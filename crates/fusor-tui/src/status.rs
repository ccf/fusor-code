//! Two independently fitted rows under the editor. The detailed `/status` report
//! keeps its own wording, including reasons that would crowd out the other facts.

use std::sync::Arc;

use fusor_agent::SpendMeter;
use fusor_policy::PermissionMode;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use rust_decimal::Decimal;
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::models;
use crate::palette::Palette;

const SEP: &str = " · ";

/// What the status line says about the session, after what the chat is doing.
#[derive(Debug, Clone)]
pub struct Status {
    /// The lead's model, as the request names it.
    pub model: String,
    pub effort: String,
    /// The model's context window in tokens, when the price table knows it.
    pub window: Option<u64>,
    /// The last answered request's prompt, in tokens; `None` before the first answer.
    pub context: Option<u64>,
    /// The session's meter: the lead's spend and its sidekicks'.
    pub meter: Option<Arc<SpendMeter>>,
    pub mode: PermissionMode,
    pub delegating: bool,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            model: String::new(),
            effort: String::new(),
            window: None,
            context: None,
            meter: None,
            mode: PermissionMode::Default,
            delegating: false,
        }
    }
}

impl Status {
    fn context_percent(&self) -> Option<u64> {
        self.window
            .map(|w| self.context.unwrap_or(0).saturating_mul(100) / w.max(1))
    }

    /// How much of the model's window the last request used, for `/status`.
    pub fn context_use(&self) -> String {
        match self.context_percent() {
            None => "context: window unknown".into(),
            Some(percent) => format!("context {percent}%"),
        }
    }

    /// The session's spend so far, in dollars and cents.
    pub fn spend(&self) -> String {
        let spent = self.meter.as_ref().map_or(Decimal::ZERO, |m| m.spent());
        let mut text = usd(spent);
        if self.meter.as_ref().is_some_and(|m| m.has_plan()) {
            text.push_str(" metered");
        }
        text
    }
}

fn capitalized(text: &str) -> String {
    let mut text = text.to_owned();
    if let Some(first) = text.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    text
}

impl App {
    /// Keep the plan and any pending change with the lead, ahead of the
    /// working keyboard hint when there is not room for both.
    fn lead(&self) -> (String, bool) {
        let Some(ctl) = &self.ctl else {
            return (self.status.model.clone(), false);
        };
        let mut lead = models::name(&ctl.model);
        // A plan charge on the session meter could be from a sidekick or a past lead.
        let plan = ctl.plan_provider == Some(ctl.model.provider);
        if plan {
            lead.push_str(" Using ChatGPT plan");
        }
        let waiting = ctl.waiting();
        if let Some(next) = &waiting {
            lead.push_str(&format!(
                " ({} {})",
                models::name(next),
                ctl.change_time(next)
            ));
        }
        lead.retain(|ch| !ch.is_control());
        (lead, plan || waiting.is_some())
    }

    /// The state and whether to offer /help after the last fact.
    fn state(&self, room: usize, colours: &Palette) -> (Line<'static>, bool) {
        let mut line = Line::default();
        let (state, keys) = if let Some(hint) = self.status_hint() {
            hint
        } else {
            if self.busy {
                let style = if self.true_colour && self.colour_enabled {
                    Style::new().fg(self.spark.1)
                } else {
                    Style::new()
                };
                line.push_span(Span::styled(self.spark.0.to_string(), style));
                line.push_span(" ");
            }
            match (self.quitting, self.busy) {
                (true, true) => ("Quitting after this turn", ""),
                (true, false) => ("Quitting", ""),
                (false, true) if self.interrupting => ("Interrupting…", ""),
                (false, true) => {
                    let keys = [
                        "(Esc or Ctrl+C interrupts · Enter queues)",
                        "(Esc stops · Enter queues)",
                    ]
                    .into_iter()
                    .find(|keys| line.width() + "Working ".width() + keys.width() <= room)
                    .unwrap_or("");
                    ("Working", keys)
                }
                (false, false) => return (Line::styled("Ready", colours.ready), true),
            }
        };
        if !state.is_empty() {
            line.push_span(Span::styled(state, colours.active));
        }
        if !keys.is_empty() {
            if !state.is_empty() {
                line.push_span(" ");
            }
            for (i, key) in keys.split(SEP).enumerate() {
                if i > 0 {
                    line.push_span(Span::styled(SEP, colours.separator));
                }
                line.push_span(Span::styled(key, colours.label));
            }
        }
        (line, false)
    }

