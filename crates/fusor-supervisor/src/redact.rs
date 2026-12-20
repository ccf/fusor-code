//! What the supervisor writes, redacted (Ruling S10): the journal's free text, and the gate
//! logs and transcripts it copies into `notes/` or blobs.

use std::io::{self, BufRead, Write};

use fusor_protocol::journal::{HoldReason, JournalEntry};
use fusor_secrets::Scanner;

/// `e` with every free-text field redacted: a sidekick's report text, the hunks of its
/// packet, a command line (`Approval`, `ProcessLeftover`), and every reason and error
/// string. Fields the supervisor reads back to decide (ids, shas, paths, flags, hashes,
/// exec keys, gate command names) and text the user typed (`HumanMessage`) are left as they
/// are. The lead's own plan and briefs are model output, which Ruling S10 leaves too.
pub(crate) fn journal_entry(scanner: &Scanner, e: &JournalEntry) -> JournalEntry {
    let r = |s: &mut String| *s = scanner.redact(s).text;
    let opt = |s: &mut Option<String>| {
        if let Some(s) = s {
            *s = scanner.redact(s).text;
        }
    };
    let mut e = e.clone();
    match &mut e {
        JournalEntry::TaskResult { result, .. } => {
            let report = &mut result.report;
            r(&mut report.notes);
            report.open_questions.iter_mut().for_each(r);
            report.findings.iter_mut().for_each(|f| r(&mut f.quote));
            for h in &mut result.review.hunks {
                r(&mut h.header);
                r(&mut h.text);
            }
        }
        JournalEntry::Approval { command, .. } => r(command),
        JournalEntry::ProcessLeftover { cmd, .. } => r(cmd),
        JournalEntry::CopyUnavailable { reason }
        | JournalEntry::GateOverride { reason, .. }
        | JournalEntry::RevertAbandoned { reason, .. }
        | JournalEntry::Parked { reason, .. }
        | JournalEntry::SupervisorStopped { reason }
        | JournalEntry::Cancelled { reason, .. }
        | JournalEntry::FinalRefused { reason, .. }
        | JournalEntry::RouterOverride { reason, .. } => r(reason),
        JournalEntry::Reconciled { report } => r(report),
        JournalEntry::GateCleanupFailed { error, .. } => r(error),
        JournalEntry::Landed { stage_kept, .. } => opt(stage_kept),
        JournalEntry::LandingReverted {
            error, stage_kept, ..
        } => {
            opt(error);
            opt(stage_kept);
        }
        JournalEntry::LandingHeld {
            reason, stage_kept, ..
        } => {
            opt(stage_kept);
            match reason {
                HoldReason::WriteFailed { error, .. } => r(error),
                HoldReason::SnapshotFailed { reason } => r(reason),
                _ => {}
            }
        }
        _ => {}
    }
    e
}

/// `bytes` redacted, as one stream.
pub(crate) fn bytes(scanner: &Scanner, bytes: &[u8]) -> Vec<u8> {
    let mut redactor = scanner.stream();
    let mut out = redactor.push(bytes);
    out.extend(redactor.finish().0);
    out
}

/// Copies a session log (`log.jsonl`) from `src` to `out`, redacting every string in each
/// record (as parsed, so a value JSON escapes is still found), so the copy is still one
/// JSON record per line. A line with nothing to redact is copied as it is; a line that is
/// not JSON is redacted as text.
pub(crate) fn transcript(
    scanner: &Scanner,
    src: impl BufRead,
    out: &mut dyn Write,
) -> io::Result<()> {
    for line in src.split(b'\n') {
        let line = line?;
        match serde_json::from_slice::<serde_json::Value>(&line) {
            Ok(mut v) => {
                let changed = std::cell::Cell::new(false);
                strings(&mut v, &|s: &mut String| {
                    let red = scanner.redact(s);
                    if !red.hits.is_empty() {
                        *s = red.text;
                        changed.set(true);
                    }
                });
                if changed.get() {
                    serde_json::to_writer(&mut *out, &v)?;
                } else {
                    out.write_all(&line)?;
                }
            }
            Err(_) => {
                let text = String::from_utf8_lossy(&line);
                out.write_all(scanner.redact(&text).text.as_bytes())?;
            }
        }
        out.write_all(b"\n")?;
    }
    Ok(())
}

