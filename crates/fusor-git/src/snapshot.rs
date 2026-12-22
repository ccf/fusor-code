//! [Live snapshots](SnapshotSource) with or without Git history. In a work tree with
//! history (Rulings 26, 33 and 48), [take] runs the capture walk over the user's
//! tree, committed in the harness repo on top of the user's `HEAD`. The user's index is never
//! read or written, and git is never given the work tree.

use std::path::{Path, PathBuf};

use fusor_protocol::task::{Flag, GitSha};

use std::collections::BTreeSet;

use crate::capture::{
    Caps, CaptureError, Listed, capture_listed, macro_names, read_rules_file, root_macros,
    rules_cap,
};
use crate::fusorignore::SessionIgnore;
use crate::harness::HarnessRepo;
use crate::lock::LandingLock;
use crate::runner::GitError;
use crate::user_repo::{IgnoreSources, UserRepo};
use crate::walk::Dir;

mod source;
pub use source::{LiveSnapshot, Omission, Progress, SnapshotChanges, SnapshotSource, Withheld};

/// The landing stages at the top of the user's tree (Ruling 61), which no snapshot holds.
/// Anchored at the root, where [`crate::land::stage_dir`] puts them.
pub const STAGE_PATTERN: &str = "/.fusor-*.stage/";

const TREE_MESSAGE: &str = "fusor: snapshot of the user's tree\n";
pub(crate) const FOLDER_MESSAGE: &str = "fusor: folder snapshot\n";

/// An extra check before discarding an unjournalled first snapshot. A pair
/// of matching refs alone must not turn a task or merge into a snapshot.
pub fn is_snapshot(h: &HarnessRepo, commit: &GitSha) -> Result<bool, GitError> {
    let message = if h.git().pinned.is_some() {
        FOLDER_MESSAGE
    } else {
        TREE_MESSAGE
    };
    let (name, email) = crate::HARNESS_IDENT;
    let actual = h.git().run_str(&[
        "log",
        "-1",
        "--format=%H%n%cn%n%ce%n%B",
        commit.as_str(),
        "--",
    ])?;
    Ok(actual == format!("{commit}\n{name}\n{email}\n{}", message.trim_end()))
}

/// The most root entries listed for its attributes files: past the capture's entry cap the
/// walk fails anyway.
fn max_entries(caps: Caps) -> usize {
    usize::try_from(caps.entries).unwrap_or(usize::MAX)
}

fn attribute_error(file: &Path, e: std::io::Error) -> CaptureError {
    std::io::Error::new(
        e.kind(),
        format!(
            "{} {e}; its attribute macros cannot be checked, so nothing was captured",
            file.display()
        ),
    )
    .into()
}

/// Keep the sources used to make capture decisions until publication. A task
/// uses the attributes copied at feed, but the user's live exclusions. Its
/// own `.fusorignore` cannot hide edits from review.
fn external_rules<'a>(
    user: &'a UserRepo,
    task: Option<&HarnessRepo>,
    ignore: &'a SessionIgnore,
    cap: u64,
    redefined: &mut BTreeSet<String>,
) -> Result<(IgnoreSources, impl Fn() -> Result<(), CaptureError> + 'a), CaptureError> {
    let exclusions = ignore.capture_state().map_err(std::io::Error::other)?;
    let configured = user.ignore_sources()?;
    let mut src = configured.clone();
    let files = if let Some(h) = task {
        src.info_exclude.push(h.path().join("info/exclude"));
        vec![h.path().join("info/attributes"), h.global_attributes(user)]
    } else {
        src.extra.push(STAGE_PATTERN.to_owned());
        user.attribute_files()?
    };
    let mut attributes = Vec::new();
    for path in &files {
        let data = read_rules_file(path, cap).map_err(|e| attribute_error(path, e))?;
        if let Some(bytes) = &data {
            redefined.extend(macro_names(bytes));
        }
        attributes.push(data);
    }
    let live_attributes = task.is_none();
    let validate = move || {
        if user.ignore_sources()? != configured
            || (live_attributes && user.attribute_files()? != files)
        {
            return Err(
                std::io::Error::other("Git rules configuration changed during capture").into(),
            );
        }
        for (file, expected) in files.iter().zip(&attributes) {
            if read_rules_file(file, cap).map_err(|e| attribute_error(file, e))? != *expected {
                return Err(std::io::Error::other(format!(
                    "Git rules file {} changed during capture",
                    file.display()
                ))
                .into());
            }
        }
        if ignore.capture_state().map_err(std::io::Error::other)? != exclusions {
            return Err(std::io::Error::other(".fusorignore rules changed during capture").into());
        }
        Ok(())
    };
    Ok((src, validate))
}

