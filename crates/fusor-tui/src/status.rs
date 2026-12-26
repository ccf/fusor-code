//! Two independently fitted rows under the editor. The detailed `/status` report
//! keeps its own wording, including reasons that would crowd out the other facts.

use std::sync::Arc;
use std::time::Instant;

use crossterm::event::KeyCode;
use fusor_agent::{ContextReading, EffortSwitch, SpendMeter};
use fusor_policy::PermissionMode;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use rust_decimal::Decimal;

use crate::app::App;
use crate::models;
use crate::palette::Palette;
use crate::words::{line_width, width as cells};

pub(crate) const SEP: &str = " · ";
const GAP: usize = 2;

/// A state and a series of keys with the dim words that follow each key.
/// An empty key introduces words before the first key, or a pause with no keys.
pub(crate) type Hint = (&'static str, &'static [(&'static str, &'static str)]);

/// Prefer the full wording, then shorter complete instructions. Only the
/// shortest variant can be clipped on an exceptionally narrow screen.
fn hint(width: usize, choices: &[Hint]) -> Hint {
    choices
        .iter()
        .find(|(state, keys)| {
            let help: usize = keys
                .iter()
                .map(|(key, words)| cells(key) + cells(words))
                .sum();
            cells(state) + help <= width
        })
        .or_else(|| choices.last())
        .copied()
        .unwrap_or_default()
}

/// What the status line says about the session, after what the chat is doing.
#[derive(Debug, Clone)]
pub struct Status {
    /// The lead's model, as the request names it.
    pub model: String,
    /// What the lead's next request asks for.
    pub effort: Option<EffortSwitch>,
    /// The model's context window in tokens, when the price table knows it.
    pub window: Option<u64>,
    /// The lead's latest measured prompt or estimate of the current history.
    pub context: Option<ContextReading>,
    /// The session's meter: the lead's spend and its sidekicks'.
    pub meter: Option<Arc<SpendMeter>>,
    pub mode: PermissionMode,
    pub delegating: bool,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            model: String::new(),
            effort: None,
            window: None,
            context: None,
            meter: None,
            mode: PermissionMode::Default,
            delegating: false,
        }
    }
}

impl Status {
    pub(crate) fn context_percent(&self) -> Option<String> {
        let window = self.window?;
        let tokens = self.context.map_or(0, |c| c.tokens);
        let percent = tokens.saturating_mul(100) / window.max(1);
        let mark = if self.context.is_some_and(|c| c.estimated) {
            "~"
        } else {
            ""
        };
        Some(format!("{mark}{percent}%"))
    }

    fn spend_parts(&self) -> (String, &'static str) {
        let spent = self.meter.as_ref().map_or(Decimal::ZERO, |m| m.spent());
        let note = match self
            .meter
            .as_deref()
            .map(|m| (m.has_plan(), m.is_partial()))
        {
            Some((true, true)) => " metered partial",
            Some((true, false)) => " metered",
            Some((false, true)) => " partial",
            _ => "",
        };
        (usd(spent), note)
    }

    /// What the cost in the status row says, and whether it is marked as used up.
    pub(crate) fn cost(&self) -> (String, bool) {
        let exhausted = self.meter.as_ref().is_some_and(|m| m.exhausted());
        (self.spend(), exhausted)
    }

    /// The session's spend so far, in dollars and cents.
    pub fn spend(&self) -> String {
        let (amount, note) = self.spend_parts();
        amount + note
    }
}

pub(crate) fn mode_name(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Default => "Default",
        PermissionMode::AcceptEdits => "Accept edits",
        PermissionMode::Plan => "Plan",
        PermissionMode::Auto => "Auto",
        PermissionMode::DontAsk => "Don't ask",
        PermissionMode::BypassPermissions => "Bypass permissions",
    }
}

fn clean(mut name: String) -> String {
    name.retain(|ch| !ch.is_control());
    name
}

/// Fit the two ends independently. Never cut into the right group.
fn aligned(mut left: Line<'static>, right: Line<'static>, width: usize) -> Line<'static> {
    let gap = width.saturating_sub(line_width(&left) + line_width(&right));
    if gap >= GAP && !right.spans.is_empty() {
        left.push_span(" ".repeat(gap));
        left.spans.extend(right.spans);
        left
    } else {
        models::fit(left, width)
    }
}

impl App {
    /// Whether a key named in the status row does nothing yet.
    fn key_waits(&self, key: &str, now: Instant) -> bool {
        match key {
            "p" | "c" => self.quit_dialog.as_ref().is_some_and(|q| !q.drawn),
            "Esc" => {
                self.repeat_blocked(KeyCode::Esc, false, now)
                    || self.plan_prompt.in_front()
                        && !self.plan_prompt.confirming()
                        && self.answers_wait(now)
            }
            "Enter" => {
                self.repeat_blocked(KeyCode::Enter, false, now) || self.approval_enter_blocked(now)
            }
            _ => false,
        }
    }

    /// Whether the last frame dims a key that works by now, as when that frame is
    /// what the key waited for.
    pub(crate) fn dims_a_working_key(&self) -> bool {
        let now = Instant::now();
        self.dimmed.borrow().iter().any(|k| !self.key_waits(k, now))
    }

