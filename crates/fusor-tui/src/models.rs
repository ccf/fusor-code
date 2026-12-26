//! Friendly model names, the model screen's rows and the question before a change.

use std::cell::Cell;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fusor_protocol::ProviderId::{Anthropic, Local, OpenAi, OpenRouter};
use fusor_protocol::critic::Depth;
use fusor_protocol::{Access, CacheTier, Effort, ModelRef, ProviderId};
use fusor_provider::Destination;
use fusor_provider::catalogue::{self, MODELS, Tier};
use fusor_provider::models::same_model;
use fusor_provider::pricing::{ModelPrice, PriceTable};
use ratatui::Frame;
use ratatui::buffer::CellWidth;
use ratatui::layout::Rect;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use rust_decimal::Decimal;
use unicode_width::UnicodeWidthStr;

use crate::CriticRole;
use crate::app::App;
use crate::commands::{self, Change, Controls, Picks, change_time, payer};
use crate::effort::{effort_change, scale};
use crate::palette::Palette;
use crate::render::{LIVE_HEIGHT, draw_lines, wrap};
use crate::sidekick::{SidekickPick, SidekickTo, tasks_text};

mod board;
mod first;
mod menu;
pub use board::Choice;
use board::{Act, Column, Columns, Host, IN_USE, Row};
pub(crate) use board::{Board, Focus, Role, STOPS, Scale};
pub use first::{
    FirstAnswer, FirstCritic, FirstModels, FirstPicks, FirstRole, FirstScreen, Refusal,
    first_models,
};
pub(crate) use menu::Menu;
pub(crate) use menu::words;

pub(crate) const PICKER_FLOOR: u16 = 10;
/// Usual height for pickers and warnings. The model board also asks
/// for its separators and any extra rows of detail.
pub(crate) const PICKER_CAP: u16 = 14;
pub(crate) const MAX_WIDTH: u16 = 96;

pub fn name(model: &ModelRef) -> String {
    catalogue::names()
        .find(|row| row.provider == model.provider && row.id == model.model)
        .map_or(model.model.as_str(), |row| row.name)
        .to_owned()
}

pub(crate) fn provider_name(provider: ProviderId) -> &'static str {
    match provider {
        Anthropic => "Anthropic",
        OpenAi => "OpenAI",
        OpenRouter => "OpenRouter",
        Local => "Local",
    }
}

fn vendor_name(vendor: &str) -> &str {
    match vendor {
        "anthropic" => "Anthropic",
        "openai" => "OpenAI",
        other => other,
    }
}

pub fn sent_to(destination: &Destination) -> String {
    if destination.vendor.is_empty() {
        provider_name(destination.provider).to_owned()
    } else {
        format!("{} through OpenRouter", vendor_name(&destination.vendor))
    }
}

/// `quiet` is whether no key came within the pause before this one: only then can it
/// answer the warning.
pub(crate) fn on_key(app: &mut App, key: KeyEvent, quiet: bool) {
    if let (Some(warning), Some(ctl)) = (&app.warning, &app.ctl) {
        if key.code == KeyCode::Esc {
            app.warning = None;
            app.wait_out(key);
            return;
        }
        // A key that follows another was not pressed to accept a cost: the rest of a
        // typed line, a held Enter, the second of a doubled answer to a prompt. Nor was
        // one pressed before the question was on screen with where it sends code.
        if !quiet || !warning.drawn {
            return;
        }
        let lead = warning.lead_facts(ctl, ctl.waiting());
        let answer = match key.code {
            KeyCode::Enter
                if key.modifiers.is_empty() && lead.as_ref().is_none_or(|l| l.limit.is_none()) =>
            {
                let now = lead.and_then(|l| l.estimate).map(|est| est.dollars);
                Change::Enter(warning.shown.get().unwrap_or(now))
            }
            // Only a lead has a conversation to compact.
            KeyCode::Char('c' | 'C')
                if lead.is_some() && (key.modifiers - KeyModifiers::SHIFT).is_empty() =>
            {
                Change::Compact
            }
            _ => return,
        };
        let changes = warning.changes.clone();
        commands::answer(app, changes, answer);
        if app.warning.is_none() {
            app.wait_out(key);
        }
        return;
    }
    if app.menu.is_some() {
        return menu::on_key(app, key);
    }
    if app.extensions.is_some() {
        return crate::extensions::on_key(app, key);
    }
    let (Some(board), Some(ctl)) = (&mut app.picker, &app.ctl) else {
        return;
    };
    let columns = columns(ctl, board, ctl.waiting().as_ref());
    let scale = scale(ctl, app.has_answered);
    match board.on_key(key, &columns, &scale) {
        Act::Stay => {}
        Act::Close => app.close_overlay_by(key),
        Act::Apply => {
            // As the typed command does before it runs.
            app.notice = None;
            let effort = board.effort();
            let [lead, sidekick, critic] = columns;
            let model = |column: Column| match column.change() {
                Some(Choice::Model(model)) => Some(model.clone()),
                _ => None,
            };
            let picks = Picks {
                lead: model(lead),
                sidekick: sidekick.change().and_then(sidekick_pick),
                critic: critic.change().and_then(Choice::typed),
                effort,
            };
            commands::change(app, picks);
            if app.picker.is_none() {
                app.close_overlay_by(key);
            }
        }
    }
}

/// The sidekick to change to, or `Some(None)` for None. Nothing picked is no change.
fn sidekick_pick(choice: &Choice) -> Option<Option<ModelRef>> {
    match choice {
        Choice::Model(model) => Some(Some(model.clone())),
        Choice::None | Choice::Auto => Some(None),
        Choice::Open => None,
    }
}

/// Read a consistent waiting change and history size for just this draw.
struct Facts<'a> {
    ctl: &'a Controls,
    waiting: Option<ModelRef>,
    size: u64,
}

impl<'a> Facts<'a> {
    /// `waiting` is the session's waiting change, read once for the draw.
    fn new(ctl: &'a Controls, waiting: Option<ModelRef>) -> Self {
        Self {
            ctl,
            waiting,
            size: ctl.switch.size(),
        }
    }

    fn price(&self, model: &ModelRef) -> Option<&ModelPrice> {
        self.ctl.switch.prices().lookup_ref(model)
    }

    /// Never the model in use: Enter there changes nothing, so nothing is compacted for it.
    fn too_large(&self, model: &ModelRef, price: &ModelPrice) -> Option<u64> {
        if *model == self.ctl.model {
            return None;
        }
        (self.ctl.compact_at)(model)
            .or(price.context_window)
            .filter(|&limit| self.size >= limit)
    }
}

