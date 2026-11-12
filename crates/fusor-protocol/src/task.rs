//! The task contract: the brief the lead writes, the report a sidekick writes and the result
//! the runtime writes, with the IDs, flags and states that go with them.
//!
//! The model-written types (`TaskBrief` and what it holds, `SidekickReport`, `Finding`) derive
//! `JsonSchema`, and their schemas are closed (`additionalProperties: false`). Their serde
//! impls stay open, because they are also journalled and an older binary must still read a
//! newer journal. Model input is parsed only through [`parse_model_input`], which refuses an
//! unknown field at any depth. A field added to any type here needs `#[serde(default)]`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::event::BlobRef;

/// A short ID made of a fixed prefix and a decimal number, such as `t3`. Shown, parsed and
/// serialized in that form; only the canonical form parses (no sign, no leading zeros).
macro_rules! short_id {
    ($(#[$meta:meta])* $name:ident, $prefix:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(pub u32);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!($prefix, "{}"), self.0)
            }
        }

        impl FromStr for $name {
            type Err = $crate::task::ParseIdError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                $crate::task::parse_short_id(s, $prefix)
                    .map($name)
                    .ok_or_else(|| $crate::task::ParseIdError {
                        expected: $prefix,
                        input: s.to_owned(),
                    })
            }
        }

        impl TryFrom<String> for $name {
            type Error = $crate::task::ParseIdError;

            fn try_from(s: String) -> Result<Self, Self::Error> {
                s.parse()
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.to_string()
            }
        }
    };
}
pub(crate) use short_id;

/// The number after `prefix`, in canonical decimal form.
pub(crate) fn parse_short_id(s: &str, prefix: &str) -> Option<u32> {
    let digits = s.strip_prefix(prefix)?;
    let canonical = !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && (digits == "0" || !digits.starts_with('0'));
    if canonical { digits.parse().ok() } else { None }
}

/// A short ID that did not parse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseIdError {
    pub expected: &'static str,
    pub input: String,
}

impl fmt::Display for ParseIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not an ID of the form {}<n>",
            self.input, self.expected
        )
    }
}

impl std::error::Error for ParseIdError {}

short_id!(
    /// A task, sequential per session, shown as `t<n>`.
    TaskId,
    "t"
);
short_id!(
    /// A plan step, sequential per session, shown as `s<n>`.
    StepId,
    "s"
);

/// A git object ID: 40 (SHA-1) or 64 (SHA-256) lowercase hex characters.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct GitSha(String);

impl GitSha {
    pub fn parse(s: &str) -> Result<GitSha, ShaError> {
        let hex = s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if hex && (s.len() == 40 || s.len() == 64) {
            Ok(GitSha(s.to_owned()))
        } else {
            Err(ShaError(s.to_owned()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for GitSha {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for GitSha {
    type Error = ShaError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        GitSha::parse(&s)
    }
}

impl From<GitSha> for String {
    fn from(sha: GitSha) -> String {
        sha.0
    }
}

/// A string that is not a git object ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShaError(pub String);

impl fmt::Display for ShaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a git object ID (40 or 64 lowercase hex characters)",
            self.0
        )
    }
}

impl std::error::Error for ShaError {}

/// The plan step a task belongs to; `version` counts the plan entries at claim time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PlanRef {
    pub step: StepId,
    pub version: u64,
}

/// What a task does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    /// Change files; needs at least one acceptance command.
    Edit,
    /// Answer a question with citations; no acceptance commands.
    Query,
}

