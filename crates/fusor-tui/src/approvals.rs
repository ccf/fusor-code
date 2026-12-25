//! The approval prompts: every `Ask` the policy leaves, queued oldest first and answered by
//! the person at the keyboard.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use fusor_agent::live::InputId;
use fusor_agent::{Answer, Answered, ApprovalCoverage, ApprovalRequest, Asker};
use fusor_policy::GrantScope;
use fusor_protocol::journal::AnswerSource;
use tokio::sync::oneshot;

mod display;

struct Waiter {
    req: ApprovalRequest,
    tx: oneshot::Sender<Answered>,
    skill: Option<(InputId, String)>,
}

/// One prompt: a request and every asker waiting on its answer, each with who it is.
struct Pending {
    waiters: Vec<Waiter>,
    folder: String,
    command: Vec<ratatui::text::Line<'static>>,
    preview: Option<crate::diff::Preview>,
    /// The notice included in the last complete copy above the live
    /// region. Empty for no notice, absent until the first copy.
    announced: Option<String>,
    /// Earliest read time for an answer, once these choices reached
    /// the terminal and any typing pause elapsed.
    accept_from: Option<Instant>,
    /// First frame of the choices still on screen.
    shown: Option<Instant>,
}

impl Pending {
    /// Empty groups are removed by prune. The first live request supplies
    /// the title, policy explanation and default scope.
    fn request(&self) -> &ApprovalRequest {
        &self.waiters[0].req
    }
}

/// What changed on the queue. A question with a different set of
/// callers keeps its text and any refusal the person is typing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueChange {
    Front,
    Callers,
    Behind,
    None,
}

/// The pending approval requests, oldest first. A request equal to a pending one (same tool,
/// input, working directory, reason and details) joins it. One answer goes to every asker waiting on
/// it. A request nobody waits on any more is withdrawn.
#[derive(Default)]
pub struct ApprovalQueue {
    items: VecDeque<Pending>,
    /// Unshown inputs in submission order. Only the first ask takes its line.
    pub(crate) inputs: BTreeMap<InputId, String>,
    /// Time on screen of withdrawn or answered cards and choices, until the reader catches up.
    withdrawn: VecDeque<(Instant, Option<Instant>)>,
    /// The last rendering cut off part of the selected scope.
    pub scope_clipped: std::cell::Cell<bool>,
    /// Prompts answered since the queue was last empty, for "2 of 5".
    answered: usize,
}

impl ApprovalQueue {
    /// Queues `req`, whose answer goes back through `waiter`.
    pub fn push(&mut self, mut req: ApprovalRequest, tx: oneshot::Sender<Answered>) -> QueueChange {
        // Identity is for display only. Keep it out of the grouping decision.
        let skill = req
            .details
            .typed
            .take()
            .and_then(|id| self.inputs.remove_entry(&id));
        if let Some((i, p)) = self
            .items
            .iter_mut()
            .enumerate()
            .find(|(_, p)| same(p.request(), &req))
        {
            p.waiters.push(Waiter { req, tx, skill });
            p.announced = None;
            return if i == 0 {
                QueueChange::Callers
            } else {
                QueueChange::Behind
            };
        }
        self.items.push_back(Pending {
            folder: display::folder(&req),
            command: display::command(&req),
            preview: None,
            waiters: vec![Waiter { req, tx, skill }],
            announced: None,
            accept_from: None,
            shown: None,
        });
        if self.items.len() == 1 {
            QueueChange::Front
        } else {
            QueueChange::Behind
        }
    }

    /// The lead checks inputs in order. At the first question, any earlier
    /// inputs left after refusals have been accepted but not yet displayed.
    pub fn take_skill(&mut self) -> Option<(Vec<String>, String)> {
        let (id, text) = self
            .items
            .front_mut()?
            .waiters
            .iter_mut()
            .filter(|w| !w.tx.is_closed())
            .find_map(|w| w.skill.take())?;
        let before = self
            .inputs
            .extract_if(..id, |_, _| true)
            .map(|(_, t)| t)
            .collect();
        Some((before, text))
    }