/// A snapshot commit: its parent is the user's `HEAD` as fed just before the walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub commit: GitSha,
    pub tree: GitSha,
    pub flags: Vec<Flag>,
}

/// Snapshots the user's work tree to `to_ref` (`refs/fusor/snapshot/<session>/<n>`, Ruling 2),
/// under the landing lock, which must be this repo's:
///
/// 1. `feed` (Ruling 33), so a commit the user made mid-session is in the harness repo. The
///    base is the `HEAD` that feed fetched, so a commit landing between the feed and the walk
///    cannot name a base the harness repo lacks.
/// 2. The conversion attributes of the base's paths, read at the base commit itself
///    (`check-attr --source=<base>`, Ruling 48): those paths keep the base's entry and are
///    flagged `Filtered`.
/// 3. The capture walk over the work tree under `caps` (Ruling 17), with the user's ignore
///    sources plus [`STAGE_PATTERN`] (Ruling 26). Each new file (not in the base) is checked
///    against the base's attributes before it is read, through one `check-attr --stdin`; one
///    git would convert is left out, flagged `Filtered`, and never streamed. Rules that are not
///    committed are read by the walk itself: a directory whose `.gitattributes` is new or
///    changed, and may convert content (or cannot be read), fails closed for its subtree: no
///    new file there is read, and no changed tracked file is streamed; each is flagged.
///
/// 4. `.fusorignore` (Rulings S12 and S13): `ignore` is refreshed first, and a refresh that
///    fails fails the snapshot. A tracked path it lists keeps the base's entry, is never read
///    and is flagged `Filtered { attr: ".fusorignore" }`; an untracked one is left out, as an
///    ignored file is. An untracked link whose target resolves, lexically in the tree, into a
///    listed path is left out too ([`SessionIgnore::link_listed`]).
///
/// A [`CaptureError`] is returned to the caller (Ruling 85).
pub fn take(
    h: &HarnessRepo,
    user: &UserRepo,
    lock: &LandingLock,
    to_ref: &str,
    caps: Caps,
    ignore: &SessionIgnore,
) -> Result<Snapshot, CaptureError> {
    take_with_progress(h, user, lock, to_ref, caps, ignore, |_| true)
}

/// Capture for integration under an existing root and landing lock. Return
/// false from `progress` to cancel without advancing any integration ref.
pub fn take_with_progress(
    h: &HarnessRepo,
    user: &UserRepo,
    lock: &LandingLock,
    to_ref: &str,
    caps: Caps,
    ignore: &SessionIgnore,
    mut progress: impl FnMut(Progress) -> bool,
) -> Result<Snapshot, CaptureError> {
    if user.is_private() {
        lock.check(h, Some(user))?;
        return user
            .source()?
            .take_for_copy(h, to_ref, caps, ignore, progress);
    }
    user.check_identity()?;
    let c = take_capture(h, user, lock, to_ref, caps, ignore, &mut progress)?;
    Ok(Snapshot {
        commit: c.commit,
        tree: c.tree,
        flags: c.flags,
    })
}

