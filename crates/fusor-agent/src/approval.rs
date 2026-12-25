//! Approval: every `Ask` a session's policy leaves goes to an [`Approver`] (Ruling 12).

use std::path::PathBuf;

use async_trait::async_trait;
use fusor_policy::GrantScope;
use fusor_protocol::AskClass;
use fusor_protocol::journal::{AnswerSource, ApprovalRecord, RecordedAnswer, RecordedScope};
use fusor_protocol::task::TaskId;
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

mod details;
mod parts;
pub use details::{
    ApprovalCause, ApprovalCoverage, ApprovalDetails, MergeCause, MergeDetails, MergeDiff,
    MergeFile, SkillCommand,
};
pub use parts::{CommandPart, command_parts};

/// The comment on the `No` given when nobody can answer, with [`AnswerSource::Unavailable`].
pub const NOBODY_CAN_ANSWER: &str = "nobody can approve this now";

/// Requests a [`ChannelApprover`] queues before `ask` waits for room.
const CHANNEL_DEPTH: usize = 16;

/// One question for the approver: a tool call the policy left at `Ask`.
#[derive(Debug, Clone, PartialEq)]
pub struct ApprovalRequest {
    pub tool: String,
    pub input: Value,
    pub cwd: PathBuf,
    /// The policy's reason for asking.
    pub reason: String,
    /// Presentation only. The reviewer and the journal use the original reason.
    pub details: ApprovalDetails,
    pub asker: Asker,
    /// Who may answer: the reviewer only for a reviewable ask (Ruling S1).
    pub class: AskClass,
}

impl ApprovalRequest {
    /// Scrub presentation fields when handing a question to the approver.
    /// Preserve the call and the original reason for the reviewer and log.
    pub fn with_redacted_details(mut self, scanner: &fusor_secrets::Scanner) -> Self {
        self.details.redact(scanner, &self.reason);
        self
    }
}

/// Who is asking.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asker {
    Lead,
    Sidekick {
        task: TaskId,
        model: String,
    },
    /// The runtime itself, such as the merge-time approval of executable config (Ruling 53).
    Runtime {
        task: TaskId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Yes,
    /// Yes, and grant the same command exactly within `scope` (Ruling 13).
    YesRule {
        scope: GrantScope,
    },
    No {
        comment: Option<String>,
    },
}

/// An answer and who gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answered {
    pub answer: Answer,
    pub source: AnswerSource,
}

impl Answered {
    /// The answer as the journal records it.
    pub fn record(&self) -> ApprovalRecord {
        let answer = match &self.answer {
            Answer::Yes => RecordedAnswer::Yes,
            Answer::YesRule { scope } => RecordedAnswer::YesRule {
                scope: match scope {
                    GrantScope::Task(t) => RecordedScope::Task(*t),
                    GrantScope::Session => RecordedScope::Session,
                },
            },
            Answer::No { comment } => RecordedAnswer::No {
                comment: comment.clone(),
            },
        };
        ApprovalRecord {
            answer,
            source: self.source,
        }
    }
}

/// Answers approval requests. It may take as long as a person does.
#[async_trait]
pub trait Approver: Send + Sync {
    /// A sidekick's session grants also reach the lead. Only for the card.
    fn lead_policy(&self) -> Option<fusor_policy::Policy> {
        None
    }

    async fn ask(&self, req: ApprovalRequest) -> Answered;
}

/// An approver whose requests go down a channel to whoever answers them: plan 5's TUI, or a
/// scripted user in tests.
#[derive(Debug, Clone)]
pub struct ChannelApprover {
    tx: mpsc::Sender<(ApprovalRequest, oneshot::Sender<Answered>)>,
}

impl ChannelApprover {
    /// The approver and the receiving end its requests arrive on, each with the sender its
    /// answer goes back through.
    #[allow(clippy::type_complexity)]
    pub fn new() -> (
        Self,
        mpsc::Receiver<(ApprovalRequest, oneshot::Sender<Answered>)>,
    ) {
        let (tx, rx) = mpsc::channel(CHANNEL_DEPTH);
        (Self { tx }, rx)
    }
}

#[async_trait]
impl Approver for ChannelApprover {
    /// Sends `req` and waits for its answer. A dropped receiver, or an answer sender dropped
    /// unanswered, gives [`nobody_can_answer`].
    async fn ask(&self, req: ApprovalRequest) -> Answered {
        let nobody = nobody_can_answer;
        let (answer_tx, answer_rx) = oneshot::channel();
        if self.tx.send((req, answer_tx)).await.is_err() {
            return nobody();
        }
        answer_rx.await.unwrap_or_else(|_| nobody())
    }
}

/// `No` from [`AnswerSource::Unavailable`]: nobody could answer. It is not anyone's refusal,
/// so it is never journalled as a keyed denial.
pub fn nobody_can_answer() -> Answered {
    Answered {
        answer: Answer::No {
            comment: Some(NOBODY_CAN_ANSWER.into()),
        },
        source: AnswerSource::Unavailable,
    }
}

/// An approver that answers every request with [`nobody_can_answer`]: for a session with
/// nobody to ask, such as `-p`. Its unattended policy turns every Ask into a Deny except a
/// reviewable ask in `auto`, which reaches this approver and is refused here.
#[derive(Debug, Clone, Copy, Default)]
pub struct DenyAll;

#[async_trait]
impl Approver for DenyAll {
    async fn ask(&self, _req: ApprovalRequest) -> Answered {
        nobody_can_answer()
    }
}