    /// Drops every asker that stopped waiting, and every prompt left with none.
    pub fn prune(&mut self) -> QueueChange {
        let mut change = QueueChange::None;
        for (index, p) in self.items.iter_mut().enumerate() {
            let count = p.waiters.len();
            p.waiters.retain(|w| !w.tx.is_closed());
            if p.waiters.len() == count {
                continue;
            }
            if change == QueueChange::None {
                change = if index != 0 {
                    QueueChange::Behind
                } else if p.waiters.is_empty() {
                    QueueChange::Front
                } else {
                    QueueChange::Callers
                };
            }
            p.announced = None;
            if let Some(first) = p.waiters.first() {
                p.folder = display::folder(&first.req);
            }
        }
        if change == QueueChange::Front {
            self.hidden();
        }
        self.items.retain(|p| !p.waiters.is_empty());
        self.settle();
        change
    }

    /// The prompt on screen: the oldest.
    pub fn current(&self) -> Option<&ApprovalRequest> {
        self.items.front().map(Pending::request)
    }

    /// A task can join a prompt first raised by the lead, or leave it again.
    pub fn task_waiting(&self) -> bool {
        self.items.front().is_some_and(|p| {
            p.waiters
                .iter()
                .any(|w| w.req.asker != Asker::Lead && !w.tx.is_closed())
        })
    }

    /// The prompt on screen's place, as "n of m".
    pub fn position(&self) -> Option<(usize, usize)> {
        (!self.items.is_empty()).then(|| (self.answered + 1, self.answered + self.items.len()))
    }

    /// Sends `answer`, as the person's, to every asker of the prompt on screen and takes it
    /// off the queue. Returns the request answered.
    pub fn answer(&mut self, answer: Answer) -> Option<ApprovalRequest> {
        self.answer_each(|_| answer.clone())
    }

    /// Sends each asker of the prompt on screen its own answer, as the person's, and takes
    /// the prompt off the queue: askers joined on one command may need different scopes.
    /// Returns the request answered.
    pub fn answer_each(&mut self, answer: impl Fn(&Asker) -> Answer) -> Option<ApprovalRequest> {
        self.hidden();
        let p = self.items.pop_front()?;
        let mut first = None;
        for w in p.waiters {
            let _ = w.tx.send(Answered {
                answer: answer(&w.req.asker),
                source: AnswerSource::User,
            });
            first.get_or_insert(w.req);
        }
        self.answered += 1;
        self.settle();
        first
    }

    /// Only callers with identical details can share an answer.
    pub fn offers_grant(&self) -> bool {
        self.current().and_then(lasting_choice).is_some()
    }

    /// The task already has the grant, so only the session can benefit.
    pub fn session_only(&self) -> bool {
        self.current().is_some_and(|r| r.details.session_only)
    }

    /// Include each new notice in full even if an earlier copy of the
    /// question has already gone into scrollback.
    pub fn announce(&mut self, notice: Option<&str>) -> bool {
        let Some(p) = self.items.front_mut() else {
            return false;
        };
        if let Some(previous) = &p.announced
            && notice.is_none_or(|text| text == previous)
        {
            return false;
        }
        p.announced = Some(notice.unwrap_or_default().to_owned());
        true
    }

    /// The frame just drawn showed the prompt on screen.
    pub fn drawn(&mut self) {
        let now = Instant::now();
        if let Some((_, replaced)) = self.withdrawn.back_mut() {
            replaced.get_or_insert(now);
        }
        if let Some(p) = self.items.front_mut() {
            p.shown.get_or_insert(now);
            p.accept_from.get_or_insert(now);
        }
    }

