//! Read only immutable blobs (or the in-memory fallback). Check both complete
//! sides before computing hunks. Never infer a deletion from a capture omission.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fusor_git::snapshot::Omission;
use fusor_git::{HarnessRepo, diff};
use fusor_protocol::journal::FileChange;
use fusor_protocol::task::{Flag, GitSha};
use fusor_secrets::Scanner;
use similar::{ChangeTag, TextDiff};

use super::{Depth, Hidden, Review, access::Access};
use crate::changes::Revision;

pub(super) struct Files {
    pub items: Vec<File>,
    pub hidden: Hidden,
    /// All excluded paths, even those that must not affect name scrubbing.
    pub excluded: BTreeSet<PathBuf>,
    /// The paths among them that this request changed.
    pub changed: BTreeSet<PathBuf>,
    /// Command inputs that copy a withheld file, or that the pinned tree
    /// lacks, so that nobody can tell.
    pub unsafe_inputs: BTreeSet<PathBuf>,
    pub withheld: usize,
    pub copy_check_incomplete: bool,
    pub capture: usize,
    pub oversize: usize,
    pub limit: Option<crate::changes::CaptureLimit>,
}

pub(super) struct File {
    pub path: String,
    pub bytes: usize,
    /// Both complete versions and their modes, for context reviews.
    pub version: Option<String>,
    pub fact: String,
    pub hunks: Vec<Vec<Line>>,
    // Only context reviews retain the spaces between normal diff hunks.
    // Keep these compact, without a String allocation per unchanged line.
    pub gaps: Vec<Gap>,
}

pub(super) struct Gap {
    pub text: String,
    pub first: u32,
    pub last: u32,
}

pub(super) struct Line {
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
}

#[derive(Default)]
struct Excluded {
    // The capture can omit whole directories in both walks. Only an actual
    // change justifies counting a withheld path or scrubbing its name.
    changed: BTreeSet<PathBuf>,
    paths: BTreeSet<PathBuf>,
    capture: BTreeSet<PathBuf>,
    oversize: BTreeSet<PathBuf>,
    /// The files that supplied command output, until their blobs are checked.
    inputs: BTreeSet<PathBuf>,
}

impl Excluded {
    fn flags(&mut self, flags: &[Flag]) {
        self.paths
            .extend(diff::withheld(flags).into_keys().map(Path::to_owned));
        for flag in flags {
            let p = match flag {
                Flag::CaseCollision { paths } => {
                    self.paths.extend(paths.iter().cloned());
                    continue;
                }
                Flag::Oversize { path } => {
                    self.oversize.insert(path.clone());
                    path
                }
                Flag::CaptureRefused { path, .. } | Flag::CrossDevice { path } => {
                    self.capture.insert(path.clone());
                    path
                }
                Flag::ProtectedPath { path, .. }
                | Flag::SecretName { path }
                | Flag::Symlink { path }
                | Flag::Filtered { path, .. }
                | Flag::EmbeddedRepo { path }
                | Flag::Submodule { path } => path,
                _ => continue,
            };
            self.paths.insert(p.clone());
        }
    }

    fn allowed(&self, path: &Path, access: &Access<'_>, scanner: &Scanner) -> bool {
        !path.ancestors().any(|p| self.paths.contains(p))
            && access.allows(path)
            && scanner.scan(&path.to_string_lossy()).is_empty()
    }
}

