//! Check quotes against this attempt's observations. File freshness is an
//! independent annotation: a changed file does not alter what was observed.
//! Command output is a dated observation and is never regenerated here.

use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use fusor_protocol::evidence::{FileIdentity, Observation};
use fusor_protocol::task::Finding;
use fusor_tools::EvidenceBook;
use sha2::{Digest, Sha256};

use crate::Limits;

/// Read each cited blob once, preserving report order and the ordinary query cap.
pub(crate) fn check(
    book: &EvidenceBook,
    findings: Vec<Finding>,
    limits: &Limits,
    mut policy: Option<fusor_policy::Policy>,
    cwd: &Path,
) -> (Vec<Finding>, usize, Vec<Observation>) {
    if let Some(p) = &mut policy {
        p.mode = fusor_policy::PermissionMode::Plan;
    }
    let mut sources = book.observations();
    let total = findings.len();
    let mut keep = vec![false; total];
    let mut by_id: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, f) in findings.iter().take(limits.query_findings_max).enumerate() {
        if let Some(id) = f.path.to_str() {
            by_id.entry(id).or_default().push(i);
        }
    }
    for source in &mut sources {
        if let Some(file) = &source.file {
            let input = serde_json::json!({"file_path":source.source});
            let read = fusor_policy::ToolCall {
                tool: "Read",
                input: &input,
                cwd,
            };
            if policy.as_ref().is_some_and(|p| {
                fusor_policy::evaluate(p, &read) == fusor_protocol::Decision::Allow
            }) {
                source.stale = !unchanged(Path::new(&source.source), file);
            } else {
                source
                    .omissions
                    .push("freshness check needs permission".into());
            }
        }
        let Some(citations) = by_id.get(source.id.as_str()) else {
            continue;
        };
        let Some(text) = book.text(&source.id) else {
            source
                .omissions
                .push("saved text missing or corrupt".into());
            continue;
        };
        let lines = text.lines().collect::<Vec<_>>();
        for &i in citations {
            let finding = &findings[i];
            let span = finding.start_line..=finding.end_line;
            keep[i] = !source.lossy_lines.iter().any(|line| span.contains(line))
                && matches_lines(&lines, source.start_line, &source.cut_after, finding);
        }
    }
    let kept: Vec<_> = findings
        .into_iter()
        .zip(keep)
        .filter_map(|(f, valid)| valid.then_some(f))
        .collect();
    let dropped = total - kept.len();
    (kept, dropped, sources)
}

fn matches_lines(lines: &[&str], first: u32, cuts: &[u32], f: &Finding) -> bool {
    if f.start_line < first || f.end_line < f.start_line || f.quote.trim().is_empty() {
        return false;
    }
    let range = (f.start_line - first) as usize..=(f.end_line - first) as usize;
    lines.get(range).is_some_and(|window| {
        !cuts.iter().any(|n| (f.start_line..f.end_line).contains(n))
            && window.iter().copied().eq(f.quote.split('\n'))
    })
}

/// Reopen only a matching regular file. A changed target, disappearance, or
/// read error fails closed. Over-limit files are already marked incomplete.
fn unchanged(path: &Path, original: &FileIdentity) -> bool {
    let same = |m: &std::fs::Metadata| {
        m.is_file()
            && m.dev() == original.device
            && m.ino() == original.inode
            && m.len() == original.size
            && (original.hashed_bytes == original.size
                || (m.mtime(), m.mtime_nsec()) == original.modified)
    };
    if !std::fs::metadata(path).is_ok_and(|m| same(&m)) {
        return false;
    }
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    else {
        return false;
    };
    if !file.metadata().is_ok_and(|m| same(&m)) {
        return false;
    }
    let mut bytes = Vec::new();
    (&file)
        .take(original.hashed_bytes)
        .read_to_end(&mut bytes)
        .is_ok()
        && bytes.len() as u64 == original.hashed_bytes
        && Sha256::digest(&bytes).as_slice() == original.sha256
        && file.metadata().is_ok_and(|m| same(&m))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(start_line: u32, end_line: u32, quote: &str) -> Finding {
        Finding {
            path: "t1a2e1".into(),
            start_line,
            end_line,
            quote: quote.into(),
        }
    }

    #[test]
    fn an_exact_quote_cannot_join_text_across_a_cut() {
        let lines = ["a", "second", "third", "fourth"];
        let holds = |s, e, q| matches_lines(&lines, 7, &[8], &finding(s, e, q));
        assert!(holds(7, 8, "a\nsecond"));
        assert!(holds(9, 10, "third\nfourth"));
        assert!(!holds(8, 9, "second\nthird"));
        assert!(!holds(7, 10, "a\nsecond\nthird\nfourth"));
        assert!(!holds(8, 8, "second "));
        assert!(!holds(8, 8, "second\n"));
        assert!(!holds(7, 8, "second"));
        assert!(!holds(1, 1, "a"));
        assert!(!holds(8, 7, "second"));
        assert!(!holds(8, u32::MAX, "second"));
        assert!(!holds(8, 8, ""));
    }

    #[test]
    fn same_size_mutation_or_replacing_a_file_with_identical_bytes_is_stale() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events");
        std::fs::write(&path, "ABC").unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let file = FileIdentity {
            device: meta.dev(),
            inode: meta.ino(),
            size: meta.len(),
            sha256: Sha256::digest(b"ABC").into(),
            hashed_bytes: 3,
            modified: (meta.mtime(), meta.mtime_nsec()),
        };
        assert!(unchanged(&path, &file));
        std::fs::write(&path, "XYZ").unwrap();
        assert!(!unchanged(&path, &file));
        std::fs::rename(&path, dir.path().join("past")).unwrap();
        std::fs::write(&path, "ABC").unwrap();
        assert!(!unchanged(&path, &file));
        std::fs::remove_file(&path).unwrap();
        assert!(!unchanged(&path, &file));
    }
}