    /// Keys arrive in read order, possibly after another card has come and gone.
    pub fn withdrawn_key(&mut self, read: Instant) -> bool {
        while self
            .withdrawn
            .pop_front_if(|(_, replaced)| replaced.is_some_and(|at| read >= at))
            .is_some()
        {}
        self.withdrawn
            .front()
            .is_some_and(|(shown, _)| read >= *shown)
    }

    pub fn hidden(&mut self) {
        if let Some(p) = self.items.front_mut() {
            p.accept_from = None;
            if let Some(shown) = p.shown.take() {
                self.withdrawn.push_back((shown, None));
            }
        }
    }

    /// Whether the oldest prompt is still to be drawn: nobody has read what it asks.
    pub fn unread(&self) -> bool {
        self.items.front().is_some_and(|p| p.accept_from.is_none())
    }

    /// A key already read during the pause may still be in the channel.
    pub fn delay_until(&mut self, at: Instant) {
        if let Some(from) = self.items.front_mut().and_then(|p| p.accept_from.as_mut()) {
            *from = (*from).max(at);
        }
    }

    pub fn too_early(&self, read: Instant) -> bool {
        self.items
            .front()
            .is_some_and(|p| p.accept_from.is_none_or(|from| read < from))
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The askers waiting, joined ones included.
    #[cfg(test)]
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
    // A live scout can be asking about exactly the same path or command as
    // the lead. Keep the scout's reason and identity visible in its own ask.
    a.tool == b.tool
        && a.input == b.input
        && a.cwd == b.cwd
        && a.reason == b.reason
        && a.details == b.details
}

/// Redaction can make distinct names identical. Use the same fallback
/// on the card and in the transcript, leaving the request untouched.
pub fn coverage(req: &ApprovalRequest) -> &ApprovalCoverage {
    use ApprovalCoverage::{Partial, Stripped, Unnamed};
    let mut names = std::collections::HashSet::new();
    if let Partial { covered, still_ask } = &req.details.coverage
        && covered.iter().chain(still_ask).any(|s| !names.insert(s))
    {
        return if still_ask.is_empty() {
            &Stripped
        } else {
            &Unnamed
        };
    }
    &req.details.coverage
}

/// The scope "Yes, don't ask again" grants for `req`, or `None` where it is not offered: it is
/// offered only for a `Bash` command, which the prompt shows in full (Ruling T10). The lead's
/// grant lasts the session. A task defaults to its own scope when that can help.
pub fn lasting_choice(req: &ApprovalRequest) -> Option<GrantScope> {
    let details = &req.details;
    let useful = details.coverage != ApprovalCoverage::None;
    (req.tool == "Bash" && useful && !details.acceptance)
        .then(|| scope_for(&req.asker, details.session_only))
}

/// The scope a lasting grant has for `asker`: the session for the lead, and for a task its
/// own task, or the session when `widened` (Tab, Ruling T10).
pub fn scope_for(asker: &Asker, widened: bool) -> GrantScope {
    match asker {
        Asker::Lead => GrantScope::Session,
        _ if widened => GrantScope::Session,
        Asker::Sidekick { task, .. } | Asker::Runtime { task } => GrantScope::Task(*task),
    }
}

/// Who asks, as the prompt names them: "lead", "t3 · <model>" or "runtime · t3".
pub fn asker_label(asker: &Asker) -> String {
    match asker {
        Asker::Lead => "lead".into(),
        Asker::Sidekick { task, model } => format!("{task} · {model}"),
        Asker::Runtime { task } => format!("runtime · {task}"),
    }
}

/// The task a task's asker is for, as "t3".
pub fn asker_task(asker: &Asker) -> String {
    match asker {
        Asker::Lead => "the lead".into(),
        Asker::Sidekick { task, .. } | Asker::Runtime { task } => task.to_string(),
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
        "apply_patch" => field("path").map(str::to_owned),
        "WebFetch" => field("url").map(str::to_owned),
        _ => None,
    }
    .unwrap_or_else(|| req.input.to_string())
}

#[cfg(test)]
mod tests;
