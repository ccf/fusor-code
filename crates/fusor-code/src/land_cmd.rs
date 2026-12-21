//! `fusor land list`, `reconcile`, `apply` and `revert` (Task 22): this folder's landings
//! across its sessions, addressed as `<session-tag>/L<n>` (Rulings 60 and 75).
//!
//! `list` reads the journals only: it takes no lock, runs no reconcile and kills nothing, and
//! it changes no journal, landing or file in the tree. (Opening the store, as every command
//! does, may still set its directory's mode, write a missing `store.json` or migrate an older
//! store.) It also lists the merges no landing records yet, which have no address, and the
//! refused Finals (final review M1 and m1). `reconcile` runs the reconcile `apply` and
//! `revert` run, and acts on no landing. `apply` and `revert` first run reconcile without
//! finishing merge queues, then take the target session's lock (a live session is refused)
//! and act only through [`Landings`], as the user ([`Resolver::User`]), and only on a landing
//! that existed before their own reconcile ran: one it just recorded is shown, not acted on.
//!
//! Landing paths, flags and reasons come from journals and repos a task could have named, so
//! text output escapes their control and bidirectional characters; `--json` carries them as
//! JSON strings.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fusor_git::UserRepo;
use fusor_git::fusorignore::SessionIgnore;
use fusor_protocol::journal::{HoldReason, JournalEntry, LandingAddr, LandingId, LandingKind};
use fusor_protocol::task::{Flag, TaskId};
use fusor_store::{SessionId, SessionStore};
use fusor_supervisor::landing::{
    self, JournalLandings, LandingInfo, LandingOutcome, LandingState, Landings, PendingMerge,
    RefusedFinal, Resolution, Resolver, RevertOutcome,
};
use fusor_supervisor::reconcile;
use serde_json::{Value, json};

use crate::{Launch, exit, headless, history};

/// `fusor land list [--json]`.
pub fn list(json_out: bool) -> u8 {
    let launch = match Launch::here() {
        Ok(r) => r,
        Err(code) => return code,
    };
    // A Fusor directory with no sessions holds no landings, and is not made by a listing.
    let found = if launch.paths.fusor_dir.join("sessions").is_dir() {
        match store(&launch) {
            Ok(store) => sessions(&store, &launch.paths.project_root),
            Err(code) => return code,
        }
    } else {
        Found::default()
    };
    if json_out {
        println!("{}", list_json(&found));
    } else {
        print!("{}", list_text(&found));
    }
    for (name, e) in &found.errors {
        eprintln!("fusor: session {}: {}", clean(name), clean(e));
    }
    exit::OK
}

/// Read from the journal and pinned commits. The displayed patch is for
/// review. Never print binary payloads or names of omitted files.
pub fn diff(addr: &str) -> u8 {
    let show = || -> Result<(), u8> {
        let addr = parse(addr)?;
        let launch = Launch::here()?;
        if !launch.paths.fusor_dir.join("sessions").is_dir() {
            eprintln!("fusor: no saved sessions in this folder");
            return Err(exit::USAGE);
        }
        let store = store(&launch)?;
        let found = sessions(&store, &launch.paths.project_root);
        let (at, id) = find(&found, &addr).map_err(|e| {
            eprintln!("fusor: {}", clean(&e.text));
            e.code
        })?;
        let session = &found.sessions[at];
        let show = saved_diff(&launch, &store, session, id).map_err(|why| {
            eprintln!("fusor: {addr}: {}", clean(&why));
            exit::FAILED
        })?;
        print!("{show}");
        Ok(())
    };
    show().map_or_else(|code| code, |()| exit::OK)
}

fn saved_diff(
    launch: &Launch,
    store: &SessionStore,
    session: &Session,
    id: LandingId,
) -> Result<String, String> {
    let entries: Vec<_> = store
        .read_journal(&session.id)
        .map_err(|_| "cannot read the saved journal")?
        .into_iter()
        .map(|r| r.entry)
        .collect();
    let (base, tip) = landing::saved_range(&entries, id).map_err(|_| "no saved range")?;
    let history = history::saved(&launch.paths, &session.id, &entries)?;
    let ignore = SessionIgnore::load_adding_only(
        &launch.paths.project_root,
        &launch.paths.fusor_dir,
        None,
        None,
    )
    .map_err(|_| "cannot verify exclusions")?;
    let (_, scanner) = crate::launch::keys_and_scanner(launch);
    let patch = fusor_git::diff::patch_capped(&history, &base, &tip, 1 << 20)
        .map_err(|_| "cannot read the saved diff")?
        .ok_or("saved diff exceeds the 1 MiB display limit")?;
    // A local rule can change between a hold and inspection. Recheck the
    // original folder's active rules when its identity still matches. For a
    // replaced root only the saved history is eligible for inspection.
    let current = UserRepo::discover_for_edits(&launch.paths.project_root)
        .ok()
        .filter(|u| u.is_private() && reconcile::check_identity(u, &entries).is_ok())
        .map(|u| u.for_copy(&launch.paths, &session.id.to_string(), &scanner))
        .transpose()
        .map_err(|_| "cannot verify private exclusions")?;
    let changes = fusor_git::diff::changes(&history, &base, &tip)
        .map_err(|_| "cannot read the saved change")?;
    let mut flags = session
        .landings
        .landings
        .iter()
        .filter(|l| l.id == id)
        .flat_map(|l| &l.flags);
    if flags.any(|f| matches!(f, Flag::SecretContent { .. } | Flag::SecretName { .. }))
        || changes.iter().any(|c| {
            fusor_git::secret::is_secret_name(&c.path)
                || !scanner.scan(&c.path.to_string_lossy()).is_empty()
                || ignore.matches_as_written(&c.path, false)
                || history.excluded(&c.path).unwrap_or(true)
                || current
                    .as_ref()
                    .is_some_and(|u| u.check_write(&c.path).is_err())
        })
    {
        return Err("saved diff withheld because it includes sensitive or excluded files".into());
    }
    let safe = scanner.redact(&String::from_utf8_lossy(&patch));
    let mut out = String::new();
    let mut binary = false;
    for line in safe.text.lines() {
        if line.starts_with("diff --git ") {
            binary = false;
        } else if line == "GIT binary patch" {
            binary = true;
            out.push_str("[binary content omitted]\n");
        }
        if !binary {
            out.push_str(&clean(line));
            out.push('\n');
        }
    }
    Ok(out)
}