/// The screen's columns for this chat. `waiting` is read once for the draw or key.
fn columns(ctl: &Controls, board: &Board, waiting: Option<&ModelRef>) -> Columns {
    let lead = lead_column(ctl, board.pick(Role::Lead), waiting);
    let next = match &lead.mark {
        Choice::Model(model) if *model != ctl.model => Some(model),
        _ => None,
    };
    let critic = critic_column(ctl, board.pick(Role::Critic), next, waiting);
    [
        lead,
        sidekick_column(ctl, board.pick(Role::Sidekick)),
        critic,
    ]
}

/// A row for each model of the tier, by the route in use or else the first that works.
/// Models in use from outside the tier, or by another route, come first.
fn tier_models(
    tier: Tier,
    in_use: &[&ModelRef],
    usable: impl Fn(&ModelRef) -> bool,
) -> Vec<ModelRef> {
    let mut models: Vec<_> = MODELS
        .iter()
        .filter(|row| row.tier == tier)
        .map(|row| {
            let routes: Vec<_> = row
                .references()
                .map(|(provider, id)| ModelRef {
                    provider,
                    model: id.to_owned(),
                })
                .collect();
            let route = in_use
                .iter()
                .copied()
                .find(|m| routes.contains(m))
                .or_else(|| routes.iter().find(|m| usable(m)));
            route.unwrap_or(&routes[0]).clone()
        })
        .collect();
    for model in in_use.iter().rev() {
        if !models.contains(model) {
            models.insert(0, (*model).clone());
        }
    }
    models
}

fn list_price(prices: &PriceTable, model: &ModelRef) -> String {
    let price = prices.lookup_ref(model);
    price.map_or_else(String::new, |p| {
        format!("{}/{}", rate(p.base.input), rate(p.base.output))
    })
}

fn sent_and_paid(model: &ModelRef, access: Access) -> String {
    let destination = sent_to(&Destination::of(model));
    format!("{destination}, your {}", payer(access))
}

/// Why a role cannot be changed in this chat, as its detail line says it.
fn kept(role: Role, model: Option<&ModelRef>, source: &str) -> String {
    let fixed = commands::fixed_by(source);
    match model {
        Some(model) => format!("This chat keeps {}: {fixed}.", name(model)),
        None => format!("This chat has no {}: {fixed}.", role.title().to_lowercase()),
    }
}

/// A column to read: the one in use stands out, and every row says why it stays.
fn read_only(mut rows: Vec<Row>, now: Choice, why: &str) -> Column {
    for row in &mut rows {
        row.usable = false;
        row.dim = row.choice != now;
        row.account = None;
        row.detail = why.to_owned();
    }
    Column::new(rows, now, None)
}

fn lead_column(ctl: &Controls, pick: Option<&Choice>, waiting: Option<&ModelRef>) -> Column {
    let facts = Facts::new(ctl, waiting.cloned());
    let key = ctl.openai_key.is_some();
    let critic = ctl.critic.active().map(|c| &c.model);
    let in_use: Vec<_> = std::iter::once(&ctl.model).chain(waiting).collect();
    let models = tier_models(Tier::Lead, &in_use, |m| ctl.roles.usable(m, key).is_ok()).into_iter();
    let rows = models.map(|model| {
        // What runs now, or was already asked for, needs no check to stay.
        let access = if in_use.contains(&&model) {
            Ok(ctl.access_for(&model))
        } else {
            ctl.roles.usable(&model, key)
        };
        let (reason, detail, account) = match access {
            Err(no) => (no.mark, format!("{} {}.", name(&model), no.why), None),
            Ok(access) => {
                let mut detail = String::new();
                if Some(&model) == waiting {
                    detail.push_str(&format!(" · waits for the {}", ctl.change_time(&model)));
                } else if model == ctl.model && waiting.is_some() {
                    detail.push_str(" · in use now");
                } else if Destination::of(&model) != Destination::of(&ctl.model) {
                    detail.push_str(" · new destination, from the next turn");
                }
                let price = facts.price(&model);
                let limit = price.and_then(|p| facts.too_large(&model, p));
                if let Some(limit) = limit {
                    detail.push_str(&format!(
                        " · too large ({} of {} tokens)",
                        separated(facts.size),
                        separated(limit)
                    ));
                    // A waiting change was asked for with its compaction.
                    if Some(&model) != waiting {
                        detail.push_str(", compacted first");
                    }
                }
                if model != ctl.model && critic.is_some_and(|c| same_model(c, &model)) {
                    detail.push_str(" · your critic turns off when it leads");
                }
                let reason = match limit {
                    Some(_) => "too large",
                    None if model == ctl.model && waiting.is_some() => IN_USE,
                    None => "",
                };
                (reason, detail, Some(sent_and_paid(&model, access)))
            }
        };
        Row {
            name: name(&model),
            price: list_price(ctl.switch.prices(), &model),
            choice: Choice::Model(model),
            reason,
            detail,
            usable: account.is_some(),
            dim: account.is_none(),
            account,
        }
    });
    let rows = rows.collect();
    let now = Choice::Model(waiting.unwrap_or(&ctl.model).clone());
    match &ctl.fixed.lead {
        Some(source) => read_only(rows, now, &kept(Role::Lead, Some(&ctl.model), source)),
        None => Column {
            waits: waiting.map(|next| ctl.change_time(next)),
            ..Column::new(rows, now, pick)
        },
    }
}

