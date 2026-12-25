//! /cost reads the session once. The live meter cannot say which models
//! contributed, which work was on a plan, or what is missing from the log.

use std::collections::{BTreeMap, BTreeSet};

use fusor_protocol::{Access, ModelRef, ProviderId, Timestamp};
use fusor_provider::pricing::PriceTable;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use rust_decimal::Decimal;

use super::Controls;
use crate::app::App;
use crate::palette::Palette;
use crate::transcript::{Kind, Row};
use crate::words::width;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CostRole {
    Lead,
    Sidekick,
    Critic,
    Scout,
    /// Spend recorded only in step checkpoints.
    Unattributed,
}

/// A missing receipt or price leaves the amount unknown. Keep any known part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Charge {
    Known(Decimal),
    Unknown(Option<Decimal>),
}

/// A model can have both plan and metered records, even for one role.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ModelCost {
    pub metered: Option<Charge>,
    pub plan: bool,
}

#[derive(Debug)]
pub struct SessionCost {
    pub total: Charge,
    /// Keep the logged provider:model keys distinct until display.
    pub rows: BTreeMap<(CostRole, String), ModelCost>,
    /// Without the lead log, even a currently selected model with no
    /// surviving receipts may have incurred charges.
    pub lead_log_missing: bool,
    pub issue: Option<String>,
    pub stale: bool,
}

/// Keep cents even for a whole dollar, and every significant place beyond
/// cents. Rounding each role separately can make the rows disagree with the sum.
fn usd(amount: Decimal) -> String {
    let amount = amount.normalize();
    if amount.scale() > 2 {
        format!("${amount}")
    } else {
        format!("${amount:.2}")
    }
}

impl Charge {
    fn text(self) -> String {
        match self {
            Self::Known(amount) => usd(amount),
            Self::Unknown(None) => "Unknown".into(),
            Self::Unknown(Some(part)) => format!("Unknown ({} known)", usd(part)),
        }
    }
}

impl ModelCost {
    fn text(&self) -> String {
        match (self.metered, self.plan) {
            (Some(amount), true) => format!("{} metered + ChatGPT plan", amount.text()),
            (Some(amount), false) => amount.text(),
            (None, true) => "ChatGPT plan".into(),
            (None, false) => "Unknown".into(),
        }
    }
}

fn name(key: &str) -> String {
    // A log key is already resolved. Parsing it as a new choice could turn
    // an old id into a different model through an alias.
    let mut name = if let Some((p, model)) = key.split_once(':')
        && let Some(provider) = ProviderId::ALL.into_iter().find(|id| id.as_str() == p)
    {
        crate::model_name(&ModelRef {
            provider,
            model: model.into(),
        })
    } else {
        key.to_owned()
    };
    name.retain(|ch| !ch.is_control());
    name
}

// Snapshot the roles when the person asks. They may switch while the logs are read.
type Choices = BTreeMap<CostRole, (String, Access)>;

fn choices(ctl: &Controls) -> Choices {
    let mut current =
        BTreeMap::from([(CostRole::Lead, (ctl.model.to_string(), ctl.lead_access()))]);
    if let Some(model) = ctl.sidekick() {
        current.insert(
            CostRole::Sidekick,
            (model.to_string(), ctl.access_for(&model)),
        );
    }
    if let Some(critic) = ctl.critic_role()
        && ctl.critic_switch.stopped().is_none()
    {
        current.insert(CostRole::Critic, (critic.model.to_string(), critic.access));
    }
    current
}