/// `fusor land reconcile`: the reconcile `apply` and `revert` run first, and nothing else
/// (final review M1). It settles every ended session of this folder, recording each merge its
/// run did not land as a Held landing, acts on no landing, and prints the listing. A session
/// another process holds is left alone and named on stderr; that alone is no failure, since a
/// running session is normal (final-fixes review m1). Exits 1 only when reconcile failed.
pub fn reconcile() -> u8 {
    let repo = match Repo::find() {
        Ok(r) => r,
        Err(code) => return code,
    };
    let store = match store(&repo.launch) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let rt = match runtime() {
        Ok(rt) => rt,
        Err(code) => return code,
    };
    let code = rt.block_on(reconcile_only(&repo, &store));
    rt.shutdown_timeout(std::time::Duration::from_secs(5));
    code
}

async fn reconcile_only(repo: &Repo, store: &Arc<SessionStore>) -> u8 {
    let report = reconcile::run(store, &repo.launch.paths, &repo.user, None).await;
    for line in headless::reconcile_notes(&report) {
        eprintln!("fusor: {}", clean(&line));
    }
    let found = sessions(store, repo.user.root());
    print!("{}", list_text(&found));
    for (name, e) in &found.errors {
        eprintln!("fusor: session {}: {}", clean(name), clean(e));
    }
    for s in &report.live {
        eprintln!(
            "fusor: session {}: another Fusor process is using it, so it was not reconciled: \
             if the session is still running, it settles this itself; otherwise run this \
             again once that process ends",
            clean(s)
        );
    }
    let failed = !report.errors.is_empty() || report.sessions.iter().any(|s| !s.errors.is_empty());
    if failed { exit::FAILED } else { exit::OK }
}

/// `fusor land apply <landing>`.
pub fn apply(addr: &str) -> u8 {
    let addr = match parse(addr) {
        Ok(a) => a,
        Err(code) => return code,
    };
    act(Some(addr), Resolution::Apply)
}

/// `fusor land revert [<landing>]`: with no landing, Ruling 60's default.
pub fn revert(addr: Option<&str>) -> u8 {
    let addr = match addr.map(parse).transpose() {
        Ok(a) => a,
        Err(code) => return code,
    };
    act(addr, Resolution::Revert)
}

fn parse(s: &str) -> Result<LandingAddr, u8> {
    s.parse().map_err(|e| {
        eprintln!("fusor: {}", clean(&format!("{e}")));
        exit::USAGE
    })
}

/// The user's repo and Fusor's paths, from the working directory.
struct Repo {
    launch: Launch,
    user: UserRepo,
}

impl Repo {
    fn find() -> Result<Repo, u8> {
        let launch = Launch::here()?;
        let user = UserRepo::discover_for_edits(&launch.paths.project_root).map_err(|_| {
            eprintln!(
                "fusor: cannot verify this folder. Inspect the saved change with fusor land diff <address>."
            );
            exit::USAGE
        })?;
        Ok(Repo { launch, user })
    }
}

fn store(launch: &Launch) -> Result<Arc<SessionStore>, u8> {
    SessionStore::open(&launch.paths.fusor_dir)
        .map(Arc::new)
        .map_err(|e| {
            eprintln!("fusor: {e}");
            exit::FAILED
        })
}

/// One lead session of this folder and its landings, as its journal records them.
struct Session {
    id: SessionId,
    tag: String,
    landings: JournalLandings,
}

impl Session {
    fn addr(&self, id: LandingId) -> String {
        format!("{}/{id}", self.tag)
    }

    fn has(&self, id: LandingId) -> bool {
        self.landings.landings.iter().any(|l| l.id == id)
    }

    fn unreverted(&self) -> Vec<&LandingInfo> {
        self.landings
            .landings
            .iter()
            .filter(|l| l.state != LandingState::Reverted)
            .collect()
    }
}

#[derive(Default)]
struct Found {
    /// In creation order, oldest first.
    sessions: Vec<Session>,
    /// Sessions that could not be read, with why.
    errors: Vec<(String, String)>,
}

/// The lead sessions whose journal starts in this folder, read without their locks.
fn sessions(store: &SessionStore, root: &Path) -> Found {
    let mut found = Found::default();
    let list = match store.sessions() {
        Ok(l) => l,
        Err(e) => {
            found.errors.push((String::new(), e.to_string()));
            return found;
        }
    };
    for (name, e) in list.unreadable {
        found.errors.push((name, e.to_string()));
    }
    let repo = canonical(root);
    for (id, meta) in list.sessions {
        if meta.parent.is_some() {
            continue;
        }
        let entries: Vec<JournalEntry> = match store.read_journal(&id) {
            Ok(r) => r.into_iter().map(|r| r.entry).collect(),
            Err(e) => {
                found.errors.push((id.to_string(), e.to_string()));
                continue;
            }
        };
        if !reconcile::can_inspect(&repo, &entries) {
            continue;
        }
        match landing::journal_landings(&entries) {
            Ok(landings) => found.sessions.push(Session {
                id,
                tag: id.tag(),
                landings,
            }),
            Err(e) => found
                .errors
                .push((id.to_string(), format!("its landings cannot be read: {e}"))),
        }
    }
    found
}