fn sidekick_column(ctl: &Controls, pick: Option<&Choice>) -> Column {
    let key = ctl.openai_key.is_some();
    let sidekick = ctl.sidekick();
    let in_use: Vec<_> = sidekick.iter().collect();
    let models = tier_models(Tier::Sidekick, &in_use, |m| {
        ctl.roles.usable(m, key).is_ok()
    })
    .into_iter();
    let mut rows: Vec<_> = models
        .map(|model| {
            let access = if in_use.contains(&&model) {
                Ok(ctl.access_for(&model))
            } else {
                ctl.roles.usable(&model, key)
            };
            let (reason, detail, account) = match access {
                Err(no) => (no.mark, format!("{} {}.", name(&model), no.why), None),
                Ok(access) => {
                    let to = Destination::of(&model);
                    // With no sidekick, code goes where the lead's does.
                    let now = sidekick.as_ref().unwrap_or(&ctl.model);
                    let new = if Destination::of(now) != to {
                        " · new destination"
                    } else {
                        ""
                    };
                    ("", new.to_owned(), Some(sent_and_paid(&model, access)))
                }
            };
            Row {
                name: name(&model),
                price: list_price(ctl.switch.prices(), &model),
                reason,
                choice: Choice::Model(model),
                detail,
                usable: account.is_some(),
                dim: account.is_none(),
                account,
            }
        })
        .collect();
    let now = sidekick.map_or(Choice::None, Choice::Model);
    let alone = "The lead does the work itself. New tasks are refused until you pick a sidekick.";
    if let Some(why) = ctl.sidekick_stays() {
        rows.push(plain_row(Choice::None, "None", String::new(), false));
        return read_only(rows, now, &why);
    }
    rows.push(match ctl.unfinished_tasks() {
        None => plain_row(Choice::None, "None", alone.to_owned(), true),
        Some(why) => Row {
            reason: "busy",
            ..plain_row(Choice::None, "None", why, false)
        },
    });
    Column {
        // Enter then records it, for a resume.
        again: pick == Some(&now) && !ctl.sidekick_kept(),
        ..Column::new(rows, now, pick)
    }
}

/// Why the critic column leaves out a model that leads, or is about to.
fn own_work(name: &str, leads: &str) -> String {
    format!("{name} {leads}, and a model cannot review its own work.")
}

fn plain_row(choice: Choice, name: &str, detail: String, usable: bool) -> Row {
    Row {
        choice,
        name: name.to_owned(),
        price: String::new(),
        account: None,
        reason: "",
        detail,
        usable,
        dim: !usable,
    }
}

/// `next` is the lead picked beside it, or the one that waits.
fn critic_column(
    ctl: &Controls,
    pick: Option<&Choice>,
    next: Option<&ModelRef>,
    waiting: Option<&ModelRef>,
) -> Column {
    let key = ctl.openai_key.is_some();
    let current = ctl.critic.active().map(|c| &c.model);
    let new_destination = |model: &ModelRef| {
        if ctl.critic_moves(model) {
            " · new destination"
        } else {
            ""
        }
    };
    let stopped = ctl.critic_switch.stopped();
    // A critic that has stopped reviews nothing, and one that becomes the lead turns off.
    let runs = |c: &&ModelRef| stopped.is_none() && !next.is_some_and(|next| same_model(c, next));
    let now = match current.filter(runs) {
        None => Choice::None,
        Some(_) if ctl.critic_choice.as_deref() == Some("auto") => Choice::Auto,
        Some(model) => Choice::Model(model.clone()),
    };
    let auto = ctl.roles.auto(&ctl.model, next, key);
    // Neither a new lead nor a new key chooses again. Only a pick does.
    let again = match pick {
        Some(Choice::Auto) => now == Choice::Auto && auto.is_some() && auto.as_ref() != current,
        Some(Choice::None) => now == Choice::None && current.is_some(),
        _ => false,
    };
    let would = auto.as_ref().map(|model| {
        let access = ctl.roles.usable(model, key);
        let access = access.unwrap_or(ctl.access_for(model));
        let sent = sent_and_paid(model, access);
        (name(model), format!("{sent}{}", new_destination(model)))
    });
    // The critic `auto` chose, unless Enter would replace it.
    let chose = ctl.critic_role().filter(|_| now == Choice::Auto && !again);
    let picks = match (&chose, would) {
        (Some(role), would) => {
            let at = sent_and_paid(&role.model, role.access);
            let mut text = format!("Auto chose {} · {at}", name(&role.model));
            if let Some((other, sent)) = would.filter(|_| auto.as_ref() != current) {
                text.push_str(&format!(" · pick Auto again for {other} · {sent}"));
            }
            text
        }
        (None, Some((model, sent))) => format!("Picks {model} now · {sent}"),
        (None, None) => "No other lead-tier model is available.".to_owned(),
    };
    let chosen = match (&chose, pick) {
        (Some(role), _) => Some(&role.model),
        (None, Some(Choice::Auto)) => auto.as_ref(),
        _ => None,
    };
    let auto_name = chosen.map_or("Auto".to_owned(), |model| format!("Auto ({})", name(model)));
    let mut off = "The lead answers without an extra review.".to_owned();
    if let Some(model) = current.filter(|_| now == Choice::None && !again) {
        let model = name(model);
        off = match stopped {
            Some(_) => format!("{model} has stopped. Pick None to remove it."),
            None => format!("{model} reviews until it leads. Pick None to turn it off now."),
        };
    }
    let models = tier_models(Tier::Lead, current.as_slice(), |m| {
        ctl.roles.usable(m, key).is_ok()
    });
    let listed = MODELS.iter().filter(|m| m.tier == Tier::Lead).count();
    let outside = models.len() - listed;
    let mut rows: Vec<_> = models
        .into_iter()
        .map(|model| {
            let text = name(&model);
            let leads = if same_model(&model, &ctl.model) {
                Some("is the lead".to_owned())
            } else if next.is_some_and(|next| same_model(&model, next)) {
                Some(if next == waiting {
                    format!("becomes the lead from the {}", ctl.change_time(&model))
                } else {
                    "is your pick for the lead".to_owned()
                })
            } else {
                None
            };
            let (reason, detail, account) = match (leads, ctl.roles.usable(&model, key)) {
                (Some(leads), _) => {
                    let mut why = own_work(&text, &leads);
                    if stopped.is_none() && current.is_some_and(|c| same_model(c, &model)) {
                        why.push_str(" It is your critic until then.");
                    }
                    ("lead", why, None)
                }
                (None, Ok(access)) => {
                    let stopped = stopped.filter(|_| Some(&model) == current);
                    let stopped = stopped
                        .map_or_else(String::new, |why| format!(" · your critic, stopped: {why}"));
                    let note = format!("{}{stopped}", new_destination(&model));
                    ("", note, Some(sent_and_paid(&model, access)))
                }
                (None, Err(no)) => (no.mark, format!("{text} {}.", no.why), None),
            };
            Row {
                name: text,
                price: list_price(ctl.switch.prices(), &model),
                choice: Choice::Model(model),
                reason,
                detail,
                usable: account.is_some(),
                dim: account.is_none(),
                account,
            }
        })
        .collect();
    let usable = auto.is_some();
    rows.insert(outside, plain_row(Choice::Auto, &auto_name, picks, usable));
    rows.insert(outside, plain_row(Choice::None, "None", off, true));
    match ctl.roles.fixed() {
        Some(source) => read_only(rows, now, &kept(Role::Critic, current, &source)),
        None => Column {
            again,
            ..Column::new(rows, now, pick)
        },
    }
}

