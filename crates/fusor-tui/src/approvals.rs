//! The approval prompts: every `Ask` the policy leaves, queued oldest first and answered by
//! the person at the keyboard.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use fusor_agent::{Answer, Answered, ApprovalRequest, Asker};
use fusor_policy::GrantScope;
use fusor_protocol::journal::AnswerSource;
use tokio::sync::oneshot;

/// One prompt: a request and every asker waiting on its answer.
struct Pending {
    req: ApprovalRequest,
    waiters: Vec<oneshot::Sender<Answered>>,
    /// Whether the prompt was written above the live region in full, because it did not fit.
    announced: bool,
}

/// What [`ApprovalQueue::prune`] withdrew.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Withdrawn {
    /// Whether any asker was dropped.
    pub any: bool,
    /// Whether the prompt on screen was withdrawn, so another (or none) is on screen now.
    pub on_screen: bool,
}

/// The pending approval requests, oldest first. A request equal to a pending one (same tool,
/// input and working directory) joins it, and one answer goes to every asker that waits on
/// it. A request nobody waits on any more is withdrawn.
#[derive(Default)]
pub struct ApprovalQueue {
    items: VecDeque<Pending>,
    /// Prompts answered since the queue was last empty, for "2 of 5".
    answered: usize,
}

impl ApprovalQueue {
    /// Queues `req`, whose answer goes back through `waiter`. Returns whether it is a new
    /// prompt on screen, which happens only when the queue was empty.
    pub fn push(&mut self, req: ApprovalRequest, waiter: oneshot::Sender<Answered>) -> bool {
        if let Some(p) = self.items.iter_mut().find(|p| same(&p.req, &req)) {
            p.waiters.push(waiter);
            return false;
        }
        self.items.push_back(Pending {
            req,
            waiters: vec![waiter],
            announced: false,
        });
        self.items.len() == 1
    }

    /// Drops every asker that stopped waiting, and every prompt left with none.
    pub fn prune(&mut self) -> Withdrawn {
        let before = self.waiting();
        for p in &mut self.items {
            p.waiters.retain(|w| !w.is_closed());
        }
        let on_screen = self.items.front().is_some_and(|p| p.waiters.is_empty());
        self.items.retain(|p| !p.waiters.is_empty());
        self.settle();
        Withdrawn {
            any: before != self.waiting(),
            on_screen,
        }
    }

    /// The prompt on screen: the oldest.
    pub fn current(&self) -> Option<&ApprovalRequest> {
        self.items.front().map(|p| &p.req)
    }

    /// The prompt on screen's place, as "n of m".
    pub fn position(&self) -> Option<(usize, usize)> {
        (!self.items.is_empty()).then(|| (self.answered + 1, self.answered + self.items.len()))
    }

    /// Sends `answer`, as the person's, to every asker of the prompt on screen and takes it
    /// off the queue. Returns the request answered.
    pub fn answer(&mut self, answer: Answer) -> Option<ApprovalRequest> {
        let p = self.items.pop_front()?;
        for w in p.waiters {
            let _ = w.send(Answered {
                answer: answer.clone(),
                source: AnswerSource::User,
            });
        }
        self.answered += 1;
        self.settle();
        Some(p.req)
    }

    /// Marks the prompt on screen as written in full above the live region. Returns whether
    /// it had not been yet.
    pub fn announce(&mut self) -> bool {
        match self.items.front_mut() {
            Some(p) if !p.announced => {
                p.announced = true;
                true
            }
            _ => false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The askers waiting, joined ones included.
    pub fn waiting(&self) -> usize {
        self.items.iter().map(|p| p.waiters.len()).sum()
    }

    /// Drops every prompt: their askers get "nobody can approve this now".
    pub fn clear(&mut self) {
        self.items.clear();
        self.settle();
    }

    fn settle(&mut self) {
        if self.items.is_empty() {
            self.answered = 0;
        }
    }
}

/// How long without a key press before a new prompt rings the bell.
const QUIET: Duration = Duration::from_secs(5);

/// How long the person must stop typing before a prompt that appeared while they typed takes
/// its answer keys, so a key meant for the draft never answers a prompt they have not seen.
pub const PAUSE: Duration = Duration::from_secs(1);

/// Whether the person pressed a key within [`PAUSE`] of `now`.
pub fn typing(last_key: Option<Instant>, now: Instant) -> bool {
    last_key.is_some_and(|t| now.saturating_duration_since(t) < PAUSE)
}

/// Whether the person has not typed for [`QUIET`], so a new prompt rings the bell.
pub fn quiet_long_enough(last_key: Option<Instant>, now: Instant) -> bool {
    last_key.is_none_or(|t| now.saturating_duration_since(t) >= QUIET)
}

/// Whether two requests ask the same thing, so one answer serves both.
fn same(a: &ApprovalRequest, b: &ApprovalRequest) -> bool {
    a.tool == b.tool && a.input == b.input && a.cwd == b.cwd
}

/// The scope "Yes, don't ask again" grants for `req`, or `None` where it is not offered: it is
/// offered only for a `Bash` command, which the prompt shows in full (Ruling T10). The lead's
/// grant lasts the session; a task's lasts that task.
pub fn lasting_choice(req: &ApprovalRequest) -> Option<GrantScope> {
    if req.tool != "Bash" {
        return None;
    }
    Some(match &req.asker {
        Asker::Lead => GrantScope::Session,
        Asker::Sidekick { task, .. } | Asker::Runtime { task } => GrantScope::Task(*task),
    })
}

/// Who asks, as the prompt names them: "lead", "t3 · <model>" or "runtime · t3".
pub fn asker_label(asker: &Asker) -> String {
    match asker {
        Asker::Lead => "lead".into(),
        Asker::Sidekick { task, model } => format!("{task} · {model}"),
        Asker::Runtime { task } => format!("runtime · {task}"),
    }
}

/// What the request would do, in full: a command, or the tool's input.
pub fn subject(req: &ApprovalRequest) -> String {
    let field = |k: &str| req.input.get(k).and_then(serde_json::Value::as_str);
    match req.tool.as_str() {
        "Bash" => field("command").map(str::to_owned),
        "Read" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => field("file_path")
            .or_else(|| field("notebook_path"))
            .map(str::to_owned),
        "WebFetch" => field("url").map(str::to_owned),
        _ => None,
    }
    .unwrap_or_else(|| req.input.to_string())
}

#[cfg(test)]
mod tests;