fn canonical(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

/// Each readable session's landing ids.
fn known(found: &Found) -> BTreeMap<SessionId, BTreeSet<LandingId>> {
    found
        .sessions
        .iter()
        .map(|s| (s.id, s.landings.landings.iter().map(|l| l.id).collect()))
        .collect()
}

/// The landings in `found` that `before` did not have: what this command's own reconcile (or
/// a running session) recorded since `before` was read. A session `before` could not read
/// counts as new throughout.
fn fresh<'a>(
    before: &BTreeMap<SessionId, BTreeSet<LandingId>>,
    found: &'a Found,
) -> Vec<(&'a Session, &'a LandingInfo)> {
    found
        .sessions
        .iter()
        .flat_map(|s| {
            let had = before.get(&s.id);
            s.landings
                .landings
                .iter()
                .filter(move |l| had.is_none_or(|h| !h.contains(&l.id)))
                .map(move |l| (s, l))
        })
        .collect()
}

/// Why a command names no one landing: printed, with the exit code.
struct NoTarget {
    text: String,
    code: u8,
}

/// The session and landing `addr` names (Ruling 60): a bare `L<n>` only when one session has
/// it, a tag only when it matches one session.
fn find(found: &Found, addr: &LandingAddr) -> Result<(usize, LandingId), NoTarget> {
    let usage = |text: String| NoTarget {
        text,
        code: exit::USAGE,
    };
    let candidates: Vec<usize> = match &addr.session_tag {
        Some(tag) => {
            let m: Vec<usize> = (0..found.sessions.len())
                .filter(|i| found.sessions[*i].tag == *tag)
                .collect();
            if m.len() > 1 {
                let names: Vec<String> = m
                    .iter()
                    .map(|i| format!("  {}", found.sessions[*i].id))
                    .collect();
                return Err(usage(format!(
                    "the tag {tag} matches more than one session of this folder:\n{}",
                    names.join("\n")
                )));
            }
            if m.is_empty() {
                return Err(usage(format!(
                    "no session of this folder has the tag {tag}"
                )));
            }
            m.into_iter()
                .filter(|i| found.sessions[*i].has(addr.id))
                .collect()
        }
        None => (0..found.sessions.len())
            .filter(|i| found.sessions[*i].has(addr.id))
            .collect(),
    };
    match candidates.as_slice() {
        [] => Err(usage(format!("there is no landing {addr} in this folder"))),
        [one] => Ok((*one, addr.id)),
        many => {
            let names: Vec<String> = many
                .iter()
                .map(|i| format!("  {}", found.sessions[*i].addr(addr.id)))
                .collect();
            Err(usage(format!(
                "more than one session of this folder has {}; name one:\n{}",
                addr.id,
                names.join("\n")
            )))
        }
    }
}

/// Ruling 60's default for `revert`: the newest unreverted landing of the one session that
/// has any; refused with a list when more than one has.
fn default_revert(found: &Found) -> Result<(usize, LandingId), NoTarget> {
    let with: Vec<usize> = (0..found.sessions.len())
        .filter(|i| !found.sessions[*i].unreverted().is_empty())
        .collect();
    match with.as_slice() {
        [] => Err(NoTarget {
            text: "there is no unreverted landing in this folder".into(),
            code: exit::USAGE,
        }),
        [one] => {
            let s = &found.sessions[*one];
            let newest = s.unreverted().last().map(|l| l.id).expect("one at least");
            Ok((*one, newest))
        }
        many => {
            let mut lines = Vec::new();
            for i in many {
                let s = &found.sessions[*i];
                for l in s.unreverted() {
                    lines.push(format!("  {}", s.addr(l.id)));
                }
            }
            Err(NoTarget {
                text: format!(
                    "more than one session of this folder has unreverted landings; name one:\n{}",
                    lines.join("\n")
                ),
                code: exit::USAGE,
            })
        }
    }
}

fn act(addr: Option<LandingAddr>, r: Resolution) -> u8 {
    let repo = match Repo::find() {
        Ok(r) => r,
        Err(code) => return code,
    };
    let store = match store(&repo.launch) {
        Ok(s) => s,
        Err(code) => return code,
    };
    let rt = match runtime() {
        Ok(rt) => rt,
        Err(code) => return code,
    };
    let code = rt.block_on(resolve(&repo, &store, addr, r));
    rt.shutdown_timeout(std::time::Duration::from_secs(5));
    code
}

fn runtime() -> Result<tokio::runtime::Runtime, u8> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| {
            eprintln!("fusor: cannot start the async runtime: {e}");
            exit::FAILED
        })
}