fn rate(value: Decimal) -> String {
    let value = value.normalize();
    match value.scale() {
        1 => format!("${value:.2}"),
        _ => format!("${value}"),
    }
}

fn separated(n: u64) -> String {
    let mut digits = n.to_string();
    let mut i = digits.len();
    while i > 3 {
        i -= 3;
        digits.insert(i, ',');
    }
    digits
}

pub(crate) fn shorten(text: &str, width: usize) -> String {
    fit(Line::from(Span::raw(text)), width).to_string()
}

/// The grid normally leaves a gap beside a name. When all its cells
/// have gone, use one cell of that gap to show the omission.
pub(crate) fn shorten_name(text: &str, width: usize) -> String {
    if width == 0 && !text.is_empty() {
        return "…".into();
    }
    shorten(text, width)
}

/// The last span and how many of its graphemes to keep if the line needs a mark.
/// A change of style can fall inside a word. Reserve one cell for the mark, but
/// only use it once the line actually runs over.
fn cut_at(line: &Line<'_>, width: usize) -> Option<(usize, usize)> {
    let mut used = 0;
    let mut end = None;
    let mut word = None;
    for (i, span) in line.spans.iter().enumerate() {
        for (n, g) in span.styled_graphemes(Style::new()).enumerate() {
            let space = g.symbol.trim().is_empty();
            if space && used < width {
                word = end;
            }
            used += usize::from(g.symbol.cell_width());
            if used > width {
                // Cut inside the first word only if no whole word fits.
                return Some(word.or(end).unwrap_or_default());
            }
            if used < width && !space && g.symbol != "…" {
                end = Some((i, n + 1));
            }
        }
    }
    None
}

/// Keep the line's style and give the mark the style of the last word shown.
pub(crate) fn fit(mut line: Line<'_>, width: usize) -> Line<'_> {
    if width == 0 {
        line.spans.clear();
    } else if let Some((i, keep)) = cut_at(&line, width) {
        line.spans.truncate(i + 1);
        let last = &mut line.spans[i];
        let mut text: String = last
            .styled_graphemes(Style::new())
            .take(keep)
            .map(|g| g.symbol)
            .collect();
        text.push('…');
        last.content = text.into();
    }
    line
}

/// A caller hid more text even if this part would fit on its own.
pub(crate) fn marked(text: &str, width: usize) -> String {
    let text = text.trim_end_matches(|c: char| c.is_whitespace() || c == '…');
    shorten(&format!("{text}…"), width)
}

/// Mark the last visible word when one or more rows of detail are hidden.
pub(crate) fn limit_rows(mut rows: Vec<String>, most: usize, width: usize) -> Vec<String> {
    if rows.len() > most {
        rows.truncate(most);
        if let Some(last) = rows.last_mut() {
            *last = marked(last, width);
        }
    }
    rows
}

/// The title's count keeps a space before it, or is left out.
pub(crate) fn counted(title: &mut Line<'static>, count: String, width: usize) {
    if title.width() + 1 + count.width() <= width {
        right(title, Span::raw(count).style(Palette::DIM), width);
    }
}

pub(crate) fn right(line: &mut Line<'static>, suffix: Span<'static>, width: usize) {
    let gap = width.saturating_sub(line.width() + suffix.width());
    line.push_span(" ".repeat(gap));
    line.push_span(suffix);
}

/// What one question asks about: at most one change for each role.
#[derive(Clone, Default)]
pub(crate) struct RoleChanges {
    pub(crate) lead: Option<ModelRef>,
    pub(crate) sidekick: Option<SidekickTo>,
    /// The sidekick in use was picked, which changes at most what a resume starts on.
    pub(crate) keep: bool,
    pub(crate) critic: Option<CriticChange>,
    /// Never asked about by itself. An answer that changes a model sets it too.
    pub(crate) effort: Option<Effort>,
}

/// A critic as the question shows it. The answer resolves `choice` again.
#[derive(Clone)]
pub(crate) struct CriticChange {
    /// The name asked for, which can be `auto` or `none`.
    pub(crate) choice: String,
    /// `None` turns the critic off.
    pub(crate) role: Option<CriticRole>,
}

/// The list stays in place behind a warning opened from it.
pub(crate) struct Warning {
    changes: RoleChanges,
    /// The lead named is the one in use, only to cancel a change that waits.
    stays: bool,
    /// Set only after the terminal successfully draws the question and, for a change to
    /// another destination, the rows that name it: Enter and `c` answer nothing else.
    pub(crate) drawn: bool,
    /// Whether the last frame rendered could be answered, as [`WarningLayout::answerable`]
    /// says. The chat clears it before each draw, so only that draw's frame sets it.
    named: Cell<bool>,
    /// The Estimate row last written above the area, for a warning too tall for it.
    announced: Option<String>,
    /// The estimate a person can see, in the area or above it: the one Enter records,
    /// though the history may have grown since it was drawn.
    shown: Cell<Option<Option<Decimal>>>,
}

struct Estimate {
    rate: Decimal,
    dollars: Decimal,
    long: bool,
}

/// The request that follows also carries the new message and any tool results, and past
/// the threshold the long-prompt rate prices all of it. So "up to" uses that rate from a
/// tenth under the threshold.
fn estimate(price: &ModelPrice, tier: CacheTier, size: u64) -> Option<Estimate> {
    let (rates, long) = match &price.long_prompt {
        Some((threshold, rates)) if size.saturating_add(size / 10) > *threshold => (rates, true),
        _ => (&price.base, false),
    };
    let rate = *rates.cache_write.get(&tier)?;
    Some(Estimate {
        rate,
        dollars: Decimal::from(size) * rate / Decimal::from(1_000_000),
        long,
    })
}

/// One draw or key for a change of the lead, using the same size for the limit and the
/// estimate.
struct WarningFacts<'a> {
    lead: &'a ModelRef,
    target: &'a ModelRef,
    size: u64,
    tier: CacheTier,
    estimate: Option<Estimate>,
    limit: Option<u64>,
    /// Another change that waits, which Esc leaves waiting.
    waiting: Option<ModelRef>,
    /// The answer keys wait for a pause, and the answer row says so.
    waits: bool,
    /// The target is the critic in use, which turns off when it leads.
    reviews: bool,
}

