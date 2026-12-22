//! A critic advises on one revision. A finding can cite only a line in its input.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Deserializer, Serialize, de};

use crate::journal::LandingId;
use crate::task::{CheckOutcome, GitSha, TaskId};
use crate::{Access, BlobRef, Effort, ModelRef};

/// A retry keeps the same key, as does a task taken over by the lead.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RoundKey {
    pub lead_session: String,
    pub work: Work,
    pub round: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Work {
    /// Log record and index of the first human-typed block.
    Request {
        seq: u64,
        block: usize,
    },
    Task(TaskId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyLimits {
    pub max_findings: usize,
    pub max_problem_chars: usize,
}

impl Default for ReplyLimits {
    fn default() -> Self {
        Self {
            max_findings: 32,
            max_problem_chars: 2_000,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub path: String,
    pub line: u32,
    pub severity: Severity,
    pub problem: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", try_from = "String")]
pub enum Severity {
    Major,
    Minor,
}

impl TryFrom<String> for Severity {
    type Error = &'static str;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        match name.as_str() {
            "major" => Ok(Self::Major),
            "minor" => Ok(Self::Minor),
            _ => Err("expected major or minor"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Depth {
    #[default]
    Context,
    Diff,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    pub timeout_seconds: u64,
    pub reply: ReplyLimits,
    /// Absent for a plan request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            timeout_seconds: 300,
            reply: ReplyLimits::default(),
            max_tokens: None,
        }
    }
}

/// Recorded independently of output. Never infer an outcome from text
/// supplied by a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandStatus {
    Exit(i32),
    Signal(i32),
    TimedOut,
    Interrupted,
    Gate(CheckOutcome),
}

impl fmt::Display for CommandStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exit(code) => write!(f, "exit {code}"),
            Self::Signal(signal) => write!(f, "signal {signal}"),
            Self::TimedOut => f.write_str("timed out"),
            Self::Interrupted => f.write_str("interrupted"),
            Self::Gate(outcome) => f.write_str(match outcome {
                CheckOutcome::Pass => "gate passed (exit 0)",
                CheckOutcome::Fail => "gate failed",
                CheckOutcome::Timeout => "gate timed out",
                CheckOutcome::Infra => "gate infrastructure error",
                CheckOutcome::Flaky => "gate flaky",
            }),
        }
    }
}

/// Last landing and the number of its writes that reached the project.
pub type LandingMark = (LandingId, usize);

/// A tool call as a later review sees it. Never holds output, and never
/// allows a file to be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Call {
    Command(Ran),
    /// A direct edit in the project, or in the checkout of a takeover.
    Edited(Option<TaskId>),
    /// No command ran, or an edit was made elsewhere.
    Unrelated,
}

/// How a command ran. The logged call holds its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ran {
    pub status: CommandStatus,
    pub cwd: PathBuf,
    /// The takeover it belongs to. Otherwise it belongs to the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskId>,
    /// Takeovers it may belong to, when it cannot be given to just one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmatched: Vec<TaskId>,
    /// It names a file in the reviewed tree that it writes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub writes: bool,
    /// The project's latest landing when the command started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed: Option<LandingMark>,
}

/// Private inputs are never tool-result pointers. Compare the unframed
/// content on recovery, and just the evidence when checking for a fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    #[serde(flatten)]
    pub key: RoundKey,
    pub attempt: u8,
    /// No commit is available when only recorded edits survived.
    #[serde(default)]
    pub revision: Option<GitSha>,
    pub depth: Depth,
    pub limits: Limits,
    pub context_percent: u8,
    pub window: u64,
    pub effort: Effort,
    pub model: ModelRef,
    pub route: String,
    pub access: Access,
    pub omissions: String,
    /// The review did not cover everything. A resume cannot always tell.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    pub instructions: BlobRef,
    pub message: BlobRef,
    pub content_sha256: String,
    pub evidence_sha256: String,
    /// One digest for each distinct command and status, so that a resume
    /// which lost some commands can still be compared with this round.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub checks: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Findings(Vec<Finding>),
    Failure(String),
}