impl SessionCost {
    fn model_rows(mut self, current: Choices, c: &Palette, rows: &mut Vec<Row>) {
        // Only a missing or unpriced receipt makes a model unknown. A role
        // without any requests still has its own payer.
        for (&role, (model, access)) in &current {
            let row = self.rows.entry((role, model.clone())).or_default();
            let in_lead_log = matches!(role, CostRole::Lead | CostRole::Critic);
            match access {
                Access::Plan => row.plan = true,
                Access::Metered if in_lead_log && self.lead_log_missing => {
                    row.metered.get_or_insert(Charge::Unknown(None));
                }
                Access::Metered => {
                    row.metered.get_or_insert(Charge::Known(Decimal::ZERO));
                }
            }
        }
        let mut routes = BTreeMap::<_, BTreeSet<_>>::new();
        for (_, key) in self.rows.keys() {
            routes.entry(name(key)).or_default().insert(key);
        }
        for (role, label) in [
            (CostRole::Lead, "Lead"),
            (CostRole::Sidekick, "Sidekick"),
            (CostRole::Critic, "Critic"),
            (CostRole::Scout, "Scout"),
        ] {
            let current_key = current.get(&role).map(|(key, _)| key);
            let mut models: Vec<_> = self
                .rows
                .iter()
                .filter(|((r, _), _)| *r == role)
                .map(|((_, key), cost)| (key, cost.text()))
                .collect();
            if models.is_empty() && role != CostRole::Scout {
                rows.push(Row::report(label, 13, Span::styled("None", c.dim), c.dim));
            }
            // Show the current model first, keeping earlier models with their roles.
            models.sort_by_key(|(key, _)| Some(*key) != current_key);
            for (key, amount) in models {
                let mut model = name(key);
                if routes[&model].len() > 1 {
                    model = key.replace(char::is_control, "");
                }
                let padding = " ".repeat(15usize.saturating_sub(width(&model)).max(2));
                let mut line = Line::raw(format!("{model}{padding}{amount}"));
                if role != CostRole::Scout && Some(key) != current_key {
                    line.push_span(Span::styled("  earlier", c.dim));
                }
                rows.push(Row::report(label, 13, line, c.dim));
            }
        }
        if let Some(cost) = self.rows.get(&(CostRole::Unattributed, String::new())) {
            rows.push(Row::report("Unattributed", 16, cost.text(), c.dim));
        }
    }
}

pub(super) fn show(app: &mut App, line: &str) {
    let Some(ctl) = &app.ctl else {
        return super::no_session(app);
    };
    let store = ctl.store.clone();
    let id = *ctl.lock.id();
    let switch = ctl.switch.clone();
    let read = ctl.text.cost;
    let current = choices(ctl);
    let at = Timestamp::now();
    let c = app.palette();
    // The report arrives in a later block, possibly after other messages.
    app.transcript.block([app.command_row(line)]);
    app.costs.spawn_blocking(move || {
        let prices = switch.prices();
        let report = read(&store, &id, prices, at)?;
        Ok(rows(report, current, prices, c))
    });
}

pub(crate) fn finish(
    app: &mut App,
    result: Result<Result<Vec<Row>, String>, tokio::task::JoinError>,
) {
    match result.unwrap_or_else(|e| Err(e.to_string())) {
        Ok(rows) => app.transcript.block(rows),
        Err(why) => app
            .transcript
            .aside_note(&format!("Cannot read the cost of this session. {why}")),
    }
}

impl App {
    pub(crate) async fn finish_costs(&mut self) {
        while let Some(result) = self.costs.join_next().await {
            finish(self, result);
        }
    }
}

fn rows(report: SessionCost, current: Choices, prices: &PriceTable, c: Palette) -> Vec<Row> {
    let metered = if report.rows.values().any(|m| m.plan) {
        " metered"
    } else {
        ""
    };
    let mut rows = vec![Row::report(
        "",
        2,
        Line::from(vec![
            Span::styled(report.total.text(), c.plain.add_modifier(Modifier::BOLD)),
            Span::raw(format!("{metered} so far in this session")),
        ]),
        c.dim,
    )];

    if let Some(issue) = &report.issue {
        rows.push(Row::report(
            "",
            2,
            Line::styled(format!("Cost is incomplete because {issue}."), c.dim),
            c.dim,
        ));
    }
    rows.push(Row::new(Kind::Blank, ""));
    let stale = report.stale;
    report.model_rows(current, &c, &mut rows);
    rows.push(Row::new(Kind::Blank, ""));
    let date = prices.as_of;
    let stale = if stale {
        " (estimate may be stale)"
    } else {
        ""
    };
    let note = format!(
        "Prices as of {} {} {}{stale}. An answer that you interrupt is not counted.",
        date.day(),
        date.month(),
        date.year()
    );
    rows.push(Row::report("", 2, Line::styled(note, c.dim), c.dim));
    rows.push(Row::report(
        "",
        2,
        Line::from(vec![
            Span::styled("/stats", c.act),
            Span::styled(" has the tokens.", c.dim),
        ]),
        c.dim,
    ));
    rows
}

#[cfg(test)]
mod tests;