impl Warning {
    pub(crate) fn new(changes: RoleChanges, stays: bool) -> Self {
        Self {
            changes,
            stays,
            drawn: false,
            named: Cell::new(false),
            announced: None,
            shown: Cell::new(None),
        }
    }

    /// Before a draw: a frame that does not render the question leaves it unanswerable.
    pub(crate) fn before_draw(&self) {
        self.named.set(false);
    }

    /// Whether the frame just drawn showed everything an answer confirms.
    pub(crate) fn answerable(&self) -> bool {
        self.named.get()
    }

    /// Show the full question again, including the short form's rows above the area.
    pub(crate) fn reset(&mut self) {
        *self = Self::new(self.changes.clone(), self.stays);
    }

    fn lead_facts<'a>(
        &'a self,
        ctl: &'a Controls,
        waiting: Option<ModelRef>,
    ) -> Option<WarningFacts<'a>> {
        // The lead in use is here to cancel a change that waits, which asks nothing.
        let target = self.changes.lead.as_ref().filter(|m| **m != ctl.model)?;
        let facts = Facts::new(ctl, waiting);
        let tier = fusor_provider::cache::family(target.provider, &target.model)
            .resolve((ctl.cache_intent)(target));
        let price = facts.price(target);
        Some(WarningFacts {
            lead: &ctl.model,
            target,
            size: facts.size,
            tier,
            estimate: if target.provider == ProviderId::OpenAi
                && ctl.openai_label() == crate::OpenAiLabel::Plan
            {
                None
            } else {
                price.and_then(|p| estimate(p, tier, facts.size))
            },
            limit: price.and_then(|p| facts.too_large(target, p)),
            waiting: facts.waiting,
            waits: false,
            reviews: self.changes.critic.is_none()
                && ctl
                    .critic_switch
                    .model()
                    .is_some_and(|critic| same_model(&critic, target)),
        })
    }

    /// The question's parts, the lead's first.
    fn parts(
        &self,
        ctl: &Controls,
        lead: Option<&WarningFacts<'_>>,
        waits: bool,
        (answered, busy): (bool, bool),
    ) -> Vec<Part> {
        let sidekick = self.changes.sidekick.as_ref();
        let critic = self.changes.critic.as_ref();
        let mut parts: Vec<_> = lead
            .map(WarningFacts::part)
            .into_iter()
            .chain(sidekick.map(|to| match to {
                SidekickTo::Model(pick) => {
                    let default = pick.effort.filter(|_| self.changes.effort.is_none());
                    sidekick_part(pick, default, waits)
                }
                SidekickTo::None { from } => no_sidekick_part(from, waits),
            }))
            .chain(critic.map(|c| critic_part(c.role.as_ref(), ctl.critic_role().as_ref(), waits)))
            .collect();
        if let (Some(part), Some(row)) = (parts.first_mut(), self.cancels(ctl)) {
            part.rows.push((RowName::Lead, row));
        }
        if let (Some(part), Some(effort)) = (parts.first_mut(), self.changes.effort) {
            // The lead's part says what the new lead re-reads. One that waits for the next turn
            // leaves this turn's requests to the lead in use.
            let rereads = match lead {
                _ if !answered => None,
                None => Some("the lead".to_owned()),
                Some(lead) => (busy && lead.crosses()).then(|| name(lead.lead)),
            };
            let delegates = match sidekick {
                Some(to) => to.model().is_some(),
                None => ctl.sidekick().is_some(),
            };
            let change = effort_change(ctl, effort, rereads, delegates);
            let row = format!("  Effort     {change}");
            // The lead's rows end with a blank one.
            let blank = part.rows.last().is_some_and(|(n, _)| *n == RowName::Blank);
            let at = part.rows.len() - usize::from(blank);
            part.rows.insert(at, (RowName::Effort, row));
        }
        parts
    }

    /// What an answer does to a lead that waits, when the lead chosen is the one in use.
    fn cancels(&self, ctl: &Controls) -> Option<String> {
        let next = ctl.waiting()?;
        let stays = self.changes.lead.as_ref() == Some(&ctl.model);
        stays.then(|| {
            let (lead, next) = (name(&ctl.model), name(&next));
            format!("  Lead       stays on {lead}; the change to {next} is cancelled")
        })
    }

    /// The rows it asks for. Several roles need more than the chat's own in a narrow window.
    pub(crate) fn rows_wanted(&self) -> u16 {
        let RoleChanges {
            lead,
            sidekick,
            critic,
            effort,
            // It changes nothing in this chat.
            keep: _,
        } = &self.changes;
        let roles = [
            lead.is_some(),
            sidekick.is_some(),
            critic.is_some(),
            effort.is_some(),
        ];
        match roles.into_iter().filter(|r| *r).count() {
            0 | 1 => LIVE_HEIGHT,
            _ => PICKER_CAP,
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum RowName {
    Title,
    Subtitle,
    Blank,
    History,
    Estimate,
    When,
    SentTo,
    /// Where task briefs go, and that they do.
    Briefs,
    Tasks,
    /// That a change of the lead which waits is cancelled.
    Lead,
    Sees,
    Kept,
    Critic,
    /// The effort an answer sets with the models, or the one a new sidekick brings.
    Effort,
}

/// One role's share of the question.
struct Part {
    rows: Vec<(RowName, String)>,
    /// The rows an answer confirms: without them and the title on screen, none is taken.
    needs: &'static [RowName],
    /// The answer keys, and the same without their words for an area with few rows.
    keys: &'static str,
    short: &'static str,
    /// What Esc leaves in effect.
    keep: String,
    waits: bool,
}

impl Part {
    fn text(&self, name: RowName) -> Option<&str> {
        let row = self.rows.iter().find(|(n, _)| *n == name);
        row.map(|(_, text)| text.as_str())
    }

    fn lines(&self, name: RowName, width: u16) -> Vec<Line<'static>> {
        self.text(name)
            .map_or_else(Vec::new, |text| row_lines(name, text, width))
    }
}

fn row_lines(name: RowName, text: &str, width: u16) -> Vec<Line<'static>> {
    let rows = match name {
        RowName::Blank => return vec![Line::default()],
        RowName::Briefs | RowName::Tasks | RowName::Lead | RowName::Sees | RowName::Effort => {
            hang(text, usize::from(width))
        }
        _ => wrap(text, width),
    };
    let line = |text| match name {
        RowName::Title => Line::from(text).bold(),
        RowName::Subtitle => Line::from(text).style(Palette::DIM),
        _ => Line::from(text),
    };
    rows.into_iter().map(line).collect()
}

