//! Prepare and send one isolated message. A skipped review still carries coverage notes.

mod access;
mod files;
mod input;
mod observations;
mod reader;
mod rounds;
mod runner;
mod switch;

pub(crate) use observations::{Observations, task_of};
pub(crate) use rounds::Book;
pub use rounds::Rounds;
pub use runner::{Report, Runner, instructions};
pub use switch::{CriticRefused, CriticSwitch};

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use aho_corasick::{AhoCorasick, MatchKind};
use fusor_git::fusorignore::SessionIgnore;
use fusor_policy::Policy;
use fusor_protocol::critic::{Finding, ReplyLimits, SentLines};
use fusor_protocol::{Message, ModelRef};
use fusor_provider::SystemBlock;
use fusor_provider::pricing::PriceTable;
use fusor_secrets::Scanner;
use fusor_tools::envelope::{Nonces, untrusted};

use crate::changes::Revision;

pub use fusor_protocol::critic::Depth;

pub use fusor_tools::review::{BashInvocation, CommandStatus};

/// A checked, scanned provider and the personal controls for its calls.
/// The provider owns the payer. No key or alternate route is selected here.
#[derive(Clone)]
pub struct Client {
    pub depth: Depth,
    pub provider: Arc<dyn fusor_provider::Provider>,
    pub model: ModelRef,
    pub ignore: Arc<SessionIgnore>,
    pub context_percent: u8,
    pub limits: fusor_protocol::critic::Limits,
}

/// Shared by task drivers, using the lead's log and live round claims.
/// Present even while the critic is off, so a chat can turn it on.
pub struct TaskCritic {
    pub rounds: Arc<Rounds>,
    pub allowance: u8,
}

impl TaskCritic {
    /// Read once per review. `None` while the critic is off.
    pub fn client(&self) -> Option<Arc<Client>> {
        self.rounds.client()
    }
}

impl Client {
    pub fn deadline(&self) -> tokio::time::Instant {
        crate::changes::deadline(self.limits.timeout_seconds)
    }
}

/// Already collected command evidence.
#[derive(Clone, Copy)]
pub struct Command<'a> {
    /// Absolute directory at invocation, before Bash can update the next call's cwd.
    pub cwd: &'a std::path::Path,
    pub command: &'a str,
    pub status: CommandStatus,
    pub output: &'a str,
    /// Evidence captured immediately before spawning Bash. Without it the
    /// command can still contribute its line and status, never its output.
    pub invocation: Option<&'a BashInvocation>,
}

impl<'a> From<&'a fusor_tools::review::RecordedCommand> for Command<'a> {
    fn from(record: &'a fusor_tools::review::RecordedCommand) -> Self {
        Self {
            cwd: record.invocation.cwd(),
            command: record.invocation.command(),
            status: record.status,
            output: &record.output,
            invocation: Some(&record.invocation),
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Context<'a> {
    pub draft: &'a str,
    pub commands: &'a [Command<'a>],
}

/// Commands known to be missing from the evidence.
#[derive(Clone, Copy, Default)]
pub struct Gaps {
    /// Run before a resume that could not restore them.
    pub before_resume: bool,
    /// Run while a takeover was open, with nothing to show which work they
    /// belonged to.
    pub unmatched: bool,
    /// Run during a takeover while there was no critic to record them for.
    pub critic_off: bool,
}

/// Supply the effective policy at review time and the session's accumulating
/// ignore matcher. Instructions are counted in the budget, never taken from the tree.
pub struct Review<'a> {
    pub model: &'a ModelRef,
    pub prices: &'a PriceTable,
    pub instructions: &'a [SystemBlock],
    pub context_percent: u8,
    pub depth: Depth,
    pub policy: &'a Policy,
    pub ignore: &'a SessionIgnore,
    pub scanner: &'a Scanner,
    pub nonces: &'a Nonces,
}

impl Review<'_> {
    /// Run on a blocking thread with the revision pinned. Errors never echo
    /// paths or untrusted bytes. No evidence means no message, even with a goal.
    pub fn prepare(
        &self,
        goal: &str,
        revision: Revision<'_>,
        context: Context<'_>,
    ) -> Result<Prepared, &'static str> {
        self.prepare_excluding(goal, revision, context, Gaps::default(), &BTreeSet::new())
    }

    /// `landed` files have had their own review.
    pub fn prepare_excluding(
        &self,
        goal: &str,
        revision: Revision<'_>,
        context: Context<'_>,
        gaps: Gaps,
        landed: &BTreeSet<PathBuf>,
    ) -> Result<Prepared, &'static str> {
        if !(1..=99).contains(&self.context_percent) {
            return Err("invalid critic input percentage");
        }
        let window = self
            .prices
            .lookup_ref(self.model)
            .and_then(|price| price.context_window);
        let label = revision.label();
        let task = match &revision {
            Revision::Task { policy, .. } => Some(*policy),
            _ => None,
        };
        let access = access::Access::new(self.policy, task, self.ignore);
        let inputs = match self.depth {
            Depth::Context => access.inputs(context.commands),
            Depth::Diff => BTreeSet::new(),
        };
        let mut files = files::collect(self, revision, &access, inputs)?;
        files
            .items
            .retain(|file| !landed.contains(std::path::Path::new(&file.path)));
        let mut input = input::pack(self, window, goal, label, files, context, gaps, &access)?;
        if matches!(revision, Revision::Recorded { .. }) {
            input.partial = true;
            // A sent message already carries the label. A skip must not read
            // as if every change had been seen.
            if input.message.is_none() {
                input.notes.push('\n');
                input.notes.push_str(label);
            }
        }
        Ok(input)
    }
}