/// A task brief, written by the lead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct TaskBrief {
    pub kind: TaskKind,
    /// One sentence: the outcome, not the steps.
    pub goal: String,
    /// Starting points, not a fence.
    pub files: Vec<PathBuf>,
    /// For example "no public API changes".
    pub constraints: Vec<String>,
    /// Edit: at least one. Query: none.
    pub acceptance: Vec<AcceptanceCommand>,
    /// Otherwise changes to protected paths such as tests are flagged.
    pub may_edit_tests: bool,
    /// Narrows the session's grant; never widens it.
    pub capabilities: Capabilities,
    /// Per step, across all attempts; clamped by the runtime.
    pub budget: Budget,
    /// Added by the lead on a retry.
    #[serde(default)]
    pub hints: Vec<String>,
}

/// A command whose success shows an Edit task is done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct AcceptanceCommand {
    pub command: String,
    pub timeout_s: u32,
}

/// A step's budget, across all its attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Budget {
    pub usd_cents: u32,
    pub wall_clock_s: u32,
}

/// Narrowing of the sidekick's policy. It carries no allow rules, so it can only narrow.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Capabilities {
    /// Extra deny rules, in permission-rule syntax.
    #[serde(default)]
    pub deny: Vec<String>,
}

/// The `TaskBrief` JSON Schema for embedding in a tool's input schema: every subschema is
/// inlined, and there is no `$schema` or `title`, so nothing dangles once it is nested.
pub fn brief_schema() -> Value {
    let generator = SchemaSettings::draft2020_12()
        .with(|s| {
            s.inline_subschemas = true;
            s.meta_schema = None;
        })
        .into_generator();
    let mut schema = generator.into_root_schema_for::<TaskBrief>().to_value();
    strip_titles(&mut schema);
    schema
}

/// Removes `title` and `$schema` from every schema object, leaving property names alone.
fn strip_titles(schema: &mut Value) {
    match schema {
        Value::Object(map) => {
            map.remove("title");
            map.remove("$schema");
            for (key, child) in map.iter_mut() {
                if key == "properties" {
                    if let Value::Object(props) = child {
                        props.values_mut().for_each(strip_titles);
                    }
                } else {
                    strip_titles(child);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(strip_titles),
        _ => {}
    }
}

/// Model-written input that does not parse.
#[derive(Debug)]
pub enum ModelInputError {
    /// The value does not fit the type.
    Invalid(serde_json::Error),
    /// Fields the type does not have, as dotted paths such as `acceptance.0.cwd`.
    UnknownFields(Vec<String>),
}

impl fmt::Display for ModelInputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(e) => write!(f, "{e}"),
            Self::UnknownFields(paths) => write!(f, "unknown fields: {}", paths.join(", ")),
        }
    }
}

impl std::error::Error for ModelInputError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(e) => Some(e),
            Self::UnknownFields(_) => None,
        }
    }
}

/// Parses model-written input, such as a brief or a report, refusing any field the type does
/// not have, at any depth. The types themselves accept unknown fields so journals stay
/// readable across versions; this is the strict path for tool inputs.
pub fn parse_model_input<T: DeserializeOwned>(input: Value) -> Result<T, ModelInputError> {
    let mut unknown = Vec::new();
    let parsed = serde_ignored::deserialize(input, |path| unknown.push(path.to_string()))
        .map_err(ModelInputError::Invalid)?;
    if unknown.is_empty() {
        Ok(parsed)
    } else {
        Err(ModelInputError::UnknownFields(unknown))
    }
}

/// Wraps the brief; written by the runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEnvelope {
    pub task_id: TaskId,
    pub base_sha: GitSha,
    pub plan_ref: PlanRef,
}

/// What the sidekick says it achieved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClaimedStatus {
    Done,
    Blocked,
}

/// A Query task's citation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Finding {
    pub path: PathBuf,
    pub start_line: u32,
    pub end_line: u32,
    /// The cited text, quoted exactly.
    pub quote: String,
}

/// A sidekick's report, written by the model and always untrusted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct SidekickReport {
    pub claimed_status: ClaimedStatus,
    /// Query: path, line range and quoted text.
    pub findings: Vec<Finding>,
    pub open_questions: Vec<String>,
    /// Under 200 words, for the lead.
    pub notes: String,
}