async fn resolve(
    repo: &Repo,
    store: &Arc<SessionStore>,
    addr: Option<LandingAddr>,
    r: Resolution,
) -> u8 {
    // What the user could have seen listed before this command changed anything.
    let before = known(&sessions(store, repo.user.root()));
    // Reconcile first (Ruling 38), while this command holds no session lock: it skips any
    // session whose lock is taken. Merge queues are only reported (`None`).
    let report = reconcile::run(store, &repo.launch.paths, &repo.user, None).await;
    for line in headless::reconcile_notes(&report) {
        eprintln!("fusor: {}", clean(&line));
    }
    let found = sessions(store, repo.user.root());
    for (name, e) in &found.errors {
        eprintln!("fusor: session {}: {}", clean(name), clean(e));
    }
    let target = match &addr {
        Some(a) => find(&found, a),
        None => default_revert(&found),
    };
    let (at, id) = match target {
        Ok(t) => t,
        Err(n) => {
            eprintln!("fusor: {}", clean(&n.text));
            return n.code;
        }
    };
    // A session that cannot be read may hold the landing a bare address means (review m1).
    if addr.as_ref().is_none_or(|a| a.session_tag.is_none()) && !found.errors.is_empty() {
        let names: Vec<String> = found
            .errors
            .iter()
            .map(|(n, _)| format!("  {}", clean(n)))
            .collect();
        eprintln!(
            "fusor: these sessions cannot be read, and one may hold the landing you mean; name \
             it as <tag>/L<n>:\n{}",
            names.join("\n")
        );
        return exit::USAGE;
    }
    let session = &found.sessions[at];
    let shown = session.addr(id);
    // A landing this command's own reconcile just recorded was never shown to the user, so
    // it is shown now and acted on only by a second run (final review M1).
    let new = fresh(&before, &found);
    if new.iter().any(|(s, l)| s.id == session.id && l.id == id) {
        for (s, l) in &new {
            eprint!("{}", landing_row(s, l));
        }
        let verb = match r {
            Resolution::Apply => "apply",
            Resolution::Revert => "revert",
        };
        eprintln!(
            "fusor: {shown} did not exist when this command started: it was just recorded, as \
             listed above, and nothing was done to it. Check what it holds, then run this \
             command again to {verb} it"
        );
        return exit::NEEDS_YOU;
    }
    let lock = match store.lock_session(&session.id) {
        Ok(Some(l)) => l,
        Ok(None) => {
            eprintln!(
                "fusor: {shown} belongs to session {}, which another Fusor process is using: \
                 if the session is still running, resolve it in the running session; \
                 otherwise run this again once that process ends",
                session.id
            );
            return exit::REFUSED;
        }
        Err(e) => {
            eprintln!("fusor: session {}: {e}", session.id);
            return exit::FAILED;
        }
    };
    // Reconcile skipped the target if its lock was taken then (review m2): read it again
    // under the lock, and act only on a session reconcile settled.
    let entries: Vec<_> = match store.read_journal(&session.id) {
        Ok(records) => records.into_iter().map(|r| r.entry).collect(),
        Err(e) => {
            eprintln!("fusor: session {}: {}", session.id, clean(&e.to_string()));
            return exit::FAILED;
        }
    };
    if reconcile::check_identity(&repo.user, &entries).is_err() {
        eprintln!(
            "fusor: {shown}: this folder or its Git history changed. Inspect it with fusor land diff {shown} and review it in a fresh session."
        );
        return exit::REFUSED;
    }
    match landing::journal_landings(&entries) {
        Ok(now) => {
            if let Some(why) = unreconciled(&session.id, &report.live, &now) {
                eprintln!("fusor: {shown}: {why}");
                return exit::REFUSED;
            }
        }
        Err(e) => {
            eprintln!("fusor: session {}: {}", session.id, clean(&e.to_string()));
            return exit::FAILED;
        }
    }
    let (_, scanner) = crate::launch::keys_and_scanner(&repo.launch);
    let (paths, user, session_id) = (repo.launch.paths.clone(), repo.user.clone(), session.id);
    let copy = tokio::task::spawn_blocking(move || {
        let user = user
            .for_copy(&paths, &session_id.to_string(), &scanner)
            .ok()?;
        let history = history::saved(&paths, &session_id, &entries).ok()?;
        Some((user, Arc::new(history)))
    })
    .await;
    let Ok(Some((user, harness))) = copy else {
        eprintln!(
            "fusor: {shown}: cannot reopen the saved copy. Inspect it with fusor land diff {shown}."
        );
        return exit::FAILED;
    };
    let landings = match Landings::open(store.clone(), &lock, harness, user, &session.id) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("fusor: {shown}: {}", clean(&e.to_string()));
            return exit::FAILED;
        }
    };
    if r == Resolution::Apply
        && let Some(info) = landings.list().into_iter().find(|l| l.id == id)
    {
        if matches!(
            info.state,
            LandingState::Held(HoldReason::Reconciled { .. })
        ) && let Some(note) =
            landing::inspection_note(&session.tag, &info, session.landings.private_history)
        {
            eprintln!("fusor: {note}");
            return exit::REFUSED;
        }
        for line in approval_lines(&shown, &info) {
            println!("{line}");
        }
    }
    let out = landings.resolve(id, r, Resolver::User).await;
    drop(landings);
    drop(lock);
    match out {
        Ok(o) => outcome(&session.tag, &o),
        Err(e) => {
            eprintln!("fusor: {shown}: {}", clean(&e.to_string()));
            match e {
                landing::LandingError::NoLanding(_) => exit::USAGE,
                landing::LandingError::Refused(_) => exit::REFUSED,
                landing::LandingError::Failed(_) => exit::FAILED,
            }
        }
    }
}

/// Why the locked `target` must not be acted on yet: reconcile found it in use (`live`), or
/// its journal, read again under the lock, still has something to settle.
fn unreconciled(target: &SessionId, live: &[String], now: &JournalLandings) -> Option<String> {
    if live.iter().any(|l| *l == target.to_string()) {
        return Some(
            "the session was busy while reconcile ran, so it is not settled yet; run this again"
                .to_owned(),
        );
    }
    now.needs_reconcile.then(|| {
        "reconcile could not settle the session; see the error printed above, which must be \
         fixed before its landings can be resolved"
            .to_owned()
    })
}

