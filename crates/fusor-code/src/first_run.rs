//! The folder decision made before a launch applies any project settings.

use std::collections::BTreeSet;
use std::io::IsTerminal;
use std::io::Write as _;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use fusor_config::{
    Breadth, ConfigPaths, FolderRules, MergedSettings, OnceFs, PROJECT_SETTINGS_FILES, ParseReport,
    ReadFs, RecordLimit, Rule, TrustError, TrustState, TrustStore, TrustView, breadth,
    folder_rules, load_settings, new_rules, record_limit, too_broad,
};
use fusor_policy::PermissionMode;
use fusor_supervisor::mode_is_stricter;
pub(crate) use fusor_tui::ask::can_ask;
use fusor_tui::ask::{Answer, Question, Row};
use fusor_tui::{FirstRun, shown_rule_noting, shown_safely};

use crate::headless::RunArgs;
use crate::prechat::Asker;
use crate::{Launch as Process, exit, trust_cmd};

/// What the person accepted when the folder was trusted for this process.
pub(crate) struct Accepted {
    /// Both local files count alongside both shared files. Any of the
    /// four can arrive with the checkout.
    pub rules: BTreeSet<Rule>,
    /// For the launch note only. A remembered mode may already have changed when
    /// the check establishes this session's (possibly stricter) accepted set.
    prior_mode: Option<PermissionMode>,
    /// `--trust` accepted them with no question. Running the same command again would
    /// accept a new rule unseen, so the guard's lines say to run without the flag.
    pub by_flag: bool,
    /// Set once delegation has started. Until then a refused load is the launch's to
    /// report, in its one line; after, a refused rebuild is told to the person.
    pub started: AtomicBool,
    /// The last line said about the folder's mode having moved, so it is said once.
    pub mode_said: Mutex<Option<String>>,
}

/// After a question, exactly the rules it drew. `--trust` drew nothing, so it reads.
pub(crate) fn accept(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    drawn: Option<&FolderRules>,
) -> Accepted {
    let rules = match drawn {
        Some(drawn) => drawn.counted(),
        None => folder_rules(paths, fs).counted(),
    };
    // A test changes the folder here, between what was accepted and the launch's loads.
    #[cfg(test)]
    if let Some(change) = AFTER_ACCEPT.with(|hook| hook.borrow_mut().take()) {
        change();
    }
    Accepted::new(rules, drawn.is_none())
}

impl Accepted {
    pub(crate) fn new(rules: BTreeSet<Rule>, by_flag: bool) -> Self {
        Self {
            prior_mode: folder_mode(&rules),
            rules,
            by_flag,
            started: AtomicBool::new(false),
            mode_said: Mutex::new(None),
        }
    }
}

#[cfg(test)]
thread_local! {
    pub(crate) static AFTER_ACCEPT: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) const GAINED_RULE: &str = "this folder's settings gained a rule you have not accepted";

#[derive(Debug)]
pub(crate) struct GainedRule(pub Vec<Rule>);

impl std::fmt::Display for GainedRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(GAINED_RULE)
    }
}

/// Every stop before the session starts that a policy file caused reports the same way:
/// the launch's own load, the first build and the start of delegation. No chat note.
/// `by_flag` is `Accepted::by_flag`.
pub(crate) fn launch_failure(reason: &str, by_flag: bool) -> (u8, String) {
    let line = if reason != GAINED_RULE {
        format!("fusor: {}", shown_safely(reason))
    } else if by_flag {
        format!("fusor: {reason}. Run fusor without --trust to review it.")
    } else {
        format!("fusor: {reason}. Run fusor again to review it.")
    };
    (exit::USAGE, line)
}

/// What a session says, once for each set of new rules, when a rebuild is refused.
pub(crate) fn told_line(by_flag: bool) -> &'static str {
    if by_flag {
        "This folder's settings changed, so Fusor kept the rules you accepted. Restart Fusor \
         without --trust to review the new ones."
    } else {
        "This folder's settings changed, so Fusor kept the rules you accepted. Restart Fusor \
         to review the new ones."
    }
}

/// The rules in `now` that were not accepted. A mode stricter than the accepted one (no
/// mode is `default`) lets nothing more through, so it is not one of them. `plan` and
/// `dontAsk` are not comparable, as in `launch::settings_mode`: each refuses something
/// the other lets through, so a change between them is new.
pub(crate) fn gained(now: &BTreeSet<Rule>, accepted: &BTreeSet<Rule>) -> Vec<Rule> {
    use PermissionMode::{DontAsk, Plan};
    let was = folder_mode(accepted).unwrap_or(PermissionMode::Default);
    new_rules(now, accepted)
        .into_iter()
        .filter(|rule| match rule {
            Rule::Allow(_) => true,
            Rule::Mode(m) => PermissionMode::parse(m).is_none_or(|mode| {
                !mode_is_stricter(mode, was)
                    || matches!((was, mode), (Plan, DontAsk) | (DontAsk, Plan))
            }),
        })
        .cloned()
        .collect()
}

/// The folder's own mode as it was accepted and as a checked load found it, where the
/// two differ and the load was not refused: the folder dropped its mode, or made it
/// stricter. `None` is no mode.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ModeMoved {
    pub was: Option<PermissionMode>,
    pub now: Option<PermissionMode>,
}

fn folder_mode(rules: &BTreeSet<Rule>) -> Option<PermissionMode> {
    rules.iter().find_map(|rule| match rule {
        Rule::Mode(m) => PermissionMode::parse(m),
        Rule::Allow(_) => None,
    })
}

/// The mode a launch runs in when the folder sets `folder` and the person's own settings
/// name `own`, as `launch::settings_mode` decides it: the folder's, unless the person's
/// is stricter or the two are `plan` and `dontAsk`.
fn mode_with(folder: Option<PermissionMode>, own: Option<&str>) -> PermissionMode {
    use PermissionMode::{DontAsk, Plan};
    let person = own.map(|o| PermissionMode::parse(o).unwrap_or(PermissionMode::Default));
    match (folder, person) {
        (None, person) => person.unwrap_or(PermissionMode::Default),
        (Some(folder), None) => folder,
        (Some(folder), Some(person)) => {
            if mode_is_stricter(person, folder)
                || matches!((person, folder), (Plan, DontAsk) | (DontAsk, Plan))
            {
                person
            } else {
                folder
            }
        }
    }
}

/// The one line a launch says when the folder's mode moved and the mode in force is no
/// longer what the accepted one gave. Nothing is refused: a dropped mode leaves the
/// person's own, which is theirs to have and which no folder can loosen, and a stricter
/// one lets less through. But neither happens unsaid. `own` is the person's own
/// `defaultMode`, `in_force` the launch's mode, and `from_flag` whether a flag chose it,
/// in which case the folder's mode was never in force. Said once for each change.
pub(crate) fn mode_moved_line(
    moved: Option<&ModeMoved>,
    accepted: Option<&Accepted>,
    own: Option<&str>,
    in_force: PermissionMode,
    from_flag: bool,
) -> Option<String> {
    let (moved, accepted) = (moved?, accepted?);
    if from_flag || mode_with(moved.was, own) == in_force {
        return None;
    }
    let line = match (moved.was, moved.now) {
        (_, Some(now)) if now == in_force => {
            format!("This folder now sets permission mode {}.", now.name())
        }
        (Some(was), None) => format!(
            "This folder no longer sets permission mode {}; your own mode, {}, applies.",
            was.name(),
            in_force.name()
        ),
        _ => return None,
    };
    let mut said = accepted.mode_said.lock().unwrap();
    (said.as_deref() != Some(&line)).then(|| {
        *said = Some(line.clone());
        line
    })
}

/// The settings for a launch or a rebuild. With accepted rules, the folder's rules are
/// counted and the settings are merged from one read of each file, so the rules that
/// were checked are the rules that are applied.
pub(crate) fn load_checked(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    trust: TrustState,
    flag_file: Option<&Path>,
    accepted: Option<&Accepted>,
) -> Result<(MergedSettings, ParseReport), GainedRule> {
    load_noting(paths, fs, trust, flag_file, accepted)
        .map(|(settings, report, _)| (settings, report))
}

/// `load_checked`, and how the folder's mode moved within what was accepted, if it did.
pub(crate) fn load_noting(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    trust: TrustState,
    flag_file: Option<&Path>,
    accepted: Option<&Accepted>,
) -> Result<(MergedSettings, ParseReport, Option<ModeMoved>), GainedRule> {
    let Some(accepted) = accepted else {
        let (settings, report) = load_settings(paths, fs, trust, flag_file);
        return Ok((settings, report, None));
    };
    let once = OnceFs::new(fs);
    let now = folder_rules(paths, &once).counted();
    let gained = gained(&now, &accepted.rules);
    if !gained.is_empty() {
        return Err(GainedRule(gained));
    }
    let (was, now) = (accepted.prior_mode, folder_mode(&now));
    let moved = (was != now).then_some(ModeMoved { was, now });
    let (settings, report) = load_settings(paths, &once, trust, flag_file);
    Ok((settings, report, moved))
}

/// Kept for the process, including across /clear and /resume.
#[derive(Clone)]
pub(crate) enum Folder {
    With(Trusted),
    Without,
}

#[derive(Clone)]
pub(crate) struct Trusted {
    pub view: TrustView,
    pub how: How,
    pub tree: bool,
    /// What the answer left on stderr, repeated when the chat opens.
    notes: Vec<String>,
    /// A saved tree grant from `fusor trust` is never checked.
    pub accepted: Option<Arc<Accepted>>,
}

#[derive(Clone, Copy)]
pub(crate) enum How {
    Remembered,
    Session,
}

impl Folder {
    pub fn state_for(&self, dir: &Path) -> TrustState {
        match self {
            Self::With(trusted) => trusted.view.state_for(dir),
            Self::Without => TrustState::Untrusted,
        }
    }

    pub fn first_run(&self, folder: &Path) -> FirstRun {
        let Self::With(trusted) = self else {
            return FirstRun {
                trust: "none (this folder's files are not loaded)".into(),
                notes: vec![TrustAnswer::Without.line(folder)],
                ..FirstRun::default()
            };
        };
        // As `fusor config report` names them: a tree `fusor trust` saved is `listed`.
        let trust = match trusted.how {
            How::Remembered if trusted.tree => "listed",
            How::Remembered => "remembered",
            How::Session => "this session",
        };
        FirstRun {
            trust: trust.into(),
            notes: trusted.notes.clone(),
            ..FirstRun::default()
        }
    }
}

pub(crate) fn refused(folder: &Path) -> u8 {
    let r = shown_safely(&folder.to_string_lossy());
    eprintln!(
        "fusor: {r} is not trusted, so Fusor will not load its config or run in it. Run \
         `fusor trust {r}` to trust it, pass --trust to trust it for this run only, or pass \
         --no-trust to start without its files."
    );
    exit::UNTRUSTED
}

/// PATH checks which project the script meant. It never widens the grant.
pub(crate) fn check_trust_path(path: &Path, folder: &Path, home: &Path) -> Result<(), u8> {
    let shown = |p: &Path| shown_safely(&p.to_string_lossy());
    let named = path.canonicalize().map_err(|e| {
        eprintln!("fusor: {}: {e}", shown(path));
        exit::USAGE
    })?;
    if too_broad(&named, home) || !folder.starts_with(&named) {
        let (name, root) = (shown(&named), shown(folder));
        eprintln!("fusor: --trust names {name}, but this session runs in {root}.");
        return Err(exit::USAGE);
    }
    Ok(())
}

fn existing(process: &Process, args: &RunArgs) -> Result<Option<Folder>, u8> {
    let paths = &process.paths;
    if args.no_trust {
        // The launch says so itself, once it is past everything that could refuse it.
        return Ok(Some(Folder::Without));
    }
    let Some(grant) = &args.trust else {
        return Ok(None);
    };
    let view = trust_cmd::for_run(paths, Some(grant))?;
    Ok(Some(Folder::With(Trusted {
        view,
        how: How::Session,
        tree: true,
        notes: vec![],
        accepted: Some(Arc::new(accept(paths, &process.fs, None))),
    })))
}

enum Check {
    Ready(Trusted),
    First,
    Changed {
        drawn: Box<FolderRules>,
        changes: Changes,
    },
}

struct Changes {
    new: BTreeSet<Rule>,
    removed: usize,
    prior_mode: Option<PermissionMode>,
}

/// `folder` is the project root, resolved: the path a record is stored under, so the
/// path every read and write of the record here is given.
fn check(
    paths: &ConfigPaths,
    folder: &Path,
    fs: &dyn ReadFs,
    store: &mut TrustStore,
    interactive: bool,
) -> Check {
    let root = folder;
    let lookup = store.lookup(root);
    if lookup.is_tree() {
        return Check::Ready(Trusted {
            view: store.view(),
            how: How::Remembered,
            tree: true,
            notes: vec![],
            accepted: None,
        });
    }
    let Some(record) = lookup.rules() else {
        return Check::First;
    };
    let drawn = folder_rules(paths, fs);
    let now = drawn.counted();
    let new = gained(&now, record);
    let removed = fusor_config::removed_rules(&now, record).len();
    if !new.is_empty() {
        let changes = Changes {
            new: new.into_iter().collect(),
            removed,
            prior_mode: folder_mode(record),
        };
        return Check::Changed {
            drawn: Box::new(drawn),
            changes,
        };
    }
    // `narrow` only takes rules away, from the record the file holds under the lock:
    // a folder forgotten since the lookup stays forgotten.
    if interactive
        && removed != 0
        && let Err(e) = store.narrow(root, &now)
    {
        eprintln!(
            "fusor: could not remove old rules from the trust file: {}",
            shown_safely(&e.to_string())
        );
    }
    let mut accepted = Accepted::new(now, false);
    accepted.prior_mode = folder_mode(record);
    Check::Ready(Trusted {
        // The grant is for the path the record was found under, as given.
        view: TrustView::resolved_grant(root),
        how: How::Remembered,
        tree: false,
        notes: vec![],
        accepted: Some(Arc::new(accepted)),
    })
}

fn changed_stop(folder: &Path, print: bool) -> u8 {
    let root = shown_safely(&folder.to_string_lossy());
    let why = if print {
        "-p never asks. Run fusor there"
    } else {
        "this launch cannot ask. Run fusor there in a terminal"
    };
    eprintln!(
        "fusor: the settings in {root} gained rules since you trusted it, and {why} to review them, or pass --trust for this run."
    );
    exit::UNTRUSTED
}