/// A labelled row broken between words, its later rows under the first one's text.
fn hang(text: &str, width: usize) -> Vec<String> {
    const LABEL: usize = 13;
    if width < 3 * LABEL {
        return menu::words(text, width);
    }
    let (label, value) = text.split_at(LABEL);
    let rows = menu::words(value, width - LABEL).into_iter().enumerate();
    rows.map(|(i, row)| format!("{:LABEL$}{row}", if i == 0 { label } else { "" }))
        .collect()
}

/// What the person reads before the sidekick changes: where new briefs go, and what happens
/// to the tasks it has. `effort` is its pair's, when that is news.
fn sidekick_part(pick: &SidekickPick, effort: Option<Effort>, waits: bool) -> Part {
    let model = name(&pick.model);
    let sent = sent_to(&Destination::of(&pick.model));
    let now = if pick.crosses() { "" } else { " as now," };
    let payer = payer(pick.access);
    let when = if pick.refused {
        "once your ChatGPT plan is back; until then new tasks are refused"
    } else {
        "from the next attempt"
    };
    let mut rows = vec![
        (RowName::Title, format!("Change the sidekick to {model}?")),
        (
            RowName::Briefs,
            format!(
                "  Sent to    {sent},{now} using your {payer}: new task briefs and the files \
                 they name"
            ),
        ),
        (RowName::When, format!("  When       {when}")),
    ];
    if let Some(effort) = effort {
        let text = format!("  Effort     {}, its default here", effort.as_str());
        rows.push((RowName::Effort, text));
    }
    if let Some(tasks) = tasks_text(&pick.tasks, &pick.model) {
        rows.push((RowName::Tasks, format!("  Tasks      {tasks}")));
    }
    Part {
        rows,
        needs: &[RowName::Briefs, RowName::Tasks, RowName::Lead],
        keys: "Enter change · ",
        short: "Enter · Esc",
        keep: format!(
            "Esc keep {}",
            pick.from.as_ref().map_or("None".to_owned(), name)
        ),
        waits,
    }
}

/// None beside a role that is asked about. By itself it asks nothing.
fn no_sidekick_part(from: &ModelRef, waits: bool) -> Part {
    Part {
        rows: vec![(RowName::Title, "Turn the sidekick off?".to_owned())],
        needs: &[RowName::Lead],
        keys: "Enter change · ",
        short: "Enter · Esc",
        keep: format!("Esc keep {}", name(from)),
        waits,
    }
}

/// What the person reads before a critic sends code somewhere new. `now` is the critic
/// in use.
fn critic_part(role: Option<&CriticRole>, now: Option<&CriticRole>, waits: bool) -> Part {
    let keep = format!(
        "Esc keep {}",
        now.map_or("None".to_owned(), |c| name(&c.model))
    );
    let (keys, short) = ("Enter change · ", "Enter · Esc");
    let Some(role) = role else {
        return Part {
            rows: vec![(RowName::Title, "Turn the critic off?".to_owned())],
            needs: &[RowName::Lead],
            keys,
            short,
            keep,
            waits,
        };
    };
    let sees = match role.depth {
        Depth::Context => {
            "your goal, the redacted changes with surrounding code, commands with their \
             results, including text from files they read, and the draft answer"
        }
        Depth::Diff => "your goal and the redacted changes",
    };
    let sent = sent_to(&Destination::of(&role.model));
    Part {
        rows: vec![
            (
                RowName::Title,
                format!("Change the critic to {}?", name(&role.model)),
            ),
            (
                RowName::SentTo,
                format!("  Sent to    {sent}, using your {}", payer(role.access)),
            ),
            (RowName::Sees, format!("  It sees    {sees}")),
        ],
        needs: &[RowName::SentTo, RowName::Sees, RowName::Lead],
        keys,
        short,
        keep,
        waits,
    }
}

struct WarningLayout {
    lines: Vec<Line<'static>>,
    /// Every row is in the area.
    fits: bool,
    /// The Estimate row is in the area.
    live: bool,
    /// Enter and `c` can be taken: the area shows every new destination. False only when
    /// the titles, the rows that name one and the answer row do not fit the area together.
    answerable: bool,
}

impl WarningFacts<'_> {
    /// What Esc leaves in effect: the model in use, and a change that already waits.
    fn keep(&self) -> String {
        match &self.waiting {
            Some(next) => {
                let when = change_time(self.lead, next);
                format!("esc keep {} ({} {when})", name(self.lead), name(next))
            }
            None if self.limit.is_some() => "esc keep".to_owned(),
            None => format!("esc keep {}", name(self.lead)),
        }
    }

    /// Whether the change sends the conversation somewhere it is not sent now.
    fn crosses(&self) -> bool {
        Destination::of(self.target) != Destination::of(self.lead)
    }

    fn part(&self) -> Part {
        let target = name(self.target);
        let size = separated(self.size);
        let mut history = format!("{size} tokens");
        if let Some(est) = &self.estimate {
            let tier = match self.tier {
                CacheTier::Auto => String::new(),
                tier => format!("{} ", tier.as_str()),
            };
            let long = if est.long { ", long prompt" } else { "" };
            let rate = est.rate.normalize();
            let decimals = rate.scale().max(2) as usize;
            history.push_str(&format!(
                " at ${rate:.decimals$} per million ({tier}cache write{long})"
            ));
        }
        let destination = Destination::of(self.target);
        let crosses = self.crosses();
        let (subtitle, cost, keys, short) = if let Some(limit) = self.limit {
            (
                format!(
                    "About {size} tokens here; {target} takes {}. Compact first.",
                    separated(limit)
                ),
                "not shown: the conversation is compacted first".to_owned(),
                "c compact first, then change · ",
                "c · esc",
            )
        } else {
            let cost = match &self.estimate {
                None => "cost unknown".to_owned(),
                Some(est) => {
                    let amount = crate::status::usd(est.dollars);
                    let small = amount == "<$0.01";
                    let amount = |about: &str| match small {
                        true => "under $0.01".to_owned(),
                        false => format!("{about} {amount}"),
                    };
                    // A change to another destination waits while the turn goes on and
                    // the history grows, so its figure is no ceiling.
                    if crosses {
                        let amount = amount("about");
                        format!("{amount} at this size; more if this turn adds to it")
                    } else {
                        let amount = amount("up to about");
                        format!("{amount} to re-read this history, then cached reads")
                    }
                }
            };
            (
                format!(
                    "{target} may have no cache here: its first request may re-read everything."
                ),
                cost,
                "enter change · c compact first, then change · ",
                "enter · c · esc",
            )
        };
        let mut sent = sent_to(&destination);
        let time = change_time(self.lead, self.target);
        let when = if crosses {
            sent.push_str(" as well, from the next turn");
            format!("at the start of the {time}")
        } else {
            sent.push_str(", as now");
            format!("at the {time}")
        };
        let mut rows = vec![
            (RowName::Title, format!("Change the lead to {target}?")),
            (RowName::Subtitle, subtitle),
            (RowName::Blank, String::new()),
            (RowName::History, format!("  History    {history}")),
            (RowName::Estimate, format!("  Estimate   {cost}")),
            (RowName::When, format!("  When       {when}")),
            (RowName::SentTo, format!("  Sent to    {sent}")),
            (RowName::Kept, "  Kept       for this session only".into()),
        ];
        if self.reviews {
            let off = "  Critic     turns off then, as a model cannot review its own work";
            rows.push((RowName::Critic, off.into()));
        }
        rows.push((RowName::Blank, String::new()));
        Part {
            rows,
            needs: if crosses { &[RowName::SentTo] } else { &[] },
            keys,
            short,
            keep: self.keep(),
            waits: self.waits,
        }
    }
}