fn take_capture(
    h: &HarnessRepo,
    user: &UserRepo,
    lock: &LandingLock,
    to_ref: &str,
    caps: Caps,
    ignore: &SessionIgnore,
    progress: &mut dyn FnMut(Progress) -> bool,
) -> Result<crate::Capture, CaptureError> {
    lock.check(h, Some(user)).map_err(CaptureError::Io)?;
    let cap = rules_cap(caps);
    let mut redefined = BTreeSet::new();
    let (src, validate) = external_rules(user, None, ignore, cap, &mut redefined)?;
    h.feed(user, lock)?;
    let head_ref = format!("refs/fusor/user/head/{}", user.worktree_hash());
    let base = h
        .resolve(&format!("{head_ref}^{{commit}}"))?
        .ok_or_else(|| GitError::Refused(format!("the user's HEAD was not fed to {head_ref}")))?;
    let entries = h.ls_tree(&base)?;
    // Every macro name in force may stand for any attribute, so a changed `.gitattributes`
    // may not set one: the base's root `.gitattributes`, the work tree's, `info/attributes`
    // and the user's global attributes file.
    if let Some(e) = entries
        .iter()
        .find(|e| e.path.as_os_str() == ".gitattributes")
    {
        redefined.extend(macro_names(&h.read_blob(&e.sha)?));
    }
    // Each is read bounded and without blocking; one that cannot be read safely fails the
    // snapshot, naming it, as an unreadable root `.gitignore` does: its macros cannot be
    // known, so no changed `.gitattributes` could be judged.
    let root_attrs = user.root().join(".gitattributes");
    let root = Dir::open_root(user.root()).map_err(CaptureError::Io)?;
    let dev = root.stat().map_err(CaptureError::Io)?.dev;
    redefined.extend(
        root_macros(&root, cap, max_entries(caps), dev)
            .map_err(|e| attribute_error(&root_attrs, e))?,
    );
    let paths: Vec<PathBuf> = entries.into_iter().map(|e| e.path).collect();
    let mut keep_base = user.conversion_attrs(&paths, &base)?;
    for p in paths.iter().filter(|p| ignore.matches(p, false)) {
        keep_base
            .entry(p.clone())
            .or_insert_with(|| crate::fusorignore::ATTR.to_owned());
    }
    // New files are asked about too, before they are read: one under a filter rule (an
    // untracked file in a git-crypt directory) is left out and flagged, never streamed.
    let mut attrs = user.conversion_checker(&base)?;
    let listed = |p: &Path, is_dir: bool| ignore.matches_as_written(p, is_dir);
    let links = |p: &Path, target: &Path| ignore.link_listed(user.root(), p, target);
    capture_listed(
        h,
        user.root(),
        &base,
        to_ref,
        &src,
        &keep_base,
        caps,
        TREE_MESSAGE,
        &mut |p| attrs.check(p),
        &redefined,
        &Listed {
            validate: &validate,
            matches: &listed,
            links: &links,
            keep: &[],
            refuse: false,
        },
        // The user's own tree: nothing in it lands through a snapshot, so it is not scanned.
        None,
        progress,
    )
}