/// Applies `f` to every string in `v`, object keys included.
fn strings(v: &mut serde_json::Value, f: &dyn Fn(&mut String)) {
    use serde_json::Value;
    match v {
        Value::String(s) => f(s),
        Value::Array(a) => a.iter_mut().for_each(|x| strings(x, f)),
        Value::Object(m) => {
            let old = std::mem::take(m);
            for (mut k, mut x) in old {
                f(&mut k);
                strings(&mut x, f);
                m.insert(k, x);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use fusor_protocol::journal::{
        AnswerSource, ApprovalRecord, HoldReason, JournalEntry, LandingId, RecordedAnswer,
    };
    use fusor_protocol::task::{
        ClaimedStatus, Finding, GitSha, Hunk, HunkReason, PlanRef, ReviewPacket, SidekickReport,
        Status, StepId, TaskId, TaskResult,
    };
    use fusor_secrets::Scanner;

    /// A made-up GitHub-token-shaped string, split so this file never holds it whole.
    fn token() -> String {
        ["ghp_", "FAKE00000000000000000000000000000000"].concat()
    }

    /// Every free-text field the journal writers pass through `journal_entry` comes out
    /// redacted, and text the user typed comes out as typed.
    #[test]
    fn every_free_text_field_is_redacted() {
        let s = Scanner::empty();
        let t = token();
        let with = || format!("it held {t}");
        let sha = GitSha::parse(&"a".repeat(40)).unwrap();
        let entries = vec![
            JournalEntry::ProcessLeftover {
                task: None,
                pid: 1,
                cmd: with(),
                marked: true,
            },
            JournalEntry::Approval {
                task: Some(TaskId(1)),
                command: with(),
                answer: ApprovalRecord {
                    answer: RecordedAnswer::Yes,
                    source: AnswerSource::User,
                },
                exec_key: Some("key".into()),
            },
            JournalEntry::GateOverride {
                task: TaskId(1),
                reason: with(),
                checks: Default::default(),
            },
            JournalEntry::RevertAbandoned {
                landing: LandingId(1),
                reason: with(),
            },
            JournalEntry::Parked {
                task: TaskId(1),
                reason: with(),
            },
            JournalEntry::Reconciled { report: with() },
            JournalEntry::SupervisorStopped { reason: with() },
            JournalEntry::Cancelled {
                task: TaskId(1),
                reason: with(),
            },
            JournalEntry::GateCleanupFailed {
                n: 1,
                error: with(),
            },
            JournalEntry::FinalRefused {
                tip: sha.clone(),
                tasks: vec![],
                reason: with(),
            },
            JournalEntry::RouterOverride {
                step: StepId(1),
                advice: "the brief names src/auth/a.rs".into(),
                reason: with(),
            },
            JournalEntry::Landed {
                landing: LandingId(1),
                fallback: vec![],
                stage_kept: Some(with()),
                not_landed: vec![],
            },
            JournalEntry::LandingReverted {
                landing: LandingId(1),
                superseding: sha,
                unrestored: vec![],
                error: Some(with()),
                stage_kept: Some(with()),
            },
            JournalEntry::LandingHeld {
                landing: LandingId(1),
                reason: HoldReason::WriteFailed {
                    error: with(),
                    paths: vec![],
                    landed_paths: vec![],
                },
                stage_kept: Some(with()),
            },
            JournalEntry::LandingHeld {
                landing: LandingId(1),
                reason: HoldReason::SnapshotFailed { reason: with() },
                stage_kept: None,
            },
        ];
        for e in &entries {
            let text = serde_json::to_string(&super::journal_entry(&s, e)).unwrap();
            assert!(!text.contains(&t), "{text}");
            assert!(text.contains("[redacted: github_token]"), "{text}");
        }
        // A `TaskResult` with the token in one free-text field at a time, so each field's
        // redaction is pinned on its own.
        let fields: [fn(&mut TaskResult, String); 5] = [
            |r, t| r.report.notes = t,
            |r, t| r.report.open_questions[0] = t,
            |r, t| r.report.findings[0].quote = t,
            |r, t| r.review.hunks[0].header = t,
            |r, t| r.review.hunks[0].text = t,
        ];
        for (i, set) in fields.iter().enumerate() {
            let mut result = task_result();
            set(&mut result, with());
            let e = JournalEntry::TaskResult {
                task: TaskId(1),
                result,
            };
            let text = serde_json::to_string(&super::journal_entry(&s, &e)).unwrap();
            assert!(!text.contains(&t), "field {i}: {text}");
            assert!(
                text.contains("[redacted: github_token]"),
                "field {i}: {text}"
            );
        }
        for unchanged in [
            JournalEntry::HumanMessage { text: with() },
            JournalEntry::BlobLabelled {
                blob: fusor_protocol::BlobRef {
                    sha256: t.clone(),
                    len: 42,
                },
                source: Some(with()),
            },
            JournalEntry::ModeChanged { mode: with() },
            JournalEntry::FolderFiles { loaded: false },
            JournalEntry::StepRaised {
                step: StepId(1),
                usd: rust_decimal::Decimal::new(125, 2),
                secs: 600,
            },
        ] {
            assert_eq!(super::journal_entry(&s, &unchanged), unchanged);
        }
    }

    /// A result with one of each free-text field, none holding anything to redact.
    fn task_result() -> TaskResult {
        TaskResult {
            task_id: TaskId(1),
            base_sha: Some(GitSha::parse(&"a".repeat(40)).unwrap()),
            head_sha: None,
            plan_ref: PlanRef {
                step: StepId(1),
                version: 1,
            },
            status: Status::Blocked,
            review: ReviewPacket {
                diffstat: vec![],
                hunks: vec![Hunk {
                    path: "a.txt".into(),
                    header: "@@ -1 +1 @@".into(),
                    text: "+x".into(),
                    why: HunkReason::Full,
                }],
                omitted: vec![],
                full: true,
                sampled: false,
                patch: None,
                patch_id: None,
                logs: Default::default(),
            },
            checks: Default::default(),
            flags: vec![],
            report: SidekickReport {
                claimed_status: ClaimedStatus::Blocked,
                findings: vec![Finding {
                    path: "a.txt".into(),
                    start_line: 1,
                    end_line: 1,
                    quote: "x".into(),
                }],
                open_questions: vec!["how?".into()],
                notes: "stuck".into(),
            },
        }
    }
}