// Never reopen an excluded path. Inspect only object IDs in the pinned trees.
// Even an unchanged file can supply the bytes of a copy. Check policy only
// for possible source blobs, not every path in a large project.
fn excluded_blobs(
    repo: &HarnessRepo,
    base: &GitSha,
    head: &GitSha,
    changes: &[FileChange],
    excluded: &mut Excluded,
    access: &Access<'_>,
    scanner: &Scanner,
) -> Result<(BTreeSet<String>, BTreeMap<PathBuf, String>), &'static str> {
    let list = |tree| {
        repo.ls_tree(tree)
            .map_err(|_| "could not check excluded blobs")
    };
    let current = if excluded.inputs.is_empty() && excluded.paths.is_empty() {
        Vec::new()
    } else {
        list(head)?
    };
    // Either side can appear in a hunk, including an original whose
    // identical excluded counterpart was never edited. A command can print
    // a copy that no hunk shows.
    let rendered: BTreeSet<_> = changes
        .iter()
        .flat_map(|c| c.before.iter().chain(&c.after))
        .map(|(_, id)| id.as_str())
        .chain(
            current
                .iter()
                .filter(|entry| excluded.inputs.contains(&entry.path))
                .map(|entry| entry.sha.as_str()),
        )
        .collect();
    let mut blocked = BTreeSet::new();
    if rendered.is_empty() && excluded.paths.is_empty() {
        return Ok((blocked, BTreeMap::new()));
    }
    let mut prior = BTreeMap::new();
    for entry in list(base)? {
        if rendered.contains(entry.sha.as_str()) && !excluded.allowed(&entry.path, access, scanner)
        {
            blocked.insert(entry.sha.to_string());
        }
        if excluded.paths.contains(&entry.path) {
            prior.insert(entry.path, (entry.mode, entry.sha));
        }
    }
    // A SecretName or Filtered flag can refer to an entry retained at
    // its base value. Its ID still protects copies, even with no diff.
    let mut inputs = BTreeMap::new();
    for entry in current {
        if excluded.inputs.contains(&entry.path) {
            inputs.insert(entry.path.clone(), entry.sha.to_string());
        }
        if !excluded.paths.contains(&entry.path) {
            continue;
        }
        blocked.insert(entry.sha.to_string());
        if prior.remove(&entry.path) != Some((entry.mode, entry.sha)) {
            excluded.changed.insert(entry.path);
        }
    }
    excluded.changed.extend(prior.into_keys());
    Ok((blocked, inputs))
}

// Finish all checks before publishing any file. The copy can sort ahead of
// the file whose original is withheld after scanning its replacement.
fn remove_copies<T: Ord>(
    candidates: Vec<(File, [Option<T>; 2])>,
    blocked: &BTreeSet<T>,
    excluded: &mut Excluded,
) -> Vec<File> {
    candidates
        .into_iter()
        .filter_map(|(file, versions)| {
            if versions.iter().flatten().any(|id| blocked.contains(id)) {
                excluded.changed.insert(file.path.into());
                None
            } else {
                Some(file)
            }
        })
        .collect()
}

fn tree_files(
    repo: &HarnessRepo,
    base: &GitSha,
    head: &GitSha,
    changes: &[FileChange],
    excluded: &mut Excluded,
    access: &Access<'_>,
    review: &Review<'_>,
) -> Result<Vec<File>, &'static str> {
    let scanner = review.scanner;
    let (mut blocked, inputs) =
        excluded_blobs(repo, base, head, changes, excluded, access, scanner)?;
    let mut candidates = Vec::new();
    for change in changes {
        let path = &change.path;
        let versions =
            [&change.before, &change.after].map(|side| side.as_ref().map(|(_, id)| id.clone()));
        let allowed = excluded.allowed(path, access, scanner);
        // A match hides the whole diff, but does not make the unrelated
        // version a source of withheld bytes for other paths.
        if allowed && versions.iter().flatten().any(|id| blocked.contains(id)) {
            excluded.changed.insert(path.clone());
            continue;
        }
        if allowed
            && let Some(old) = blob(repo, &change.before)
            && let Some(new) = blob(repo, &change.after)
            && let Some(file) = file(
                review,
                path,
                old.as_deref(),
                new.as_deref(),
                change
                    .before
                    .as_ref()
                    .zip(change.after.as_ref())
                    .map(|(a, b)| (a.0, b.0)),
            )
        {
            candidates.push((file, versions));
        } else {
            excluded.changed.insert(path.clone());
            blocked.extend(versions.into_iter().flatten());
        }
    }
    excluded
        .inputs
        .retain(|path| inputs.get(path).is_none_or(|id| blocked.contains(id)));
    Ok(remove_copies(candidates, &blocked, excluded))
}