/// What applying a Held landing approves (Ruling 72): the hold's own flags, and, since the
/// user's approval skips the hold check, every other flag recorded for it. Empty for a
/// landing not held for its flags or a request.
fn approval_lines(shown: &str, info: &LandingInfo) -> Vec<String> {
    let LandingState::Held(reason) = &info.state else {
        return Vec::new();
    };
    let (mut what, held_by): (Vec<String>, Vec<Flag>) = match reason {
        HoldReason::Flagged(fl) => (Vec::new(), fl.clone()),
        // Its run did not land it, and the user is landing it anyway (final review M1).
        HoldReason::Reconciled { flags, not_landed } => (
            vec![match not_landed {
                Some(n) => format!(
                    "landing a merge its run did not land: {}",
                    landing::not_landed_text(*n)
                ),
                None => "landing a merge its run ended without landing".into(),
            }],
            flags.clone(),
        ),
        HoldReason::GateOverride => (
            vec!["the gate failure that was overridden".into()],
            Vec::new(),
        ),
        HoldReason::Requested => (vec!["the --land hold request".into()], Vec::new()),
        _ => return Vec::new(),
    };
    let mut flags = held_by;
    for f in &info.flags {
        if !flags.contains(f) {
            flags.push(f.clone());
        }
    }
    what.extend(flags.iter().map(flag_text));
    let mut out = vec![format!(
        "applying {shown}, which is held ({}), approves:",
        reason_text(reason)
    )];
    out.extend(what.iter().map(|w| format!("  {}", clean(w))));
    out
}

/// What a resolve did, printed, and its exit code.
fn outcome(tag: &str, o: &LandingOutcome) -> u8 {
    let addr = |id: &LandingId| format!("{tag}/{id}");
    let paths = |label: &str, ps: &[PathBuf]| -> Vec<String> {
        ps.iter()
            .map(|p| format!("  {label} {}", clean(&p.to_string_lossy())))
            .collect()
    };
    let kept = |k: &Option<landing::KeptStage>| -> Vec<String> {
        k.iter()
            .map(|k| {
                format!(
                    "  stage kept {} ({})",
                    clean(&k.path.to_string_lossy()),
                    clean(&k.reason)
                )
            })
            .collect()
    };
    let (head, body, code) = match o {
        LandingOutcome::Landed {
            landing,
            paths: written,
            fallback,
            stage_kept,
            not_landed,
        } => {
            let mut b = paths("wrote", written);
            b.extend(paths("wrote without an atomic rename", fallback));
            b.extend(paths("gitlink not landed", not_landed));
            b.extend(kept(stage_kept));
            (format!("landed {}", addr(landing)), b, exit::OK)
        }
        LandingOutcome::Held {
            landing,
            reason,
            stage_kept,
        } => {
            let mut b: Vec<String> = landing::reason_lines(reason, &[])
                .iter()
                .map(|l| format!("  {}", clean(l)))
                .collect();
            b.extend(kept(stage_kept));
            (
                format!(
                    "{} is held ({}); `fusor land list` shows it",
                    addr(landing),
                    reason_text(reason)
                ),
                b,
                exit::NEEDS_YOU,
            )
        }
        LandingOutcome::Reverted(r) => match r {
            RevertOutcome::Reverted {
                landing,
                superseding,
                restored,
                stage_kept,
            } => {
                let mut b = paths("restored", restored);
                b.extend(kept(stage_kept));
                (
                    format!(
                        "reverted {}: superseded on the integration branch by {superseding}",
                        addr(landing)
                    ),
                    b,
                    exit::OK,
                )
            }
            RevertOutcome::TreeMoved {
                landing,
                superseding,
                paths: moved,
                stage_kept,
            } => {
                let mut b = paths("changed since", moved);
                b.extend(kept(stage_kept));
                (
                    format!(
                        "reverted {} on the integration branch ({superseding}), but these files \
                         changed since it landed, or the branch did, so nothing was restored in \
                         your tree",
                        addr(landing)
                    ),
                    b,
                    exit::NEEDS_YOU,
                )
            }
            RevertOutcome::RestoreFailed {
                landing,
                superseding,
                error,
                restored,
                unrestored,
                stage_kept,
            } => {
                let mut b = vec![format!("  error {}", clean(error))];
                b.extend(paths("restored", restored));
                b.extend(paths("still as landed", unrestored));
                b.extend(kept(stage_kept));
                (
                    format!(
                        "reverted {} on the integration branch ({superseding}), but restoring \
                         your tree failed",
                        addr(landing)
                    ),
                    b,
                    exit::NEEDS_YOU,
                )
            }
            RevertOutcome::RevertFirst {
                landing,
                later,
                paths: overlap,
            } => {
                let later: Vec<String> = later.iter().map(addr).collect();
                (
                    format!(
                        "nothing was written: revert {} first, which change the same lines as {}",
                        later.join(", "),
                        addr(landing)
                    ),
                    paths("overlapping", overlap),
                    exit::REFUSED,
                )
            }
        },
    };
    let stream = |s: &str| {
        if code == exit::OK {
            println!("{s}")
        } else {
            eprintln!("fusor: {s}")
        }
    };
    stream(&head);
    for l in body {
        if code == exit::OK {
            println!("{l}")
        } else {
            eprintln!("{l}")
        }
    }
    code
}

// ---- listing ----

fn kind_name(k: &LandingKind) -> &'static str {
    match k {
        LandingKind::Merge { .. } => "merge",
        LandingKind::Final { .. } => "final",
        LandingKind::Revert { .. } => "revert",
    }
}