    pub fn status_lines(&self, width: u16) -> Vec<Line<'static>> {
        const LEAD: &str = "Lead: ";
        let width = usize::from(width);
        let c = Palette::new(self.colour_enabled, self.true_colour);
        let s = &self.status;
        let (lead, annotated) = self.lead();
        let room = if annotated {
            width.saturating_sub(SEP.width() + LEAD.width() + lead.width())
        } else {
            width
        };
        let (state, ready) = self.state(room, &c);
        let context = s
            .context_percent()
            .map_or_else(|| "Window unknown".into(), |p| format!("{p}%"));
        // Follow the lead's compaction threshold, using the same share of the
        // full window even if automatic compaction is disabled.
        let threshold = self
            .ctl
            .as_ref()
            .and_then(|ctl| (ctl.compact_at)(&ctl.model))
            .or_else(|| fusor_agent::compact_at(s.window, true, None));
        let high = s
            .context
            .zip(threshold)
            .is_some_and(|(used, at)| used >= at);
        let exhausted = s.meter.as_ref().is_some_and(|m| m.exhausted());

        // Keep a prefix of each row. Drop help, cost, context, effort, then lead.
        let first = fit_row(
            state,
            width,
            &c,
            [
                (LEAD, lead, c.value),
                ("Effort: ", capitalized(&s.effort), c.value),
                ("Context: ", context, if high { c.active } else { c.value }),
                (
                    "Cost: ",
                    s.spend(),
                    if exhausted { c.active } else { c.value },
                ),
                (
                    "",
                    if ready { "/help for commands" } else { "" }.into(),
                    c.label,
                ),
            ],
        );

        // The reviewer and sandbox are unavailable in this build, in every mode.
        let mode = if s.mode == PermissionMode::Default {
            c.value
        } else {
            c.attention
        };
        let (delegation, style) = if s.delegating {
            ("On", c.value)
        } else {
            ("Off", c.attention)
        };
        let second = fit_row(
            Line::default(),
            width,
            &c,
            [
                ("Mode: ", capitalized(s.mode.name()), mode),
                ("Delegation: ", delegation.into(), style),
                ("Sandbox: ", "Off".into(), c.value),
                ("Auto reviewer: ", "Off".into(), c.value),
            ],
        );
        vec![first, second]
    }

    #[cfg(test)]
    pub fn status_rows(&self, width: u16) -> Vec<String> {
        self.status_lines(width)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[cfg(test)]
    pub fn status_line(&self) -> String {
        self.status_rows(u16::MAX).join(SEP)
    }
}

/// Append whole facts only. The first item (state or mode) always gets a row,
/// even if a very narrow window can show only part of it.
fn fit_row(
    mut row: Line<'static>,
    width: usize,
    colours: &Palette,
    facts: impl IntoIterator<Item = (&'static str, String, Style)>,
) -> Line<'static> {
    for (label, value, style) in facts {
        if value.is_empty() {
            continue;
        }
        if !row.spans.is_empty() {
            if row.width() + SEP.width() + label.width() + value.width() > width {
                // Signal when even delegation is hidden on a tiny terminal.
                if label == "Delegation: " && row.width() < width {
                    row.push_span(Span::styled("…", colours.separator));
                }
                break;
            }
            row.push_span(Span::styled(SEP, colours.separator));
        }
        if !label.is_empty() {
            row.push_span(Span::styled(label, colours.label));
        }
        row.push_span(Span::styled(value, style));
    }
    models::fit(row, width)
}

/// `$1.23`, or `<$0.01` for a spend too small to show in cents.
pub fn usd(d: Decimal) -> String {
    if d > Decimal::ZERO && d < Decimal::new(1, 2) {
        "<$0.01".into()
    } else {
        format!("${:.2}", d.round_dp(2))
    }
}

/// The sandbox as this build has it (Ruling T2).
pub const SANDBOX: &str = "sandbox: off (not in this build)";

/// `parts` joined with ` · ` into rows of at most `width` columns, breaking only between
/// parts; a part wider than `width` takes a row of its own.
pub fn pack(parts: &[String], width: usize) -> Vec<String> {
    let mut rows: Vec<String> = Vec::new();
    for p in parts {
        match rows.last_mut() {
            Some(row) if row.chars().count() + SEP.chars().count() + p.chars().count() <= width => {
                row.push_str(SEP);
                row.push_str(p);
            }
            _ => rows.push(p.clone()),
        }
    }
    rows
}

#[cfg(test)]
mod tests;