pub(super) fn collect(
    review: &Review<'_>,
    revision: Revision<'_>,
    access: &Access<'_>,
    inputs: BTreeSet<PathBuf>,
) -> Result<Files, &'static str> {
    let scanner = review.scanner;
    let mut excluded = Excluded {
        inputs,
        ..Excluded::default()
    };
    let mut limit = None;
    // Task captures can silently skip Git-ignored files. Recorded writes
    // lack unchanged sources. Only a private walk can account for every path.
    let mut copy_check_incomplete = true;
    let items = match revision {
        Revision::Snapshots {
            repo,
            before,
            after,
            delta,
        } => {
            excluded.flags(&before.flags);
            excluded.flags(&after.flags);
            for (path, why) in &delta.withheld {
                let reasons = [why.before, why.after];
                if reasons
                    .iter()
                    .flatten()
                    .all(|r| matches!(r, Omission::GitMetadata | Omission::LandingStage))
                {
                    continue;
                }
                if why.before != why.after {
                    excluded.changed.insert(path.clone());
                }
                if reasons.contains(&Some(Omission::Oversize)) {
                    excluded.oversize.insert(path.clone());
                } else if reasons.iter().flatten().any(|r| {
                    matches!(
                        r,
                        Omission::CaptureRefused | Omission::Changed | Omission::Mount
                    )
                }) {
                    excluded.capture.insert(path.clone());
                }
                excluded.paths.insert(path.clone());
            }
            copy_check_incomplete =
                before.may_skip_ignored || after.may_skip_ignored || !excluded.paths.is_empty();
            tree_files(
                repo,
                &before.tree,
                &after.tree,
                &delta.changes,
                &mut excluded,
                access,
                review,
            )?
        }
        Revision::Task {
            repo,
            base,
            head,
            base_flags,
            head_flags,
            ..
        } => {
            excluded.flags(base_flags);
            excluded.flags(head_flags);
            let changes =
                diff::changes(repo, base, head).map_err(|_| "could not compare task commits")?;
            tree_files(repo, base, head, &changes, &mut excluded, access, review)?
        }
        Revision::Recorded {
            edits,
            omitted,
            limit: reason,
            ..
        } => {
            limit = reason;
            // Without a tree only the copy notice can cover these.
            excluded.inputs.clear();
            excluded.paths.extend(omitted.iter().cloned());
            excluded.changed.extend(omitted.iter().cloned());
            let mut blocked = BTreeSet::new();
            let mut candidates = Vec::new();
            for (path, edit) in edits {
                if edit.before == edit.after {
                    continue;
                }
                if excluded.allowed(path, access, scanner)
                    && let Some(file) = file(
                        review,
                        path,
                        edit.before.as_deref(),
                        edit.after.as_deref(),
                        None,
                    )
                {
                    candidates.push((file, [edit.before.as_deref(), edit.after.as_deref()]));
                } else {
                    excluded.changed.insert(path.clone());
                    blocked.extend(edit.before.as_deref());
                    blocked.extend(edit.after.as_deref());
                }
            }
            remove_copies(candidates, &blocked, &mut excluded)
        }
    };
    let mut names = Vec::new();
    for path in &excluded.changed {
        for p in [path.to_str(), path.file_name().and_then(|s| s.to_str())]
            .into_iter()
            .flatten()
        {
            if !p.is_empty() {
                names.push(p);
            }
        }
    }
    names.sort_unstable();
    names.dedup();
    let hidden = Hidden::new(&names)?;
    excluded.paths.extend(excluded.changed.iter().cloned());
    Ok(Files {
        items,
        hidden,
        withheld: excluded.changed.len(),
        excluded: excluded.paths,
        changed: excluded.changed,
        unsafe_inputs: excluded.inputs,
        copy_check_incomplete,
        limit,
        capture: excluded.capture.len(),
        oversize: excluded.oversize.len(),
    })
}

// Outer None means unreadable or not a regular file. Inner None means absent.
fn blob(repo: &HarnessRepo, entry: &Option<(u32, String)>) -> Option<Option<Vec<u8>>> {
    match entry {
        None => Some(None),
        Some((0o100644 | 0o100755, sha)) => {
            let id = GitSha::parse(sha).ok()?;
            Some(Some(repo.read_blob(&id).ok()?))
        }
        _ => None,
    }
}

fn clean(scanner: &Scanner, bytes: &[u8]) -> bool {
    let mut scan = scanner.stream();
    for chunk in bytes.chunks(64 * 1024) {
        scan.push(chunk);
        if scan.hits_held() > 0 {
            return false;
        }
    }
    scan.finish().1.is_empty()
}

// Bound the search for a minimal edit script. On expiry similar can use
// larger replacements, which still represent all the original file lines.
const DIFF_TIME: Duration = Duration::from_secs(1);