fn kind_text(k: &LandingKind) -> String {
    match k {
        LandingKind::Merge { task, .. } => format!("merge of {task}"),
        LandingKind::Final { tasks, .. } if tasks.is_empty() => "final".into(),
        LandingKind::Final { tasks, .. } => format!(
            "final of {}",
            tasks
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        LandingKind::Revert { of, .. } => format!("revert of {of}"),
    }
}

fn tasks_of(k: &LandingKind) -> Vec<String> {
    match k {
        LandingKind::Merge { task, .. } => vec![task.to_string()],
        LandingKind::Final { tasks, .. } => tasks.iter().map(ToString::to_string).collect(),
        LandingKind::Revert { .. } => Vec::new(),
    }
}

fn state_name(s: &LandingState) -> &'static str {
    match s {
        LandingState::Queued => "queued",
        LandingState::Held(_) => "held",
        LandingState::Landed => "landed",
        LandingState::Reverted => "reverted",
        LandingState::Interrupted => "interrupted",
    }
}

/// A hold reason in a few words.
fn reason_text(r: &HoldReason) -> String {
    match r {
        HoldReason::Flagged(_) => "flagged".into(),
        HoldReason::GateOverride => "a gate failure was overridden".into(),
        HoldReason::TreeMoved { .. } => "tree moved".into(),
        HoldReason::WriteFailed { .. } => "a write failed".into(),
        HoldReason::SnapshotFailed { .. } => "its snapshot failed".into(),
        HoldReason::BranchChanged { .. } => "the branch changed".into(),
        HoldReason::Requested => "--land hold".into(),
        HoldReason::Reconciled { .. } => "finished by reconcile".into(),
    }
}

/// The paths a hold names as moved or not written (Ruling 72).
fn hold_paths(r: &HoldReason) -> Vec<PathBuf> {
    match r {
        HoldReason::TreeMoved { paths, .. } | HoldReason::WriteFailed { paths, .. } => {
            paths.clone()
        }
        _ => Vec::new(),
    }
}

/// A flag in plain words: its kind, its path or paths and anything else it carries.
fn flag_text(f: &Flag) -> String {
    if let Flag::Submodule { path } = f {
        // Carry 6: what approving one does is not obvious.
        return format!(
            "submodule (gitlink) {}: a landing cannot write it, so it is left out; where it \
             replaces a directory, that directory's files are deleted",
            path.to_string_lossy()
        );
    }
    let v = serde_json::to_value(f).unwrap_or_default();
    let mut out = v["kind"].as_str().unwrap_or("flag").replace('_', " ");
    if let Value::Object(m) = &v {
        for (k, x) in m {
            match (k.as_str(), x) {
                ("kind", _) => {}
                ("path", Value::String(p)) => out.push_str(&format!(" {p}")),
                ("paths", Value::Array(ps)) => {
                    let ps: Vec<&str> = ps.iter().filter_map(Value::as_str).collect();
                    out.push_str(&format!(" {}", ps.join(", ")));
                }
                (k, Value::String(s)) => out.push_str(&format!(" ({k}: {s})")),
                (k, x) => out.push_str(&format!(" ({k}: {x})")),
            }
        }
    }
    out
}