/// Captures a task's `work/` to `to_ref` on top of `base`, a harness commit (Rulings 25 and
/// 48), with Ruling 48's checks answered by the harness repo at `base`: paths of the base
/// whose attributes convert content keep their base entry and are flagged `Filtered`, each new
/// file is checked before it is read and left out when git would convert it, and a new or
/// changed `.gitattributes` fails closed for its subtree. The ignore sources are the user's
/// plus the harness repo's `info/exclude`. The `info/attributes` used is the copy the last
/// feed made; every snapshot feeds, and a task's base comes from one.
///
/// `.fusorignore` (Ruling S13): the paths the task's checkout left out keep their base entries
/// without being read or flagged, so a merge never deletes them. Those are the paths of `base`
/// missing from the filtered commit the checkout was built from (pinned as
/// [`crate::fusorignore::filtered_pin`] of `pin`, the checkout's pin), together with
/// [`crate::fusorignore::checkout_drops`] of `base` now. The recomputed drops alone are not
/// enough: the patterns only grow, but a link is resolved against the user's current tree, so
/// a link dropped at checkout may no longer resolve into a listed path. A listed path, or a
/// dropped one, found in `work` was made by the sidekick: it is left out and flagged
/// `CaptureRefused`, as is a link whose target resolves, lexically in `work`, into a listed
/// path ([`SessionIgnore::link_listed`]).
///
/// Every blob the capture streams is scanned with `scanner`, and one holding a secret is
/// flagged [`Flag::SecretContent`] (Ruling S11). A listed or dropped path is never read, so
/// never scanned.
#[allow(clippy::too_many_arguments)]
pub fn capture_task(
    h: &HarnessRepo,
    user: &UserRepo,
    work: &Path,
    base: &GitSha,
    to_ref: &str,
    caps: Caps,
    ignore: &SessionIgnore,
    pin: &str,
    scanner: &fusor_secrets::Scanner,
) -> Result<crate::capture::Capture, CaptureError> {
    if user.is_private() {
        user.check_base(h, base)?;
    }
    let entries = h.ls_tree(base)?;
    let mut redefined = BTreeSet::new();
    if let Some(e) = entries
        .iter()
        .find(|e| e.path.as_os_str() == ".gitattributes")
    {
        redefined.extend(macro_names(&h.read_blob(&e.sha)?));
    }
    let cap = rules_cap(caps);
    let (src, validate) = external_rules(user, Some(h), ignore, cap, &mut redefined)?;
    let root = Dir::open_root(work).map_err(CaptureError::Io)?;
    let dev = root.stat().map_err(CaptureError::Io)?.dev;
    redefined.extend(
        root_macros(&root, cap, max_entries(caps), dev)
            .map_err(|e| attribute_error(&work.join(".gitattributes"), e))?,
    );
    let paths: Vec<PathBuf> = entries.into_iter().map(|e| e.path).collect();
    let keep_base = h.conversion_attrs(user, &paths, base)?;
    let mut attrs = h.conversion_checker(user, base)?;
    let mut dropped = crate::fusorignore::checkout_drops(h, base, Some(ignore))?;
    if let Some(filtered) = h.resolve(&crate::fusorignore::filtered_pin(pin))? {
        let checked_out: BTreeSet<PathBuf> =
            h.ls_tree(&filtered)?.into_iter().map(|e| e.path).collect();
        dropped.extend(paths.iter().filter(|p| !checked_out.contains(*p)).cloned());
    }
    // A new file can match rules that the task never saw, including an
    // omitted .gitignore, a global attribute or an earlier ignore generation.
    let source = user.is_private().then(|| user.source()).transpose()?;
    let destinations = source
        .as_ref()
        .map(|s| s.task_rules(h))
        .transpose()?
        .map(std::cell::RefCell::new);
    let listed = |p: &Path, is_dir: bool| {
        ignore.matches_as_written(p, is_dir)
            || source.as_ref().is_some_and(|s| s.excluded(p))
            || h.omitted(p, is_dir).unwrap_or(true)
    };
    let validate = || {
        validate()?;
        if let Some(live) = &destinations {
            live.borrow_mut().validate()?;
        }
        Ok(())
    };
    let mut new_file = |p: &Path| {
        if let Some(live) = &destinations
            && live.borrow_mut().excludes(p).map_err(|_| {
                GitError::Refused("cannot check the live folder's exclusions".into())
            })?
        {
            return Ok(Some("excluded by the live folder's rules".into()));
        }
        attrs.check(p)
    };
    let links = |p: &Path, target: &Path| ignore.link_listed(work, p, target);
    capture_listed(
        h,
        work,
        base,
        to_ref,
        &src,
        &keep_base,
        caps,
        "fusor: capture of a task's work\n",
        &mut new_file,
        &redefined,
        &Listed {
            validate: &validate,
            matches: &listed,
            links: &links,
            keep: &dropped,
            refuse: true,
        },
        Some(scanner),
        &mut |_| true,
    )
}