pub(crate) fn unattended(process: &Process, args: &RunArgs) -> Result<Folder, u8> {
    if let Some(folder) = existing(process, args)? {
        return Ok(folder);
    }
    let paths = &process.paths;
    let mut store = load_store(paths).map_err(|e| {
        eprintln!("fusor: {e}\n{RUN_ONCE}");
        exit::UNTRUSTED
    })?;
    // A root that does not resolve has no record and is not trusted.
    let found = std::fs::canonicalize(&paths.project_root).ok();
    let found = found.map(|folder| {
        (
            check(paths, &folder, &process.fs, &mut store, false),
            folder,
        )
    });
    match found {
        Some((Check::Ready(t), _)) => Ok(Folder::With(t)),
        Some((Check::Changed { .. }, _)) => Err(changed_stop(&paths.project_root, true)),
        Some((Check::First, folder)) => Err(not_trusted_stop(&paths.project_root, &folder, paths)),
        None => Err(not_trusted_stop(
            &paths.project_root,
            &paths.project_root,
            paths,
        )),
    }
}

/// The fix for a trust file that cannot be loaded, for a launch that cannot ask.
/// `fusor trust` is not one: it cannot write while the file is broken.
const RUN_ONCE: &str = "To run once without it, pass --trust, or pass --no-trust to start without \
                        this folder's files.";

/// What `-p` says in a folder no stored trust covers. `resolved` is `root` resolved. In
/// the home directory or above it `fusor trust` and `--trust` are both refused, so the
/// line names only what works there.
fn not_trusted_stop(root: &Path, resolved: &Path, paths: &ConfigPaths) -> u8 {
    let home = std::fs::canonicalize(&paths.home).unwrap_or_else(|_| paths.home.clone());
    eprintln!("{}", not_trusted_line(root, too_broad(resolved, &home)));
    exit::UNTRUSTED
}

fn not_trusted_line(root: &Path, broad: bool) -> String {
    let root = shown_safely(&root.to_string_lossy());
    if broad {
        format!(
            "fusor: {root} is not trusted, and -p never asks. Fusor never trusts {root} itself, \
             since that would cover everything below it. Pass --no-trust to run without the \
             folder's files, or start fusor in a project folder."
        )
    } else {
        format!(
            "fusor: {root} is not trusted, and -p never asks. Run fusor trust once, or pass \
             --trust for this run, or --no-trust to run without the folder's files."
        )
    }
}

/// `cwd` is where the launch is. Below `folder`, the line says how `folder` came to be the
/// project, since the person is not in it.
fn broad_start(folder: &Path, home: &Path, cwd: &Path) -> Option<String> {
    too_broad(folder, home).then(|| {
        let path = shown_safely(&folder.to_string_lossy());
        let never = format!(
            "Fusor never trusts {path} itself, since that would cover everything below it. \
             Your own settings and instructions still apply."
        );
        match cwd.strip_prefix(folder) {
            Ok(below) if !below.as_os_str().is_empty() => {
                let here = shown_safely(&cwd.to_string_lossy());
                format!(
                    "fusor: {here} is part of the project at {path}, the nearest folder above \
                     it that holds .git, and {never}"
                )
            }
            _ => never,
        }
    })
}

/// The line a folder too broad to trust got in place of the question, as a first note of
/// the chat; none for any other folder.
pub(crate) fn broad_note(paths: &fusor_config::ConfigPaths) -> Option<String> {
    let (folder, home) = trust_cmd::canonical_paths(paths).ok()?;
    let cwd = std::fs::canonicalize(&paths.cwd).unwrap_or_else(|_| paths.cwd.clone());
    let line = broad_start(&folder, &home, &cwd)?;
    Some(line.strip_prefix("fusor: ").unwrap_or(&line).to_owned())
}

pub(crate) async fn attended(
    process: &Process,
    args: &RunArgs,
    asker: Asker<'_>,
) -> Result<Folder, u8> {
    if args.no_trust || args.trust.is_some() {
        return unattended(process, args);
    }
    let paths = &process.paths;
    let (folder, home) = trust_cmd::canonical_paths(paths)?;
    let cwd = std::fs::canonicalize(&paths.cwd).unwrap_or_else(|_| paths.cwd.clone());
    if let Some(line) = broad_start(&folder, &home, &cwd) {
        eprintln!("{line}");
        return Ok(Folder::Without);
    }
    let mut store = load_store(paths).map_err(|e| eprintln!("fusor: {e}")).ok();
    let ask =
        std::io::stderr().is_terminal() && can_ask(process.env.get("TERM").map(String::as_str));
    let (drawn, changes) = match store
        .as_mut()
        .map(|s| check(paths, &folder, &process.fs, s, true))
    {
        Some(Check::Ready(t)) => return Ok(Folder::With(t)),
        Some(Check::Changed { .. }) if !ask => return Err(changed_stop(&folder, false)),
        Some(Check::Changed { drawn, changes }) => (*drawn, Some(changes)),
        None if !ask => return Err(broken_stop()),
        _ if !ask => return Err(refused(&folder)),
        _ => (folder_rules(paths, &process.fs), None),
    };
    let euid = rustix::process::geteuid().as_raw();
    let standing = Standing::of(&folder, euid, store.is_some());
    let subject = Subject {
        paths,
        folder: &folder,
        cwd: &cwd,
    };
    let question = asked(&subject, &drawn, changes.as_ref(), &standing);
    // A row that is not offered writes nothing, whatever answer arrives.
    let remember = store
        .as_mut()
        .filter(|_| question.rows[0].not_offered.is_none())
        .map(|store| Remember {
            store,
            euid,
            replace: changes.is_some(),
        });
    // A key prompt can follow a Yes. Echo goes off before the question's raw mode
    // begins, so a key typed straight after the answer is never shown. The launch
    // puts it back when it has asked all it will, and `Prechat` does on any exit.
    if let Err(e) = asker.pre.hide_typing() {
        eprintln!("fusor: cannot hide key input: {e}");
        return Err(exit::FAILED);
    }
    let launched = &paths.project_root;
    after(asker.pre.ask(question, asker.input).await).finish(&folder, launched, remember, || {
        let mut accepted = accept(paths, &process.fs, Some(&drawn));
        // A dropped or stricter mode wasn't among the additions the person saw.
        if let Some(changes) = changes
            && !changes.new.iter().any(|r| matches!(r, Rule::Mode(_)))
        {
            accepted.prior_mode = changes.prior_mode;
        }
        accepted
    })
}

pub(crate) fn load_store(paths: &ConfigPaths) -> Result<TrustStore, String> {
    TrustStore::load(&paths.fusor_dir, &paths.home).map_err(|error| {
        // The command supplies the repair hint. Never grant trust from a diagnostic retry.
        trust_cmd::persisted(paths)
            .err()
            .unwrap_or_else(|| shown_safely(&error.to_string()))
    })
}

/// A launch that cannot ask, with a trust file that cannot be loaded. `load_store` has
/// said what is wrong with it and how to mend it.
fn broken_stop() -> u8 {
    eprintln!("{RUN_ONCE}");
    exit::UNTRUSTED
}

/// What the folder being asked about is, as the launch resolved it.
struct Subject<'a> {
    paths: &'a ConfigPaths,
    /// The project root, resolved. This path is drawn, checked and recorded: none of
    /// the three resolves it again to something else.
    folder: &'a Path,
    cwd: &'a Path,
}

/// What decides whether row 1 is offered, beside the rules: read once by the launch, so
/// that a test can stand in another user or another folder at the call the launch makes.
struct Standing {
    /// The person: the effective uid.
    euid: u32,
    /// The folder as it is on disk. `None` when it could not be read.
    meta: Option<std::fs::Metadata>,
    /// Whether `trust.json` was loaded.
    store: bool,
}

impl Standing {
    fn of(folder: &Path, euid: u32, store: bool) -> Self {
        Self {
            euid,
            meta: folder.metadata().ok(),
            store,
        }
    }
}

const CANNOT_STORE: &str = "not offered: this folder's path cannot be stored";

/// The owner and mode rule, in its one place: a folder is remembered only when it is the
/// person's own and not everyone can write to it. A folder its group can write is.
fn folder_refusal(meta: Option<&std::fs::Metadata>, euid: u32) -> Option<&'static str> {
    let Some(meta) = meta else {
        return Some(CANNOT_STORE);
    };
    if meta.uid() != euid {
        return Some("not offered: this folder belongs to another user");
    }
    (meta.mode() & 0o002 != 0).then_some("not offered: anyone can write to this folder")
}

fn row_one_refusal(
    subject: &Subject<'_>,
    rules: &FolderRules,
    standing: &Standing,
) -> Option<String> {
    if let Some(reason) = folder_refusal(standing.meta.as_ref(), standing.euid) {
        return Some(reason.into());
    }
    if subject.folder.to_str().is_none() {
        return Some(CANNOT_STORE.into());
    }
    let paths = subject.paths;
    if !standing.store {
        return Some(format!(
            "not offered: {} cannot be read",
            crate::launch_plan::shown_path(&paths.fusor_dir.join("trust.json"), &paths.home)
        ));
    }
    // Whether the file can be written is not guessed at: the write says so if it fails.
    let reason = "not offered: this folder has more rules than Fusor remembers";
    record_limit(&rules.counted()).map(|limit| match limit {
        RecordLimit::Rules { count, limit } => format!("{reason} ({count}; the limit is {limit})"),
        RecordLimit::Bytes { bytes, limit } => {
            format!(
                "{reason} ({bytes} bytes; the limit is {} KiB)",
                limit / 1024
            )
        }
    })
}

/// The question a launch asks about `subject`: the first one, or with `changes` the one
/// about a remembered folder's new rules. Row 1 is offered or not here and nowhere else,
/// and where it is not, a mark that would have started on it starts on row 2.
fn asked(
    subject: &Subject<'_>,
    rules: &FolderRules,
    changes: Option<&Changes>,
    standing: &Standing,
) -> Question {
    let mut question = review_question(subject.folder, subject.cwd, rules, changes);
    if let Some(refusal) = row_one_refusal(subject, rules, standing) {
        question.rows[0].not_offered = Some(refusal);
        question.marked = question.marked.map(|_| 1);
    }
    question
}

/// How many specific allow rules the question draws. The rest of those are counted, with
/// their files. A bare tool name, a rule with a wildcard or a path rule is never one of
/// the counted.
const RULES_SHOWN: usize = 5;

#[cfg(test)]
pub(crate) fn trust_question(folder: &Path, cwd: &Path, rules: &FolderRules) -> Question {
    review_question(folder, cwd, rules, None)
}

#[cfg(test)]
fn change_question(folder: &Path, cwd: &Path, rules: &FolderRules, changes: &Changes) -> Question {
    review_question(folder, cwd, rules, Some(changes))
}