pub struct Prepared {
    pub message: Option<Message>,
    /// Redacted coverage for the lead. Deliver only inside a new envelope.
    pub notes: String,
    /// Actual gaps in the review, excluding general caveats about ignored
    /// copies and estimated model windows.
    pub(crate) partial: bool,
    pub(crate) files: usize,
    pub(crate) missed: usize,
    pub tokens: u64,
    pub window: u64,
    model: ModelRef,
    depth: Depth,
    context_percent: u8,
    instructions: Vec<u8>,
    content_sha256: String,
    evidence_sha256: String,
    checks: BTreeSet<String>,
    checks_missing: bool,
    sent: SentLines,
    /// Locations that name both a removed line and a line of the new version.
    ambiguous: BTreeSet<(String, u32)>,
    hidden: Hidden,
    scanner: Scanner,
}

fn encode_instructions(blocks: &[SystemBlock]) -> Result<Vec<u8>, &'static str> {
    serde_json::to_vec(
        &blocks
            .iter()
            .map(|block| (&block.text, block.cache))
            .collect::<Vec<_>>(),
    )
    .map_err(|_| "cannot record critic instructions")
}

impl Prepared {
    /// Check the exact sent lines first. Scan the decoded text, including
    /// escapes, before the caller can log or display any finding.
    pub fn findings(&self, reply: &str, limits: ReplyLimits) -> Result<Vec<Finding>, &'static str> {
        if self.message.is_none() {
            return Err("critic review was skipped");
        }
        self.clean(self.sent.parse(reply, limits)?)
    }

    fn clean(&self, mut findings: Vec<Finding>) -> Result<Vec<Finding>, &'static str> {
        for finding in &mut findings {
            if !self.scanner.scan(&finding.path).is_empty() {
                return Err("sensitive finding location");
            }
            finding.problem = self
                .hidden
                .scrub(&self.scanner.redact(&finding.problem).text);
        }
        Ok(findings)
    }

    pub fn feedback(
        &self,
        reply: &str,
        limits: ReplyLimits,
        nonces: &Nonces,
    ) -> Result<String, &'static str> {
        wrap(
            nonces,
            "critic-feedback",
            &self.feedback_body(self.findings(reply, limits)?, &self.notes)?,
        )
    }

    fn feedback_body(&self, findings: Vec<Finding>, notes: &str) -> Result<String, &'static str> {
        let mut body = format!("{}\n", serde_json::json!({"findings":findings}));
        // A finding holds only a path and a line. The lead cannot see which
        // of the two rows the critic was reading.
        let cited: BTreeSet<_> = findings.into_iter().map(|f| (f.path, f.line)).collect();
        for (path, line) in cited.intersection(&self.ambiguous) {
            body.push_str(&format!(
                "{path}:{line} is both a removed line and a current line.\n"
            ));
        }
        body.push_str(&self.hidden.scrub(notes));
        if !self.scanner.scan(&body).is_empty() {
            return Err("sensitive critic feedback");
        }
        Ok(body)
    }
}

fn wrap(nonces: &Nonces, source: &str, body: &str) -> Result<String, &'static str> {
    untrusted(nonces, source, &[], body)
        .map(|w| w.text)
        .map_err(|_| "could not wrap critic evidence")
}

/// The same names may occur in a goal, another file or a quoted command.
/// Match the full set in one pass even when capture excluded many paths.
struct Hidden(Option<AhoCorasick>);

impl Hidden {
    fn new(names: &[&str]) -> Result<Self, &'static str> {
        if names.is_empty() {
            return Ok(Self(None));
        }
        AhoCorasick::builder()
            .match_kind(MatchKind::LeftmostLongest)
            .ascii_case_insensitive(true)
            .build(names)
            .map(|m| Self(Some(m)))
            .map_err(|_| "could not check withheld names")
    }

    fn scrub(&self, text: &str) -> String {
        let Some(matcher) = &self.0 else {
            return text.to_owned();
        };
        let mut out = String::new();
        let mut last = 0;
        for m in matcher.find_iter(text) {
            // A short name like "a" must not erase every word containing it.
            let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
            if text[..m.start()].chars().next_back().is_some_and(word)
                || text[m.end()..].chars().next().is_some_and(word)
            {
                continue;
            }
            out.push_str(&text[last..m.start()]);
            out.push_str("[withheld]");
            last = m.end();
        }
        out.push_str(&text[last..]);
        out
    }
}
