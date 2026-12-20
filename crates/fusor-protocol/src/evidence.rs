//! Redacted observations. The text belongs to one sidekick session, never to a
//! checkout. Metadata travels with the checked report so replay needs no I/O.

use std::fmt::Write;

use serde::{Deserialize, Serialize};

use crate::{BlobRef, Timestamp};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observation {
    /// Unique within the lead session, including the task and attempt.
    pub id: String,
    /// File name, command, search or stored-output pointer. Always untrusted.
    pub source: String,
    pub time: Timestamp,
    /// SHA-256 and byte count of the redacted text, without display line numbers.
    pub body: BlobRef,
    /// Inclusive, one-based. A range ending in zero has no lines.
    pub start_line: u32,
    pub end_line: u32,
    /// Pairs of adjacent displayed lines that must never be joined in a quote.
    pub cut_after: Vec<u32>,
    /// Displayed lines with replacement text for invalid UTF-8. An exact
    /// citation cannot include even a single such line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lossy_lines: Vec<u32>,
    pub omissions: Vec<String>,
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<FileIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Command>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    /// Digest from the same descriptor. For an oversized file only the
    /// bounded prefix is covered, and the observation is marked incomplete.
    pub sha256: [u8; 32],
    pub hashed_bytes: u64,
    pub modified: (i64, i64),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub directory: String,
    /// None for a killed or interrupted command with no exit code.
    pub exit: Option<i32>,
    /// Redacted output beyond the command's storage limit.
    pub dropped_bytes: u64,
}

impl Observation {
    /// Includes untrusted names and command text. Enclose it as such for a model.
    pub fn summary(&self) -> String {
        let mut text = format!(
            "{} · {} · {}",
            self.id,
            self.time.rfc3339_seconds(),
            self.source
        );
        if let Some(c) = &self.command {
            let status = c
                .exit
                .map_or_else(|| "interrupted".into(), |code| format!("exit {code}"));
            let _ = write!(text, " ({} · {status})", c.directory);
        }
        if self.end_line == 0 {
            text.push_str(" · no lines");
        } else {
            let _ = write!(text, " · lines {}–{}", self.start_line, self.end_line);
        }
        if self.stale {
            text.push_str(" · stale");
        }
        if !self.omissions.is_empty() {
            let _ = write!(text, " · incomplete ({})", self.omissions.join(", "));
        }
        text
    }
}