/// Serde also accepts positional arrays for structs. Require an object at both
/// levels and deserialize directly from the text so duplicate keys survive.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct OnlyMap<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for OnlyMap<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object")
            }

            fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<Object<T>, A::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map)).map(Object)
            }
        }

        d.deserialize_map(OnlyMap(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    findings: Vec<Object<Finding>>,
}

/// Register one-based lines as they are sent, leaving holes for every omission.
/// Diff-only inputs register only file lines.
#[derive(Debug, Default)]
pub struct SentLines(BTreeMap<String, BTreeSet<u32>>);

impl SentLines {
    /// Use the new line number except for deletions, which have only an old number.
    pub fn file_line(&mut self, path: &str, old: Option<u32>, new: Option<u32>) {
        if let Some(line) = new.or(old)
            && !path.contains('\0')
            && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
        {
            self.insert(path, line);
        }
    }

    pub fn draft_line(&mut self, line: u32) {
        self.insert("/draft", line);
    }

    /// The command and its result share a single sequence of line numbers.
    pub fn command_line(&mut self, command: u32, line: u32) {
        if command > 0 {
            self.insert(&format!("/commands/{command}"), line);
        }
    }

    fn insert(&mut self, path: &str, line: u32) {
        if line > 0 {
            if let Some(lines) = self.0.get_mut(path) {
                lines.insert(line);
            } else {
                self.0.insert(path.into(), BTreeSet::from([line]));
            }
        }
    }

    /// Reject the entire reply on any error. Never echo untrusted text in an error.
    pub fn parse(&self, text: &str, limits: ReplyLimits) -> Result<Vec<Finding>, &'static str> {
        let Object(reply): Object<Reply> =
            serde_json::from_str(text).map_err(|_| "invalid critic reply")?;
        if reply.findings.len() > limits.max_findings {
            return Err("too many findings");
        }
        reply
            .findings
            .into_iter()
            .map(|Object(f)| {
                if f.problem.trim().is_empty()
                    || f.problem.chars().count() > limits.max_problem_chars
                {
                    return Err("empty or overlong problem");
                }
                if !self
                    .0
                    .get(&f.path)
                    .is_some_and(|lines| lines.contains(&f.line))
                {
                    return Err("finding cites a line outside the review");
                }
                Ok(f)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task::TaskId;
    use serde_json::json;

    fn reply(path: &str, line: u32) -> String {
        json!({"findings":[{"path":path, "line":line, "severity":"major", "problem":"Expired"}]})
            .to_string()
    }

    #[test]
    fn a_round_belongs_to_one_session_and_one_request_or_task() {
        let key = RoundKey {
            lead_session: "session".into(),
            work: Work::Request { seq: 1, block: 0 },
            round: 1,
        };
        assert_ne!(
            key,
            RoundKey {
                work: Work::Task(TaskId(1)),
                ..key.clone()
            }
        );
        assert_ne!(
            key,
            RoundKey {
                work: Work::Request { seq: 1, block: 1 },
                ..key.clone()
            }
        );
        assert_ne!(
            key,
            RoundKey {
                lead_session: "other".into(),
                ..key.clone()
            }
        );
        assert_ne!(
            key,
            RoundKey {
                round: 2,
                ..key.clone()
            }
        );
    }

    #[test]
    fn empty_list_and_exact_file_locations_on_both_sides() {
        let mut sent = SentLines::default();
        let limits = ReplyLimits::default();
        assert_eq!(sent.parse(r#"{"findings":[]}"#, limits).unwrap(), []);
        sent.file_line("src/cache.rs", Some(42), None);
        sent.file_line("src/cache.rs", None, Some(17));
        sent.file_line("src/cache.rs", Some(44), Some(18));
        for line in [42, 17, 18] {
            let found = sent.parse(&reply("src/cache.rs", line), limits).unwrap();
            assert_eq!(found[0].severity, Severity::Major);
            assert_eq!(found[0].line, line);
        }
        for line in [0, 16, 19, 41, 44] {
            assert!(sent.parse(&reply("src/cache.rs", line), limits).is_err());
        }
        for path in [
            "",
            "/draft",
            "/commands/1",
            "/etc/file",
            "../file",
            "src/../file",
            "./file",
        ] {
            sent.file_line(path, None, Some(1));
            assert!(sent.parse(&reply(path, 1), limits).is_err());
        }
    }

    #[test]
    fn draft_alone_and_only_the_command_lines_sent() {
        let mut sent = SentLines::default();
        let limits = ReplyLimits::default();
        sent.draft_line(1);
        let draft = reply("/draft", 1).replace("major", "minor");
        assert_eq!(
            sent.parse(&draft, limits).unwrap()[0].severity,
            Severity::Minor
        );
        sent.command_line(3, 1);
        sent.command_line(3, 3);
        assert!(sent.parse(&reply("/commands/3", 3), limits).is_ok());
        for (path, line) in [
            ("/draft", 2),
            ("draft", 1),
            ("/commands/3", 2),
            ("/commands/2", 1),
            ("/commands/03", 1),
        ] {
            assert!(sent.parse(&reply(path, line), limits).is_err());
        }
    }

    #[test]
    fn exactly_one_object_with_unique_required_fields() {
        let mut sent = SentLines::default();
        sent.draft_line(1);
        let good = reply("/draft", 1);
        for bad in [
            r#"{"findings":[],"extra":null}"#.into(),
            r#"{"findings":[],"findings":[]}"#.into(),
            r#"[[]]"#.into(),
            r#"{"findings":[["/draft",1,"major","Expired"]]}"#.into(),
            format!("Here: {good}"),
            format!("{good} done"),
            format!("{good}{good}"),
            good.replace("\"line\":1,", ""),
            good.replace("\"line\":1", "\"line\":1,\"line\":1"),
            good.replace("\"line\":1", "\"line\":1,\"extra\":true"),
            good.replace("major", "high"),
            good.replace("\"major\"", r#"{"major":null}"#),
            good.replace("Expired", "   "),
        ] {
            assert!(sent.parse(&bad, ReplyLimits::default()).is_err(), "{bad}");
        }
    }

    #[test]
    fn inclusive_findings_and_unicode_character_limits() {
        let mut sent = SentLines::default();
        sent.draft_line(1);
        let list = |n, len| {
            let entry =
                json!({"path":"/draft","line":1,"severity":"minor","problem":"é".repeat(len)});
            json!({"findings": vec![entry; n]}).to_string()
        };
        let limits = ReplyLimits::default();
        assert_eq!(sent.parse(&list(32, 2000), limits).unwrap().len(), 32);
        assert!(sent.parse(&list(33, 1), limits).is_err());
        assert!(sent.parse(&list(1, 2001), limits).is_err());
        let small = ReplyLimits {
            max_findings: 1,
            max_problem_chars: 2,
        };
        assert!(sent.parse(&list(1, 2), small).is_ok());
        assert!(sent.parse(&list(2, 2), small).is_err());
        assert!(sent.parse(&list(1, 3), small).is_err());
    }
}