/// The answer row and what Esc leaves in effect.
fn answer_row(parts: &[Part]) -> (String, String) {
    let keep = match parts {
        [part] => part.keep.clone(),
        [first, ..] if first.keys.starts_with('E') => "Esc change nothing".to_owned(),
        _ => "esc change nothing".to_owned(),
    };
    let keys = parts.first().map_or("", |part| part.keys);
    (format!("{keys}{keep}"), keep)
}

/// The answer row of an area too small to show where code would be sent: the longest form
/// that takes one row. Esc still declines.
fn too_small(keep: &str, width: u16) -> String {
    let forms = [
        format!("window too small to confirm · {keep}"),
        "window too small to confirm · esc".to_owned(),
    ];
    let fits = |text: &String| wrap(text, width).len() == 1;
    let form = forms.into_iter().find(fits);
    form.unwrap_or_else(|| "too small · esc".to_owned())
}

/// The answer row of an area with few rows while the keys wait.
const SHORT_WAIT: &str = "wait · esc";

fn layout(parts: &[Part], width: u16, height: u16) -> WarningLayout {
    let width = width.min(MAX_WIDTH);
    let height = usize::from(height);
    let rows = parts.iter().flat_map(|part| &part.rows);
    let mut lines: Vec<_> = rows
        .flat_map(|(name, text)| row_lines(*name, text, width))
        .collect();
    let dim = |text: &str| {
        wrap(text, width)
            .into_iter()
            .map(|s| Line::from(s).style(Palette::DIM))
    };
    let (answer, keep) = answer_row(parts);
    let mut answers: Vec<_> = dim(&answer).collect();
    let mut wait: Vec<_> = dim(&format!("keys active in a moment · {keep}")).collect();
    if lines.len() + answers.len() > height {
        lines.retain(|line| !line.spans.is_empty());
    }
    let fits = lines.len() + answers.len() <= height;
    let mut live = fits;
    let mut answerable = true;
    if !fits {
        // The rows that name a new destination are the last to go: they stay in the area
        // under their titles, ahead of the figures and the pointer.
        let needed: Vec<Vec<_>> = parts
            .iter()
            .map(|part| {
                let rows = part.needs.iter();
                rows.flat_map(|name| part.lines(*name, width)).collect()
            })
            .collect();
        let sent = needed.iter().map(Vec::len).sum::<usize>();
        // A question about another role, or about several, confirms every model it names,
        // so its titles stay whole. The lead's own keeps the first row of its title.
        let alone = parts.len() == 1;
        let whole = !alone
            || parts
                .iter()
                .any(|part| part.text(RowName::History).is_none());
        let titles: Vec<_> = parts
            .iter()
            .map(|part| {
                let mut title = part.lines(RowName::Title, width);
                title.truncate(if whole { title.len() } else { 1 });
                title
            })
            .collect();
        let titled = titles.iter().map(Vec::len).sum::<usize>();
        let named = if alone && sent == 0 { 0 } else { titled + sent };
        // Keep the answers even when they wrap over several rows.
        if named + answers.len() > height {
            answers = dim(parts.first().map_or("esc", |part| part.short)).collect();
            wait = dim(SHORT_WAIT).collect();
        }
        answerable = named == 0 || named + answers.len() <= height;
        if answerable {
            let room = height.saturating_sub(answers.len());
            let pointer: Vec<_> = dim("  (shown in full above)").collect();
            // Under the title, the figures Enter confirms stay in the area while rows
            // allow, so they are the session's as it is now and not as it was when the
            // rest was written above. History goes before the pointer does.
            let mut spare = room.saturating_sub(titled + sent);
            live = true;
            lines.clear();
            for ((part, title), needed) in parts.iter().zip(titles).zip(needed) {
                lines.extend(title);
                let history = part.lines(RowName::History, width);
                let estimate = part.lines(RowName::Estimate, width);
                if estimate.len() > spare {
                    live = false;
                } else {
                    if history.len() + estimate.len() + pointer.len() <= spare {
                        spare -= history.len();
                        lines.extend(history);
                    }
                    spare -= estimate.len();
                    lines.extend(estimate);
                }
                lines.extend(needed);
            }
            lines.extend(pointer);
            lines.truncate(room);
        } else {
            // Nothing here can be confirmed, and the answer row says so. What rows
            // are left show where code would be sent.
            answers = dim(&too_small(&keep, width)).collect();
            live = false;
            lines = needed.into_iter().flatten().collect();
            lines.truncate(height.saturating_sub(answers.len()));
        }
    }
    if answerable && parts.iter().any(|part| part.waits) {
        // In place of the answers and on as many rows, so nothing moves when the keys
        // come alive. Esc never waits.
        // A critic's answers can be shorter than the wait line, which is then the short one.
        let rows = answers.len();
        if wait.len() > rows {
            wait = dim(SHORT_WAIT).collect();
        }
        answers = wait;
        answers.resize(rows, Line::default());
    }
    lines.extend(answers.into_iter().take(height));
    WarningLayout {
        lines,
        fits,
        live,
        answerable,
    }
}

