//! The status line's facts: the model and its effort, how full its context is, the session's
//! spend, the permission mode, delegation and the sandbox.

use std::sync::Arc;

use fusor_agent::SpendMeter;
use fusor_policy::PermissionMode;
use rust_decimal::Decimal;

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
    /// The facts in the order they show, each a piece the line may wrap between.
    /// `next` includes the waiting model's name and when it takes effect.
    pub fn facts(&self, model: &str, next: Option<&str>) -> Vec<String> {
        let model = match next {
            Some(next) => format!("{model} ({next})"),
            None => model.to_owned(),
        };
        let mut out: Vec<String> = [model, self.effort.clone()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect();
        out.push(self.context_use());
        out.push(self.spend());
        out.push(format!("mode: {}", self.mode.name()));
        // The reviewer is parked, so `auto` asks the person (Ruling T1).
        if self.mode == PermissionMode::Auto {
            out.push("auto reviewer: not available, asks come to you".into());
        }
        out.push(format!(
            "delegation: {}",
            if self.delegating { "on" } else { "off" }
        ));
        out.push(SANDBOX.into());
        out
    }

    /// How much of the model's window the last request used.
    pub fn context_use(&self) -> String {
        match (self.context, self.window) {
            (_, None) => "context: window unknown".into(),
            (None, Some(_)) => "context 0%".into(),
            (Some(used), Some(w)) => format!("context {}%", used.saturating_mul(100) / w.max(1)),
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
    const SEP: &str = " · ";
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