/// A task's outcome as the runtime judges it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Done,
    Blocked,
    OverBudget,
    Failed,
    Cancelled,
}

/// The outcome of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckOutcome {
    Pass,
    Fail,
    Timeout,
    Infra,
    Flaky,
}

/// A task's result, written by the runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskResult {
    pub task_id: TaskId,
    pub base_sha: GitSha,
    /// Edit only.
    pub head_sha: Option<GitSha>,
    pub plan_ref: PlanRef,
    pub status: Status,
    pub review: ReviewPacket,
    pub checks: BTreeMap<String, CheckOutcome>,
    pub flags: Vec<Flag>,
    pub report: SidekickReport,
}

/// What the lead reviews: a diffstat, the hunks worth reading and pointers to the rest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewPacket {
    pub diffstat: Vec<DiffStat>,
    pub hunks: Vec<Hunk>,
    pub omitted: Vec<Omitted>,
    /// Every hunk is included.
    pub full: bool,
    /// Drawn by the random review sample.
    pub sampled: bool,
    pub patch: Option<BlobRef>,
    pub patch_id: Option<String>,
    pub logs: BTreeMap<String, BlobRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffStat {
    pub path: PathBuf,
    pub added: u32,
    pub removed: u32,
    pub change: ChangeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
    TypeChanged,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    pub path: PathBuf,
    pub header: String,
    pub text: String,
    pub why: HunkReason,
}

/// Why a hunk is in the packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HunkReason {
    Flagged,
    InBrief,
    Full,
}

/// A changed file whose hunks the packet leaves out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Omitted {
    pub path: PathBuf,
    pub lines: u32,
}

/// The kinds of protected path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtectedClass {
    Tests,
    Snapshots,
    LintConfig,
    BuildScripts,
    Ci,
    AgentConfig,
    Instructions,
    GitMeta,
}

impl ProtectedClass {
    /// Whether a change here can run code, so it needs approval before it merges.
    pub fn is_executable(&self) -> bool {
        matches!(
            self,
            Self::BuildScripts | Self::Ci | Self::AgentConfig | Self::GitMeta
        )
    }
}

/// Something about a result that the runtime raises for review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Flag {
    ProtectedPath {
        path: PathBuf,
        class: ProtectedClass,
    },
    RemovedTest {
        path: PathBuf,
    },
    OutsideBrief {
        path: PathBuf,
    },
    InTreeProgram {
        path: PathBuf,
        setting: String,
    },
    SecretName {
        path: PathBuf,
    },
    Symlink {
        path: PathBuf,
    },
    ModeChange {
        path: PathBuf,
    },
    LockfileChanged {
        path: PathBuf,
    },
    CaptureRefused {
        path: PathBuf,
        reason: String,
    },
    Oversize {
        path: PathBuf,
    },
    EmbeddedRepo {
        path: PathBuf,
    },
    Submodule {
        path: PathBuf,
    },
    CaseCollision {
        paths: Vec<PathBuf>,
    },
    Filtered {
        path: PathBuf,
        attr: String,
    },
    AcceptancePassesOnBase {
        command: String,
    },
    NotesTruncated,
    SelfReviewed,
    Ungated,
    GateOverride,
    BuiltOnSuperseded {
        step: StepId,
    },
}

/// Where a task is in the state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Setup,
    Running,
    Gates,
    CitationCheck,
    LeadDecision,
    Review,
    MergeQueue,
    Merged,
    Takeover,
    TakeoverGates,
    Waiting,
    Parked,
    Cancelled,
    Abandoned,
    Delivered,
}

impl TaskState {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Merged | Self::Delivered | Self::Cancelled | Self::Abandoned
        )
    }

    /// Whether the task waits on the lead.
    pub fn awaits_lead(&self) -> bool {
        matches!(self, Self::LeadDecision | Self::Review | Self::Takeover)
    }
}