/// Writes a warning too tall for its area above it, once. Where even its Estimate row
/// has no room in the area, the figures are written again whenever that row changes: the
/// figure a person can see when they press Enter is the one recorded.
pub(crate) fn announce(app: &mut App, area: Rect) {
    // Under a plan prompt the question is not on screen. It is measured when it returns.
    let Some(height) = app.overlay_rows() else {
        return;
    };
    let height = height.min(area.height);
    let (Some(warning), Some(ctl)) = (&mut app.warning, &app.ctl) else {
        return;
    };
    let lead = warning.lead_facts(ctl, ctl.waiting());
    let parts = warning.parts(ctl, lead.as_ref(), false, (app.has_answered, app.busy));
    let layout = layout(&parts, area.width, height);
    if layout.fits {
        return;
    }
    // Only the lead's part has figures, and it comes first.
    let figures = [RowName::Title, RowName::History, RowName::Estimate]
        .map(|name| parts[0].text(name).unwrap_or_default().to_owned());
    let estimate = figures[2].clone();
    let notes = match &warning.announced {
        None => {
            let rows = parts.iter().flat_map(|part| &part.rows);
            let mut notes: Vec<_> = rows.map(|(_, text)| text.clone()).collect();
            notes.push(answer_row(&parts).0);
            notes
        }
        Some(last) if !layout.live && *last != estimate => figures.to_vec(),
        Some(_) => return,
    };
    if let Some(lead) = lead {
        warning
            .shown
            .set(Some(lead.estimate.map(|est| est.dollars)));
    }
    warning.announced = Some(estimate);
    app.transcript
        .block(notes.into_iter().map(crate::transcript::Row::note));
}

/// A question about the lead is answered once its model is the one in use: it closes, and
/// an Enter on its way to it chooses nothing under it. Other roles asked about with it are
/// still asked about.
pub(crate) fn close_answered(app: &mut App) {
    let (Some(warning), Some(ctl)) = (&mut app.warning, &app.ctl) else {
        return;
    };
    if warning.changes.lead.as_ref() != Some(&ctl.model) {
        // Another model leads now, so going back to this one is a change to ask about.
        warning.stays = false;
        return;
    }
    warning.changes.lead = None;
    let asked = !std::mem::take(&mut warning.stays);
    let asks = warning.changes.sidekick.is_some() || warning.changes.critic.is_some();
    warning.reset();
    let line = format!(
        "model: {} is in use now, so the question about changing to it is closed",
        ctl.model
    );
    if !asks {
        app.warning = None;
    }
    app.wait_out_enter();
    if asked {
        app.transcript.aside_note(&line);
    }
}

/// Ask for the whole model board separately from save, extensions and
/// confirmation screens. Keep its allocation when a warning covers it,
/// so a cancelled choice can return to the board in place.
pub(crate) fn board_rows(app: &App, width: u16) -> Option<u16> {
    let board = app.picker.as_ref()?;
    let ctl = app.ctl.as_ref()?;
    let (columns, scale) = shown_board(app, ctl, board, ctl.waiting().as_ref());
    let rows = board.chat_rows(
        &columns,
        &scale,
        usize::from(width.min(board::BOARD_WIDTH)),
        app.scanner.as_deref(),
    );
    Some(u16::try_from(rows).unwrap_or(u16::MAX))
}

/// The board as it is measured and drawn. Display copies are scanned before a custom name
/// is clipped or a detail wraps. The actual choices are also used for navigation and stay
/// untouched.
fn shown_board(
    app: &App,
    ctl: &Controls,
    board: &Board,
    waiting: Option<&ModelRef>,
) -> (Columns, board::Scale) {
    let mut columns = columns(ctl, board, waiting);
    let mut scale = scale(ctl, app.has_answered);
    let safe = |text: &str| crate::words::Typed::Command.show(text, app.scanner.as_deref());
    for row in columns.iter_mut().flat_map(|c| &mut c.rows) {
        row.name = safe(&row.name);
        row.detail = safe(&row.detail);
    }
    scale.detail = safe(&scale.detail);
    (columns, scale)
}

pub(crate) fn render(app: &App, frame: &mut Frame) {
    let (Some(ctl), Some(height)) = (&app.ctl, app.overlay_rows()) else {
        return;
    };
    let area = frame.area();
    // Once for the whole draw, so the columns and the question agree.
    let waiting = ctl.waiting();
    let height = if app.picker.is_some() && app.warning.is_none() {
        // Spare board gaps yield to the panel before taking any of the
        // rows that previously belonged to it.
        height.max(area.height.saturating_sub(app.panel.height()))
    } else {
        height
    }
    .min(area.height);
    let colours = app.palette();
    let panel = app.panel.lines(
        area.width,
        area.height - height,
        std::time::SystemTime::now(),
        app,
    );
    draw_lines(&panel, frame.buffer_mut());
    let rect = Rect {
        y: area.y + panel.len() as u16,
        width: if app.warning.is_some() || app.menu.is_some() {
            area.width.min(MAX_WIDTH)
        } else {
            area.width
        },
        height,
        ..area
    };
    let mut draw = |lines| Paragraph::new(colours.resolve(lines)).render(rect, frame.buffer_mut());
    if let Some(warning) = &app.warning {
        let waits = !warning.drawn || app.answers_wait(std::time::Instant::now());
        let mut lead = warning.lead_facts(ctl, waiting);
        if let Some(lead) = &mut lead {
            lead.waits = waits;
        }
        let parts = warning.parts(ctl, lead.as_ref(), waits, (app.has_answered, app.busy));
        let layout = layout(&parts, rect.width, height);
        warning.named.set(layout.answerable);
        if let Some(lead) = lead.filter(|_| layout.live) {
            warning
                .shown
                .set(Some(lead.estimate.map(|est| est.dollars)));
        }
        draw(layout.lines);
        return;
    }
    let style = colours.act;
    if let Some(menu) = &app.menu {
        let lines = menu.lines((rect.width, rect.height), style);
        draw(lines);
        return;
    }
    if let (Some(screen), Some(shared)) = (&app.extensions, &ctl.extensions) {
        let lines = screen.lines(
            &shared.view(),
            (rect.width, rect.height),
            style,
            &ctl.policy.home,
            app.scanner.as_deref(),
        );
        draw(lines);
        return;
    }
    let Some(board) = &app.picker else { return };
    let (columns, scale) = shown_board(app, ctl, board, waiting.as_ref());
    let size = (usize::from(rect.width), usize::from(rect.height));
    let scanner = app.scanner.as_deref();
    let lines = board.lines(&columns, &scale, vec![], size, style, scanner);
    draw(lines);
}

#[cfg(test)]
pub(crate) mod tests;
