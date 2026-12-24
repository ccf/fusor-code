//! Two independently fitted rows under the editor. The detailed `/status` report
//! keeps its own wording, including reasons that would crowd out the other facts.

use std::sync::Arc;

use fusor_agent::{ContextReading, EffortSwitch, SpendMeter};
use fusor_policy::PermissionMode;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use rust_decimal::Decimal;
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::models;
use crate::palette::Palette;

pub(crate) const SEP: &str = " · ";
const LEAD: &str = "Lead: ";

/// A state followed by its key help, including any space between them.
pub(crate) type Hint = (&'static str, &'static str);

/// Prefer the full wording, then shorter complete instructions. Only the
/// shortest variant can be clipped on an exceptionally narrow screen.
fn hint(width: usize, choices: &[Hint]) -> Hint {
    choices
        .iter()
        .find(|(state, keys)| state.width() + keys.width() <= width)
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
    fn context_percent(&self) -> Option<String> {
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

    /// How much of the model's window is in use, for `/status`.
    pub fn context_use(&self) -> String {
        match self.context_percent() {
            None => "context: window unknown".into(),
            Some(percent) => format!("context {percent}"),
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

pub(crate) fn capitalized(text: &str) -> String {
    let mut text = text.to_owned();
    if let Some(first) = text.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    text
}

fn mode_fact(mode: PermissionMode, width: usize) -> (&'static str, &'static str) {
    let name = match mode {
        PermissionMode::Default => "Default",
        PermissionMode::AcceptEdits => "Accept edits",
        PermissionMode::Plan => "Plan",
        PermissionMode::Auto => "Auto",
        PermissionMode::DontAsk => "Don't ask",
        PermissionMode::BypassPermissions => "Bypass permissions",
    };
    if "Mode: ".width() + name.width() <= width {
        ("Mode: ", name)
    } else if let Some((word, _)) = name.split_once(' ')
        && word.width() == width
    {
        // Don't spend the last cell of a whole word on a truncation mark.
        ("", word)
    } else {
        ("", name)
    }
}

impl App {
    /// The current lead owns its access label. A pending switch is optional.
    fn lead(&self, room: usize) -> String {
        let Some(ctl) = &self.ctl else {
            return self.status.model.clone();
        };
        let mut lead = models::name(&ctl.model);
        lead.retain(|ch| !ch.is_control());
        // A plan charge on the session meter could be from a sidekick or a past lead.
        if ctl.plan_provider == Some(ctl.model.provider) {
            lead.push_str(" Using ChatGPT plan");
        }
        if let Some(next) = ctl.waiting() {
            let mut suffix = format!(" ({} {})", models::name(&next), ctl.change_time(&next));
            suffix.retain(|ch| !ch.is_control());
            if lead.width() + suffix.width() <= room {
                lead.push_str(&suffix);
            }
        }
        lead
    }

    /// Reserve the state before its spark, and the lead before the working hint.
    fn state_and_lead(
        &self,
        width: usize,
        exhausted: bool,
        c: &Palette,
    ) -> (Line<'static>, String, bool) {
        let prompt = self.status_hints();
        let mut ready = false;
        // Only a question, or a stop that the person has to lift, needs them.
        let mut needed = false;
        let mut working = false;
        let choices: &[Hint] = match (prompt, self.quitting, self.busy) {
            (Some(hints), _, _) => {
                needed = self.asking();
                hints
            }
            (None, true, true) => &[("Quitting after this turn", ""), ("Quitting", "")],
            (None, true, false) => &[("Quitting", "")],
            (None, false, true) if self.interrupting => {
                &[("Interrupting…", ""), ("Interrupting", "")]
            }
            (None, false, true) => {
                working = true;
                &[("Working", "")]
            }
            (None, false, false) if exhausted => {
                needed = true;
                &[("Budget reached", ""), ("Budget…", ""), ("Budget", "")]
            }
            (None, false, false) => {
                ready = true;
                &[("Ready", "")]
            }
        };
        let (state, mut keys) = hint(width, choices);
        // Keys that do nothing yet are not where the person can act.
        let waits = self.approvals.current().is_some() && self.pausing(std::time::Instant::now());
        let mut line = Line::default();
        if prompt.is_none() && self.busy && state.width() + 2 <= width {
            line.push_span(Span::styled(self.spark.0.to_string(), c.spark));
            line.push_span(" ");
        }
        if !state.is_empty() {
            let style = if needed { c.need } else { c.plain };
            line.push_span(Span::styled(state, style.add_modifier(Modifier::BOLD)));
        }
        let room = width.saturating_sub(line.width() + keys.width());
        let prefix = SEP.width() + LEAD.width();
        let lead = self.lead(room.saturating_sub(prefix));
        if working {
            let available = if !lead.is_empty() && prefix + lead.width() <= room {
                room - prefix - lead.width()
            } else {
                room
            };
            keys = [
                " (Esc or Ctrl+C interrupts · Enter queues)",
                " (Esc stops · Enter queues)",
            ]
            .into_iter()
            .find(|keys| keys.width() <= available)
            .unwrap_or("");
        }
        for (i, key) in keys.split(SEP).enumerate() {
            if i > 0 {
                line.push_span(Span::styled(SEP, c.dim));
            }
            if !key.is_empty() {
                line.push_span(Span::styled(key, if waits { c.dim } else { c.act }));
            }
        }
        (line, lead, ready)
    }

    pub(crate) fn palette(&self) -> Palette {
        Palette::new(
            self.colour_enabled,
            self.true_colour,
            self.light_background,
            self.background,
            self.spark.1,
        )
    }

    pub fn status_lines(&self, width: u16) -> Vec<Line<'static>> {
        let width = usize::from(width);
        let c = self.palette();
        let s = &self.status;
        let exhausted = s.meter.as_ref().is_some_and(|m| m.exhausted());
        let (state, lead, ready) = self.state_and_lead(width, exhausted, &c);
        let context = s
            .context_percent()
            .unwrap_or_else(|| "Window unknown".into());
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
            .is_some_and(|(used, at)| used.tokens >= at);

        let effort = s.effort.as_ref().map_or("", |e| e.get().as_str());
        let effort = capitalized(effort);
        // Keep a prefix of each row. Drop help, cost, context, effort, then lead.
        let first = fit_row(
            state,
            width,
            &c,
            [
                (LEAD, lead, c.plain),
                ("Effort: ", effort, c.plain),
                (
                    "Context: ",
                    context,
                    if high {
                        c.plain.add_modifier(Modifier::BOLD)
                    } else {
                        c.plain
                    },
                ),
                (
                    "Cost: ",
                    s.spend(),
                    if exhausted { c.need } else { c.plain },
                ),
                (
                    "",
                    if ready { "/help for commands" } else { "" }.into(),
                    c.act,
                ),
            ],
        );

        // The reviewer and sandbox are unavailable in this build, in every mode.
        let delegation = if s.delegating { "On" } else { "Off" };
        let (label, name) = mode_fact(s.mode, width);
        let scouts = match self.panel.scouts {
            0 => String::new(),
            n => n.to_string(),
        };
        // The next task's. Each row of the task list names its own.
        let sidekick = self.ctl.as_ref().and_then(|ctl| ctl.sidekick());
        let mut sidekick = sidekick.map_or_else(String::new, |m| models::name(&m));
        sidekick.retain(|ch| !ch.is_control());
        let second = fit_row(
            Line::default(),
            width,
            &c,
            [
                (label, name.into(), c.plain),
                ("Scouts: ", scouts, c.plain),
                ("Delegation: ", delegation.into(), c.plain),
                ("Sidekick: ", sidekick, c.plain),
                ("Sandbox: ", "Off".into(), c.plain),
                ("Auto reviewer: ", "Off".into(), c.plain),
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
                    row.push_span(Span::styled("…", colours.dim));
                }
                break;
            }
            row.push_span(Span::styled(SEP, colours.dim));
        }
        if !label.is_empty() {
            row.push_span(Span::styled(label, colours.dim));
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