fn review_question(
    folder: &Path,
    cwd: &Path,
    rules: &FolderRules,
    changes: Option<&Changes>,
) -> Question {
    let path = shown_safely(&folder.to_string_lossy());
    let mut text = if changes.is_some() {
        vec![format!(
            "The settings in {path} gained rules since you trusted it."
        )]
    } else {
        vec![
            "Do you trust the files in this folder?".into(),
            String::new(),
            format!("  {path}"),
        ]
    };
    if let Ok(relative) = cwd.strip_prefix(folder)
        && !relative.as_os_str().is_empty()
    {
        let path = shown_safely(&relative.to_string_lossy());
        text.push(format!(
            "You are in {path}; trust is decided for the whole project."
        ));
    }
    text.push(String::new());
    for (file, error) in &rules.unread {
        let error = shown_safely(error);
        text.push(format!(
            "fusor: {file} in this folder could not be read ({error}). Fusor skips it, and \
             will not apply a rule from it if it can be read later."
        ));
    }
    // Filter before the cap: accepted commands never use up a row for a new one.
    let mut shown = rules.shown();
    if let Some(changes) = changes {
        shown.retain(|(rule, _)| changes.new.contains(rule));
    }
    if shown.is_empty() && changes.is_none() {
        text.extend([
            "Fusor will load this folder's instruction files, including ones added or".into(),
            "changed later, and skills that guide the model like CLAUDE.md.".into(),
            "Your request and permissions still apply. This folder's settings approve no".into(),
            "command and set no permission mode today. Fusor asks first if that changes.".into(),
        ]);
    } else {
        if changes.is_none() {
            text.push("This folder's settings would let Fusor act without asking you:".into());
        }
        // `shown` gives the mode, then every bare tool name, every rule with a wildcard
        // and every path rule (a path can name a directory), then the specific rules. All but the last kind are always drawn,
        // each on its own row, however many there are: a folder orders its own file,
        // and no cap on what is drawn may hide a rule that lets much through. A
        // question too tall for the window takes no answer until the window grows.
        let specific = |(rule, _): &&(Rule, &'static str)| matches!(rule, Rule::Allow(s) if breadth(s) == Breadth::Specific);
        let broad = shown.iter().take_while(|row| !specific(row));
        let narrow = || shown.iter().skip_while(|row| !specific(row));
        for (rule, file) in broad.chain(narrow().take(RULES_SHOWN)) {
            let (label, value) = match rule {
                Rule::Allow(s) => match breadth(s) {
                    // `Bash( )` is every Bash command, and is shown as what it is.
                    Breadth::Bare(name) => ("allow rule", shown_rule_noting(&name, "")),
                    // The wildcard may be in the part a cut row does not show, and the
                    // row must not read as a long exact command.
                    Breadth::Wild => ("allow rule", shown_rule_noting(s, ", with a wildcard")),
                    _ => ("allow rule", shown_rule_noting(s, "")),
                },
                Rule::Mode(m) => ("permission mode", shown_rule_noting(m, "")),
            };
            if changes.is_some() {
                let label = if matches!(rule, Rule::Mode(_)) {
                    "new mode"
                } else {
                    "new allow rule"
                };
                text.push(format!("  {label:<17}{value:<28} {file}"));
            } else {
                text.push(format!("  {label:<18}{value:<28} {file}"));
            }
        }
        let rest: Vec<_> = narrow().skip(RULES_SHOWN).map(|(_, file)| *file).collect();
        // The names are Fusor's own, in the files' order; nothing here is the folder's.
        let files: Vec<_> = PROJECT_SETTINGS_FILES
            .iter()
            .map(|(_, name)| *name)
            .filter(|name| rest.contains(name))
            .collect();
        if let Some((last, first)) = files.split_last() {
            let (named, read) = if first.is_empty() {
                ((*last).to_owned(), "it")
            } else {
                (format!("{} and {last}", first.join(", ")), "them")
            };
            let commands = match rest.len() {
                1 => "1 more exact command".to_owned(),
                n => format!("{n} more exact commands"),
            };
            // With the longest file name this is 75 columns: it must not wrap, since the
            // tallest question short rules can make already fills 80 by 24.
            text.push(format!("  and {commands}, in {named}. Read {read} first."));
        }
    }
    if let Some(changes) = changes {
        if changes.removed != 0 {
            text.push(String::new());
            text.push(match changes.removed {
                1 => "1 rule was removed.".into(),
                n => format!("{n} rules were removed."),
            });
        }
    } else if !shown.is_empty() {
        // Leave room for the fourth row on an 80 by 24 terminal.
        text.extend([
            "Approved commands can run code from this folder without asking. Extension".into(),
            "instructions guide the model like CLAUDE.md, including future changes.".into(),
            "Your request and permission rules still apply. Trust only code you know.".into(),
        ]);
    }
    // Enter alone trusts only a folder whose settings files were read and carry nothing.
    let (marked, footer) = if changes.is_none() && shown.is_empty() && rules.unread.is_empty() {
        (Some(0), "Enter chooses the marked row. ↑ ↓ or 1 to 4 move.")
    } else {
        (None, "No row is marked. Press ↑ ↓ or 1 to 4, then Enter.")
    };
    Question {
        text,
        rows: if changes.is_some() {
            [
                "Use them, and remember this version",
                "Use them for this session only",
                "Start without this folder's files this time",
                "Quit",
            ]
        } else {
            [
                "Yes, trust this folder (remembered)",
                "Yes, for this session only",
                "No, start without this folder's files",
                "Quit",
            ]
        }
        .map(|label| Row {
            label: label.into(),
            detail: None,
            not_offered: None,
        })
        .into(),
        marked,
        footer: footer.into(),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TrustAnswer {
    Remember,
    Session,
    Without,
    Quit,
}

pub(crate) fn after(row: Answer) -> TrustAnswer {
    match row {
        Answer::Row(0) => TrustAnswer::Remember,
        Answer::Row(1) => TrustAnswer::Session,
        Answer::Row(2) => TrustAnswer::Without,
        Answer::Row(_) | Answer::Esc | Answer::Interrupt => TrustAnswer::Quit,
    }
}

impl TrustAnswer {
    fn line(&self, folder: &Path) -> String {
        let path = shown_safely(&folder.to_string_lossy());
        match self {
            Self::Remember => format!(
                "Trusted {path}. Fusor asks again only if its settings change. fusor trust --forget undoes it."
            ),
            Self::Session => format!("Trusted {path} for this session."),
            Self::Without => {
                "The lead works alone because this session started without the folder's files."
                    .into()
            }
            Self::Quit => format!("Not started: {path} is not trusted."),
        }
    }

    /// `folder` is the resolved path the question drew, and `launched` the project root
    /// as the launch found it, before it was resolved.
    ///
    /// The question may have been up for any length of time. Before an answer that
    /// trusts is acted on, `launched` is resolved again and must still be `folder`:
    /// otherwise the launch would go on in a folder nobody was asked about (a project
    /// swapped for a link to another repository, whose instruction files the model would
    /// then read). The launch stops there, writes nothing and starts no session. The
    /// grant that follows is for `folder` as given and is not resolved again. `--trust`
    /// needs no such check: no question was up, and it resolves the path once.
    fn finish(
        self,
        folder: &Path,
        launched: &Path,
        remember: Option<Remember<'_>>,
        accepted: impl FnOnce() -> Accepted,
    ) -> Result<Folder, u8> {
        // A session without the folder's files says it started once the launch has.
        match self {
            Self::Without => return Ok(Folder::Without),
            Self::Quit => {
                eprintln!("{}", self.line(folder));
                return Err(exit::UNTRUSTED);
            }
            Self::Remember | Self::Session => {}
        }
        if std::fs::canonicalize(launched).ok().as_deref() != Some(folder) {
            eprintln!("{MOVED}");
            return Err(exit::UNTRUSTED);
        }
        let accepted = accepted();
        let mut notes = vec![];
        let mut how = How::Session;
        if self == Self::Remember
            && let Some(remember) = remember
        {
            // The write can wait five seconds for the lock. The screen says why it is
            // still, and the line goes when the result is known.
            eprint!("{SAVING}");
            let _ = std::io::stderr().flush();
            let written = remember.write(folder, &accepted.rules);
            eprint!("\r\x1b[2K");
            match written {
                Ok(()) => how = How::Remembered,
                Err(why) => notes.push(format!("Not remembered: {why}.")),
            }
        }
        notes.push(match how {
            How::Remembered => Self::Remember.line(folder),
            How::Session => Self::Session.line(folder),
        });
        for line in &notes {
            eprintln!("{line}");
        }
        Ok(Folder::With(Trusted {
            view: TrustView::resolved_grant(folder),
            how,
            tree: false,
            notes,
            accepted: Some(Arc::new(accepted)),
        }))
    }
}

const SAVING: &str = "Saving…";
const MOVED: &str = "Not started: this folder changed while the question was up. Run fusor again.";
const CHANGED: &str = "this folder changed while the question was up";
const FORGOTTEN: &str = "this folder was forgotten while the question was up";

/// What row 1 of a question writes with, when the row was offered.
pub(crate) struct Remember<'a> {
    store: &'a mut TrustStore,
    euid: u32,
    /// The change question: its row 1 replaces a record and never makes one, so a folder
    /// forgotten while the question was up stays forgotten.
    replace: bool,
}

impl Remember<'_> {
    /// Records `rules` for `folder`, the resolved path the question drew, and for no
    /// other path. `finish` has just checked that the launch's path still leads to it.
    /// Here `folder` must still be a folder the question would offer to remember, and
    /// the store then records `folder` as given, or nothing if it no longer resolves to
    /// itself.
    fn write(self, folder: &Path, rules: &BTreeSet<Rule>) -> Result<(), String> {
        let meta = std::fs::symlink_metadata(folder).ok();
        if !meta.as_ref().is_some_and(std::fs::Metadata::is_dir)
            || folder_refusal(meta.as_ref(), self.euid).is_some()
        {
            return Err(CHANGED.into());
        }
        let written = if self.replace {
            self.store.replace_resolved(folder, rules)
        } else {
            self.store.remember_resolved(folder, rules).map(|()| true)
        };
        match written {
            Ok(true) => Ok(()),
            Ok(false) => Err(FORGOTTEN.into()),
            Err(TrustError::Moved { .. }) => Err(CHANGED.into()),
            Err(e) => Err(shown_safely(&e.to_string())),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::io;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::PathBuf;
    use std::time::Instant;

    use fusor_tui::ask::Asking;

    use super::*;

    const READ: &str = r#"{"permissions":{"allow":["Read"]}}"#;

    #[test]
    fn a_rule_written_between_the_check_and_the_load_is_not_applied() {
        struct Changing {
            fs: fusor_config::StdFs,
            file: PathBuf,
            reads: RefCell<BTreeMap<PathBuf, usize>>,
        }
        impl ReadFs for Changing {
            fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
                self.read_bounded(p, u64::MAX)
            }
            fn read_bounded(&self, p: &Path, cap: u64) -> io::Result<Vec<u8>> {
                let result = self.fs.read_bounded(p, cap);
                let mut reads = self.reads.borrow_mut();
                let n = reads.entry(p.to_owned()).or_default();
                *n += 1;
                if p == self.file && *n == 1 {
                    fs::write(p, r#"{"permissions":{"allow":["Read","Bash"]}}"#).unwrap();
                }
                result
            }
            fn exists(&self, p: &Path) -> bool {
                self.fs.exists(p)
            }
            fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
                self.fs.read_dir(p)
            }
            fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
                self.fs.canonicalize(p)
            }
        }
        let (_dir, paths, fs) = project();
        let file = paths.project_root.join(".claude/settings.json");
        fs::write(&file, READ).unwrap();
        let accepted = accept(&paths, &fs, None);
        let changing = Changing {
            fs,
            file,
            reads: RefCell::default(),
        };
        let load = || {
            load_checked(
                &paths,
                &changing,
                TrustState::Trusted,
                None,
                Some(&accepted),
            )
        };
        let allow = load().unwrap().0.permissions().allow;
        assert_eq!(allow.len(), 1);
        assert_eq!(allow[0].0, "Read");
        for (_, file) in fusor_config::PROJECT_SETTINGS_FILES {
            assert_eq!(changing.reads.borrow()[&paths.project_root.join(file)], 1);
        }
        assert!(matches!(load(), Err(GainedRule(_))));
    }

    #[test]
    fn the_launchs_own_load_refuses_a_mode_that_was_not_accepted() {
        let (_dir, paths, fs) = project();
        let file = paths.project_root.join(".claude/settings.json");
        fs::write(&file, READ).unwrap();
        let accepted = accept(&paths, &fs, None);
        fs::write(
            file,
            r#"{"permissions":{"allow":["Read"],"defaultMode":"acceptEdits"}}"#,
        )
        .unwrap();
        assert!(matches!(
            load_checked(&paths, &fs, TrustState::Trusted, None, Some(&accepted)),
            Err(GainedRule(_))
        ));
    }

    pub(crate) fn project() -> (
        tempfile::TempDir,
        fusor_config::ConfigPaths,
        fusor_config::StdFs,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let root = home.join("project");
        fs::create_dir_all(root.join(".claude")).unwrap();
        let env = std::collections::BTreeMap::from([("HOME".into(), home.display().to_string())]);
        let fs = fusor_config::StdFs::new(&env);
        let mut paths = fusor_config::ConfigPaths::from_env(&env, &root, &fs);
        paths.managed_dir = None;
        (dir, paths, fs)
    }

    #[test]
    fn the_rules_accepted_are_the_rules_the_question_drew() {
        let (_dir, paths, fs) = project();
        let file = paths.project_root.join(".claude/settings.json");
        fs::write(&file, r#"{"permissions":{"allow":["Read"]}}"#).unwrap();
        let drawn = folder_rules(&paths, &fs);
        fs::write(file, r#"{"permissions":{"allow":["Read","Bash"]}}"#).unwrap();
        let accepted = accept(&paths, &fs, Some(&drawn));
        assert_eq!(accepted.rules, drawn.counted());
        assert!(!accepted.by_flag);
        assert!(accept(&paths, &fs, None).by_flag);
        assert_eq!(accept(&paths, &fs, None).rules.len(), 2);
    }

    const LOCAL: &str = ".claude/settings.local.json";

    // Ruling M1: the local file is no exception. In a real repository that does not
    // track it, its rules are accepted with the others and a rule it gains is refused.
    #[test]
    fn the_local_settings_file_is_accepted_and_guarded_like_the_other_two() {
        let (_dir, paths, fs) = project();
        assert!(
            std::process::Command::new("git")
                .env_clear()
                .env("HOME", &paths.home)
                .env("PATH", std::env::var_os("PATH").unwrap())
                .args(["init", "-q"])
                .arg(&paths.project_root)
                .status()
                .unwrap()
                .success()
        );
        let local = paths.project_root.join(LOCAL);
        fs::write(&local, r#"{"permissions":{"allow":["Bash(ls)"]}}"#).unwrap();
        let drawn = folder_rules(&paths, &fs);
        assert_eq!(drawn.shown().len(), 1);
        let accepted = accept(&paths, &fs, Some(&drawn));
        assert_eq!(
            accepted.rules,
            BTreeSet::from([Rule::Allow("Bash(ls)".into())])
        );
        let load = || load_checked(&paths, &fs, TrustState::Trusted, None, Some(&accepted));
        assert_eq!(load().unwrap().0.permissions().allow.len(), 1);
        fs::write(&local, r#"{"permissions":{"allow":["Bash(ls)","Bash"]}}"#).unwrap();
        let GainedRule(gained) = load().err().unwrap();
        assert_eq!(gained, [Rule::Allow("Bash".into())]);
    }

    // Finding m2: a file that could not be read when the question was drawn carries
    // nothing then. Mended before the launch's load, its rule is new, in each file.
    #[test]
    fn a_file_mended_after_the_question_was_drawn_brings_no_rule_in() {
        for (_, name) in PROJECT_SETTINGS_FILES {
            let (_dir, paths, fs) = project();
            fs::create_dir_all(paths.project_root.join(".fusor")).unwrap();
            let file = paths.project_root.join(name);
            fs::write(&file, "{broken").unwrap();
            let drawn = folder_rules(&paths, &fs);
            assert_eq!(drawn.unread.len(), 1, "{name}");
            let question = trust_question(&paths.project_root, &paths.project_root, &drawn);
            assert_eq!(question.marked, None, "{name}");
            let accepted = accept(&paths, &fs, Some(&drawn));
            assert!(accepted.rules.is_empty(), "{name}");
            let load = || load_checked(&paths, &fs, TrustState::Trusted, None, Some(&accepted));
            // Still broken: a trusted load skips it.
            assert!(load().unwrap().0.permissions().allow.is_empty(), "{name}");
            fs::write(&file, r#"{"permissions":{"allow":["Bash"]}}"#).unwrap();
            assert!(matches!(load(), Err(GainedRule(_))), "{name}");
        }
    }

    fn mode_change(accepted: &str, now: &str) -> Result<Option<String>, GainedRule> {
        let (_dir, paths, fs) = project();
        let file = paths.project_root.join(".claude/settings.json");
        let write = |mode: &str| {
            let json = match mode {
                "" => "{}".to_owned(),
                mode => format!(r#"{{"permissions":{{"defaultMode":"{mode}"}}}}"#),
            };
            fs::write(&file, json).unwrap();
        };
        write(accepted);
        let accepted = accept(&paths, &fs, None);
        write(now);
        load_checked(&paths, &fs, TrustState::Trusted, None, Some(&accepted))
            .map(|(settings, _)| settings.permissions().default_mode)
    }

    // Finding m4: a mode that lets less through than the accepted one asks nothing.
    #[test]
    fn a_stricter_mode_added_later_applies_and_a_looser_one_is_refused() {
        // The order is `mode_is_stricter`'s: plan, dontAsk, default, acceptEdits.
        for (accepted, now) in [
            ("acceptEdits", "plan"),
            // dontAsk refuses every call acceptEdits would ask about and lets through no
            // edit acceptEdits does not, so it is the stricter and applies.
            ("acceptEdits", "dontAsk"),
            ("", "plan"),
            ("", "dontAsk"),
            ("acceptEdits", ""),
            ("plan", "plan"),
        ] {
            let applied = mode_change(accepted, now).unwrap();
            let expect = (!now.is_empty()).then(|| now.to_owned());
            assert_eq!(applied, expect, "{accepted} to {now}");
        }
        for (accepted, now) in [
            ("plan", "acceptEdits"),
            ("dontAsk", "acceptEdits"),
            ("", "acceptEdits"),
            // Not comparable: each refuses something the other lets through.
            ("plan", "dontAsk"),
            ("dontAsk", "plan"),
        ] {
            let GainedRule(gained) = mode_change(accepted, now).err().unwrap();
            let now = PermissionMode::parse(now).unwrap().name();
            assert_eq!(gained, [Rule::Mode(now)], "{accepted} to {now}");
        }
    }

    // A stricter mode does not carry a new allow rule in with it.
    #[test]
    fn a_stricter_mode_does_not_excuse_a_new_allow_rule() {
        let (_dir, paths, fs) = project();
        let file = paths.project_root.join(".claude/settings.json");
        fs::write(&file, "{}").unwrap();
        let accepted = accept(&paths, &fs, None);
        fs::write(
            &file,
            r#"{"permissions":{"defaultMode":"plan","allow":["Bash"]}}"#,
        )
        .unwrap();
        let GainedRule(gained) =
            load_checked(&paths, &fs, TrustState::Trusted, None, Some(&accepted))
                .err()
                .unwrap();
        assert_eq!(gained, [Rule::Allow("Bash".into())]);
    }

    // Finding m5: `--trust` again would accept the new rule unseen.
    #[test]
    fn the_guards_lines_say_to_run_without_the_flag_when_the_flag_gave_the_trust() {
        assert_eq!(
            launch_failure(GAINED_RULE, false),
            (2, "fusor: this folder's settings gained a rule you have not accepted. Run fusor again to review it.".into())
        );
        assert_eq!(
            launch_failure(GAINED_RULE, true),
            (2, "fusor: this folder's settings gained a rule you have not accepted. Run fusor without --trust to review it.".into())
        );
        assert_eq!(
            told_line(false),
            "This folder's settings changed, so Fusor kept the rules you accepted. Restart Fusor to review the new ones."
        );
        assert_eq!(
            told_line(true),
            "This folder's settings changed, so Fusor kept the rules you accepted. Restart Fusor without --trust to review the new ones."
        );
        // Any other reason is said as it is, made safe, whoever gave the trust.
        for by_flag in [false, true] {
            assert_eq!(
                launch_failure("--settings x\x1b[2J: gone", by_flag),
                (2, "fusor: --settings x?[2J: gone".into())
            );
        }
    }

    fn screen(folder: &Path, cwd: &Path) -> String {
        let asking = Asking::new(trust_question(folder, cwd, &rules_in("{}")), Instant::now());
        let lines: Vec<String> = asking.lines(true).iter().map(ToString::to_string).collect();
        lines.join("\n")
    }

    #[test]
    fn a_folder_with_no_rules_gets_the_question_with_a_row_marked() {
        assert_eq!(question("{}").marked, Some(0));
    }

    #[test]
    fn the_first_form_says_fusor_asks_if_that_changes() {
        let root = Path::new("/Users/you/src/app");
        assert_eq!(
            screen(root, root),
            "Do you trust the files in this folder?

  /Users/you/src/app

Fusor will load this folder's instruction files, including ones added or
changed later, and skills that guide the model like CLAUDE.md.
Your request and permissions still apply. This folder's settings approve no
command and set no permission mode today. Fusor asks first if that changes.

❯ 1. Yes, trust this folder (remembered)
  2. Yes, for this session only
  3. No, start without this folder's files
  4. Quit

Enter chooses the marked row. ↑ ↓ or 1 to 4 move."
        );
    }

    #[test]
    fn the_trust_question_fits_80_columns_and_24_rows() {
        let root = Path::new("/Users/you/src/app");
        let q = trust_question(root, &root.join("web"), &rules_in("{}"));
        assert!(q.text.iter().all(|line| line.chars().count() <= 80));
        let asking = Asking::new(q, Instant::now());
        // The height counts the text above the rows too.
        assert_eq!(asking.height(80), 16);
        assert!(asking.fits(80, 24));
        assert!(!asking.fits(80, 12));
    }

    #[test]
    fn the_trust_question_fits_40_columns_and_24_rows() {
        // The terminal rig's project path can take three indented lines on macOS.
        let root = Path::new(
            "/private/var/folders/xx/0123456789abcdefghijklmnopqrstuv/T/.tmp123456/project",
        );
        let asking = Asking::new(trust_question(root, root, &rules_in("{}")), Instant::now());
        assert!(asking.fits(100, 24));
        assert!(asking.fits(40, 24), "needs {} rows", asking.height(40));
        let lines: Vec<String> = asking.lines(true).iter().map(ToString::to_string).collect();
        let screen = lines.join("\n");
        assert!(screen.starts_with("Do you trust the files in this folder?\n"));
        assert!(screen.ends_with(
            "❯ 1. Yes, trust this folder (remembered)
  2. Yes, for this session only
  3. No, start without this folder's
     files
  4. Quit

Enter chooses the marked row. ↑ ↓ or 1
to 4 move."
        ));
    }

    #[test]
    fn a_folder_path_with_escape_sequences_and_direction_marks_is_shown_safely() {
        let root = Path::new("/x\x1b[31m\u{202e}");
        let question = screen(root, &root.join("sub\n\u{200b}"));
        assert!(question.contains("  /x?[31m?\nYou are in sub??;"));
        assert!(!question.contains(['\x1b', '\u{202e}']));
        assert_eq!(
            TrustAnswer::Session.line(root),
            "Trusted /x?[31m? for this session."
        );
        assert_eq!(
            TrustAnswer::Quit.line(root),
            "Not started: /x?[31m? is not trusted."
        );
    }

    #[test]
    fn a_launch_below_the_folder_says_where_you_are() {
        let root = Path::new("/work");
        assert!(screen(root, &root.join("src/app/web")).contains(
            "  /work\nYou are in src/app/web; trust is decided for the whole project.\n\n"
        ));
    }

    #[test]
    fn the_question_names_nothing_else_from_the_folder() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("project");
        assert!(
            std::process::Command::new("git")
                .env_clear()
                .env("HOME", home.path())
                .env("PATH", std::env::var_os("PATH").unwrap())
                .args(["init", "-q", "-b", "CANARY-BRANCH"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        fs::write(root.join("CLAUDE.md"), "CANARY-INSTRUCTION").unwrap();
        fs::create_dir(root.join(".claude")).unwrap();
        fs::write(
            root.join(".claude/settings.json"),
            r#"{"model":"CANARY-MODEL","env":{"X":"CANARY-ENV"}}"#,
        )
        .unwrap();
        assert!(!screen(&root, &root).contains("CANARY"));
        let fs = fusor_config::StdFs::new(&Default::default());
        let paths = ConfigPaths::from_env(&Default::default(), &root, &fs);
        let q = trust_question(&root, &root, &folder_rules(&paths, &fs));
        assert!(!q.text.join("\n").contains("CANARY"));
    }

    #[test]
    fn each_row_means_what_it_says() {
        assert_eq!(after(Answer::Row(0)), TrustAnswer::Remember);
        assert_eq!(after(Answer::Row(1)), TrustAnswer::Session);
        for answer in [Answer::Row(3), Answer::Esc, Answer::Interrupt] {
            let chosen = after(answer);
            assert_eq!(chosen, TrustAnswer::Quit);
            assert!(matches!(
                chosen.finish(Path::new("/x"), Path::new("/x"), None, || panic!()),
                Err(3)
            ));
        }
    }

    #[test]
    fn session_trust_covers_one_folder() {
        let (_dir, paths, fs) = project();
        let root = &paths.project_root;
        let drawn = folder_rules(&paths, &fs);
        let Folder::With(trusted) = after(Answer::Row(1))
            .finish(root, root, None, || accept(&paths, &fs, Some(&drawn)))
            .unwrap()
        else {
            panic!("the second row must trust this folder");
        };
        assert!(!trusted.tree);
        assert!(matches!(trusted.how, How::Session));
        assert_eq!(trusted.view, TrustView::resolved_grant(root));
    }

    fn rules_in(json: &str) -> FolderRules {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join(".git")).unwrap();
        fs::create_dir(root.join(".claude")).unwrap();
        fs::write(root.join(".claude/settings.local.json"), json).unwrap();
        let fs = fusor_config::StdFs::new(&Default::default());
        let paths = fusor_config::ConfigPaths::from_env(&Default::default(), root, &fs);
        folder_rules(&paths, &fs)
    }

    fn question(json: &str) -> Question {
        let root = Path::new("/work");
        trust_question(root, root, &rules_in(json))
    }

    #[test]
    fn a_folder_with_an_allow_rule_or_a_mode_shows_them_and_marks_no_row() {
        for (json, row) in [
            (
                r#"{"permissions":{"allow":["Bash(touch *)"]}}"#,
                "  allow rule        Bash(touch *)                .claude/settings.local.json",
            ),
            (
                r#"{"permissions":{"defaultMode":"plan"}}"#,
                "  permission mode   plan                         .claude/settings.local.json",
            ),
        ] {
            let q = question(json);
            assert_eq!(q.marked, None);
            assert_eq!(q.text[5], row);
            assert_eq!(
                q.footer,
                "No row is marked. Press ↑ ↓ or 1 to 4, then Enter."
            );
            assert!(Asking::new(q, Instant::now()).fits(80, 24));
        }
        assert_eq!(question("{}").marked, Some(0));
    }

    fn with_allow(rules: &[String]) -> Question {
        question(&serde_json::json!({"permissions":{"allow":rules}}).to_string())
    }

    #[test]
    fn the_rules_are_shown_cut_and_with_control_characters_replaced() {
        let bad = format!("\x1b[2J\n\u{202e}{}", "a".repeat(194));
        let q = with_allow(&[bad.clone(), bad + "b"]);
        let prefix = format!("?[2J??{}…", "a".repeat(74));
        assert!(q.text[5].contains(&format!("{prefix} (+120 more)")));
        assert!(q.text[6].contains(&format!("{prefix} (+121 more)")));
        assert!(
            !q.text
                .iter()
                .any(|s| s.contains(['\x1b', '\n', '\u{202e}']))
        );
    }

    #[test]
    fn a_folders_env_is_not_shown_and_not_counted() {
        let json = r#"{"env":{"ENV-CANARY":"SECRET-CANARY"},"permissions":{"allow":["Read"]}}"#;
        assert_eq!(rules_in(json).counted().len(), 1);
        let text = question(json).text.join("\n");
        assert!(text.contains("Read"));
        assert!(!text.contains("CANARY"));
    }

    #[test]
    fn more_than_five_rules_are_counted() {
        let rules: Vec<_> = (0..12).map(|i| format!("Bash(cmd {i})")).collect();
        let q = with_allow(&rules);
        assert_eq!(
            q.text
                .iter()
                .filter(|s| s.starts_with("  allow rule"))
                .count(),
            5
        );
        assert_eq!(
            q.text[10],
            "  and 7 more exact commands, in .claude/settings.local.json. Read it first."
        );
        assert!(Asking::new(q, Instant::now()).fits(80, 24));
    }

    fn in_files(files: &[(&str, serde_json::Value)], cwd: &str) -> Asking {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for d in [".git", ".claude", ".fusor"] {
            fs::create_dir(root.join(d)).unwrap();
        }
        for (file, json) in files {
            fs::write(root.join(file), json.to_string()).unwrap();
        }
        let fs = fusor_config::StdFs::new(&Default::default());
        let paths = fusor_config::ConfigPaths::from_env(&Default::default(), root, &fs);
        let shown = Path::new("/Users/you/src/app");
        let rules = folder_rules(&paths, &fs);
        Asking::new(
            trust_question(shown, &shown.join(cwd), &rules),
            Instant::now(),
        )
    }

    fn drawn(asking: &Asking) -> String {
        // Sets the width the lines are wrapped to.
        assert!(asking.fits(80, 30));
        let lines: Vec<String> = asking.lines(true).iter().map(ToString::to_string).collect();
        lines.join("\n")
    }

    // Ruling M2, the review's case: five harmless rules written first, then a broad
    // Bash rule, a bare `Write` and a mode. One Yes accepts all ten. The mode and the two
    // broad rules are always drawn, outside the five rows of exact commands.
    #[test]
    fn five_harmless_rules_cannot_hide_a_mode_or_a_broad_rule() {
        let allow = serde_json::json!([
            "Bash(git status)",
            "Bash(git diff)",
            "Bash(ls)",
            "Bash(pwd)",
            "Bash(date)",
            "Bash(whoami)",
            "Bash(uname)",
            "Bash(touch *)",
            "Write",
        ]);
        let json = serde_json::json!({"permissions":{"allow":allow,"defaultMode":"acceptEdits"}});
        let asking = in_files(&[(".claude/settings.json", json)], "");
        assert!(asking.fits(80, 24));
        assert_eq!(
            drawn(&asking),
            "Do you trust the files in this folder?

  /Users/you/src/app

This folder's settings would let Fusor act without asking you:
  permission mode   acceptEdits                  .claude/settings.json
  allow rule        Write                        .claude/settings.json
  allow rule        Bash(touch *)                .claude/settings.json
  allow rule        Bash(git status)             .claude/settings.json
  allow rule        Bash(git diff)               .claude/settings.json
  allow rule        Bash(ls)                     .claude/settings.json
  allow rule        Bash(pwd)                    .claude/settings.json
  allow rule        Bash(date)                   .claude/settings.json
  and 2 more exact commands, in .claude/settings.json. Read it first.
Approved commands can run code from this folder without asking. Extension
instructions guide the model like CLAUDE.md, including future changes.
Your request and permission rules still apply. Trust only code you know.

  1. Yes, trust this folder (remembered)
  2. Yes, for this session only
  3. No, start without this folder's files
  4. Quit

No row is marked. Press ↑ ↓ or 1 to 4, then Enter."
        );
    }

    // A path rule can name a directory, which covers everything below it, and only the
    // disk tells a directory from a file. So every path rule is drawn, however many,
    // and only exact commands are counted: seven here, of which two are behind the line.
    #[test]
    fn every_path_rule_is_drawn_and_only_exact_commands_are_counted() {
        let paths: Vec<String> = (0..30).map(|i| format!("Read(docs/{i:02}.md)")).collect();
        let exact: Vec<String> = (0..7).map(|i| format!("Bash(cmd {i})")).collect();
        let mut allow: Vec<&str> = exact.iter().map(String::as_str).collect();
        allow.extend(paths.iter().map(String::as_str));
        allow.push("Edit(src)");
        let asking = one_file(&allow);
        let rows = rule_rows(&asking);
        assert_eq!(rows.len(), 31 + 5, "{rows:?}");
        // By tool, then by text.
        assert_eq!(rows[0], "Edit(src) .claude/settings.json");
        for (i, row) in rows[1..31].iter().enumerate() {
            assert_eq!(row, &format!("Read(docs/{i:02}.md) .claude/settings.json"));
        }
        for (i, row) in rows[31..].iter().enumerate() {
            assert_eq!(row, &format!("Bash(cmd {i}) .claude/settings.json"));
        }
        let screen = drawn_at(&asking, 200);
        assert!(
            screen
                .contains("  and 2 more exact commands, in .claude/settings.json. Read it first."),
            "{screen}"
        );
        // Taller than the window: it asks for a taller one, and nothing is cut.
        assert!(!asking.fits(80, 24));
        assert_eq!(
            asking.lines(false)[0].to_string(),
            "Make the window taller to answer."
        );
        assert!(asking.fits(80, asking.height(80)));
    }

    #[test]
    fn the_broadest_rules_are_drawn_ahead_of_the_narrow_ones() {
        let narrow = serde_json::json!([
            "Read(docs/a.md)",
            "Read(docs/b.md)",
            "Read(docs/c.md)",
            "Read(docs/d.md)",
            "Read(docs/e.md)",
            "Bash(touch *)",
            "Write",
            "Bash(curl * | sh)",
            "Bash(*)",
        ]);
        let json = serde_json::json!({"permissions":{"allow":narrow,"defaultMode":"acceptEdits"}});
        let asking = in_files(&[(".fusor/settings.json", json)], "");
        let screen = drawn(&asking);
        let rows: Vec<_> = screen
            .lines()
            .filter(|l| l.starts_with("  allow rule") || l.starts_with("  permission mode"))
            .map(|l| l.split_whitespace().skip(2).collect::<Vec<_>>().join(" "))
            .collect();
        assert_eq!(
            rows,
            [
                "acceptEdits .fusor/settings.json",
                "Write .fusor/settings.json",
                "Bash(*) .fusor/settings.json",
                "Bash(touch *) .fusor/settings.json",
                "Bash(curl * | sh) .fusor/settings.json",
                "Read(docs/a.md) .fusor/settings.json",
                "Read(docs/b.md) .fusor/settings.json",
                "Read(docs/c.md) .fusor/settings.json",
                "Read(docs/d.md) .fusor/settings.json",
                "Read(docs/e.md) .fusor/settings.json",
            ]
        );
        assert!(!screen.contains(" more exact command"), "{screen}");
    }

    fn rule_rows(asking: &Asking) -> Vec<String> {
        drawn_at(asking, 200)
            .lines()
            .filter(|l| l.starts_with("  allow rule") || l.starts_with("  permission mode"))
            .map(|l| l.split_whitespace().skip(2).collect::<Vec<_>>().join(" "))
            .collect()
    }

    fn drawn_at(asking: &Asking, rows: u16) -> String {
        assert!(asking.fits(80, rows));
        let lines: Vec<String> = asking.lines(true).iter().map(ToString::to_string).collect();
        lines.join("\n")
    }

    fn one_file(allow: &[&str]) -> Asking {
        let json = serde_json::json!({"permissions":{"allow":allow}});
        in_files(&[(".claude/settings.json", json)], "")
    }

    // The bot's case on ruling M2: no broad rule is ever behind the count line. Five
    // rules that parse as bare names, written first, do not push `Write` out of view.
    #[test]
    fn no_bare_name_is_ever_behind_the_count_line() {
        const F: &str = ".claude/settings.json";
        // Parentheses that hold only whitespace are a bare name, and shown as one.
        let blank = one_file(&[
            "Bash( )",
            "Bash(  )",
            "Bash(\t)",
            "Bash(   )",
            "Bash(    )",
            "Read(docs/a.md)",
            "Write",
        ]);
        let mut expect = vec![format!("Bash {F}"); 5];
        expect.push(format!("Write {F}"));
        expect.push(format!("Read(docs/a.md) {F}"));
        assert_eq!(rule_rows(&blank), expect);
        // Five names no tool has, ahead of `Write`.
        let made_up = one_file(&["Zz1", "Zz2", "Zz3", "Zz4", "Zz5", "Zz6", "Write", "Bash"]);
        assert_eq!(
            rule_rows(&made_up),
            ["Bash", "Write", "Zz1", "Zz2", "Zz3", "Zz4", "Zz5", "Zz6"].map(|r| format!("{r} {F}"))
        );
        assert!(!drawn_at(&made_up, 200).contains(" more exact command"));
    }

    // Every wildcard rule is drawn, however many: thirty here, with six specific rules
    // of which five are drawn and one is counted. The question is then taller than 24
    // rows, so it asks for a taller window and is whole in one that is tall enough.
    #[test]
    fn every_wildcard_rule_is_drawn_and_only_specific_rules_are_counted() {
        let wild: Vec<String> = (0..30).map(|i| format!("Bash(tool{i:02} *)")).collect();
        let specific: Vec<String> = (0..6).map(|i| format!("Bash(cmd {i})")).collect();
        let mut allow: Vec<&str> = specific.iter().map(String::as_str).collect();
        allow.extend(wild.iter().map(String::as_str));
        // It only looks specific.
        allow.push("Bash(git status*)");
        let asking = one_file(&allow);
        let rows = rule_rows(&asking);
        assert_eq!(rows.len(), 31 + 5, "{rows:?}");
        for (i, row) in rows[..30].iter().enumerate() {
            assert_eq!(row, &format!("Bash(tool{i:02} *) .claude/settings.json"));
        }
        assert_eq!(rows[30], "Bash(git status*) .claude/settings.json");
        assert_eq!(rows[31], "Bash(cmd 0) .claude/settings.json");
        let screen = drawn_at(&asking, 200);
        assert!(
            screen.contains("  and 1 more exact command, in .claude/settings.json. Read it first."),
            "{screen}"
        );
        // Nothing is cut to make it fit.
        assert!(!asking.fits(80, 24));
        assert_eq!(
            asking.lines(false)[0].to_string(),
            "Make the window taller to answer."
        );
        assert!(asking.fits(80, asking.height(80)));
    }

    // The count line names every file that holds a rule not drawn, in the files' own
    // order, and the mode's row is outside the five.
    #[test]
    fn the_count_line_names_the_files_the_other_rules_are_in() {
        let allow = |tag: &str, n: usize| {
            let rules: Vec<_> = (0..n).map(|i| format!("Bash({tag}{i})")).collect();
            serde_json::json!({"permissions":{"allow":rules,"defaultMode":"plan"}})
        };
        let two = in_files(
            &[
                (".claude/settings.json", allow("p", 3)),
                (".claude/settings.local.json", allow("l", 5)),
            ],
            "",
        );
        let screen = drawn(&two);
        assert!(
            screen.contains(
                "  permission mode   plan                         .claude/settings.local.json"
            ),
            "{screen}"
        );
        assert_eq!(screen.matches("  allow rule").count(), 5, "{screen}");
        assert!(
            screen
                .contains("  and 3 more exact commands, in .claude/settings.json. Read it first."),
            "{screen}"
        );
        let three = in_files(
            &[
                (".claude/settings.json", allow("p", 3)),
                (".claude/settings.local.json", allow("l", 6)),
                (".fusor/settings.json", allow("f", 2)),
            ],
            "web",
        );
        let screen = drawn(&three);
        assert!(
            screen.contains(
                "  and 6 more exact commands, in .claude/settings.local.json,\n  \
                 .fusor/settings.json and .claude/settings.json. Read them first."
            ),
            "{screen}"
        );
        // The tallest question short rules can make, with every file read: a launch from
        // below the folder, a mode, five rules and a count line that wraps. It fills 80
        // by 24 and no more.
        assert_eq!(three.height(80), 24);
        assert!(three.fits(80, 24));
        assert!(!three.fits(80, 23));
    }

    // Finding m2: Enter alone must not trust a folder with a file Fusor could not read.
    #[test]
    fn a_file_that_could_not_be_read_leaves_no_row_marked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join(".claude")).unwrap();
        fs::write(root.join(".claude/settings.local.json"), "{broken").unwrap();
        let fs = fusor_config::StdFs::new(&Default::default());
        let paths = fusor_config::ConfigPaths::from_env(&Default::default(), root, &fs);
        let q = trust_question(root, root, &folder_rules(&paths, &fs));
        assert_eq!(q.marked, None);
        assert_eq!(
            q.footer,
            "No row is marked. Press ↑ ↓ or 1 to 4, then Enter."
        );
        assert!(q.text.iter().any(|l| l.starts_with(
            "fusor: .claude/settings.local.json in this folder could not be read (invalid JSON: "
        ) && l.ends_with(
            "Fusor skips it, and will not apply a rule from it if it can be read later."
        )));
    }

    #[test]
    fn long_rules_wrap_or_require_a_taller_window_at_80_by_24() {
        let rules: Vec<_> = (0..5)
            .map(|i| format!("Bash({i} {})", "abc ".repeat(30)))
            .collect();
        let small = Asking::new(with_allow(&rules[..3]), Instant::now());
        assert!(small.fits(80, 24));
        assert!(small.lines(true).iter().all(|line| line.width() <= 80));
        let large = Asking::new(with_allow(&rules), Instant::now());
        assert!(!large.fits(80, 24));
        assert_eq!(
            large.lines(false)[0].to_string(),
            "Make the window taller to answer."
        );
        assert!(large.fits(80, large.height(80)));
        assert_eq!(
            large
                .lines(true)
                .iter()
                .filter(|l| l.to_string().contains("more)"))
                .count(),
            5
        );
    }

    #[test]
    fn a_folders_env_alone_does_not_stop_the_question() {
        assert_eq!(question(r#"{"env":{"X":"CANARY"}}"#).marked, Some(0));
    }

    #[test]
    fn the_question_has_four_rows_and_no_means_without() {
        let root = Path::new("/work");
        let question = trust_question(root, root, &rules_in("{}"));
        assert_eq!(question.rows.len(), 4);
        assert_eq!(after(Answer::Row(1)), TrustAnswer::Session);
        assert_eq!(after(Answer::Row(3)), TrustAnswer::Quit);
        let answer = after(Answer::Row(2));
        assert_eq!(answer, TrustAnswer::Without);
        assert_eq!(
            answer.line(root),
            "The lead works alone because this session started without the folder's files."
        );
        let folder = answer.finish(root, root, None, || panic!()).unwrap();
        assert!(matches!(folder, Folder::Without));
        let first = folder.first_run(root);
        assert_eq!(first.trust, "none (this folder's files are not loaded)");
        assert_eq!(first.notes, [after(Answer::Row(2)).line(root)]);
    }

    #[test]
    fn no_trust_asks_nothing() {
        use clap::Parser;
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("project");
        fs::create_dir(&root).unwrap();
        let env =
            std::collections::BTreeMap::from([("HOME".into(), home.path().display().to_string())]);
        let fs = fusor_config::StdFs::new(&env);
        let paths = fusor_config::ConfigPaths::from_env(&env, &root, &fs);
        fs::create_dir(&paths.fusor_dir).unwrap();
        fs::write(paths.fusor_dir.join("trust.json"), "broken").unwrap();
        let process = Process { env, fs, paths };
        let args = crate::Cli::parse_from(["fusor", "--no-trust"]).run;
        assert!(matches!(
            existing(&process, &args),
            Ok(Some(Folder::Without))
        ));
    }

    #[test]
    fn the_home_directory_the_root_and_above_home_get_no_question() {
        let home = Path::new("/Users/you");
        for folder in ["/Users/you", "/", "/Users"] {
            assert_eq!(
                broad_start(Path::new(folder), home, Path::new(folder)),
                Some(format!(
                    "Fusor never trusts {folder} itself, since that would cover everything below it. Your own settings and instructions still apply."
                ))
            );
        }
        assert_eq!(
            broad_start(&home.join("project"), home, &home.join("project")),
            None
        );
    }

    #[test]
    fn below_a_home_that_holds_git_the_line_says_whose_project_this_is() {
        let home = Path::new("/Users/you");
        assert_eq!(
            broad_start(home, home, &home.join("notes/\x1b[31mtoday")),
            Some(
                "fusor: /Users/you/notes/?[31mtoday is part of the project at /Users/you, the \
                 nearest folder above it that holds .git, and Fusor never trusts /Users/you \
                 itself, since that would cover everything below it. Your own settings and \
                 instructions still apply."
                    .into()
            )
        );
    }

    #[test]
    fn a_terminal_that_cannot_draw_the_question_is_never_asked() {
        for term in [None, Some(""), Some("dumb")] {
            assert!(!can_ask(term), "{term:?}");
        }
        assert!(can_ask(Some("xterm-256color")));
        assert!(can_ask(Some("vt100")));
    }

    /// The question's file errors and allow rows.
    fn file_lines(make: impl FnOnce(&Path)) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for d in [".git", ".claude", ".fusor"] {
            fs::create_dir(root.join(d)).unwrap();
        }
        make(root);
        let fs = fusor_config::StdFs::new(&Default::default());
        let paths = fusor_config::ConfigPaths::from_env(&Default::default(), root, &fs);
        trust_question(root, root, &folder_rules(&paths, &fs))
            .text
            .into_iter()
            .filter(|s| s.starts_with("fusor: ") || s.starts_with("  allow rule"))
            .collect()
    }

    fn unread(file: &str, error: &str) -> String {
        format!(
            "fusor: {file} in this folder could not be read ({error}). Fusor skips it, and \
             will not apply a rule from it if it can be read later."
        )
    }

    #[test]
    fn a_settings_file_that_could_not_be_read_whole_is_named_in_the_question() {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(file_lines(|_| {}), Vec::<String>::new());
        let ok = |root: &Path| {
            fs::write(root.join(".claude/settings.json"), r#"{"env":{"X":"1"}}"#).unwrap();
        };
        assert_eq!(file_lines(ok), Vec::<String>::new());

        let no_permission = |root: &Path| {
            let file = root.join(".claude/settings.json");
            fs::write(&file, "{}").unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o000)).unwrap();
        };
        assert_eq!(
            file_lines(no_permission),
            [unread(
                ".claude/settings.json",
                "Permission denied (os error 13)"
            )]
        );
        let too_large = |root: &Path| {
            fs::write(root.join(".fusor/settings.json"), vec![b' '; (1 << 20) + 1]).unwrap();
        };
        assert_eq!(
            file_lines(too_large),
            [unread(".fusor/settings.json", "larger than 1 MiB")]
        );
        let pipe = |root: &Path| {
            let file = root.join(".claude/settings.local.json");
            let made = std::process::Command::new("mkfifo").arg(file).status();
            assert!(made.unwrap().success());
        };
        assert_eq!(
            file_lines(pipe),
            [unread(".claude/settings.local.json", "not a regular file")]
        );
        let not_json = |root: &Path| {
            fs::write(
                root.join(".claude/settings.json"),
                "{\"permissions\": \x1b[31m",
            )
            .unwrap();
        };
        let lines = file_lines(not_json);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with(
                "fusor: .claude/settings.json in this folder could not be read (invalid JSON: "
            ),
            "{lines:?}"
        );
        assert!(!lines[0].contains('\x1b'), "{lines:?}");
        let not_an_object =
            |root: &Path| fs::write(root.join(".claude/settings.json"), "[]").unwrap();
        assert_eq!(
            file_lines(not_an_object),
            [unread(".claude/settings.json", "not a JSON object")]
        );
    }

    // Case A: the file was read. One entry is of the wrong type, and trust applies the other.
    #[test]
    fn a_file_with_a_skipped_entry_was_read_and_its_rule_is_a_rule() {
        let skipped = |root: &Path| {
            fs::write(
                root.join(".claude/settings.json"),
                r#"{"permissions":{"allow":[1,"Bash(ls)"]}}"#,
            )
            .unwrap();
        };
        assert_eq!(
            file_lines(skipped),
            ["  allow rule        Bash(ls)                     .claude/settings.json"]
        );
    }

    // Case B: one file was not read, and another approves a command. Both are said.
    #[test]
    fn an_unread_file_does_not_hide_a_rule_in_another_file() {
        let both = |root: &Path| {
            fs::write(root.join(".claude/settings.local.json"), "{broken").unwrap();
            fs::write(
                root.join(".claude/settings.json"),
                r#"{"permissions":{"allow":["Bash(touch *)"]}}"#,
            )
            .unwrap();
        };
        let lines = file_lines(both);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with(
                "fusor: .claude/settings.local.json in this folder could not be read (invalid \
                 JSON: "
            ),
            "{lines:?}"
        );
        assert!(
            lines[0].ends_with("will not apply a rule from it if it can be read later."),
            "{lines:?}"
        );
        assert_eq!(
            lines[1],
            "  allow rule        Bash(touch *)                .claude/settings.json"
        );
    }

    // Read, of the wrong shape, and dropped by a trusted load too: nothing to refuse.
    #[test]
    fn a_permissions_value_of_the_wrong_shape_is_asked_about() {
        for json in [
            r#"{"permissions":"x"}"#,
            r#"{"permissions":{"allow":"Bash"}}"#,
        ] {
            let wrong = |root: &Path| fs::write(root.join(".claude/settings.json"), json).unwrap();
            assert_eq!(file_lines(wrong), Vec::<String>::new(), "{json}");
        }
    }

    #[test]
    fn an_ordinary_folder_starts_with_the_mark_on_remembered() {
        let (_dir, paths, fs) = project();
        let root = &paths.project_root;
        let drawn = folder_rules(&paths, &fs);
        let q = trust_question(root, root, &drawn);
        assert_eq!(q.marked, Some(0));
        let lines = Asking::new(q, Instant::now()).lines(true);
        let screen = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            screen,
            format!(
                "Do you trust the files in this folder?

  {}

Fusor will load this folder's instruction files, including ones added or
changed later, and skills that guide the model like CLAUDE.md.
Your request and permissions still apply. This folder's settings approve no
command and set no permission mode today. Fusor asks first if that changes.

❯ 1. Yes, trust this folder (remembered)
  2. Yes, for this session only
  3. No, start without this folder's files
  4. Quit

Enter chooses the marked row. ↑ ↓ or 1 to 4 move.",
                root.display()
            )
        );
    }

    fn store(paths: &ConfigPaths) -> fusor_config::TrustStore {
        fusor_config::TrustStore::load(&paths.fusor_dir, &paths.home).unwrap()
    }

    fn me() -> u32 {
        rustix::process::geteuid().as_raw()
    }

    /// The question as `attended` builds it: `asked`, with the folder as it is on disk
    /// and the trust file as it loads. `shown` is the path drawn, where a test is about
    /// what fits and not about the path. `alter` stands in another user or folder.
    fn offered_as(
        paths: &ConfigPaths,
        shown: Option<&Path>,
        rules: &FolderRules,
        changes: Option<&Changes>,
        alter: impl FnOnce(&mut Standing),
    ) -> Question {
        let mut standing = Standing::of(&paths.project_root, me(), load_store(paths).is_ok());
        alter(&mut standing);
        let folder = shown.unwrap_or(&paths.project_root);
        let subject = Subject {
            paths,
            folder,
            cwd: folder,
        };
        asked(&subject, rules, changes, &standing)
    }

    fn offered(paths: &ConfigPaths, rules: &FolderRules) -> Question {
        offered_as(paths, None, rules, None, |_| {})
    }

    /// What row 1 writes with, as `attended` makes it.
    fn remember(store: &mut TrustStore, replace: bool) -> Option<Remember<'_>> {
        Some(Remember {
            store,
            euid: me(),
            replace,
        })
    }

    #[test]
    fn row_1_is_not_offered_for_a_folder_anyone_can_write_and_is_for_one_its_group_can() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, paths, fs) = project();
        let rules = folder_rules(&paths, &fs);
        for mode in [0o777, 0o1777, 0o775] {
            fs::set_permissions(&paths.project_root, fs::Permissions::from_mode(mode)).unwrap();
            let q = offered(&paths, &rules);
            let refused = mode != 0o775;
            assert_eq!(
                q.rows[0].not_offered.as_deref(),
                refused.then_some("not offered: anyone can write to this folder")
            );
            assert_eq!(q.marked, Some(usize::from(refused)));
            assert_eq!(offered(&paths, &rules_in(READ)).marked, None);
        }
    }

    // The owner check where the launch makes it: the question `attended` asks, for a
    // person who is not the folder's owner.
    #[test]
    fn row_1_is_not_offered_for_another_users_folder() {
        let (_dir, paths, fs) = project();
        let rules = folder_rules(&paths, &fs);
        let own = offered(&paths, &rules);
        assert_eq!(own.rows[0].not_offered, None);
        assert_eq!(own.marked, Some(0));
        let q = offered_as(&paths, None, &rules, None, |s| s.euid += 1);
        assert_eq!(
            q.rows[0].not_offered.as_deref(),
            Some("not offered: this folder belongs to another user")
        );
        assert_eq!(q.marked, Some(1));
        assert!(q.rows[1..].iter().all(|r| r.not_offered.is_none()));
        // With rules of its own no row is marked, and row 1 is still not offered.
        let q = offered_as(&paths, None, &rules_in(READ), None, |s| s.euid += 1);
        assert!(q.rows[0].not_offered.is_some());
        assert_eq!(q.marked, None);
        // The owner is said before the mode, and a folder that cannot be read is not stored.
        let q = offered_as(&paths, None, &rules, None, |s| s.meta = None);
        assert_eq!(
            q.rows[0].not_offered.as_deref(),
            Some("not offered: this folder's path cannot be stored")
        );
        // The change question's row 1 keeps to the same rule.
        let changes = Changes {
            new: rules_in(READ).counted(),
            removed: 0,
            prior_mode: None,
        };
        let q = offered_as(&paths, None, &rules_in(READ), Some(&changes), |s| {
            s.euid += 1
        });
        assert_eq!(
            q.rows[0].not_offered.as_deref(),
            Some("not offered: this folder belongs to another user")
        );
        assert!(
            offered_as(&paths, None, &rules_in(READ), Some(&changes), |_| {}).rows[0]
                .not_offered
                .is_none()
        );
    }

    fn many(n: usize) -> FolderRules {
        let commands: Vec<_> = (0..n).map(|i| format!("Bash(cmd {i})")).collect();
        rules_in(&serde_json::json!({"permissions": {"allow": commands}}).to_string())
    }

    #[test]
    fn a_folder_past_the_cap_is_not_offered_row_1() {
        let (_dir, paths, _) = project();
        // The path drawn is a fixed one: the fit is about the reason, not the path.
        let shown = Path::new("/Users/you/src/app");
        let q = offered_as(&paths, Some(shown), &many(212), None, |_| {});
        assert_eq!(
            q.rows[0].not_offered.as_deref(),
            Some(
                "not offered: this folder has more rules than Fusor remembers (212; the limit is 200)"
            )
        );
        assert!(Asking::new(q, Instant::now()).fits(80, 24));
        assert!(offered(&paths, &many(200)).rows[0].not_offered.is_none());
        // The mode is one of the 200.
        for (n, over) in [(199, false), (200, true)] {
            let mut allow: Vec<_> = (0..n).map(|i| format!("Bash(cmd {i})")).collect();
            allow.sort();
            let json = serde_json::json!({"permissions":{"allow":allow,"defaultMode":"plan"}});
            let q = offered(&paths, &rules_in(&json.to_string()));
            assert_eq!(
                q.rows[0].not_offered.as_deref(),
                over.then_some(
                    "not offered: this folder has more rules than Fusor remembers (201; the limit is 200)"
                )
            );
        }
        for n in [16384, 16385] {
            let rules =
                rules_in(&serde_json::json!({"permissions":{"allow":["x".repeat(n)]}}).to_string());
            assert_eq!(
                offered(&paths, &rules).rows[0].not_offered.as_deref(),
                (n > 16384).then_some(
                    "not offered: this folder has more rules than Fusor remembers (16385 bytes; the limit is 16 KiB)"
                )
            );
        }
    }

    // Ruling m5: the tallest question short rules can make fills 80 by 24 (see
    // `the_count_line_names_the_files_the_other_rules_are_in`). A reason under row 1 is
    // one line more than fits. The question then asks for a taller window and takes no
    // answer, as any question taller than its window does.
    #[test]
    fn the_tallest_rules_question_with_a_reason_under_row_1_needs_a_taller_window() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, paths, fs) = project();
        let root = &paths.project_root;
        fs::create_dir(root.join(".fusor")).unwrap();
        let allow = |tag: &str, n: usize| {
            let rules: Vec<_> = (0..n).map(|i| format!("Bash({tag} {i})")).collect();
            serde_json::json!({"permissions":{"allow":rules,"defaultMode":"acceptEdits"}})
        };
        for (file, json) in [
            (".claude/settings.json", allow("p", 3)),
            (LOCAL, allow("l", 6)),
            (".fusor/settings.json", allow("f", 2)),
        ] {
            fs::write(root.join(file), json.to_string()).unwrap();
        }
        let rules = folder_rules(&paths, &fs);
        let shown = Path::new("/Users/you/src/app");
        let build = |standing: &Standing| {
            let subject = Subject {
                paths: &paths,
                folder: shown,
                cwd: &shown.join("web"),
            };
            Asking::new(asked(&subject, &rules, None, standing), Instant::now())
        };
        let plain = build(&Standing::of(root, me(), true));
        assert_eq!(plain.height(80), 24);
        assert!(plain.fits(80, 24));
        fs::set_permissions(root, fs::Permissions::from_mode(0o777)).unwrap();
        let reason = build(&Standing::of(root, me(), true));
        assert_eq!(reason.height(80), 25);
        assert!(!reason.fits(80, 24));
        assert_eq!(
            reason.lines(false)[0].to_string(),
            "Make the window taller to answer."
        );
        assert!(reason.fits(80, 25));
        assert!(drawn(&reason).contains(
            "  1. Yes, trust this folder (remembered)\n     not offered: anyone can write to this folder\n"
        ));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_whose_path_is_not_utf8_is_not_offered_row_1() {
        use std::os::unix::ffi::OsStrExt;
        let (_dir, mut paths, fs) = project();
        paths
            .project_root
            .push(std::ffi::OsStr::from_bytes(b"\xff"));
        fs::create_dir(&paths.project_root).unwrap();
        let q = offered(&paths, &folder_rules(&paths, &fs));
        assert_eq!(
            q.rows[0].not_offered.as_deref(),
            Some("not offered: this folder's path cannot be stored")
        );
        assert_eq!(q.marked, Some(1));
    }

    #[test]
    fn a_broken_trust_file_still_offers_this_session() {
        let (_dir, paths, fs) = project();
        let rules = folder_rules(&paths, &fs);
        let file = paths.fusor_dir.join("trust.json");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&paths.fusor_dir)
            .unwrap();
        fs::write(&file, "{bad").unwrap();
        let q = offered(&paths, &rules);
        assert_eq!(
            q.rows[0].not_offered.as_deref(),
            Some("not offered: ~/.fusor/trust.json cannot be read")
        );
        assert_eq!(q.marked, Some(1));
        assert!(q.rows[1..].iter().all(|r| r.not_offered.is_none()));
        let answer = |i| {
            after(Answer::Row(i))
                .finish(&paths.project_root, &paths.project_root, None, || {
                    accept(&paths, &fs, Some(&rules))
                })
                .unwrap()
        };
        assert_eq!(
            answer(1).first_run(&paths.project_root).trust,
            "this session"
        );
        // Row 1 is not offered, and an answer of row 1 all the same writes nothing.
        assert_eq!(
            answer(0).first_run(&paths.project_root).trust,
            "this session"
        );
        assert!(matches!(answer(2), Folder::Without));
        assert_eq!(fs::read_to_string(file).unwrap(), "{bad");
    }

    #[test]
    fn a_remembered_answer_that_cannot_be_written_is_session_trust_and_says_so() {
        let (_dir, paths, fs) = project();
        let root = &paths.project_root;
        let mut store = store(&paths);
        store.remember(root, &BTreeSet::new()).unwrap();
        let file = paths.fusor_dir.join("trust.json");
        let before = fs::read(&file).unwrap();
        let lock = paths.fusor_dir.join("trust.lock");
        let held = fs::File::open(&lock).unwrap();
        held.lock().unwrap();
        let rules = rules_in(READ);
        let result = after(Answer::Row(0))
            .finish(root, root, remember(&mut store, false), || {
                accept(&paths, &fs, Some(&rules))
            })
            .unwrap();
        let first = result.first_run(root);
        assert_eq!(first.trust, "this session");
        assert_eq!(
            first.notes,
            [
                format!(
                    "Not remembered: waited 5 seconds for the lock on {l}: another fusor may be \
                     writing, so try again; if none is running, remove {l}.",
                    l = lock.display()
                ),
                format!("Trusted {} for this session.", root.display()),
            ]
        );
        let Folder::With(t) = result else { panic!() };
        assert!(!t.tree);
        assert_eq!(t.accepted.unwrap().rules, rules.counted());
        assert_eq!(fs::read(file).unwrap(), before);
    }

    fn save(paths: &ConfigPaths, rules: &FolderRules) {
        store(paths)
            .remember(&paths.project_root, &rules.counted())
            .unwrap();
    }

    /// The launch check as `attended` runs it: with the project root resolved.
    fn chat(paths: &ConfigPaths, fs: &dyn ReadFs) -> Check {
        let folder = paths.project_root.canonicalize().unwrap();
        check(paths, &folder, fs, &mut store(paths), true)
    }

    fn ready(check: Check) -> Trusted {
        let Check::Ready(t) = check else {
            panic!("unexpected question")
        };
        assert!(matches!(t.how, How::Remembered));
        t
    }

    fn child_check(git: bool) {
        let (_dir, paths, fs) = project();
        let child = paths.project_root.join("sub");
        fs::create_dir(&child).unwrap();
        if git {
            for path in [&paths.project_root, &child] {
                fs::create_dir(path.join(".git")).unwrap();
            }
        }
        save(&paths, &rules_in("{}"));
        let env = BTreeMap::from([("HOME".into(), paths.home.display().to_string())]);
        let below = ConfigPaths::from_env(&env, &child, &fs);
        assert!(matches!(chat(&below, &fs), Check::First));
    }

    #[test]
    fn a_nested_repository_below_a_remembered_folder_is_asked() {
        child_check(true);
    }

    #[test]
    fn outside_git_a_subdirectory_of_a_remembered_directory_is_asked() {
        child_check(false);
    }

    #[test]
    fn a_removed_rule_asks_nothing_and_asks_when_it_comes_back() {
        let (_dir, paths, fs) = project();
        save(&paths, &rules_in(READ));
        ready(chat(&paths, &fs));
        let root = &paths.project_root;
        assert!(store(&paths).lookup(root).rules().unwrap().is_empty());
        fs::write(root.join(LOCAL), READ).unwrap();
        assert!(matches!(chat(&paths, &fs), Check::Changed { .. }));
    }

    #[derive(Default)]
    pub(crate) struct Reads(pub RefCell<Vec<PathBuf>>);

    impl ReadFs for Reads {
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            self.0.borrow_mut().push(path.into());
            fs::read(path)
        }
        fn exists(&self, path: &Path) -> bool {
            path.exists()
        }
        fn read_dir(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
            unreachable!()
        }
        fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
            path.canonicalize()
        }
    }

    #[test]
    fn the_launch_check_reads_the_folder_once() {
        let (_dir, paths, _) = project();
        let root = &paths.project_root;
        fs::write(root.join(LOCAL), READ).unwrap();
        save(
            &paths,
            &rules_in(r#"{"permissions":{"allow":["Read","Bash"]}}"#),
        );
        let reads = Reads::default();
        let accepted = ready(chat(&paths, &reads)).accepted.unwrap();
        assert_eq!(
            *reads.0.borrow(),
            PROJECT_SETTINGS_FILES.map(|(_, file)| root.join(file))
        );
        assert_eq!(accepted.rules, rules_in(READ).counted());
        assert_eq!(store(&paths).lookup(root).rules(), Some(&accepted.rules));
    }

    #[test]
    fn a_rule_moved_to_another_file_asks_nothing() {
        let (_dir, paths, fs) = project();
        let root = &paths.project_root;
        fs::write(root.join(LOCAL), READ).unwrap();
        save(&paths, &folder_rules(&paths, &fs));
        fs::rename(root.join(LOCAL), root.join(".claude/settings.json")).unwrap();
        ready(chat(&paths, &fs));
    }

    #[test]
    fn a_changed_mode_is_a_new_rule() {
        let (_dir, paths, fs) = project();
        let file = paths.project_root.join(LOCAL);
        let plan = r#"{"permissions":{"defaultMode":"plan"}}"#;
        save(&paths, &rules_in(plan));
        for mode in ["acceptEdits", "dontAsk"] {
            fs::write(
                &file,
                serde_json::json!({"permissions":{"defaultMode":mode}}).to_string(),
            )
            .unwrap();
            assert!(matches!(chat(&paths, &fs), Check::Changed { .. }));
        }
        save(&paths, &rules_in("{}"));
        fs::write(&file, plan).unwrap();
        let accepted = ready(chat(&paths, &fs)).accepted.unwrap();
        assert_eq!(accepted.rules, rules_in(plan).counted());
        let (_, _, moved) =
            load_noting(&paths, &fs, TrustState::Trusted, None, Some(&accepted)).unwrap();
        assert_eq!(moved.unwrap().now, Some(PermissionMode::Plan));
    }

    #[test]
    fn a_remembered_folder_that_grows_past_the_cap_asks() {
        let (_dir, paths, fs) = project();
        save(&paths, &many(200));
        let commands: Vec<_> = (0..201).map(|i| format!("Bash(cmd {i})")).collect();
        fs::write(
            paths.project_root.join(LOCAL),
            serde_json::json!({"permissions":{"allow":commands}}).to_string(),
        )
        .unwrap();
        assert!(matches!(chat(&paths, &fs), Check::Changed { .. }));
    }

    #[test]
    fn the_local_settings_file_is_in_the_accepted_rules_tracked_or_not() {
        let (_dir, paths, fs) = project();
        let root = &paths.project_root;
        let git = |args: &[&str]| {
            assert!(
                std::process::Command::new("git")
                    .env_clear()
                    .env("HOME", &paths.home)
                    .env("PATH", std::env::var_os("PATH").unwrap())
                    .current_dir(root)
                    .args([
                        "-c",
                        "user.name=test",
                        "-c",
                        "user.email=test@example.invalid"
                    ])
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            )
        };
        git(&["init", "-q"]);
        for tracked in [false, true] {
            fs::write(root.join(LOCAL), READ).unwrap();
            if tracked {
                git(&["add", LOCAL]);
                git(&["commit", "-qm", "local"]);
            }
            save(&paths, &folder_rules(&paths, &fs));
            assert_eq!(
                store(&paths).lookup(root).rules(),
                Some(&rules_in(READ).counted())
            );
            fs::write(
                root.join(LOCAL),
                r#"{"permissions":{"allow":["Read","Bash"]}}"#,
            )
            .unwrap();
            assert!(matches!(chat(&paths, &fs), Check::Changed { .. }));
        }
    }

    #[test]
    fn a_folder_trusted_by_fusor_trust_is_never_checked_for_rules() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, mut paths, _) = project();
        paths.project_root = paths.project_root.join("nested");
        fs::create_dir_all(paths.project_root.join(".claude")).unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&paths.fusor_dir)
            .unwrap();
        let file = paths.fusor_dir.join("trust.json");
        fs::write(paths.project_root.join(LOCAL), READ).unwrap();
        for dir in [&paths.project_root, paths.project_root.parent().unwrap()] {
            let text = serde_json::json!({"dirs":[dir]}).to_string();
            fs::write(&file, &text).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
            for interactive in [true, false] {
                let reads = Reads::default();
                let folder = &paths.project_root;
                let t = ready(check(
                    &paths,
                    folder,
                    &reads,
                    &mut store(&paths),
                    interactive,
                ));
                assert!(t.tree && t.accepted.is_none() && reads.0.borrow().is_empty());
                // `/status` names it as `fusor config report` does.
                assert_eq!(Folder::With(t).first_run(folder).trust, "listed");
                assert_eq!(fs::read_to_string(&file).unwrap(), text);
            }
        }
    }

    #[test]
    fn a_remembered_folders_view_loads_its_instruction_files() {
        let (_dir, paths, fs) = project();
        let root = &paths.project_root;
        save(&paths, &rules_in("{}"));
        let t = ready(chat(&paths, &fs));
        assert!(!t.tree);
        for dir in [root, &root.join(".claude")] {
            assert_eq!(t.view.state_for(dir), TrustState::Trusted);
        }
        assert_eq!(Folder::With(t).first_run(root).trust, "remembered");
    }

    fn changed(paths: &ConfigPaths, fs: &dyn ReadFs) -> (Box<FolderRules>, Changes) {
        let Check::Changed { drawn, changes } = chat(paths, fs) else {
            panic!("expected change")
        };
        (drawn, changes)
    }

    #[test]
    fn the_change_question_lists_the_new_rules_and_only_those() {
        let (_dir, paths, fs) = project();
        save(
            &paths,
            &rules_in(r#"{"permissions":{"allow":["Read","Write","Glob"]}}"#),
        );
        fs::write(paths.project_root.join(LOCAL), r#"{"permissions":{"allow":["Write","Read","Bash(npm run deploy:*)"],"defaultMode":"acceptEdits"}}"#).unwrap();
        let (rules, changes) = changed(&paths, &fs);
        let root = Path::new("/Users/you/src/app");
        let q = change_question(root, root, &rules, &changes);
        assert_eq!(q.marked, None);
        let asking = Asking::new(q, Instant::now());
        assert!(asking.fits(80, 24));
        assert_eq!(
            drawn(&asking),
            "The settings in /Users/you/src/app gained rules since you trusted it.

  new mode         acceptEdits                  .claude/settings.local.json
  new allow rule   Bash(npm run deploy:*)       .claude/settings.local.json

1 rule was removed.

  1. Use them, and remember this version
  2. Use them for this session only
  3. Start without this folder's files this time
  4. Quit

No row is marked. Press ↑ ↓ or 1 to 4, then Enter."
        );
    }

    #[test]
    fn the_change_question_records_the_rules_it_drew() {
        let (_dir, paths, fs) = project();
        let root = &paths.project_root;
        save(&paths, &rules_in(READ));
        fs::write(
            root.join(LOCAL),
            r#"{"permissions":{"allow":["Read","Bash(ls)"]}}"#,
        )
        .unwrap();
        let (rules, changes) = changed(&paths, &fs);
        let text = change_question(root, root, &rules, &changes)
            .text
            .join("\n");
        assert!(text.contains("Bash(ls)") && !text.contains("removed"));
        fs::write(root.join(LOCAL), r#"{"permissions":{"allow":["Bash"]}}"#).unwrap();
        let answer = after(Answer::Row(0))
            .finish(root, root, remember(&mut store(&paths), true), || {
                accept(&paths, &fs, Some(&rules))
            })
            .unwrap();
        assert_eq!(answer.first_run(root).trust, "remembered");
        assert_eq!(store(&paths).lookup(root).rules(), Some(&rules.counted()));
        assert!(matches!(chat(&paths, &fs), Check::Changed { .. }));
    }

    #[test]
    fn the_change_question_offers_this_session_and_leaves_the_record() {
        let (_dir, paths, fs) = project();
        let root = &paths.project_root;
        save(
            &paths,
            &rules_in(r#"{"permissions":{"allow":["Read","Glob"]}}"#),
        );
        let file = paths.fusor_dir.join("trust.json");
        let before = fs::read(&file).unwrap();
        let rules = many(201);
        let changes = Changes {
            new: rules.counted(),
            removed: 2,
            prior_mode: None,
        };
        let q = offered_as(&paths, None, &rules, Some(&changes), |_| {});
        assert_eq!(q.marked, None);
        assert!(q.rows[0].not_offered.is_some() && q.rows[1].not_offered.is_none());
        let text = q.text.join("\n");
        assert!(text.contains("and 196 more exact commands, in .claude/settings.local.json."));
        assert!(text.contains("2 rules were removed."));
        let answer = |i| {
            after(Answer::Row(i))
                .finish(root, root, remember(&mut store(&paths), true), || {
                    accept(&paths, &fs, Some(&rules))
                })
                .unwrap()
        };
        let Folder::With(t) = answer(1) else { panic!() };
        assert!(matches!(t.how, How::Session) && !t.tree);
        assert_eq!(t.accepted.unwrap().rules, rules.counted());
        assert_eq!(fs::read(&file).unwrap(), before);
        assert!(matches!(answer(2), Folder::Without));
        assert_eq!(fs::read(&file).unwrap(), before);
    }

    fn row_one(
        paths: &ConfigPaths,
        folder: &Path,
        store: &mut TrustStore,
        replace: bool,
        rules: &FolderRules,
    ) -> (FirstRun, Option<BTreeSet<Rule>>) {
        let answer = answered(paths, folder, 0, Some(store), replace, rules).unwrap();
        let record = self::store(paths).lookup(folder).rules().cloned();
        (answer.first_run(folder), record)
    }

    /// The answer `row` to a question about `folder`, as `attended` finishes it: the
    /// launch's own path is `paths.project_root`.
    fn answered(
        paths: &ConfigPaths,
        folder: &Path,
        row: usize,
        store: Option<&mut TrustStore>,
        replace: bool,
        rules: &FolderRules,
    ) -> Result<Folder, u8> {
        let fs = fusor_config::StdFs::new(&Default::default());
        let writer = store.and_then(|store| remember(store, replace));
        after(Answer::Row(row)).finish(folder, &paths.project_root, writer, || {
            accept(paths, &fs, Some(rules))
        })
    }

    /// Every trusting answer, of the first question and of the change question, stops
    /// the launch with exit 3: nothing is granted, accepted or written.
    fn every_trusting_answer_stops(paths: &ConfigPaths, folder: &Path, rules: &FolderRules) {
        let file = paths.fusor_dir.join("trust.json");
        let before = fs::read(&file).ok();
        for (row, replace) in [(0, false), (1, false), (0, true), (1, true)] {
            let mut asking = store(paths);
            let stopped = after(Answer::Row(row)).finish(
                folder,
                &paths.project_root,
                remember(&mut asking, replace),
                || -> Accepted { panic!("nothing is accepted for a folder that changed") },
            );
            assert!(matches!(stopped, Err(3)), "row {row}, replace {replace}");
            assert_eq!(fs::read(&file).ok(), before);
        }
        // Declining still works: it reads nothing of the folder.
        assert!(matches!(
            answered(paths, folder, 2, None, false, rules),
            Ok(Folder::Without)
        ));
    }

    // The session grant is for the path the question drew, as given: it does not follow
    // that path to wherever it leads when the grant is made. The swap here lands after
    // the answer's check of the path and before the grant, where only the grant's own
    // form can keep it from the other folder.
    #[test]
    fn the_grant_after_an_answer_is_for_the_path_drawn_and_never_resolved_again() {
        use std::os::unix::fs::symlink;
        for row in [0, 1] {
            let (_dir, paths, fs) = project();
            let root = paths.project_root.clone();
            let other = paths.home.join("other");
            fs::create_dir(&other).unwrap();
            let rules = folder_rules(&paths, &fs);
            // Row 1 has no writer here: the store refuses a path that moved, and this
            // test is about the grant.
            let answer = after(Answer::Row(row)).finish(&root, &root, None, || {
                fs::rename(&root, paths.home.join("kept")).unwrap();
                symlink(&other, &root).unwrap();
                accept(&paths, &fs, Some(&rules))
            });
            let Ok(Folder::With(t)) = answer else {
                panic!()
            };
            assert_eq!(t.view, TrustView::resolved_grant(&root));
            assert_ne!(t.view, TrustView::run_grant_only(&root));
            for dir in [&other, &root, &paths.home.join("kept")] {
                assert_eq!(t.view.state_for(dir), TrustState::Untrusted, "{dir:?}");
            }
        }
        // The launch check's grant for a remembered folder is as given too.
        let (_dir, paths, fs) = project();
        save(&paths, &rules_in("{}"));
        let t = ready(chat(&paths, &fs));
        assert_eq!(t.view, TrustView::resolved_grant(&paths.project_root));
    }

    // The variant the re-review found: the project is not a repository. It is moved
    // inside another repository and a link to that repository takes its path. A grant
    // that followed the path would cover the other repository, whose instruction files
    // would reach the model.
    #[test]
    fn a_project_moved_inside_another_repository_stops_every_trusting_answer() {
        use std::os::unix::fs::symlink;
        let (_dir, paths, fs) = project();
        let root = paths.project_root.clone();
        let other = paths.home.join("other");
        fs::create_dir_all(other.join(".git")).unwrap();
        fs::write(other.join("CLAUDE.md"), "CANARY-OTHER").unwrap();
        fs::write(root.join("CLAUDE.md"), "CANARY-PROJECT").unwrap();
        let rules = folder_rules(&paths, &fs);
        assert_eq!(offered(&paths, &rules).marked, Some(0));
        fs::rename(&root, other.join("x")).unwrap();
        symlink(&other, &root).unwrap();
        every_trusting_answer_stops(&paths, &root, &rules);
        assert!(!paths.fusor_dir.join("trust.json").exists());
    }

    // Ruling m1: whether the write will work is not guessed at. A read-only trust file
    // in the person's own directory is replaced by the rename, and a write that fails
    // says so.
    #[test]
    fn a_read_only_trust_file_is_offered_row_1_and_the_outcome_is_said_as_it_was() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, paths, fs) = project();
        let root = &paths.project_root;
        let rules = folder_rules(&paths, &fs);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&paths.fusor_dir)
            .unwrap();
        let file = paths.fusor_dir.join("trust.json");
        fs::write(&file, "{}").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400)).unwrap();
        let q = offered(&paths, &rules);
        assert_eq!(q.rows[0].not_offered, None);
        assert_eq!(q.marked, Some(0));
        let (first, record) = row_one(&paths, root, &mut store(&paths), false, &rules);
        assert_eq!(first.trust, "remembered");
        assert_eq!(first.notes, [TrustAnswer::Remember.line(root)]);
        assert_eq!(record, Some(BTreeSet::new()));

        // A home that cannot be written: still offered, and the answer says what happened.
        let mut store = store(&paths);
        store.forget(root).unwrap();
        fs::remove_file(paths.fusor_dir.join("trust.lock")).unwrap();
        fs::set_permissions(&paths.fusor_dir, fs::Permissions::from_mode(0o500)).unwrap();
        assert_eq!(offered(&paths, &rules).rows[0].not_offered, None);
        let (first, record) = row_one(&paths, root, &mut store, false, &rules);
        fs::set_permissions(&paths.fusor_dir, fs::Permissions::from_mode(0o700)).unwrap();
        // Root writes where the mode says no one may.
        if record.is_some() {
            assert_eq!((me(), first.trust.as_str()), (0, "remembered"));
        } else {
            assert_eq!(first.trust, "this session");
            let lock = paths.fusor_dir.join("trust.lock");
            assert_eq!(
                first.notes,
                [
                    format!(
                        "Not remembered: {}: Permission denied (os error 13).",
                        lock.display()
                    ),
                    TrustAnswer::Session.line(root),
                ]
            );
        }
    }

    // Ruling M2: what is recorded is the folder the question drew, or nothing.
    #[test]
    fn a_folder_swapped_while_the_question_was_up_is_not_remembered() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let changed = |root: &Path| {
            [
                "Not remembered: this folder changed while the question was up.".to_owned(),
                TrustAnswer::Session.line(root),
            ]
        };
        let trust_file = |paths: &ConfigPaths| fs::read(paths.fusor_dir.join("trust.json")).ok();

        // The project is moved away and a link to another repository takes its path:
        // the launch stops, whichever row trusts.
        let (_dir, paths, fs) = project();
        let root = paths.project_root.clone();
        let other = paths.home.join("other");
        fs::create_dir_all(other.join(".claude")).unwrap();
        fs::write(other.join(LOCAL), READ).unwrap();
        let rules = folder_rules(&paths, &fs);
        assert_eq!(offered(&paths, &rules).marked, Some(0));
        fs::rename(&root, paths.home.join("moved")).unwrap();
        symlink(&other, &root).unwrap();
        every_trusting_answer_stops(&paths, &root, &rules);
        assert_eq!(trust_file(&paths), None);
        assert!(store(&paths).lookup(&other).rules().is_none());

        // The launch's own path was a link, and now leads to the other repository.
        let (_dir, mut paths, fs) = project();
        let root = paths.project_root.clone();
        let other = paths.home.join("other");
        fs::create_dir(&other).unwrap();
        let link = paths.home.join("link");
        symlink(&root, &link).unwrap();
        paths.project_root = link.clone();
        let rules = folder_rules(&paths, &fs);
        fs::remove_file(&link).unwrap();
        symlink(&other, &link).unwrap();
        every_trusting_answer_stops(&paths, &root, &rules);
        assert_eq!(trust_file(&paths), None);

        // The same folder, opened to everyone while the question was up; then one that
        // became another user's, as far as this process is told.
        let (_dir, paths, fs) = project();
        let root = paths.project_root.clone();
        let rules = folder_rules(&paths, &fs);
        fs::set_permissions(&root, fs::Permissions::from_mode(0o777)).unwrap();
        let (first, _) = row_one(&paths, &root, &mut store(&paths), false, &rules);
        assert_eq!(first.notes, changed(&root));
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        let mut asking = store(&paths);
        let another = Remember {
            store: &mut asking,
            euid: me() + 1,
            replace: false,
        };
        let answer = after(Answer::Row(0))
            .finish(&root, &root, Some(another), || {
                accept(&paths, &fs, Some(&rules))
            })
            .unwrap();
        assert_eq!(answer.first_run(&root).notes, changed(&root));
        assert_eq!(trust_file(&paths), None);

        // Nothing changed: the record is under the path drawn, letter for letter.
        let (first, record) = row_one(&paths, &root, &mut store(&paths), false, &rules);
        assert_eq!(first.trust, "remembered");
        assert_eq!(record, Some(BTreeSet::new()));
        let doc: serde_json::Value = serde_json::from_slice(&trust_file(&paths).unwrap()).unwrap();
        let keys: Vec<_> = doc["folders"].as_object().unwrap().keys().collect();
        assert_eq!(keys, [root.to_str().unwrap()]);
    }

    // Ruling J1.
    #[test]
    fn row_1_of_the_change_question_does_not_bring_back_a_folder_forgotten_meanwhile() {
        let (_dir, paths, fs) = project();
        let root = paths.project_root.clone();
        save(&paths, &rules_in("{}"));
        fs::write(root.join(LOCAL), READ).unwrap();
        let (rules, _) = changed(&paths, &fs);
        let mut asking = store(&paths);
        // `fusor trust --forget` in another terminal.
        assert!(store(&paths).forget(&root).unwrap().removed);
        let before = fs::read(paths.fusor_dir.join("trust.json")).unwrap();
        let (first, record) = row_one(&paths, &root, &mut asking, true, &rules);
        assert_eq!(first.trust, "this session");
        assert_eq!(
            first.notes,
            [
                "Not remembered: this folder was forgotten while the question was up.".to_owned(),
                TrustAnswer::Session.line(&root),
            ]
        );
        assert_eq!(record, None);
        assert_eq!(
            fs::read(paths.fusor_dir.join("trust.json")).unwrap(),
            before
        );
        // The first question's row 1 makes the record of a folder never remembered.
        let (first, record) = row_one(&paths, &root, &mut asking, false, &rules);
        assert_eq!(first.trust, "remembered");
        assert_eq!(record, Some(rules.counted()));
    }

    // Ruling m3: the record is narrowed under the path it is stored under.
    #[test]
    fn the_launch_check_narrows_the_record_of_a_folder_reached_through_a_link() {
        use std::os::unix::fs::symlink;
        let (_dir, mut paths, fs) = project();
        let root = paths.project_root.clone();
        save(
            &paths,
            &rules_in(r#"{"permissions":{"allow":["Read","Bash"]}}"#),
        );
        fs::write(root.join(LOCAL), READ).unwrap();
        let link = paths.home.join("link");
        symlink(&root, &link).unwrap();
        paths.project_root = link;
        let t = ready(chat(&paths, &fs));
        assert_eq!(t.accepted.unwrap().rules, rules_in(READ).counted());
        assert_eq!(
            store(&paths).lookup(&root).rules(),
            Some(&rules_in(READ).counted())
        );
    }

    /// Forgets the folder, as another process would, when the launch check reads it.
    struct Forgetting<'a>(&'a ConfigPaths, std::cell::Cell<bool>);

    impl ReadFs for Forgetting<'_> {
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            if !self.1.replace(true) {
                let root = &self.0.project_root;
                assert!(store(self.0).forget(root).unwrap().removed);
            }
            fs::read(path)
        }
        fn exists(&self, path: &Path) -> bool {
            path.exists()
        }
        fn read_dir(&self, _: &Path) -> io::Result<Vec<PathBuf>> {
            unreachable!()
        }
        fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
            path.canonicalize()
        }
    }

    // Ruling m3: the launch check's write is `narrow`, which only removes.
    #[test]
    fn a_folder_forgotten_between_the_lookup_and_the_narrowing_stays_forgotten() {
        let (_dir, paths, _) = project();
        let root = &paths.project_root;
        save(
            &paths,
            &rules_in(r#"{"permissions":{"allow":["Read","Bash"]}}"#),
        );
        fs::write(root.join(LOCAL), READ).unwrap();
        let forgetting = Forgetting(&paths, std::cell::Cell::new(false));
        // This launch goes on with what it found; the next one asks.
        let t = ready(chat(&paths, &forgetting));
        assert!(forgetting.1.get());
        assert_eq!(t.accepted.unwrap().rules, rules_in(READ).counted());
        let doc: serde_json::Value =
            serde_json::from_slice(&fs::read(paths.fusor_dir.join("trust.json")).unwrap()).unwrap();
        assert_eq!(doc.get("folders"), None, "{doc}");
        assert!(matches!(chat(&paths, &paths_fs()), Check::First));
    }

    fn paths_fs() -> fusor_config::StdFs {
        fusor_config::StdFs::new(&Default::default())
    }

    // Ruling m4: in the home directory `fusor trust` and `--trust` are refused, so the
    // line names neither.
    #[test]
    fn print_mode_in_a_folder_too_broad_to_trust_names_only_what_works() {
        let home = Path::new("/Users/you");
        let line = not_trusted_line(home, true);
        assert_eq!(
            line,
            "fusor: /Users/you is not trusted, and -p never asks. Fusor never trusts /Users/you \
             itself, since that would cover everything below it. Pass --no-trust to run without \
             the folder's files, or start fusor in a project folder."
        );
        assert!(!line.contains("fusor trust") && !line.contains("pass --trust"));
        assert_eq!(
            not_trusted_line(&home.join("src/app"), false),
            "fusor: /Users/you/src/app is not trusted, and -p never asks. Run fusor trust once, \
             or pass --trust for this run, or --no-trust to run without the folder's files."
        );
    }

    // A cut row that holds a wildcard says so: the wildcard may be in the part not shown.
    #[test]
    fn a_cut_rule_with_a_wildcard_is_not_mistaken_for_a_cut_exact_command() {
        let long = "a".repeat(90);
        let q = with_allow(&[
            format!("Bash({long} *)"),
            format!("Bash({long} b)"),
            format!("Bash({long} *cd)"),
            "Bash(ls *)".into(),
        ]);
        let text = q.text.join("\n");
        let cut = format!("Bash({}…", "a".repeat(75));
        // Broad rules are drawn first; two cut differently are still told apart.
        assert!(
            text.contains(&format!("{cut} (+18 more, with a wildcard)")),
            "{text}"
        );
        assert!(
            text.contains(&format!("{cut} (+20 more, with a wildcard)")),
            "{text}"
        );
        assert!(text.contains(&format!("{cut} (+18 more) ")), "{text}");
        // A rule shown whole needs no note: its wildcard is on screen.
        assert!(text.contains("  allow rule        Bash(ls *)  "), "{text}");
        assert_eq!(text.matches("with a wildcard").count(), 2);
    }
}