fn path_strings(ps: &[PathBuf]) -> Vec<String> {
    ps.iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// A pending merge's state, in a few words.
fn pending_text(p: &PendingMerge) -> String {
    match p.not_landed {
        Some(n) => format!(
            "pending: not landed by its run, because {}",
            landing::not_landed_text(n)
        ),
        None => "pending: merged, and no landing records it yet".into(),
    }
}

fn task_list(tasks: &[TaskId]) -> String {
    tasks
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

fn list_json(found: &Found) -> Value {
    let mut landings = Vec::new();
    let mut pending = Vec::new();
    let mut refused = Vec::new();
    for s in &found.sessions {
        for p in &s.landings.pending {
            pending.push(json!({
                "session": s.id.to_string(),
                "tag": s.tag,
                "kind": "merge",
                "task": p.task.to_string(),
                "state": "pending",
                "not_landed": p.not_landed.map(landing::not_landed_name),
                "flags": serde_json::to_value(&p.flags).unwrap_or_default(),
            }));
        }
        for f in &s.landings.refused {
            refused.push(refused_json(s, f));
        }

        for l in &s.landings.landings {
            let reason = match &l.state {
                LandingState::Held(r) => Some(r),
                _ => None,
            };
            landings.push(json!({
                "address": s.addr(l.id),
                "session": s.id.to_string(),
                "landing": l.id.to_string(),
                "kind": kind_name(&l.kind),
                "tasks": tasks_of(&l.kind),
                "state": state_name(&l.state),
                "reason": reason.map(landing::reason_name),
                "hold": reason.map(|r| serde_json::to_value(r).unwrap_or_default()),
                "flags": serde_json::to_value(&l.flags).unwrap_or_default(),
                "paths": path_strings(&reason.map(hold_paths).unwrap_or_default()),
                "landed_paths": path_strings(&l.landed),
                "needs_reconcile": landing::reconcile_settles(l),
            }));
        }
    }
    let sessions: Vec<Value> = found
        .sessions
        .iter()
        .map(|s| {
            json!({
                "session": s.id.to_string(),
                "tag": s.tag,
                "needs_reconcile": s.landings.needs_reconcile,
            })
        })
        .collect();
    let errors: Vec<Value> = found
        .errors
        .iter()
        .map(|(s, e)| json!({"session": s, "error": e}))
        .collect();
    json!({
        "landings": landings,
        "pending": pending,
        "refused": refused,
        "sessions": sessions,
        "errors": errors,
    })
}

fn refused_json(s: &Session, f: &RefusedFinal) -> Value {
    json!({
        "session": s.id.to_string(),
        "tag": s.tag,
        "kind": "final",
        "tip": f.tip.to_string(),
        "tasks": f.tasks.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "state": "refused",
        "reason": f.reason,
    })
}

/// One landing as the listing shows it: its address, kind and state, then its lines.
fn landing_row(s: &Session, l: &LandingInfo) -> String {
    let state = match &l.state {
        LandingState::Held(r) => format!("held ({})", reason_text(r)),
        LandingState::Interrupted => "interrupted (needs reconcile)".into(),
        LandingState::Queued if landing::reconcile_settles(l) => {
            "queued (needs reconcile if its session has ended)".into()
        }
        // Reconcile never runs a landing, so only the user lands a Final left Queued in an
        // ended session (final review m5).
        LandingState::Queued => format!(
            "queued (if its session has ended, `fusor land apply {}` lands it)",
            s.addr(l.id)
        ),
        other => state_name(other).into(),
    };
    let mut out = format!("{}  {}  {state}\n", s.addr(l.id), kind_text(&l.kind));
    let mut lines = Vec::new();
    if let LandingState::Held(r) = &l.state {
        // The reason's own lines name what held it: its flags, its moved and landed
        // paths, the error and, for a repaired merge, why its run did not land it.
        lines.extend(landing::reason_lines(r, &[]));
        lines.extend(landing::inspection_note(
            &s.tag,
            l,
            s.landings.private_history,
        ));
        if !matches!(r, HoldReason::Flagged(_) | HoldReason::Reconciled { .. }) {
            lines.extend(l.flags.iter().map(|f| format!("flag {}", flag_text(f))));
        }
    } else if l.state != LandingState::Reverted {
        lines.extend(
            l.landed
                .iter()
                .map(|p| format!("landed {}", p.to_string_lossy())),
        );
    }
    for line in lines {
        out.push_str(&format!("    {}\n", clean(&line)));
    }
    out
}

fn list_text(found: &Found) -> String {
    let mut out = String::new();
    let mut any = false;
    for s in &found.sessions {
        for l in &s.landings.landings {
            any = true;
            out.push_str(&landing_row(s, l));
        }
        // Merges with no landing yet have no address (final review M1).
        for p in &s.landings.pending {
            any = true;
            out.push_str(&format!(
                "{}  merge of {}  {}\n",
                s.tag,
                p.task,
                pending_text(p)
            ));
            for f in &p.flags {
                out.push_str(&format!("    flag {}\n", clean(&flag_text(f))));
            }
            out.push_str(
                "    once its session has ended, `fusor land reconcile` records it as a held \
                 landing, with an address to apply or revert\n",
            );
        }
        // A Final refused before it was queued has no landing record (final review m1).
        for f in &s.landings.refused {
            any = true;
            out.push_str(&format!(
                "{}  final of {}  refused, so nothing was landed\n    reason {}\n",
                s.tag,
                task_list(&f.tasks),
                clean(&f.reason)
            ));
        }
        if s.landings.needs_reconcile {
            any = true;
            out.push_str(&format!(
                "session {}: needs reconcile, or is still running: a running session settles \
                 this itself; otherwise `fusor land reconcile` settles it, as `fusor land \
                 apply` and `fusor land revert` do first\n",
                s.tag
            ));
        }
    }
    if !any {
        out.push_str("no landings in this folder\n");
    }
    out
}

/// `s` with every control character, Unicode line or paragraph separator and bidirectional
/// or invisible format character escaped as `\u{..}`, and backslashes doubled, so text a task
/// chose can neither move the cursor nor pass for other text in a terminal.
pub(crate) fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let hidden = c.is_control()
            || matches!(
                c,
                '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{2069}'
                    | '\u{feff}'
            );
        if c == '\\' {
            out.push_str("\\\\");
        } else if hidden {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_escapes_what_a_terminal_would_act_on() {
        assert_eq!(clean("a.txt"), "a.txt");
        assert_eq!(clean("a\u{1b}[2Jb"), "a\\u{1b}[2Jb");
        assert_eq!(clean("x\ny\r"), "x\\u{a}y\\u{d}");
        assert_eq!(clean("evil\u{202e}txt.exe"), "evil\\u{202e}txt.exe");
        assert_eq!(clean("a\\u{1b}"), "a\\\\u{1b}");
    }

    fn one_session(needs_reconcile: bool, state: LandingState) -> (SessionId, JournalLandings) {
        let id: SessionId = "01a1c359-100f-733b-a26c-b7b62539dd4b".parse().unwrap();
        let landings = JournalLandings {
            landings: vec![LandingInfo {
                id: LandingId(1),
                kind: LandingKind::Final {
                    tip: fusor_protocol::task::GitSha::parse(&"a".repeat(40)).unwrap(),
                    tasks: vec![],
                },
                state,
                flags: vec![],
                landed: vec![],
            }],
            needs_reconcile,
            ..JournalLandings::default()
        };
        (id, landings)
    }

    #[test]
    fn a_target_nobody_reconciled_is_refused_as_busy() {
        // Review m2: reconcile found the target live, or the journal re-read under the lock
        // still has something to settle.
        let (id, settled) = one_session(false, LandingState::Held(HoldReason::Requested));
        let (_, open) = one_session(true, LandingState::Interrupted);
        assert!(unreconciled(&id, &[], &settled).is_none());
        let busy = unreconciled(&id, &[id.to_string()], &settled).unwrap();
        assert!(busy.contains("run this again"), "{busy}");
        assert!(!busy.contains("could not settle"), "{busy}");
        // Reconcile ran on it and left it unsettled: that names the error, not a busy lock.
        let stuck = unreconciled(&id, &["other".into()], &open).unwrap();
        assert!(stuck.contains("reconcile could not settle"), "{stuck}");
        assert!(stuck.contains("error printed above"), "{stuck}");
        assert!(!stuck.contains("busy"), "{stuck}");
        assert!(unreconciled(&id, &["other".into()], &settled).is_none());
    }

    #[test]
    fn needs_reconcile_allows_for_a_running_session() {
        // Review m5: `list` cannot tell a running session, which apply and revert refuse.
        let (id, landings) = one_session(true, LandingState::Interrupted);
        let found = Found {
            sessions: vec![Session {
                id,
                tag: id.tag(),
                landings,
            }],
            errors: vec![],
        };
        let text = list_text(&found);
        assert!(text.contains("still running"), "{text}");
    }

    #[test]
    fn a_queued_merge_is_listed_as_needing_reconcile_once_its_session_ends() {
        // PR #59: reconcile's repair holds a Merge left Queued in an ended session; in a
        // running one it may be waiting its turn, which `list` cannot tell apart.
        let (id, mut landings) = one_session(true, LandingState::Queued);
        landings.landings[0].kind = LandingKind::Merge {
            task: fusor_protocol::task::TaskId(1),
            commit: fusor_protocol::task::GitSha::parse(&"b".repeat(40)).unwrap(),
        };
        let found = Found {
            sessions: vec![Session {
                id,
                tag: id.tag(),
                landings,
            }],
            errors: vec![],
        };
        let text = list_text(&found);
        assert!(
            text.contains("merge of t1  queued (needs reconcile if its session has ended)"),
            "{text}"
        );
        let v = list_json(&found);
        assert_eq!(v["landings"][0]["needs_reconcile"], true, "{v:#}");
    }

    #[test]
    fn a_refused_final_is_listed_with_its_reason() {
        // Final review m1: a Final refused before it was queued has no landing record.
        let id: SessionId = "01a1c359-100f-733b-a26c-b7b62539dd4b".parse().unwrap();
        let tip = fusor_protocol::task::GitSha::parse(&"c".repeat(40)).unwrap();
        let found = Found {
            sessions: vec![Session {
                id,
                tag: id.tag(),
                landings: JournalLandings {
                    refused: vec![landing::RefusedFinal {
                        tip: tip.clone(),
                        tasks: vec![fusor_protocol::task::TaskId(1)],
                        reason: "an unexplained commit\u{1b}[2J".into(),
                    }],
                    ..JournalLandings::default()
                },
            }],
            errors: vec![],
        };
        let text = list_text(&found);
        assert!(
            text.contains("b62539dd4b  final of t1  refused, so nothing was landed"),
            "{text}"
        );
        assert!(
            text.contains("reason an unexplained commit\\u{1b}[2J"),
            "{text}"
        );
        assert!(!text.contains("no landings"), "{text}");
        let v = list_json(&found);
        assert_eq!(v["refused"][0]["tasks"][0], "t1", "{v:#}");
        assert_eq!(v["refused"][0]["tip"], tip.to_string(), "{v:#}");
        assert_eq!(
            v["refused"][0]["reason"], "an unexplained commit\u{1b}[2J",
            "{v:#}"
        );
    }

    #[test]
    fn a_queued_final_says_how_to_land_it() {
        // Final review m5: reconcile never runs a landing, so a Final left Queued in an ended
        // session waits for the user.
        let (id, landings) = one_session(false, LandingState::Queued);
        let found = Found {
            sessions: vec![Session {
                id,
                tag: id.tag(),
                landings,
            }],
            errors: vec![],
        };
        let text = list_text(&found);
        assert!(
            text.contains(
                "b7b62539dd4b/L1  final  queued (if its session has ended, `fusor land apply \
                 b7b62539dd4b/L1` lands it)"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_gitlink_flag_says_what_approving_it_deletes() {
        let t = flag_text(&Flag::Submodule {
            path: "vendor/lib".into(),
        });
        assert!(t.contains("vendor/lib"), "{t}");
        assert!(t.contains("that directory's files are deleted"), "{t}");
    }

    #[test]
    fn a_secret_content_flag_names_its_kind_and_path() {
        let t = flag_text(&Flag::SecretContent {
            path: "src/config.rs".into(),
            kind: "aws_access_key_id".into(),
        });
        assert_eq!(
            t,
            "secret content src/config.rs (secret_kind: aws_access_key_id)"
        );
    }

    #[test]
    fn a_listed_hold_escapes_its_paths() {
        let mut found = Found::default();
        let id: SessionId = "01a1c359-100f-733b-a26c-b7b62539dd4b".parse().unwrap();
        found.sessions.push(Session {
            id,
            tag: id.tag(),
            landings: JournalLandings {
                landings: vec![LandingInfo {
                    id: LandingId(1),
                    kind: LandingKind::Final {
                        tip: fusor_protocol::task::GitSha::parse(&"a".repeat(40)).unwrap(),
                        tasks: vec![fusor_protocol::task::TaskId(1)],
                    },
                    state: LandingState::Held(HoldReason::TreeMoved {
                        paths: vec!["a\u{1b}]0;pwned\u{7}.txt".into()],
                        landed_paths: vec!["b.txt".into()],
                    }),
                    flags: vec![Flag::OutsideBrief {
                        path: "c\n.txt".into(),
                    }],
                    landed: vec!["b.txt".into()],
                }],
                needs_reconcile: false,
                ..JournalLandings::default()
            },
        });
        let text = list_text(&found);
        assert!(
            !text.contains('\u{1b}') && !text.contains('\u{7}'),
            "{text:?}"
        );
        assert!(text.contains("moved a\\u{1b}]0;pwned\\u{7}.txt"), "{text}");
        assert!(text.contains("landed b.txt"), "{text}");
        assert!(text.contains("outside brief c\\u{a}.txt"), "{text}");
        assert!(
            text.contains("b62539dd4b/L1  final of t1  held (tree moved)"),
            "{text}"
        );
        // JSON carries the raw text as a string.
        let v = list_json(&found);
        assert_eq!(v["landings"][0]["paths"][0], "a\u{1b}]0;pwned\u{7}.txt");
        assert_eq!(v["landings"][0]["reason"], "tree_moved");
    }
}