    /// Leave room for the state before its spark and for the keys before the facts.
    fn state(&self, width: usize, exhausted: bool, c: &Palette) -> Line<'static> {
        let prompt = self.status_hints();
        let mut needed = false;
        let count = self.landings.waiting().count();
        let choices: &[Hint] = match (prompt, self.quitting, self.busy) {
            (Some(hints), _, _) => {
                needed = self.asking();
                hints
            }
            (None, true, true) => &[("Quitting after this turn", &[]), ("Quitting", &[])],
            (None, true, false) => &[("Quitting", &[])],
            (None, false, true) if self.interrupting => {
                &[("Interrupting…", &[]), ("Interrupting", &[])]
            }
            (None, false, _) if count > 0 => {
                let state = if count == 1 {
                    "1 change waits for you".to_owned()
                } else {
                    format!("{count} changes wait for you")
                };
                let state = if cells(&state) <= width {
                    state
                } else {
                    format!("{count} waiting")
                };
                return Line::from(Span::styled(state, c.need.add_modifier(Modifier::BOLD)));
            }
            (None, false, true) if self.menu_open() => &[
                (
                    "Working",
                    &[("", SEP), ("Esc", " closes · "), ("Ctrl+C", " stops")],
                ),
                ("", &[("Esc", " closes · "), ("Ctrl+C", " stops")]),
                ("Working", &[("", SEP), ("Esc", " closes")]),
                ("", &[("Esc", " closes")]),
            ],
            (None, false, true) => &[
                (
                    "Working",
                    &[("", SEP), ("Esc", " stops · "), ("Enter", " queues")],
                ),
                ("Working", &[("", SEP), ("Esc", " stops")]),
                ("Working", &[]),
            ],
            (None, false, false) if exhausted => {
                needed = true;
                &[("Budget reached", &[]), ("Budget…", &[]), ("Budget", &[])]
            }
            (None, false, false) => &[("Ready", &[])],
        };
        let show_spark = prompt.is_none() && self.busy;
        // The working hint must fit with the spark or fall back to a shorter
        // variant. A state without keys can use the spark's cells itself.
        let room = if show_spark && !self.quitting && !self.interrupting {
            width.saturating_sub(2)
        } else {
            width
        };
        let (state, keys) = hint(room, choices);
        let mut line = Line::default();
        if show_spark && cells(state) + 2 <= width {
            line.push_span(Span::styled(self.spark.0.to_string(), c.spark));
            line.push_span(" ");
        }
        if !state.is_empty() {
            let style = if needed { c.need } else { c.plain };
            line.push_span(Span::styled(state, style.add_modifier(Modifier::BOLD)));
        }
        let now = Instant::now();
        for &(key, words) in keys {
            if !key.is_empty() {
                let style = if self.key_waits(key, now) {
                    self.dimmed.borrow_mut().push(key);
                    c.dim
                } else {
                    c.act.add_modifier(Modifier::BOLD)
                };
                line.push_span(Span::styled(key, style));
            }
            line.push_span(Span::styled(words, c.dim));
        }
        line
    }

    pub(crate) fn palette(&self) -> Palette {
        let mut palette = Palette::new(
            self.colour_enabled,
            self.true_colour,
            self.light_background,
            self.background,
            self.spark.1,
        );
        if !self.motion {
            palette.spark = palette.resting_spark();
        }
        palette
    }

    fn context_fact(&self, c: &Palette) -> Line<'static> {
        let s = &self.status;
        let Some(percent) = s.context_percent() else {
            return Line::from(Span::styled("Window unknown", c.dim));
        };
        // Follow the lead's compaction threshold even if automatic compaction is off.
        let threshold = self
            .ctl
            .as_ref()
            .and_then(|ctl| (ctl.compact_at)(&ctl.model))
            .or_else(|| fusor_agent::compact_at(s.window, true, None));
        let high = s
            .context
            .zip(threshold)
            .is_some_and(|(used, at)| used.tokens >= at);
        let style = if high {
            c.plain.add_modifier(Modifier::BOLD)
        } else {
            c.plain
        };
        Line::from(vec![
            Span::styled(percent, style),
            Span::styled(" context", c.dim),
        ])
    }

    /// Reserve the cost first, then the lead, context and finally effort. Draw
    /// these in reading order, leaving the amount in the last column.
    fn facts(&self, room: usize, compact: bool, exhausted: bool, c: &Palette) -> Line<'static> {
        let s = &self.status;
        let (amount, note) = s.spend_parts();
        let mut cost = Line::from(Span::styled(
            amount,
            if exhausted { c.need } else { c.plain },
        ));
        if !note.is_empty() {
            cost.push_span(Span::styled(note, c.dim));
        }
        let cost_width = line_width(&cost);
        if cost_width >= room {
            return cost;
        }

        let lead = clean(
            self.ctl
                .as_ref()
                .map_or_else(|| s.model.clone(), |ctl| models::name(&ctl.model)),
        );
        let mut free = room - cost_width;
        let mut right = Line::default();
        let sep = Span::styled(SEP, c.dim);
        let gap = cells(SEP);
        if !lead.is_empty() {
            let needed = cells(&lead) + gap;
            if needed > free {
                return cost;
            }
            free -= needed;
            right.push_span(Span::styled(lead, c.plain));
            right.push_span(sep.clone());
        }
        let context = self.context_fact(c);
        if let Some(left) = free.checked_sub(line_width(&context) + gap) {
            if let Some(effort) = &s.effort {
                let short = effort.get().as_str();
                let full = format!("{short} effort");
                let effort = if !compact && cells(&full) + gap <= left {
                    full
                } else {
                    short.to_owned()
                };
                if cells(&effort) + gap <= left {
                    right.push_span(Span::styled(effort, c.dim));
                    right.push_span(sep.clone());
                }
            }
            right.spans.extend(context.spans);
            right.push_span(sep);
        }
        right.spans.extend(cost.spans);
        right
    }

    fn settings(&self, width: usize, c: &Palette) -> Line<'static> {
        let mode = self.status.mode;
        let style = match mode {
            PermissionMode::Default => c.dim,
            PermissionMode::BypassPermissions => c.plain.add_modifier(Modifier::BOLD),
            _ => c.plain,
        };
        let mut name = mode_name(mode);
        if let Some((word, _)) = name.split_once(' ')
            && cells(word) == width
        {
            name = word;
        }
        let mut left = Line::from(Span::styled(name, style));
        if mode != PermissionMode::BypassPermissions && line_width(&left) + cells(" mode") <= width
        {
            left.push_span(Span::styled(" mode", style));
        }
        let ctl = self.ctl.as_ref();
        let sidekick = match ctl.and_then(|ctl| ctl.sidekick()) {
            Some(model) => {
                let off = if self.status.delegating {
                    ""
                } else {
                    " · off"
                };
                format!("Sidekick {}{off}", clean(models::name(&model)))
            }
            None if self.status.delegating => "Sidekick on".to_owned(),
            None => "No sidekick".to_owned(),
        };
        // Fit notes only in the space left beside the sidekick. Reserve the
        // pending lead's name before adding optional details.
        let room = width.saturating_sub(line_width(&left));
        let mut free = room.checked_sub(cells(&sidekick) + GAP).unwrap_or(room);
        let pending = ctl.and_then(|ctl| {
            let next = ctl.waiting()?;
            let model = clean(models::name(&next));
            let when = ctl.change_time(&next);
            Some([
                format!("Next lead {model} {when}"),
                format!("Lead {model} {when}"),
                format!("Next lead {model}"),
            ])
        });
        let size = |text: &str| cells(SEP) + cells(text);
        let mut note = |text: &str| {
            left.push_span(Span::styled(SEP, c.dim));
            left.push_span(Span::styled(text.to_owned(), c.dim));
        };
        let reserve = pending
            .as_ref()
            .map(|[_, _, short]| size(short))
            .filter(|&n| n <= free)
            .unwrap_or(0);
        if self.panel.scouts > 0 {
            let n = self.panel.scouts;
            let label = if n == 1 { "scout" } else { "scouts" };
            let scouts = format!("{n} {label}");
            if size(&scouts) + reserve <= free {
                note(&scouts);
                free -= size(&scouts);
            }
        }
        // Shorten the plan note if that keeps the switch timing visible.
        // A plan charge on the meter may belong to a sidekick or a past lead.
        if ctl.is_some_and(|ctl| ctl.plan_provider == Some(ctl.model.provider)) {
            let short = "Using plan";
            let keep = pending
                .as_ref()
                .map(|[_, timed, _]| size(timed))
                .filter(|&n| n + size(short) <= free)
                .unwrap_or(reserve);
            if let Some(plan) = ["Using ChatGPT plan", "ChatGPT plan", short]
                .into_iter()
                .find(|text| size(text) + keep <= free)
            {
                note(plan);
                free -= size(plan);
            }
        }
        if let Some(lead) = pending
            .as_ref()
            .and_then(|labels| labels.iter().find(|text| size(text) <= free))
        {
            note(lead);
        }
        let right = Line::from(Span::styled(sidekick, c.dim));
        aligned(left, right, width)
    }

    pub fn status_lines(&self, width: u16) -> Vec<Line<'static>> {
        let width = usize::from(width);
        let c = self.palette();
        let exhausted = self.status.meter.as_ref().is_some_and(|m| m.exhausted());
        let state = self.state(width, exhausted, &c);
        let room = width.saturating_sub(line_width(&state) + GAP);
        let facts = self.facts(room, width <= 60, exhausted, &c);
        vec![aligned(state, facts, width), self.settings(width, &c)]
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

/// `$1.23`, or `<$0.01` for a spend too small to show in cents.
pub fn usd(d: Decimal) -> String {
    if d > Decimal::ZERO && d < Decimal::new(1, 2) {
        "<$0.01".into()
    } else {
        format!("${:.2}", d.round_dp(2))
    }
}

#[cfg(test)]
mod tests;