fn line_diff<'a>(old: &'a str, new: &'a str, deadline: Instant) -> TextDiff<'a, 'a, str> {
    // Git and the lead number lines by LF. TextDiff's default line tokenizer
    // treats a bare CR as another line and shifts every following citation.
    let a = old.split_inclusive('\n').collect::<Vec<_>>();
    let b = new.split_inclusive('\n').collect::<Vec<_>>();
    TextDiff::configure()
        .deadline(deadline)
        .newline_terminated(true)
        .diff_slices(&a, &b)
}

fn file(
    review: &Review<'_>,
    path: &Path,
    old: Option<&[u8]>,
    new: Option<&[u8]>,
    modes: Option<(u32, u32)>,
) -> Option<File> {
    let scanner = review.scanner;
    let (before, after) = (old.unwrap_or_default(), new.unwrap_or_default());
    if !clean(scanner, before) || !clean(scanner, after) {
        return None;
    }
    let mut fact = match (old, new, modes) {
        (None, _, _) => "added\n".to_owned(),
        (_, None, _) => "removed\n".to_owned(),
        (_, _, Some((a, b))) if a != b => format!("mode {a:o} to {b:o}\n"),
        _ => String::new(),
    };
    let mut hunks = Vec::new();
    let mut gaps = Vec::new();
    let mut raw = String::new();
    if let (Ok(a), Ok(b)) = (std::str::from_utf8(before), std::str::from_utf8(after))
        && !a.contains('\0')
        && !b.contains('\0')
    {
        let diff = line_diff(a, b, Instant::now() + DIFF_TIME);
        // An unchanged row always has a current location, even when the
        // neighbouring change only removes lines. Only removals use old
        // numbers. A removed file consists entirely of such rows.
        let gap = |first: usize, end: usize| Gap {
            first: first as u32 + 1,
            last: end as u32,
            text: (first..end).filter_map(|i| diff.new_slice(i)).collect(),
        };
        let mut previous = 0;
        for group in diff.grouped_ops(3) {
            if review.depth == Depth::Context
                && let (Some(first), Some(last)) = (group.first(), group.last())
            {
                gaps.push(gap(previous, first.new_range().start));
                previous = last.new_range().end;
            }
            let mut hunk = Vec::new();
            raw.push_str("@@\n");
            for op in &group {
                for c in diff.iter_changes(op) {
                    let sign = match c.tag() {
                        ChangeTag::Equal => ' ',
                        ChangeTag::Insert => '+',
                        ChangeTag::Delete => '-',
                    };
                    raw.push(sign);
                    raw.push_str(c.value());
                    let (line, ending) = match c.value().strip_suffix('\n') {
                        Some(line) => (line, ""),
                        None => (c.value(), " [no final newline]"),
                    };
                    hunk.push(Line {
                        old: c.old_index().map(|i| i as u32 + 1),
                        new: c.new_index().map(|i| i as u32 + 1),
                        text: format!("{sign}{line}{ending}"),
                    });
                }
            }
            if !hunk.is_empty() {
                hunks.push(hunk);
            }
        }
        if !gaps.is_empty() {
            gaps.push(gap(previous, diff.new_len()));
        }
        // A replacement could consume line breaks and invalidate citations.
        // Withhold the whole section in that case rather than renumber it.
        if !diff::redact_section(scanner, &raw).hits.is_empty() {
            return None;
        }
    } else {
        fact.push_str("binary change\n");
    }
    // Content and mode, independent of how much text fits the window.
    let version = (review.depth == Depth::Context).then(|| {
        let digest = |data: Option<&[u8]>| data.map(fusor_store::SessionStore::content_digest);
        format!("{:?} {:?} {modes:?}", digest(old), digest(new))
    });
    Some(File {
        version,
        path: path.to_str()?.to_owned(),
        bytes: raw.len() + fact.len(),
        fact,
        hunks,
        gaps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_diff_deadline_still_accounts_for_every_line_on_both_sides() {
        let old = (0..300).map(|n| format!("line {n}\n")).collect::<String>();
        let new = (0..300)
            .rev()
            .map(|n| format!("line {n}\n"))
            .collect::<String>();
        let diff = line_diff(&old, &new, std::time::Instant::now());
        let mut before = String::new();
        let mut after = String::new();
        for line in diff.iter_all_changes() {
            if line.old_index().is_some() {
                before.push_str(line.value());
            }
            if line.new_index().is_some() {
                after.push_str(line.value());
            }
        }
        assert_eq!(before, old);
        assert_eq!(after, new);
    }
}
