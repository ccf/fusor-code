//! The decision for one tool call.

use std::collections::HashMap;
use std::fmt::Debug;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use fusor_config::PermissionSettings;
use fusor_protocol::{AskClass, Decision};
use serde_json::Value;

use crate::denied::{denied_class, git_args, is_denied_tool};
use crate::lexer::lex;
use crate::paths::{
    ComponentGlob, FOLDS, ListedScan, NamesBelow, Place, configured_remotes, count_fs_call,
    embedded_git_dir, expand_braces, expand_home, file_negates_secret, fold_path, forms,
    glob_may_hit_secret, global_excludes, has_broken_link, has_glob, has_unresolved_link,
    holds_secret, hooks_paths, is_secret_path, looks_like_git_dir, names_protected, negates_ignore,
    normalize, path_work, resolve, scan_for_listed, scan_for_secrets,
};
use crate::readonly::{grep_recurses, harmless_prefix, is_read_only};
use crate::rule::{Rule, RuleError, RuleKind, parse_rule};
use crate::shell::{
    ListOp, SHELLS, SimpleCommand, Strip, args_from_stdin, basename, command_candidates,
    has_expansion, is_dynamic, is_short_cluster, nested_scripts, reads_script_from_stdin,
    shell_args, split_commands_marked, strip_wrappers, too_many_candidates,
};
use crate::worker::{LEAD_TOOLS, WORKER_TOOLS, WorkerCx, WorkerLimits, is_toolchain_secret};

/// Prefixed to the reason when an unattended run turns an Ask into a Deny.
pub const UNATTENDED_PREFIX: &str = "no one can approve this in an unattended run; do not retry: ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionMode {
    Default,
    AcceptEdits,
    Plan,
    /// As `Default`, except that an unattended run keeps a reviewable ask as an Ask, for
    /// the reviewer to answer, and still denies a person ask (Rulings S1 and S2).
    Auto,
    DontAsk,
    BypassPermissions,
}

impl PermissionMode {
    /// Parses a mode name, ignoring ASCII case but not whitespace. `manual` is `default`.
    pub fn parse(s: &str) -> Option<Self> {
        let modes = [
            ("default", Self::Default),
            ("manual", Self::Default),
            ("acceptedits", Self::AcceptEdits),
            ("plan", Self::Plan),
            ("auto", Self::Auto),
            ("dontask", Self::DontAsk),
            ("bypasspermissions", Self::BypassPermissions),
        ];
        modes
            .into_iter()
            .find(|(name, _)| s.eq_ignore_ascii_case(name))
            .map(|(_, m)| m)
    }

    /// The mode's name as settings and `--permission-mode` write it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::Auto => "auto",
            Self::DontAsk => "dontAsk",
            Self::BypassPermissions => "bypassPermissions",
        }
    }

    /// The mode a setting names, or `Default` when it is unset or not a mode.
    pub fn from_setting(s: Option<&str>) -> Self {
        s.and_then(Self::parse).unwrap_or(Self::Default)
    }
}

/// The paths a session's `.fusorignore` lists (Rulings S12 and S13), as the policy asks about
/// them. Every reader the policy judges (`Read`, `Grep`, `Glob`, `Edit`, `Write` and Bash's
/// path operands) is denied a path for which this is true, in every mode.
pub trait IgnoredPaths: Send + Sync + Debug {
    /// Whether the absolute path `abs` is listed. The policy asks about each path both as
    /// written and with its links resolved; an implementation errs toward true.
    fn is_ignored(&self, abs: &Path) -> bool;

    /// Whether no path at all is listed, so a glob need not be expanded to check it. An
    /// implementation that cannot tell answers false.
    fn lists_nothing(&self) -> bool {
        false
    }
}

/// Rules, mode and the paths the policy needs. Rules that do not parse are left out of the
/// lists and recorded in `invalid_rules`, so the caller can report them.
#[derive(Debug, Clone)]
pub struct Policy {
    pub deny: Vec<Rule>,
    pub ask: Vec<Rule>,
    pub allow: Vec<Rule>,
    pub mode: PermissionMode,
    pub unattended: bool,
    pub project_root: PathBuf,
    pub home: PathBuf,
    /// The resolved `ConfigPaths.fusor_dir`, so `FUSOR_HOME` moves the trust file with it.
    pub fusor_dir: PathBuf,
    /// Rules that did not parse, deny list first, then ask, then allow.
    pub invalid_rules: Vec<RuleError>,
    /// Set for a sidekick: its path limits (Ruling 15, [`Policy::for_worker`]).
    pub worker: Option<WorkerLimits>,
    /// Directories that count as inside the project root, for allow rules and
    /// `acceptEdits`; M0's protected names apply relative to each (Ruling 42).
    pub extra_write_roots: Vec<PathBuf>,
    /// The tasks root. For a lead, a git command that runs in it needs a person, whatever
    /// `extra_write_roots` holds (Ruling 79).
    pub tasks_dir: Option<PathBuf>,
    /// The session's `.fusorignore` matcher, which [`crate::PolicyOverlay::apply`] copies
    /// in: a path it lists is denied to every reader, whatever the rules and the mode.
    pub ignored: Option<Arc<dyn IgnoredPaths>>,
}

/// Hand-written because the derive cannot compare a trait object: two policies are equal
/// when every other field is, and they hold the same matcher (the same `Arc`) or none. A
/// matcher is the session's one shared object, so pointer identity is what "the same"
/// means for it.
impl PartialEq for Policy {
    fn eq(&self, other: &Self) -> bool {
        let same_ignored = match (&self.ignored, &other.ignored) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        same_ignored
            && self.deny == other.deny
            && self.ask == other.ask
            && self.allow == other.allow
            && self.mode == other.mode
            && self.unattended == other.unattended
            && self.project_root == other.project_root
            && self.home == other.home
            && self.fusor_dir == other.fusor_dir
            && self.invalid_rules == other.invalid_rules
            && self.worker == other.worker
            && self.extra_write_roots == other.extra_write_roots
            && self.tasks_dir == other.tasks_dir
    }
}

impl Eq for Policy {}

impl Policy {
    pub fn from_settings(
        p: &PermissionSettings,
        mode: PermissionMode,
        unattended: bool,
        project_root: &Path,
        home: &Path,
        fusor_dir: &Path,
    ) -> Self {
        let mut invalid_rules = Vec::new();
        let mut parse = |rules: &[(String, fusor_config::RuleOrigin)]| {
            let mut parsed = Vec::new();
            for (text, origin) in rules {
                match parse_rule(text, origin.clone()) {
                    Ok(rule) => parsed.push(rule),
                    Err(e) => invalid_rules.push(e),
                }
            }
            parsed
        };
        let (deny, ask, allow) = (parse(&p.deny), parse(&p.ask), parse(&p.allow));
        Self {
            deny,
            ask,
            allow,
            invalid_rules,
            mode,
            unattended,
            project_root: project_root.to_path_buf(),
            home: home.to_path_buf(),
            fusor_dir: fusor_dir.to_path_buf(),
            worker: None,
            extra_write_roots: Vec::new(),
            tasks_dir: None,
            ignored: None,
        }
    }

    /// A policy with no rules, for struct literals outside the crate
    /// (`Policy { allow, ..Policy::new(..) }`).
    pub fn new(
        mode: PermissionMode,
        unattended: bool,
        project_root: &Path,
        home: &Path,
        fusor_dir: &Path,
    ) -> Self {
        Self::from_settings(
            &PermissionSettings::default(),
            mode,
            unattended,
            project_root,
            home,
            fusor_dir,
        )
    }

    fn rules(&self, kind: RuleKind) -> &[Rule] {
        match kind {
            RuleKind::Allow => &self.allow,
            RuleKind::Ask => &self.ask,
            RuleKind::Deny => &self.deny,
        }
    }
}

/// A policy with its anchor paths resolved once per call, in both their written and
/// symlink-resolved forms.
struct Ctx<'a> {
    p: &'a Policy,
    homes: Vec<PathBuf>,
    fusor_dirs: Vec<PathBuf>,
    roots: Vec<PathBuf>,
    /// The `core.hooksPath` directories, in all their forms.
    hooks: Vec<PathBuf>,
    /// A worker's limits, resolved.
    worker: Option<WorkerCx>,
    /// The tasks root, in all its forms; empty for a worker, whose own limits cover it.
    tasks: Vec<PathBuf>,
    /// The extra write roots alone (a takeover's `work/`), in all their forms.
    extra: Vec<PathBuf>,
    /// The entries and matching work the call's glob expansions for the `.fusorignore`
    /// check have done so far.
    glob_spent: std::cell::Cell<GlobBudget>,
    /// The work and the directory entries the call's protected-path check has charged so
    /// far ([`Self::charge_protected`]), and the most work it may do.
    protect_work: std::cell::Cell<usize>,
    protect_entries: std::cell::Cell<usize>,
    protect_bound: usize,
    /// [`path_work`] when the protected-path check last charged, and how deeply its
    /// parts are running ([`Self::protected_work`]).
    protect_mark: std::cell::Cell<usize>,
    protect_depth: std::cell::Cell<usize>,
    /// The paths the protected-path check has resolved in this call.
    places: std::cell::RefCell<HashMap<PathBuf, std::rc::Rc<Place>>>,
    /// The matching work its glob expansions have done so far, against [`GLOB_WORK`].
    protect_matching: std::cell::Cell<usize>,
    /// The answers the protected-path check has given in this call, by glob pattern (and
    /// whether the leading-dot rule held) and by directory: both parsers' readings of a
    /// line name the same targets, and a repeat costs nothing.
    globs_protected: std::cell::RefCell<HashMap<(PathBuf, bool), bool>>,
    dirs_protected: std::cell::RefCell<HashMap<PathBuf, bool>>,
}

impl<'a> Ctx<'a> {
    fn new(p: &'a Policy) -> Self {
        Self {
            p,
            homes: forms(&p.home),
            fusor_dirs: forms(&p.fusor_dir),
            roots: std::iter::once(&p.project_root)
                .chain(&p.extra_write_roots)
                .flat_map(|r| forms(r))
                .collect(),
            hooks: hooks_paths(&p.project_root, &p.home)
                .iter()
                .flat_map(|h| forms(h))
                .collect(),
            worker: WorkerCx::new(p),
            tasks: match (&p.worker, &p.tasks_dir) {
                (None, Some(t)) => forms(t),
                _ => Vec::new(),
            },
            extra: p.extra_write_roots.iter().flat_map(|r| forms(r)).collect(),
            glob_spent: std::cell::Cell::default(),
            protect_work: std::cell::Cell::default(),
            protect_entries: std::cell::Cell::default(),
            protect_bound: PROTECT_CALL_WORK,
            protect_mark: std::cell::Cell::default(),
            protect_depth: std::cell::Cell::default(),
            places: std::cell::RefCell::default(),
            protect_matching: std::cell::Cell::default(),
            globs_protected: std::cell::RefCell::default(),
            dirs_protected: std::cell::RefCell::default(),
        }
    }

    /// For a lead, whether a write to `path` lands in the tasks root outside every active
    /// write root: no lead flow needs one, so it needs a person in every mode, bypass
    /// included (review D1). A path through a link that cannot be resolved counts as
    /// outside the roots.
    fn writes_tasks_dir(&self, path: &Path) -> bool {
        let in_root = !has_unresolved_link(path)
            && forms(path)
                .iter()
                .all(|f| self.extra.iter().any(|r| f.starts_with(r)));
        self.in_tasks_dir(path) && !in_root
    }

    /// For a lead, whether `dir` lies in the tasks root, as written or with its links
    /// resolved.
    fn in_tasks_dir(&self, dir: &Path) -> bool {
        forms(dir)
            .iter()
            .any(|f| self.tasks.iter().any(|t| f.starts_with(t)))
    }

    /// Whether `path` (joined but not normalized) is a secret, read lexically and with its
    /// links resolved, `..` targets included, or a path `.fusorignore` lists. A link loop or
    /// unreadable link may hide one.
    fn secrecy(&self, path: &Path) -> Secrecy {
        let path_forms = forms(path);
        let secret = path_forms.iter().any(|f| {
            self.homes
                .iter()
                .any(|h| self.fusor_dirs.iter().any(|d| is_secret_path(f, h, d)))
        });
        if secret {
            Secrecy::Secret
        } else if self.forms_ignored(&path_forms) {
            Secrecy::Ignored
        } else if has_broken_link(path) {
            Secrecy::Unknown
        } else {
            Secrecy::Not
        }
    }

    /// Whether a glob pattern (joined but not normalized) may match a secret. The literal
    /// directories before the first glob are resolved through their links. A `..` after a
    /// glob climbs out of whatever the glob matched, which may be a link, so it is unknown.
    fn glob_secrecy(&self, pattern: &Path) -> Secrecy {
        let comps: Vec<Component> = pattern.components().collect();
        let first_glob = comps
            .iter()
            .position(|c| has_glob(&c.as_os_str().to_string_lossy()))
            .unwrap_or(comps.len());
        if comps[first_glob..].contains(&Component::ParentDir) {
            return Secrecy::Unknown;
        }
        let prefix: PathBuf = comps[..first_glob].iter().collect();
        let rest: PathBuf = comps[first_glob..].iter().collect();
        let hit = forms(&prefix).iter().any(|f| {
            self.homes.iter().any(|h| {
                self.fusor_dirs
                    .iter()
                    .any(|d| glob_may_hit_secret(&f.join(&rest), h, d))
            })
        });
        if hit {
            Secrecy::Secret
        } else if has_broken_link(&prefix) {
            Secrecy::Unknown
        } else {
            Secrecy::Not
        }
    }

    /// Whether `.fusorignore` lists `path` (joined but not normalized), as written or with
    /// its links resolved (Ruling S13).
    fn ignored(&self, path: &Path) -> bool {
        self.p.ignored.is_some() && self.forms_ignored(&forms(path))
    }

    /// Whether `.fusorignore` lists any of a path's `forms`.
    fn forms_ignored(&self, path_forms: &[PathBuf]) -> bool {
        self.p
            .ignored
            .as_ref()
            .is_some_and(|m| path_forms.iter().any(|f| m.is_ignored(f)))
    }

    /// Whether a glob operand (joined but not normalized) may name a path `.fusorignore`
    /// lists. Bash keeps a word that matches nothing as written, so the word itself is
    /// checked; then it is expanded against the file system as Bash would expand it, and
    /// each match checked. Broad: a component is read every way quoting could make it
    /// ([`ComponentGlob`]), components match ignoring case, `*` matches a leading dot, and
    /// a whole-component `**` matches one component as `*` does and also any depth of
    /// real directories, a superset of Bash with `globstar` off or on. A component with no wildcard in any reading names only
    /// itself (`[`, `a[b`). With nothing listed the file system is not read.
    fn glob_ignored(&self, pattern: &Path) -> Secrecy {
        if self.p.ignored.as_ref().is_none_or(|m| m.lists_nothing()) {
            return Secrecy::Not;
        }
        if self.ignored(pattern) {
            return Secrecy::Ignored;
        }
        let is_glob =
            |c: &Component| ComponentGlob::new(&c.as_os_str().to_string_lossy()).is_pattern();
        let comps: Vec<Component> = pattern.components().collect();
        let first_glob = comps.iter().position(is_glob).unwrap_or(comps.len());
        if first_glob == comps.len() {
            return Secrecy::Not;
        }
        if comps[first_glob..].contains(&Component::ParentDir) {
            return Secrecy::Unexpanded(Unchecked::Climbs);
        }
        let prefix: PathBuf = comps[..first_glob].iter().collect();
        let rest: Vec<String> = comps[first_glob..]
            .iter()
            .filter(|c| **c != Component::CurDir)
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        // Each operand has its own bound, and every operand of the call shares one more.
        let spent = self.glob_spent.get();
        let mut budget = GlobBudget {
            entry_limit: GLOB_ENTRIES.min(GLOB_CALL_ENTRIES.saturating_sub(spent.entries)),
            work_limit: GLOB_WORK.min(GLOB_CALL_WORK.saturating_sub(spent.work)),
            ..GlobBudget::default()
        };
        let found = self.expand_ignored(&prefix, &rest, true, &mut budget);
        self.glob_spent.set(GlobBudget {
            entries: spent.entries + budget.entries,
            work: spent.work.saturating_add(budget.work),
            ..spent
        });
        match found {
            Ok(Hit::Exact) => Secrecy::Ignored,
            Ok(Hit::Quoted) => Secrecy::Unexpanded(Unchecked::Quoting),
            Ok(Hit::None) => Secrecy::Not,
            Err(why) => Secrecy::Unexpanded(why),
        }
    }

    /// Whether any path `rest` matches below `dir` is listed, in the exact reading of
    /// every component so far (`exact`) or only in a broad one; `Err` when that cannot be
    /// known within the bound.
    fn expand_ignored(
        &self,
        dir: &Path,
        rest: &[String],
        exact: bool,
        budget: &mut GlobBudget,
    ) -> Result<Hit, Unchecked> {
        let Some((head, tail)) = rest.split_first() else {
            return Ok(match (self.ignored(dir), exact) {
                (false, _) => Hit::None,
                (true, true) => Hit::Exact,
                (true, false) => Hit::Quoted,
            });
        };
        let mut glob = ComponentGlob::new(head);
        let one_reading = !glob.has_bracket();
        if !glob.is_pattern() {
            return self.expand_ignored(&dir.join(head), tail, exact, budget);
        }
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            // A directory that is not there matches nothing; one that cannot be listed may.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(Hit::None);
            }
            Err(_) => return Err(Unchecked::Unlistable),
        };
        let any_depth = head == "**";
        let mut found = Hit::None;
        // `**` also matches no directory at all.
        if any_depth {
            found = self.expand_ignored(dir, tail, exact, budget)?;
            if found == Hit::Exact {
                return Ok(found);
            }
        }
        for entry in entries {
            let entry = entry.map_err(|_| Unchecked::Unlistable)?;
            budget.entries += 1;
            if budget.entries > budget.entry_limit {
                return Err(Unchecked::Bound);
            }
            let path = entry.path();
            let hit = if any_depth {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    // Any depth of real directories (globstar on). The `**` also matching
                    // no directory below covers this one as a single component.
                    self.expand_ignored(&path, rest, exact, budget)?
                } else if tail.is_empty() || path.is_dir() {
                    // One component, as `*` (globstar off): a file, or a link entered as
                    // `*/` enters it. Never deeper through a link, so a loop cannot run on.
                    self.expand_ignored(&path, tail, exact, budget)?
                } else {
                    Hit::None
                }
            } else {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let limit = budget.work_limit;
                let mut matches = |broad| {
                    glob.matches_within(&name, broad, &mut budget.work, limit)
                        .ok_or(Unchecked::Bound)
                };
                let exact_here = exact && matches(false)?;
                // With no `[`, every reading is the exact one.
                if !exact_here && ((exact && one_reading) || !matches(true)?) {
                    continue;
                }
                let exact = exact_here;
                if tail.is_empty() || path.is_dir() {
                    self.expand_ignored(&path, tail, exact, budget)?
                } else {
                    Hit::None
                }
            };
            if hit == Hit::Exact {
                return Ok(hit);
            }
            found = found.max(hit);
        }
        Ok(found)
    }

    /// Whether a bounded scan of `dir` finds a secret-looking file, a link out of the
    /// tree, or more than it can check.
    fn scan_for_secrets(&self, dir: &Path, hidden: bool, follow: bool) -> bool {
        scan_for_secrets(dir, hidden, follow, &|f| {
            self.homes
                .iter()
                .any(|h| self.fusor_dirs.iter().any(|d| is_secret_path(f, h, d)))
        })
    }

    /// Whether a recursive read of `dir` may reach a path `.fusorignore` lists: `dir` is
    /// listed, or a bounded scan below it finds a listed path or cannot finish (Rulings S1
    /// and S13). With nothing listed the file system is not read.
    fn listed_below(&self, dir: &Path) -> ListedScan {
        let Some(m) = self.p.ignored.as_ref().filter(|m| !m.lists_nothing()) else {
            return ListedScan::Clear;
        };
        if self.ignored(dir) {
            return ListedScan::Found;
        }
        scan_for_listed(dir, &|f| m.is_ignored(f))
    }

    /// The first of `dirs` a recursive read of which may reach a listed path, and the
    /// reason that makes it a person ask, for the command `c`.
    fn listed_ask(&self, c: &SimpleCommand, dirs: &[PathBuf], how: &str) -> Option<String> {
        let mut seen = std::collections::HashSet::new();
        dirs.iter()
            .filter(|d| seen.insert(normalize(d)))
            .find_map(|d| match self.listed_below(d) {
                ListedScan::Clear => None,
                ListedScan::Found => Some(format!(
                    "`{}` reads {} {how}, which holds a path listed in .fusorignore",
                    show(c),
                    d.display()
                )),
                ListedScan::Unfinished => Some(format!(
                    "`{}` reads {} {how}, and whether it holds a path listed in .fusorignore \
                     could not be checked (too deep, too large, unreadable, or a link out of it)",
                    show(c),
                    d.display()
                )),
            })
    }

    /// Whether an ignore file with a `!` line that may re-include a secret applies to
    /// `dir`: in `dir` or any directory above it, in `.git/info/exclude` of a repository
    /// above it, or in the user's global excludes file. `rg` and `ag` may then read hidden
    /// files there.
    fn ignore_negated_above(&self, dir: &Path) -> bool {
        let dir = normalize(dir);
        dir.ancestors()
            .any(|a| negates_ignore(a) || file_negates_secret(&a.join(".git/info/exclude")))
            || global_excludes(&self.p.home)
                .iter()
                .any(|f| file_negates_secret(f))
    }

    /// Whether `dir` is, or holds, a secret under home or the Fusor directory.
    fn holds_secret(&self, dir: &Path) -> bool {
        forms(dir).iter().any(|f| {
            self.homes
                .iter()
                .any(|h| self.fusor_dirs.iter().any(|d| holds_secret(f, h, d)))
        }) || has_broken_link(dir)
    }

    /// Whether writing `path` (joined but not normalized) changes a protected path. Its
    /// resolution is charged against the call's bound; past it, it counts as protected.
    fn is_protected(&self, path: &Path) -> bool {
        self.protected_work(|| {
            let place = self.place(path);
            !self.charge_protected(0) || self.place_protected(&place)
        })
    }

    /// `path` resolved, once per call: a literal target is checked by both parsers'
    /// readings and by more than one rule.
    fn place(&self, path: &Path) -> std::rc::Rc<Place> {
        if let Some(place) = self.places.borrow().get(path) {
            return place.clone();
        }
        let place = std::rc::Rc::new(Place::new(path));
        self.places
            .borrow_mut()
            .insert(path.to_path_buf(), place.clone());
        place
    }

    /// Runs `check`, a part of the protected-path check, so that every file-system call
    /// it makes is charged ([`Self::charge_protected`]): what it does after its last
    /// charge is charged when the outermost part returns, against later checks.
    fn protected_work<T>(&self, check: impl FnOnce() -> T) -> T {
        let depth = self.protect_depth.get();
        if depth == 0 {
            self.protect_mark.set(path_work());
        }
        self.protect_depth.set(depth + 1);
        let out = check();
        self.protect_depth.set(depth);
        if depth == 0 {
            self.charge_protected(0);
        }
        out
    }

    /// Charges against the bounds every target and working directory of the call shares
    /// the work the protected-path check has done since it last charged: the path
    /// components its file-system calls passed ([`path_work`]: the kernel walks each),
    /// and `entries` directory entries read, [`ENTRY_WORK`] each. False once the call is
    /// past [`PROTECT_CALL_WORK`], or past [`PROTECT_CALL_ENTRIES`] entries.
    fn charge_protected(&self, entries: usize) -> bool {
        let now = path_work();
        let walked = now.saturating_sub(self.protect_mark.replace(now));
        let work = self
            .protect_work
            .get()
            .saturating_add(walked)
            .saturating_add(entries.saturating_mul(ENTRY_WORK));
        self.protect_work.set(work);
        let read = self.protect_entries.get().saturating_add(entries);
        self.protect_entries.set(read);
        work <= self.protect_bound && read <= PROTECT_CALL_ENTRIES
    }

    /// [`Self::is_protected`] of a resolved place: it reads nothing more, except whether
    /// a `config` entry sits beside a `HEAD`.
    fn place_protected(&self, place: &Place) -> bool {
        if place.unresolved() {
            return true;
        }
        let forms = place.forms();
        forms
            .iter()
            .enumerate()
            .any(|(i, f)| place.in_git_dir(i, f))
            || place.names_hit.unwrap_or_else(|| {
                forms
                    .iter()
                    .any(|f| names_protected(f, &self.roots, &self.fusor_dirs, &self.hooks))
            })
    }

    /// Whether a glob write target (joined but not normalized) reaches a protected path as
    /// Bash expands it: each match on the file system is checked as a literal target is,
    /// itself and the protected entries directly in it. Read broadly ([`ComponentGlob`]),
    /// ignoring case; a leading `.` is matched only by a leading `.` where `dot_rule`
    /// holds. A pattern that matches nothing is passed on as written, and that word is
    /// checked as a literal target already. A `..` after a glob, a directory that cannot
    /// be listed, or passing the call's bound ([`Self::charge_protected`]) count as
    /// reaching one.
    fn glob_protected(&self, pattern: &Path, dot_rule: bool) -> bool {
        let key = (pattern.to_path_buf(), dot_rule);
        if let Some(&known) = self.globs_protected.borrow().get(&key) {
            return known;
        }
        let protected = self.protected_work(|| self.expand_glob_protected(pattern, dot_rule));
        self.globs_protected.borrow_mut().insert(key, protected);
        protected
    }

    fn expand_glob_protected(&self, pattern: &Path, dot_rule: bool) -> bool {
        let comps: Vec<Component> = pattern.components().collect();
        let is_glob = |c: &Component| has_glob(&c.as_os_str().to_string_lossy());
        let Some(first) = comps.iter().position(is_glob) else {
            return self.is_protected(pattern) || self.dir_holds_protected(pattern);
        };
        if comps[first..].contains(&Component::ParentDir) {
            return true;
        }
        let prefix: PathBuf = comps[..first].iter().collect();
        let rest: Vec<String> = comps[first..]
            .iter()
            .filter(|c| **c != Component::CurDir)
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let prefix = self.place(&prefix);
        if !self.charge_protected(0) {
            return true;
        }
        self.expand_protected(&prefix, &rest, None, dot_rule)
            .unwrap_or(true)
    }

    /// Whether some path `rest` matches below `dir` is protected; `None` when that cannot
    /// be known within the bound. `kind` is `dir`'s file type, when its listing told.
    fn expand_protected(
        &self,
        dir: &Place,
        rest: &[String],
        kind: Option<std::fs::FileType>,
        dot_rule: bool,
    ) -> Option<bool> {
        let Some((head, tail)) = rest.split_first() else {
            // Only a directory, or a link that may lead to one, holds entries.
            let listable = kind.is_none_or(|k| k.is_dir() || k.is_symlink());
            return Some(
                self.place_protected(dir) || (listable && self.place_holds_protected(dir)),
            );
        };
        if !has_glob(head) {
            let name = std::ffi::OsStr::new(head);
            let next = self.entry(dir, name, None)?;
            return self.expand_protected(&next, tail, None, dot_rule);
        }
        count_fs_call(dir.written());
        let list = match std::fs::read_dir(dir.written()) {
            Ok(list) => list,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Some(false);
            }
            Err(_) => return None,
        };
        if !self.charge_protected(0) {
            return None;
        }
        let mut glob = ComponentGlob::new(head);
        for entry in list {
            let entry = entry.ok()?;
            if !self.charge_protected(1) {
                return None;
            }
            let name = entry.file_name();
            let text = name.to_string_lossy();
            if dot_rule && text.starts_with('.') && !head.starts_with('.') {
                continue;
            }
            // The matching work is counted against the call's bound too.
            let mut work = self.protect_matching.get();
            let matched = glob.matches_within(&text, true, &mut work, GLOB_WORK);
            self.protect_matching.set(work);
            if !matched? {
                continue;
            }
            let kind = entry.file_type().ok();
            let next = self.entry(dir, &name, kind.map(|k| k.is_symlink()))?;
            let enters = || match kind {
                Some(k) if k.is_dir() => true,
                Some(k) if !k.is_symlink() => false,
                _ => {
                    let path = entry.path();
                    count_fs_call(&path);
                    path.is_dir()
                }
            };
            if (tail.is_empty() || enters())
                && self.expand_protected(&next, tail, kind, dot_rule)?
            {
                return Some(true);
            }
        }
        Some(false)
    }

    /// The entry `name` below `dir`, resolved; a link is resolved in full. `None` once
    /// the call is past its bound.
    /// Its names are judged from `dir`'s [`NamesBelow`], so the entry's own name is all
    /// that is read.
    fn entry(&self, dir: &Place, name: &std::ffi::OsStr, link: Option<bool>) -> Option<Place> {
        let place = match dir.child(name, link) {
            Some(mut place) => {
                if !place.unresolved() {
                    let below = dir.names_below(|f| {
                        NamesBelow::new(f, &self.roots, &self.fusor_dirs, &self.hooks)
                    });
                    place.names_hit = below
                        .iter()
                        .try_fold(false, |hit, b| Some(hit || b.as_ref()?.protects(name)?));
                }
                place
            }
            None => Place::new(&dir.written().join(name)),
        };
        self.charge_protected(0).then_some(place)
    }

    /// Whether `dir` is a directory that directly holds a protected entry (other than
    /// `.git`, which `checkout` and `restore` do not write) or a `core.hooksPath`
    /// directory: writing all of it writes those. Its walk and each entry read are
    /// charged against the call's bound ([`Self::charge_protected`]); past it, the
    /// directory counts as holding one.
    fn dir_holds_protected(&self, dir: &Path) -> bool {
        if let Some(&known) = self.dirs_protected.borrow().get(dir) {
            return known;
        }
        self.protected_work(|| {
            let place = self.place(dir);
            !self.charge_protected(0) || self.place_holds_protected(&place)
        })
    }

    fn place_holds_protected(&self, dir: &Place) -> bool {
        if let Some(&known) = self.dirs_protected.borrow().get(dir.written()) {
            return known;
        }
        let holds = self.read_dir_protected(dir);
        self.dirs_protected
            .borrow_mut()
            .insert(dir.written().to_path_buf(), holds);
        holds
    }

    /// Each entry costs a file-system call or two whatever `dir`'s depth: it is judged
    /// from `dir`'s resolution ([`Place::child`]), and only an entry that is a link is
    /// resolved in full, charged by its walk.
    fn read_dir_protected(&self, dir: &Place) -> bool {
        count_fs_call(dir.written());
        let Ok(entries) = std::fs::read_dir(dir.written()) else {
            return false;
        };
        if !self.charge_protected(0) {
            return true;
        }
        let dir_forms = dir.forms();
        self.hooks.iter().any(|h| {
            dir_forms.iter().any(|d| {
                FOLDS
                    .iter()
                    .any(|&g| fold_path(h, g).starts_with(fold_path(d, g)))
            })
        }) || entries.flatten().any(|e| {
            if !self.charge_protected(1) {
                return true;
            }
            let name = e.file_name();
            if name == ".git" {
                return false;
            }
            let link = e.file_type().ok().map(|k| k.is_symlink());
            self.entry(dir, &name, link)
                .is_none_or(|place| self.place_protected(&place))
        })
    }

    /// The first directory git may discover as a repository it was not meant to find,
    /// walking up from `dir` to the project root (or `dir` alone outside the project).
    fn embedded_repo(&self, dir: &Path) -> Option<PathBuf> {
        let written = normalize(dir);
        let root = self.roots.iter().find(|r| written.starts_with(r));
        let lexical = written
            .ancestors()
            .take_while(|d| *d == written || root.is_some_and(|r| d.starts_with(r)))
            .find(|d| embedded_git_dir(d, root.is_some_and(|r| *d == r.as_path())))
            .map(Path::to_path_buf);
        lexical.or_else(|| self.resolved_repo(dir))
    }

    /// git chdirs into a directory and walks up from where it really is, links resolved:
    /// the walk is repeated on `dir`'s canonical path, bounded by the canonical project
    /// root. A directory that does not exist is checked elsewhere; one that cannot be
    /// resolved, or that resolves outside the project, is returned as the problem.
    fn resolved_repo(&self, dir: &Path) -> Option<PathBuf> {
        if std::fs::symlink_metadata(dir).is_err() {
            return None;
        }
        let Ok(real) = std::fs::canonicalize(dir) else {
            return Some(dir.to_path_buf());
        };
        let Ok(root) = std::fs::canonicalize(&self.p.project_root) else {
            return Some(real);
        };
        if !real.starts_with(&root) {
            return Some(real);
        }
        real.ancestors()
            .take_while(|d| d.starts_with(&root))
            .find(|d| embedded_git_dir(d, *d == root))
            .map(Path::to_path_buf)
    }

    fn inside_root(&self, path: &Path) -> bool {
        !has_unresolved_link(path)
            && forms(path)
                .iter()
                .all(|f| self.roots.iter().any(|r| f.starts_with(r)))
    }
}

/// Whether a path names a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Secrecy {
    Not,
    /// A glob's expansion could not settle the `.fusorignore` check, for the reason
    /// given. It may name a listed path.
    Unexpanded(Unchecked),
    /// It passes through a link loop or an unreadable link, or a glob climbs out of a
    /// match with `..`: it may name a secret.
    Unknown,
    /// `.fusorignore` lists it (Ruling S13): denied in every mode, as a secret is.
    Ignored,
    Secret,
}

/// The most directory entries one glob operand's expansion reads for the `.fusorignore`
/// check before it counts as unknown.
const GLOB_ENTRIES: usize = 20_000;

/// The most matching work, in the steps [`ComponentGlob::matches_within`] counts, one glob
/// operand's expansion does for the `.fusorignore` check before it counts as unknown.
/// The steps are real ones, so this bounds the check's time per operand.
const GLOB_WORK: usize = 20_000_000;

/// The most directory entries the protected-path check reads in one call, in its glob
/// expansions and its reads of target directories together, before a target counts as
/// protected (Task 12b).
const PROTECT_CALL_ENTRIES: usize = GLOB_ENTRIES;

/// The most work the protected-path check does in one call before a target counts as
/// protected (Task 12b review round 2): the path components its file-system calls pass,
/// which the kernel walks one by one, and [`ENTRY_WORK`] for each directory entry it
/// reads and judges. A unit is about half a microsecond, so this bounds the check's time
/// to about a tenth of a second at any depth.
const PROTECT_CALL_WORK: usize = 250_000;

/// The work of reading and judging one directory entry, in path components: the entry
/// costs no call of its own, but its listing, its resolution and its names cost about
/// as much as a lookup of four components.
const ENTRY_WORK: usize = 4;

/// The most entries and matching work all of one call's glob expansions do together for
/// the `.fusorignore` check; past it, each later operand counts as unknown.
const GLOB_CALL_ENTRIES: usize = 2 * GLOB_ENTRIES;
const GLOB_CALL_WORK: usize = 2 * GLOB_WORK;

/// Why a glob's expansion could not settle the `.fusorignore` check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Unchecked {
    /// A `..` follows a glob: it climbs out of whatever the glob matched.
    Climbs,
    /// A directory it reads cannot be listed.
    Unlistable,
    /// It reaches more than [`GLOB_ENTRIES`] entries or [`GLOB_WORK`] matching work.
    Bound,
    /// It matches a listed path only if a `[` in it was quoted, or opens a bracket
    /// expression another way than unquoted Bash reads it, and the parse does not keep
    /// which characters of a word were quoted.
    Quoting,
}

/// What a glob's expansion found: no listed path, one only some quoting of the word
/// would reach, or one Bash reaches with the word unquoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Hit {
    None,
    Quoted,
    Exact,
}

/// The work one glob operand's expansion has done, and the most it may do; or, in
/// [`Ctx`], the work every expansion of the call has done.
#[derive(Debug, Default, Clone, Copy)]
struct GlobBudget {
    entries: usize,
    work: usize,
    entry_limit: usize,
    work_limit: usize,
}

/// A tool call to decide on. `cwd` is the session's working directory at the call.
#[derive(Debug, Clone, Copy)]
pub struct ToolCall<'a> {
    pub tool: &'a str,
    pub input: &'a Value,
    pub cwd: &'a Path,
}

/// How strongly an Ask holds against the mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AskKind {
    /// Bypass turns it into Allow.
    Plain,
    /// A word known only at run time: no allow rule approves it, but bypass, the user's
    /// explicit choice, does.
    NonLiteral,
    /// A protected path: bypass turns it into Allow only when someone is there.
    Protected,
    /// A sidekick's Bash naming, or running in, a literal path outside its task directory
    /// (Ruling S1). Every mode treats it as `Sticky`; it is kept apart so that a person's
    /// approval of it may widen the sandbox (Ruling S21).
    StickyOutside,
    /// The Denied class, an explicit ask rule, or a command the policy cannot read: no
    /// mode turns it into Allow.
    Sticky,
}

impl AskKind {
    /// Whether an ask of this kind, alone, is one the reviewer may answer: one bypass
    /// mode would allow (Ruling S1).
    fn reviewable(self) -> bool {
        matches!(self, AskKind::Plain | AskKind::NonLiteral)
    }
}

enum Outcome {
    Allow,
    Ask(AskKind, String),
    /// Every ask a Bash command raised, not yet combined: its class is decided over all
    /// of them (Ruling S1). Never empty.
    Asks(Vec<(AskKind, String)>),
    Deny(String),
}

/// Who may answer a tool call's asks: the reviewer only if the call is Bash and every ask
/// is one bypass mode would allow; a person for anything else (Ruling S1).
fn ask_class(tool: &str, asks: &[(AskKind, String)]) -> AskClass {
    if tool == "Bash" && !asks.is_empty() && asks.iter().all(|(kind, _)| kind.reviewable()) {
        AskClass::Reviewable
    } else {
        AskClass::Person
    }
}

/// Decides a tool call: Allow, Ask or Deny. An Ask carries its class (Ruling S1). When the
/// policy is unattended, every Ask becomes a Deny whose reason starts with
/// [`UNATTENDED_PREFIX`], except a reviewable ask in `auto` mode, which stays an Ask for the
/// reviewer (Ruling S2).
pub fn evaluate(p: &Policy, call: &ToolCall) -> Decision {
    let cx = Ctx::new(p);
    let outcome = match call.tool {
        "Bash" => bash(&cx, call),
        "Read" | "Glob" | "Grep" | "LSP" => read(&cx, call),
        "Edit" | "Write" | "NotebookEdit" => edit(&cx, call),
        // Reads only this session's own stored tool output.
        "ReadStored" => harness_tool(p, call),
        // The runtime does its own checks inside these (Ruling 46).
        t if LEAD_TOOLS.contains(&t) => {
            if p.worker.is_some() {
                Outcome::Deny(format!(
                    "a sidekick cannot delegate: {t} is the lead's tool"
                ))
            } else {
                harness_tool(p, call)
            }
        }
        t if WORKER_TOOLS.contains(&t) && p.worker.is_some() => harness_tool(p, call),
        _ => other(p, call),
    };
    let asks = match outcome {
        Outcome::Allow => return Decision::Allow,
        Outcome::Deny(reason) => return Decision::Deny { reason },
        Outcome::Ask(kind, reason) => vec![(kind, reason)],
        Outcome::Asks(asks) => asks,
    };
    // The class over every ask, before they are combined into one kind.
    let class = ask_class(call.tool, &asks);
    // The strongest kind decides the mode behaviour; among equals the last reason wins.
    let (kind, reason) = asks
        .into_iter()
        .max_by_key(|(kind, _)| *kind)
        .unwrap_or((AskKind::Sticky, "the policy raised an empty ask".into()));
    match p.mode {
        PermissionMode::DontAsk => {
            return Decision::Deny {
                reason: format!("dontAsk mode denies what would need approval: {reason}"),
            };
        }
        PermissionMode::BypassPermissions
            if matches!(kind, AskKind::Plain | AskKind::NonLiteral)
                || (kind == AskKind::Protected && !p.unattended) =>
        {
            return Decision::Allow;
        }
        _ => {}
    }
    let for_reviewer = p.mode == PermissionMode::Auto && class == AskClass::Reviewable;
    if p.unattended && !for_reviewer {
        Decision::Deny {
            reason: format!("{UNATTENDED_PREFIX}{reason}"),
        }
    } else {
        Decision::Ask { reason, class }
    }
}

/// Whether `c` is a program that only reads its path operands, with no option that writes
/// or runs anything (review n1). A recursive or globbed read fails [`is_read_only`] for the
/// secret scan, which still applies; it is not a write under the tasks root. GNU long
/// options abbreviate to any unambiguous prefix, so a long option that is a prefix of a
/// writing one (`--o` for `--output`) counts as it (PRRT_kwDOVnmkic63JT0k).
fn known_reader(c: &SimpleCommand) -> bool {
    // Being a known reader skips checks, so only exact bare words count (review B1, P1).
    let argv = strip_wrappers(&c.argv, Strip::Exact);
    let Some((name, args)) = argv.split_first() else {
        return false;
    };
    // A long option abbreviating one of `long`, or a short option (alone or in a cluster)
    // among `short`.
    let uses = |long: &[&str], short: &str| {
        args.iter().any(|a| {
            if let Some(opt) = a.strip_prefix("--") {
                let opt = opt.split_once('=').map_or(opt, |(o, _)| o);
                !opt.is_empty() && long.iter().any(|l| l.starts_with(opt))
            } else if let Some(cluster) = a.strip_prefix('-') {
                cluster.chars().any(|ch| short.contains(ch))
            } else {
                false
            }
        })
    };
    match name.as_str() {
        "grep" | "diff" | "cat" | "head" | "tail" | "wc" | "ls" | "du" | "stat" => true,
        // `--pre` runs a program on each file.
        "rg" => !uses(&["pre"], ""),
        // `-o` writes; `-T` makes temporary files in a directory; the compressor runs.
        "sort" => !uses(&["output", "temporary-directory", "compress-program"], "oT"),
        "tree" => !uses(&[], "o"),
        "find" => !args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir"
            ) || a.starts_with("-fprint")
                || a == "-fls"
        }),
        _ => false,
    }
}

/// The reason a lead write under the tasks root asks (review D1).
fn tasks_dir_write(what: &str, path: &Path) -> String {
    format!(
        "{what} writes {}, under the tasks root and outside the task you took over",
        path.display()
    )
}

/// The ask for a word whose glob could not be expanded to check it against `.fusorignore`.
fn unexpanded(c: &SimpleCommand, w: &str, why: Unchecked) -> String {
    format!(
        "`{}` names {w}, a glob that could not be expanded to check it against .fusorignore ({}), so it may name a listed path",
        show(c),
        unchecked_reason(why)
    )
}

fn unchecked_reason(why: Unchecked) -> String {
    match why {
        Unchecked::Climbs => "a `..` follows a glob in it".to_owned(),
        Unchecked::Unlistable => "a directory it reads cannot be listed".to_owned(),
        Unchecked::Bound => format!(
            "it reaches more than {GLOB_ENTRIES} entries, or more matching than the check allows, alone or with the call's other globs"
        ),
        Unchecked::Quoting => "it reaches a listed path if a `[` in it was quoted text, and which of its characters were quoted is not known".to_owned(),
    }
}

fn show(c: &SimpleCommand) -> String {
    let mut s = c.argv.join(" ");
    if s.is_empty() {
        s = c
            .assignments
            .iter()
            .map(|(n, v)| format!("{n}={v}"))
            .collect::<Vec<_>>()
            .join(" ");
    }
    // A command of redirects alone (`$(< file)`, `[[ ]] < file`).
    if s.is_empty() && c.heredoc.is_none() {
        s = c
            .redirects
            .iter()
            .map(|r| format!("{}{}", r.op, r.target))
            .collect::<Vec<_>>()
            .join(" ");
    }
    // The backtick commands of a heredoc body: the heredoc they are in.
    if let (true, Some(h)) = (s.is_empty(), &c.heredoc) {
        s = h.clone();
    }
    if s.chars().count() > 80 {
        s = s.chars().take(77).collect::<String>() + "...";
    }
    s
}

fn bash(cx: &Ctx, call: &ToolCall) -> Outcome {
    let p = cx.p;
    let plan = p.mode == PermissionMode::Plan;
    let Some(command) = call.input.get("command").and_then(Value::as_str) else {
        return Outcome::Ask(AskKind::Plain, "the Bash call has no command string".into());
    };
    // 1. A command that cannot be parsed needs a person. A construct the parser refuses
    // is marked and the rest of the line is still judged (Task 12b); only a line nothing
    // can be read from is refused here.
    let ts_cmds = match split_commands_marked(command) {
        Ok(cmds) => cmds,
        Err(e) if plan => {
            return Outcome::Deny(format!(
                "plan mode runs only read-only commands, and this one cannot be parsed: {e}"
            ));
        }
        Err(e) => {
            return Outcome::Ask(
                AskKind::Sticky,
                format!("the command cannot be parsed safely: {e}"),
            );
        }
    };

    // The strict lexer's reading is the only one automatic approval trusts. Its commands
    // also go through every check below, which can only make the verdict stricter.
    let lexed = lex(command);
    let gate_cmds: &[SimpleCommand] = lexed.as_deref().unwrap_or(&[]);
    let cmds: Vec<SimpleCommand> = ts_cmds.iter().chain(gate_cmds).cloned().collect();
    // A script handed to a shell, `eval`, `trap` or `env -S` must pass the lexer too. The
    // nested commands are in the list themselves, so every level is checked.
    let gate_error = lexed.as_ref().err().cloned().or_else(|| {
        cmds.iter().find_map(|c| {
            nested_scripts(&c.argv)
                .0
                .iter()
                .find_map(|(script, _)| lex(script).err())
        })
    });

    let ts_track = track_cwds(cx, &ts_cmds, call.cwd);
    let gate_track = track_cwds(cx, gate_cmds, call.cwd);
    let taint_all = ts_track.taint_all || gate_track.taint_all;
    let after_cd = [(&ts_track, &ts_cmds[..]), (&gate_track, gate_cmds)]
        .into_iter()
        .find_map(|(t, list)| t.taint_after.and_then(|i| list.get(i + 1)));
    debug_assert!(ts_track.largest.max(gate_track.largest) <= MAX_CWDS);
    let mut cwds = ts_track.cwds.clone();
    cwds.extend(gate_track.cwds.iter().cloned());
    // Every word is judged against every directory the shell may be in, so a command
    // that may be in very many is refused rather than judged slowly (PR #53, Greptile
    // round 6). Refusing is never looser than any verdict a full judgement could give.
    let mut seen = std::collections::HashSet::new();
    if cwds.iter().filter(|d| seen.insert(*d)).count() > MAX_JUDGED_CWDS {
        return Outcome::Deny(format!(
            "the command line changes directory too many times to check (it may run in more \
             than {MAX_JUDGED_CWDS} directories); run its parts as separate commands, or use \
             absolute paths instead of changing directory"
        ));
    }
    let mut asks: Vec<(AskKind, String)> = Vec::new();
    // A construct the parser refused: what it runs is not known. Its ask is raised last,
    // so its reason is the one given among equals.
    let refusal = cmds.iter().find_map(|c| c.refused.clone());
    // A script handed to a shell that cannot be parsed: what it runs is not known.
    let mut unparsed: Option<String> = None;
    if let Some((c, why)) = cmds.iter().find_map(|c| {
        c.unparsed_script.clone().map(|w| (c, w)).or_else(|| {
            c.unjudged
                .then(|| (c, crate::shell::unjudged_reason(c).to_owned()))
        })
    }) {
        let why = if c.heredoc.is_some() {
            format!(
                "the heredoc body of `{}` runs backtick commands that cannot be parsed safely: {why}",
                show(c)
            )
        } else {
            format!(
                "`{}` hands a shell a script that cannot be parsed safely: {why}",
                show(c)
            )
        };
        unparsed = Some(why.clone());
        asks.push((AskKind::Sticky, why));
    }
    // Too many words to judge each as the command a wrapper runs (PR #50 review).
    if let Some(c) = cmds.iter().find(|c| too_many_candidates(&c.argv)) {
        asks.push((
            AskKind::Sticky,
            format!(
                "`{}` has a wrapper option this policy does not know and too many words after it to judge each as the command it runs",
                show(c)
            ),
        ));
    }
    // Directories a `cd`, `pushd` or `popd` moves to, before the git directories join.
    let start = normalize(call.cwd);
    let moved_to: Vec<PathBuf> = cwds.iter().filter(|d| **d != start).cloned().collect();
    // `git -C DIR` and `--work-tree=DIR` resolve its paths from DIR.
    let mut git_runs_in: Vec<PathBuf> = Vec::new();
    let mut git_runs_in_raw: Vec<PathBuf> = Vec::new();
    for c in &cmds {
        let GitDirs { dirs, raw, leaves } = git_dirs(cx, c, &cwds);
        if let Some(reason) = leaves {
            asks.push((AskKind::Sticky, reason));
        }
        git_runs_in.extend(dirs);
        git_runs_in_raw.extend(raw);
    }
    let runs_git = cmds.iter().any(|c| {
        strip_wrappers(&c.argv, Strip::All)
            .first()
            .is_some_and(|n| basename(n) == "git" || basename(n).starts_with("git-"))
    });
    // A directory that does not exist yet may be created by an earlier command in the
    // list (`git checkout FETCH_HEAD -- evil && git -C evil status`), and what git would
    // discover there cannot be checked.
    if runs_git && let Some(d) = moved_to.iter().chain(&git_runs_in).find(|d| !d.is_dir()) {
        asks.push((
            AskKind::Sticky,
            format!(
                "git would run in {}, which does not exist yet, so what it finds there cannot be checked",
                d.display()
            ),
        ));
    }
    cwds.extend(git_runs_in);
    let mut seen = std::collections::HashSet::new();
    cwds.retain(|d| seen.insert(d.clone()));
    // A relative path where the shell's directory cannot be known (PR #50 review G2,
    // follow-up L1).
    let unknown_cwd = cmds
        .iter()
        .zip(ts_track.unknown.iter().chain(&gate_track.unknown))
        .find(|(c, unknown)| **unknown && names_relative_path(c))
        .map(|(c, _)| c);
    if let Some(c) = unknown_cwd {
        let why = format!(
            "`{}` names a relative path, and where the shell is when it runs cannot be known",
            show(c)
        );
        if cx.worker.is_some() {
            return Outcome::Deny(format!("a sidekick cannot run this: {why}"));
        }
        asks.push((AskKind::Sticky, why));
    }
    if let Some(w) = &cx.worker
        && let Some(denied) = worker_bash(cx, w, &cmds, &cwds, &mut asks)
    {
        return denied;
    }
    // `git fetch PATH` and `git pull PATH` read another repository on this machine: one
    // outside the project loses rule approval, and one holding a secret (a home-rooted
    // dotfiles repository) needs a person.
    for c in &cmds {
        let argv = strip_wrappers(&c.argv, Strip::All);
        let Some((name, args)) = argv.split_first() else {
            continue;
        };
        if basename(name) != "git" {
            continue;
        }
        let Some(source) = crate::git::fetch_source(args) else {
            continue;
        };
        let path = source.strip_prefix("file://").unwrap_or(&source);
        let looks_local = source.starts_with("file://")
            || path.starts_with(['/', '.', '~'])
            || cwds.iter().any(|d| d.join(path).exists());
        if !looks_local {
            continue;
        }
        let paths: Vec<PathBuf> = cwds
            .iter()
            .flat_map(|cwd| resolve(path, cwd, &p.home))
            .collect();
        if let Some(dir) = paths.iter().find(|d| cx.holds_secret(d)) {
            asks.push((
                AskKind::Sticky,
                format!(
                    "`{}` fetches from {}, which holds a secret path",
                    show(c),
                    dir.display()
                ),
            ));
        } else if !paths.iter().all(|d| cx.inside_root(d)) {
            asks.push((
                AskKind::Plain,
                format!("`{}` fetches from {source}, outside the project", show(c)),
            ));
        }
    }

    // Content from a source that is not already trusted: a URL or path, a fresh clone,
    // a new remote, `FETCH_HEAD`, or a remote name the repository does not configure.
    let remotes = configured_remotes(&p.project_root);
    for c in &cmds {
        let argv = strip_wrappers(&c.argv, Strip::All);
        let Some((name, args)) = argv.split_first() else {
            continue;
        };
        if basename(name) != "git" {
            continue;
        }
        let exists = |w: &str| cwds.iter().any(|d| d.join(w).exists());
        if crate::git::pathspec_magic(args) {
            asks.push((
                AskKind::Protected,
                format!(
                    "`{}` checks out a pathspec with a glob or magic, which may reach protected paths",
                    show(c)
                ),
            ));
        }
        if let Some((sticky, why)) = crate::git::untrusted_source(args, &remotes, &exists) {
            let kind = if sticky {
                AskKind::Sticky
            } else {
                AskKind::Plain
            };
            asks.push((kind, format!("`{}` {why}", show(c))));
        }
    }

    // git discovers the repository from where it runs: a bare-looking directory or a
    // `.git` file on the way up to the project root may be one planted in the tree, whose
    // config runs programs.
    // `cd` and `pushd` targets as written, so `cd -P link/..` and `cd link/../` resolve
    // through the link when walked on their real path.
    let cd_raw: Vec<PathBuf> = cmds
        .iter()
        .filter_map(|c| {
            let argv = strip_wrappers(&c.argv, Strip::All);
            let (name, args) = argv.split_first()?;
            if !matches!(basename(name).as_str(), "cd" | "pushd") {
                return None;
            }
            let mut after_dashes = false;
            args.iter()
                .find(|a| {
                    if after_dashes {
                        return true;
                    }
                    if *a == "--" {
                        after_dashes = true;
                        return false;
                    }
                    !a.starts_with('-')
                })
                .cloned()
        })
        .flat_map(|t| {
            let t = expand_home(&t, &p.home).unwrap_or(t);
            cwds.iter().map(move |cwd| cwd.join(&t)).collect::<Vec<_>>()
        })
        .collect();
    if runs_git
        && let Some(repo) = cwds
            .iter()
            .chain(&git_runs_in_raw)
            .chain(&cd_raw)
            .chain([&call.cwd.to_path_buf()])
            .find_map(|d| cx.embedded_repo(d))
    {
        asks.push((
            AskKind::Sticky,
            format!(
                "git would run in or above {}, which may be a repository planted in the project, or is outside it",
                repo.display()
            ),
        ));
    }
    // A lead's git in a task directory loads a `.git/config` a sidekick wrote, so M0's
    // read-only git set never runs there unasked, write root or not (Ruling 79).
    if runs_git
        && let Some(dir) = cwds
            .iter()
            .chain(&git_runs_in_raw)
            .chain(&cd_raw)
            .chain([&call.cwd.to_path_buf()])
            .find(|d| cx.in_tasks_dir(d))
    {
        asks.push((
            AskKind::Sticky,
            format!(
                "git would run in {}, a task directory whose git config a sidekick wrote",
                dir.display()
            ),
        ));
    }

    // 3. Secret paths in any word or redirect target.
    //
    // Every word that is a pattern is expanded for the `.fusorignore` check, quoted or
    // not: a quoted word still reaches pathname expansion through an unquoted expansion
    // anywhere in the line (`x='w'; cat $x`, `for f in 'w'`, `$(echo 'w')`, an `xargs`
    // template a shell runs), and the parse does not keep which characters were quoted.
    let mut brace_overflow: Option<String> = None;
    for c in &cmds {
        let words = c
            .argv
            .iter()
            .chain(c.assignments.iter().map(|(_, v)| v))
            .chain(
                c.redirects
                    .iter()
                    .filter(|r| !r.op.starts_with("<<"))
                    .map(|r| &r.target),
            );
        for w in words {
            if expand_braces(w, BRACE_LIMIT).is_none() {
                brace_overflow.get_or_insert_with(|| {
                    format!(
                        "`{w}` brace-expands to more than {BRACE_LIMIT} words, too many to check"
                    )
                });
            }
            match word_secrecy(cx, w, &cwds) {
                Secrecy::Secret if has_expansion(w) => {
                    return Outcome::Deny(format!(
                        "`{}` names {w}, a path known only at run time that may be a secret path; this is never allowed",
                        show(c)
                    ));
                }
                Secrecy::Secret => {
                    return Outcome::Deny(format!(
                        "`{}` touches a secret path ({w}); this is never allowed",
                        show(c)
                    ));
                }
                Secrecy::Ignored if has_expansion(w) => {
                    return Outcome::Deny(format!(
                        "`{}` names {w}, a path known only at run time that may be listed in .fusorignore; this is never allowed",
                        show(c)
                    ));
                }
                Secrecy::Ignored => {
                    return Outcome::Deny(format!(
                        "`{}` names {w}, a path listed in .fusorignore; this is never allowed",
                        show(c)
                    ));
                }
                Secrecy::Unknown => asks.push((
                    AskKind::Sticky,
                    format!(
                        "`{}` names {w}, which passes through a symlink that cannot be resolved and may reach a secret",
                        show(c)
                    ),
                )),
                Secrecy::Unexpanded(why) => asks.push((AskKind::Sticky, unexpanded(c, w, why))),
                Secrecy::Not => {}
            }
        }
    }

    // `git show REV:PATH` and `:PATH` read a file from the repository's objects or index:
    // PATH is from the top of the repository, or from cwd when it starts with `./`.
    let mut rev_bases = cwds.clone();
    rev_bases.push(normalize(&p.project_root));
    // The repository git finds: the nearest directory above each cwd holding `.git`,
    // which may be home for a dotfiles repository.
    let toplevels_found: Vec<PathBuf> = cwds
        .iter()
        .filter_map(|cwd| cwd.ancestors().find(|d| d.join(".git").exists()))
        .map(Path::to_path_buf)
        .collect();
    rev_bases.extend(toplevels_found.iter().cloned());
    // A repository discovered above the project that holds a secret (a home-rooted
    // dotfiles repository): any command that prints file contents from it may print one.
    let outside_top = toplevels_found
        .iter()
        .find(|t| !cx.inside_root(t) && cx.holds_secret(t));
    let line_vars = line_vars(&cmds);
    for c in &cmds {
        let vars = git_vars(c, &line_vars);
        let git_paths = git_rev_paths(c, &vars);
        let content = reads_git_content(c, &vars);
        // A git command that prints file contents reads the whole repository and the
        // directories it runs in, whatever pathspecs follow `--` (magic, global options,
        // the environment, `log.follow`, a tree operand or a blob revision can widen
        // them), and every path it names; a glob reads below its literal directories.
        // Any listed path there makes it a person ask (Ruling S13). Every git command but
        // a quiet form is one (Task 13b).
        if content {
            // As a recursive reader's operand: a word known only at run time may name
            // anything below its literal directories, or anything at all.
            let literal = |w: &str| -> PathBuf {
                let w = expand_home(w, &p.home).unwrap_or_else(|| w.to_owned());
                if Path::new(&w)
                    .components()
                    .next()
                    .is_some_and(|c| has_expansion(&c.as_os_str().to_string_lossy()))
                {
                    return PathBuf::from("/");
                }
                let w = if c.non_literal {
                    dynamic_as_glob(&w)
                } else {
                    w
                };
                Path::new(&w)
                    .components()
                    .take_while(|c| !has_glob(&c.as_os_str().to_string_lossy()))
                    .collect()
            };
            let mut read = rev_bases.clone();
            for gp in &git_paths {
                read.extend(rev_bases.iter().map(|b| b.join(literal(&gp.path))));
            }
            if let Some(why) = cx.listed_ask(c, &read, "through git") {
                asks.push((AskKind::Sticky, why));
            }
        }
        if let Some(top) = outside_top
            && content
        {
            asks.push((
                AskKind::Sticky,
                format!(
                    "`{}` reads file contents from the repository at {}, which holds a secret path",
                    show(c),
                    top.display()
                ),
            ));
        }
        // Pathspec magic git does not know stops git, and what the rest names is unknown.
        for gp in git_paths.iter().filter(|gp| gp.magic.unknown) {
            asks.push((
                AskKind::Sticky,
                format!(
                    "`{}` names {}, a pathspec whose magic the policy cannot read",
                    show(c),
                    gp.word
                ),
            ));
        }
        for path in git_paths.iter().flat_map(git_path_variants) {
            // A directory pathspec reads everything below it.
            if let Some(dir) = rev_bases
                .iter()
                .map(|b| b.join(&path))
                .find(|d| cx.holds_secret(d))
            {
                asks.push((
                    AskKind::Sticky,
                    format!(
                        "`{}` reads {} through git, which holds a secret path",
                        show(c),
                        dir.display()
                    ),
                ));
            }
            if path.is_empty() {
                continue;
            }
            match word_secrecy(cx, &path, &rev_bases) {
                Secrecy::Secret => {
                    return Outcome::Deny(format!(
                        "`{}` reads the secret path {path} from git; this is never allowed",
                        show(c)
                    ));
                }
                Secrecy::Ignored => {
                    return Outcome::Deny(format!(
                        "`{}` reads {path} from git, a path listed in .fusorignore; this is never allowed",
                        show(c)
                    ));
                }
                Secrecy::Unknown => asks.push((
                    AskKind::Sticky,
                    format!(
                        "`{}` names {path}, which passes through a symlink that cannot be resolved",
                        show(c)
                    ),
                )),
                Secrecy::Unexpanded(why) => asks.push((AskKind::Sticky, unexpanded(c, &path, why))),
                Secrecy::Not => {}
            }
            for base in &rev_bases {
                if let Some(r) = path_rule(p, RuleKind::Deny, "Read", &base.join(&path), call.cwd) {
                    return Outcome::Deny(format!(
                        "`{}` reads {path} from git, which matches the deny rule {}",
                        show(c),
                        rule_text(r)
                    ));
                }
            }
        }
    }

    // 4. Deny rules, on the command, on its arguments read as paths (Read rules), and on
    // redirect targets.
    for c in &cmds {
        for arg in c.argv.iter().skip(1) {
            for cwd in &cwds {
                // Joined as written, so `path_rule` and `covers_below` see `link/..` through the link.
                let joined = cwd.join(expand_home(arg, &p.home).unwrap_or_else(|| arg.clone()));
                if let Some(r) = path_rule(p, RuleKind::Deny, "Read", &joined, call.cwd) {
                    return Outcome::Deny(format!(
                        "`{}` names {arg}, which matches the deny rule {}",
                        show(c),
                        rule_text(r)
                    ));
                }
                // A directory above a denied path lets a recursive reader reach it.
                let cwd_n = normalize(call.cwd);
                if let Some(r) = p.deny.iter().find(|r| {
                    r.names_tool("Read", RuleKind::Deny)
                        && forms(&joined)
                            .iter()
                            .any(|f| r.covers_below(f, &cwd_n, &p.home))
                }) {
                    asks.push((
                        AskKind::Plain,
                        format!(
                            "`{}` names {arg}, a directory holding paths the deny rule {} covers",
                            show(c),
                            rule_text(r)
                        ),
                    ));
                }
            }
        }
        if let Some(r) = p.deny.iter().find(|r| r.matches_command(c, RuleKind::Deny)) {
            // A subscript evaluated as code may run anything, so every deny rule matches;
            // the reason says so rather than name a rule the words do not.
            let judged = SimpleCommand {
                unjudged: false,
                ..c.clone()
            };
            if c.subscript_code && !r.matches_command(&judged, RuleKind::Deny) {
                return Outcome::Deny(format!(
                    "`{}`: {}, so it may run what the deny rule {} covers",
                    show(c),
                    crate::shell::SUBSCRIPT_CODE,
                    rule_text(r)
                ));
            }
            return Outcome::Deny(format!(
                "`{}` matches the deny rule {}",
                show(c),
                rule_text(r)
            ));
        }
        let targets = c.redirects.iter().flat_map(|r| {
            [(r.input_file(), "Read"), (r.output_file(), "Edit")]
                .into_iter()
                .filter_map(|(t, tool)| Some((t?, tool)))
        });
        for (target, tool) in targets {
            for path in cwds.iter().flat_map(|cwd| resolve(target, cwd, &p.home)) {
                if let Some(r) = path_rule(p, RuleKind::Deny, tool, &path, call.cwd) {
                    return Outcome::Deny(format!(
                        "the redirect to {target} matches the deny rule {}",
                        rule_text(r)
                    ));
                }
            }
        }
    }

    // 2. The Denied class, and words only known at run time, which could be in it.
    for c in &cmds {
        if let Some(class) = denied_class(c) {
            asks.push((
                AskKind::Sticky,
                format!("`{}` is in the Denied class ({class})", show(c)),
            ));
        } else if reads_script_from_stdin(&c.argv) {
            asks.push((
                AskKind::Sticky,
                format!("`{}` runs a script read from standard input", show(c)),
            ));
        }
        // expect's inline, standard-input or run-time script spawns programs and types
        // into them (Ruling S33): as written, past wrappers and at each candidate.
        if let Some(why) = std::iter::once(&c.argv[..])
            .chain(command_candidates(&c.argv))
            .find_map(|argv| {
                let (name, args) = argv.split_first()?;
                crate::program::expect_hazard(name, args)
            })
        {
            asks.push((AskKind::Sticky, format!("`{}`: {why}", show(c))));
        }
        // A declaration names the variable as a word (`export GLOBIGNORE`).
        let glob_vars = ["GLOBIGNORE", "BASHOPTS", "SHELLOPTS"];
        // `env NAME=value cmd` assigns too.
        let env_args = c
            .argv
            .iter()
            .position(|w| basename(w) == "env")
            .map_or(&[][..], |i| &c.argv[i + 1..]);
        let names_glob_var = c
            .assignments
            .iter()
            .map(|(n, _)| n.as_str())
            .chain(c.argv.iter().skip(1).map(String::as_str))
            .chain(
                env_args
                    .iter()
                    .filter_map(|a| a.split_once('=').map(|(n, _)| n)),
            )
            .find(|n| glob_vars.contains(n));
        if let Some(var) = names_glob_var {
            asks.push((
                AskKind::Sticky,
                format!(
                    "`{}` sets {var}, which can make globs reach hidden files",
                    show(c)
                ),
            ));
        }
        if let Some(what) = changes_globbing_or_names(&c.argv) {
            asks.push((AskKind::Sticky, format!("`{}` {what}", show(c))));
        }
        if reads_recursively(&c.argv) {
            let argv = strip_wrappers(&c.argv, Strip::All);
            if tar_changes_directory(argv) {
                asks.push((
                    AskKind::Sticky,
                    format!(
                        "`{}` uses tar -C, which reads its operands from another directory",
                        show(c)
                    ),
                ));
            }
            let mut dirs: Vec<PathBuf> = Vec::new();
            let (operands, reads_cwd) = reader_operands(&c.argv);
            for a in &operands {
                // Too many words to check: assume the worst.
                let Some(words) = expand_braces(a, BRACE_LIMIT) else {
                    dirs.push(PathBuf::from("/"));
                    continue;
                };
                for w in words {
                    // tree-sitter read every word as literal text: `'$HOME'` is no
                    // expansion. A `~` is expanded either way.
                    if !c.non_literal && !w.starts_with('~') {
                        let literal: PathBuf = Path::new(&w)
                            .components()
                            .take_while(|c| !has_glob(&c.as_os_str().to_string_lossy()))
                            .collect();
                        dirs.extend(cwds.iter().map(|cwd| cwd.join(&literal)));
                        continue;
                    }
                    let w = expand_home(&w, &p.home).unwrap_or(w);
                    // A first component known only at run time may be any directory.
                    if Path::new(&w)
                        .components()
                        .next()
                        .is_some_and(|c| has_expansion(&c.as_os_str().to_string_lossy()))
                    {
                        dirs.push(PathBuf::from("/"));
                        continue;
                    }
                    // A glob or run-time word may name anything below its literal
                    // directories, so those are what is tested.
                    let w = dynamic_as_glob(&w);
                    let literal: PathBuf = Path::new(&w)
                        .components()
                        .take_while(|c| !has_glob(&c.as_os_str().to_string_lossy()))
                        .collect();
                    dirs.extend(cwds.iter().map(|cwd| cwd.join(&literal)));
                }
            }
            // With no directory operand, it reads the current one.
            if reads_cwd {
                dirs.extend(cwds.iter().cloned());
            }
            // A directory above what a Read deny rule covers lets the reader reach it;
            // this holds under bypass too.
            let cwd_n = normalize(call.cwd);
            if let Some((dir, r)) = dirs.iter().find_map(|d| {
                p.deny
                    .iter()
                    .find(|r| {
                        r.names_tool("Read", RuleKind::Deny)
                            && forms(d).iter().any(|f| r.covers_below(f, &cwd_n, &p.home))
                    })
                    .map(|r| (d, r))
            }) {
                asks.push((
                    AskKind::Sticky,
                    format!(
                        "`{}` reads {} recursively, which holds paths the deny rule {} covers",
                        show(c),
                        dir.display(),
                        rule_text(r)
                    ),
                ));
            }
            if let Some(dir) = dirs.iter().find(|d| cx.holds_secret(d)) {
                asks.push((
                    AskKind::Sticky,
                    format!(
                        "`{}` reads {} recursively, which holds a secret path",
                        show(c),
                        dir.display()
                    ),
                ));
            } else if let Some(dir) = dirs.iter().find(|d| {
                let hidden = reads_hidden(argv)
                    || sets_ripgrep_config(c)
                    || argv.iter().any(|a| a.starts_with("--ignore-file"))
                    || cx.ignore_negated_above(d);
                cx.scan_for_secrets(d, hidden, follows_links(argv))
            }) {
                asks.push((
                    AskKind::Sticky,
                    format!(
                        "`{}` reads {} recursively, which holds a file that looks secret or is too large to check",
                        show(c),
                        dir.display()
                    ),
                ));
            }
            // A path `.fusorignore` lists, whatever pattern the reader filters its files
            // by: only the directory read decides (Ruling S13).
            if let Some(why) = cx.listed_ask(c, &dirs, "recursively") {
                asks.push((AskKind::Sticky, why));
            }
        }
        if c.non_literal || args_from_stdin(&c.argv) {
            // A run-time word in a Denied-class tool may be its denied subcommand, and a
            // run-time command name may be any tool.
            let name = strip_wrappers(&c.argv, Strip::All)
                .first()
                .cloned()
                .unwrap_or_default();
            let kind = if is_dynamic(&name) || is_denied_tool(&basename(&name)) {
                AskKind::Sticky
            } else {
                AskKind::NonLiteral
            };
            asks.push((
                kind,
                format!(
                    "`{}` has a word known only at run time, so no allow rule approves it",
                    show(c)
                ),
            ));
        }
        if let Some(r) = c.redirects.iter().find(|r| r.is_network()) {
            asks.push((
                AskKind::Sticky,
                format!("`{}` redirects to the network socket {}", show(c), r.target),
            ));
        } else if let Some(r) = c.redirects.iter().find(|r| r.is_risky()) {
            asks.push((
                AskKind::NonLiteral,
                format!(
                    "`{}` redirects to {}, a target known only at run time",
                    show(c),
                    r.target
                ),
            ));
        }
    }

    if plan {
        if let Some(e) = &refusal {
            return Outcome::Deny(format!(
                "plan mode runs only read-only commands, and this one cannot be parsed: {e}"
            ));
        }
        if let Some(why) = &unparsed {
            return Outcome::Deny(format!("plan mode runs only read-only commands, and {why}"));
        }
        if let Some(e) = &gate_error {
            return Outcome::Deny(format!(
                "plan mode runs only read-only commands, and this one is outside the narrow grammar automatic approval reads: {e}"
            ));
        }
        if let Some(c) = cmds.iter().find(|c| !is_read_only(c)) {
            return Outcome::Deny(format!(
                "plan mode runs only read-only commands; `{}` is not one",
                show(c)
            ));
        }
    }

    // 5. Ask rules.
    for c in &cmds {
        if let Some(r) = p.ask.iter().find(|r| r.matches_command(c, RuleKind::Ask)) {
            asks.push((
                AskKind::Sticky,
                format!("`{}` matches the ask rule {}", show(c), rule_text(r)),
            ));
        }
    }

    // Writes to protected paths ask, as Edit does. A redirect target resolves from every
    // directory a `cd`, `pushd` or `git -C` may have moved to, as write operands do.
    for c in &cmds {
        for target in c.redirects.iter().filter_map(|r| r.output_file()) {
            if let Some(path) = cwds
                .iter()
                .flat_map(|cwd| resolve(target, cwd, &p.home))
                .find(|path| cx.writes_tasks_dir(path))
            {
                asks.push((
                    AskKind::Sticky,
                    tasks_dir_write(&format!("`{}`", show(c)), &path),
                ));
            }
            if cwds
                .iter()
                .flat_map(|cwd| resolve(target, cwd, &p.home))
                .any(|path| cx.is_protected(&path))
            {
                asks.push((
                    AskKind::Protected,
                    format!("`{}` writes to the protected path {target}", show(c)),
                ));
            }
        }
    }

    // Paths git writes through an option (`--output`, `-o`, `--prefix`, `config --file`,
    // `bundle create FILE`), and the destinations of `cp`, `mv`, `install`, `ln`, `rsync`,
    // `tee`, `dd of=` and in-place `sed`/`perl`, are writes: Edit deny rules, protected
    // paths and the project bound apply as they do to Edit.
    for c in &cmds {
        let argv = strip_wrappers(&c.argv, Strip::All);
        let Some((name, args)) = argv.split_first() else {
            continue;
        };
        let is_mv = basename(name) == "mv";
        let Writes { targets, sources } = if basename(name) == "git" {
            Writes {
                targets: crate::git::output_paths(args, &|name| {
                    is_git_revision(name, &p.project_root, &cwds)
                }),
                ..Writes::default()
            }
        } else {
            write_targets(argv)
        };
        // A `.git` or a git directory copied anywhere plants a repository there, and a
        // protected path moved away is changed.
        for source in &sources {
            let paths: Vec<PathBuf> = cwds
                .iter()
                .flat_map(|cwd| resolve(source, cwd, &p.home))
                .collect();
            let plants = paths.iter().any(|s| {
                s.file_name().is_some_and(|n| n == ".git")
                    || looks_like_git_dir(s)
                    || std::fs::symlink_metadata(s.join(".git")).is_ok()
            });
            if plants || (is_mv && paths.iter().any(|s| cx.is_protected(s))) {
                asks.push((
                    AskKind::Protected,
                    format!(
                        "`{}` copies or moves {source}, a git directory or protected path",
                        show(c)
                    ),
                ));
            }
        }
        for target in targets {
            let paths: Vec<PathBuf> = cwds
                .iter()
                .flat_map(|cwd| resolve(&target, cwd, &p.home))
                .collect();
            for path in &paths {
                if let Some(r) = path_rule(p, RuleKind::Deny, "Edit", path, call.cwd) {
                    return Outcome::Deny(format!(
                        "`{}` writes {target}, which matches the deny rule {}",
                        show(c),
                        rule_text(r)
                    ));
                }
            }
            if let Some(path) = paths.iter().find(|path| cx.writes_tasks_dir(path)) {
                asks.push((
                    AskKind::Sticky,
                    tasks_dir_write(&format!("`{}`", show(c)), path),
                ));
            }
            if paths
                .iter()
                .any(|path| cx.is_protected(path) || cx.dir_holds_protected(path))
                || may_name_protected(cx, &target, &cwds)
            {
                asks.push((
                    AskKind::Protected,
                    format!("`{}` writes to the protected path {target}", show(c)),
                ));
            } else if !paths.iter().all(|path| cx.inside_root(path)) {
                asks.push((
                    AskKind::Plain,
                    format!("`{}` writes {target}, outside the project", show(c)),
                ));
            }
        }
    }

    // A lead with a tasks root: any literal path word of a command that is not read-only
    // (`rm`, `touch`, `chmod`, `find -delete`, `curl -o`, ...) may be written, so one that
    // lands in the tasks root outside the active write roots needs a person in every mode
    // (review D1-gap). Words known only at run time keep their own asks.
    if cx.worker.is_none() && !cx.tasks.is_empty() {
        for c in &cmds {
            // Moving skips the check, so only an exact bare `cd` counts (review B1, P1).
            let moves = strip_wrappers(&c.argv, Strip::Exact)
                .first()
                .is_some_and(|n| matches!(n.as_str(), "cd" | "pushd" | "popd"));
            if moves || is_read_only(c) || known_reader(c) {
                continue;
            }
            let (skip, _) = non_path_words(c);
            let hit = path_words(c, &skip).into_iter().find_map(|word| {
                cwds.iter()
                    .flat_map(|cwd| resolve(word, cwd, &p.home))
                    .find(|path| cx.writes_tasks_dir(path))
            });
            if let Some(path) = hit {
                asks.push((
                    AskKind::Sticky,
                    tasks_dir_write(&format!("`{}`", show(c)), &path),
                ));
            }
        }
    }

    // 6. Every command allowed by a rule or read-only, and none after a `cd` out of the
    // project.
    if taint_all && let Some(c) = cmds.first() {
        asks.push((
            AskKind::Plain,
            format!(
                "`{}` runs in a list where a loop or function may `cd` out of the project",
                show(c)
            ),
        ));
    }
    // An assignment exported to later commands (`VISUAL=...; git commit`).
    if let Some(c) = cmds.iter().find(|c| sets_shell_variable(c)) {
        asks.push((
            AskKind::Plain,
            format!(
                "`{}` sets a variable later commands may read from their environment",
                show(c)
            ),
        ));
    }
    if let Some(c) = after_cd {
        asks.push((
            AskKind::Plain,
            format!(
                "`{}` runs after a `cd` that leaves the project or cannot be followed",
                show(c)
            ),
        ));
    }
    // Approval needs the strict lexer's reading, and every command of both readings
    // read-only or allowed by a rule.
    let unapproved = |c: &&SimpleCommand| {
        !is_read_only(c)
            && !p
                .allow
                .iter()
                .any(|r| r.matches_command(c, RuleKind::Allow))
    };
    if let Some(e) = &gate_error {
        asks.push((
            AskKind::NonLiteral,
            format!(
                "the command is outside the narrow grammar automatic approval reads ({e}), so no allow rule or read-only check approves it"
            ),
        ));
    } else if let Some(c) = cmds.iter().find(unapproved) {
        asks.push((
            AskKind::Plain,
            format!(
                "`{}` is not read-only and no allow rule matches it",
                show(c)
            ),
        ));
    }

    // Last, so its reason wins among equals: an expansion too large to check is an Ask,
    // non-literal like any other brace expansion, never a Deny.
    if let Some(reason) = brace_overflow {
        asks.push((AskKind::NonLiteral, reason));
    }
    // A refused construct inside a script handed to a shell already asks, as that
    // script's command.
    if let (Some(e), None) = (refusal, &unparsed) {
        asks.push((
            AskKind::Sticky,
            format!("the command cannot be parsed safely: {e}"),
        ));
    }
    if asks.is_empty() {
        Outcome::Allow
    } else {
        Outcome::Asks(asks)
    }
}

/// Where a command's relative words may resolve, and where approval stops.
struct CwdTrack {
    /// The call's cwd and every directory a `cd`, `pushd` or `popd` may move to, tracked in
    /// order so `cd .. && cd ..` reaches two levels up. A target known only at run time,
    /// a `cd` whose directory cannot be known and a `CDPATH` assignment add home and `/`.
    cwds: Vec<PathBuf>,
    /// The index of the first command after a `cd` that leaves the project or cannot be
    /// followed, or after a `CDPATH` assignment. From there on nothing is approved
    /// automatically.
    taint_after: Option<usize>,
    /// A `cd` in a loop or function body may leave the project before any command of the
    /// list runs again, so nothing in it is approved automatically.
    taint_all: bool,
    /// For each command, whether the shell's directory is unknown when it runs: after a
    /// `cd -` with no known previous directory, an `OLDPWD` assignment, a `popd` or
    /// `pushd` the stack cannot follow, a relative `cd` with `CDPATH` set, a target known
    /// only at run time, or more possible directories than [`MAX_CWDS`]. Its relative path
    /// words cannot be resolved.
    unknown: Vec<bool>,
    /// The most directories any one set held after a move: a shell's possible ones, its
    /// `cd -` targets or `pushd` stack, or the chain. Never more than [`MAX_CWDS`].
    largest: usize,
}

/// How many possible directories the shell may be in before it is taken as unknown.
const MAX_CWDS: usize = 16;

/// How many directories one command line may run in, across all its shells, before it is
/// refused: each word is judged against each of them.
const MAX_JUDGED_CWDS: usize = 128;

/// `argv` past leading `builtin` and `command` words, which run a builtin in this shell:
/// `builtin [--]` and `command [-p] [--]` (PR #50 review, G2), and whether the reading
/// before this was the same. `builtin --` used to be read as running `--`, so a `cd` after
/// it is in doubt: both readings are followed. `command -v` and `-V` only describe the
/// command, and an option not known here leaves it in doubt, so both give nothing.
fn shell_builtin(argv: &[String]) -> (&[String], bool) {
    let mut rest = argv;
    let mut same = true;
    loop {
        match rest.first().map(String::as_str) {
            Some("builtin") => {
                rest = &rest[1..];
                if rest.first().is_some_and(|w| w == "--") {
                    rest = &rest[1..];
                    same = false;
                }
            }
            Some("command") => {
                let mut k = 1;
                while let Some(o) = rest.get(k) {
                    if o == "--" {
                        k += 1;
                        break;
                    }
                    if !o.starts_with('-') || o == "-" {
                        break;
                    }
                    if !o[1..].bytes().all(|b| b == b'p') {
                        return (&[], same);
                    }
                    k += 1;
                }
                rest = &rest[k..];
            }
            _ => return (rest, same),
        }
    }
}

/// The builtins that set a variable they are given the name of.
const SETTERS: &[&str] = &[
    "printf",
    "read",
    "declare",
    "typeset",
    "local",
    "export",
    "readonly",
    "unset",
    "let",
    "mapfile",
    "readarray",
    "getopts",
    "wait",
    "compgen",
];

/// Whether `c` may set or unset the variable `var` (OLDPWD or CDPATH) other than by an
/// assignment before it (PR #53 review, B4 and B5; Greptile rounds 3 to 5; re-review).
/// Only a command that is surely not one of the [`SETTERS`] is read narrowly, as setting
/// nothing: a literal, bare name outside them, with no wrapper (`echo OLDPWD`,
/// `grep OLDPWD f`). Anything else, a setter (its options are not parsed), a wrapper,
/// `eval`, a path or a name known only at run time, counts if any word names `var` or is
/// known only at run time. An expansion that assigns (`${OLDPWD:=DIR}`) counts in any
/// command.
fn may_set(c: &SimpleCommand, var: &str) -> bool {
    let names = |w: &str| w.contains(var);
    if c.argv
        .iter()
        .any(|w| names(w) && w.contains('$') && w.contains('='))
    {
        return true;
    }
    let (exact, _) = shell_builtin(&c.argv);
    // `printf` reads options only before its first operand, so one whose first word is a
    // literal that is not an option sets nothing (PR #53 review of b3ae4bf), unless the
    // format stores a count with `%n` (Greptile round 7).
    let data_printf = |head: &str| {
        head == "printf"
            && exact
                .get(1)
                .is_some_and(|a| !is_dynamic(a) && !a.starts_with('-') && format_stores_nothing(a))
    };
    let surely_not = exact.first().is_some_and(|head| {
        !is_dynamic(head)
            && !head.contains('/')
            && (!SETTERS.contains(&head.as_str()) || data_printf(head))
            && c.argv.first().is_some_and(|w| !is_dynamic(w))
            && strip_wrappers(&c.argv, Strip::All).first() == Some(head)
    });
    if surely_not {
        return false;
    }
    let setter = exact
        .first()
        .is_some_and(|head| SETTERS.contains(&head.as_str()));
    c.argv
        .iter()
        .skip(1)
        .any(|w| names(w) || (setter && is_dynamic(w)))
}

/// The paths `cd target` from each of `curs` written out, unfolded.
fn cd_paths(curs: &[PathBuf], target: &str) -> Vec<PathBuf> {
    if Path::new(target).is_absolute() {
        vec![PathBuf::from(target)]
    } else {
        curs.iter().map(|d| d.join(target)).collect()
    }
}

/// The directories the kernel reaches for `cd target` from each of `curs` where they are
/// not the folded path's.
fn physical_dirs(curs: &[PathBuf], target: &str) -> Vec<PathBuf> {
    cd_paths(curs, target)
        .iter()
        .filter_map(|raw| {
            let physical = std::fs::canonicalize(raw).ok()?;
            (std::fs::canonicalize(normalize(raw)).ok() != Some(physical.clone()))
                .then_some(physical)
        })
        .collect()
}

/// Whether the `printf` format `fmt` surely has no `%n` conversion, which stores the
/// count of characters written so far in a variable. Each conversion is read as
/// `%[flags][width][.precision][length]letter`, with `*` for a width or precision; `%%`
/// is a percent sign. An escape that may make a `%` (`\045`, `\x25`, `\u0025`) or a
/// conversion that does not end reads as storing.
fn format_stores_nothing(fmt: &str) -> bool {
    let b = fmt.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' => match b.get(i + 1) {
                Some(c) if b"abcefnrtv\\\"'?".contains(c) => i += 2,
                _ => return false,
            },
            b'%' => {
                i += 1;
                if b.get(i) == Some(&b'%') {
                    i += 1;
                    continue;
                }
                while b.get(i).is_some_and(|c| b"-+ #0'".contains(c)) {
                    i += 1;
                }
                let digits = |i: &mut usize| {
                    if b.get(*i) == Some(&b'*') {
                        *i += 1;
                    } else {
                        while b.get(*i).is_some_and(u8::is_ascii_digit) {
                            *i += 1;
                        }
                    }
                };
                digits(&mut i);
                if b.get(i) == Some(&b'.') {
                    i += 1;
                    digits(&mut i);
                }
                while b.get(i).is_some_and(|c| b"hlLqjzt".contains(c)) {
                    i += 1;
                }
                match b.get(i) {
                    Some(c) if c.is_ascii_alphabetic() && *c != b'n' => i += 1,
                    _ => return false,
                }
            }
            _ => i += 1,
        }
    }
    true
}

/// Whether the options before `cd`'s operand are only `-L` (the default) and `--`.
fn plain_cd_options(args: &[String]) -> bool {
    for a in args {
        if a == "--"
            || a == "-"
            || !a.starts_with('-')
            || a[1..].bytes().all(|b| b.is_ascii_digit())
        {
            return true;
        }
        if a != "-L" {
            return false;
        }
    }
    true
}

/// Whether `c` may make `cd` other than the builtin: it follows a function definition
/// named `cd`, `pushd`, `popd`, `builtin`, `command` or `enable` (or one whose name
/// cannot be read), or is `enable`, `alias` or `shopt`
/// naming `cd`, `expand_aliases` or a word known only at run time.
fn overrides_cd(c: &SimpleCommand) -> bool {
    // `builtin cd`, `command cd` and `enable cd` reach the builtin only while those three
    // are not functions themselves (PR #55 review).
    let named_cd = |n: &String| {
        matches!(
            n.trim_matches(|ch| matches!(ch, '"' | '\'' | '\\')),
            "cd" | "pushd" | "popd" | "builtin" | "command" | "enable"
        ) || n.is_empty()
            || is_dynamic(n)
    };
    if c.defines.iter().any(named_cd) {
        return true;
    }
    let (exact, _) = shell_builtin(&c.argv);
    let argv = if exact.is_empty() { &c.argv[..] } else { exact };
    let Some((head, args)) = argv.split_first() else {
        return false;
    };
    matches!(
        basename(head).as_str(),
        "enable" | "alias" | "shopt" | "unalias"
    ) && args
        .iter()
        .any(|w| w.contains("cd") || w.contains("expand_aliases") || is_dynamic(w))
}

/// Whether `c` may turn on the physical mode in which `cd` follows symbolic links before
/// `..` (`set -P`, `set -o physical`).
fn sets_physical(c: &SimpleCommand) -> bool {
    let (exact, _) = shell_builtin(&c.argv);
    let argv = if exact.is_empty() { &c.argv[..] } else { exact };
    let Some((head, args)) = argv.split_first() else {
        return false;
    };
    basename(head) == "set"
        && args.iter().any(|w| {
            is_dynamic(w)
                || w.contains("physical")
                || ((w.starts_with('-') || w.starts_with('+')) && w.contains('P'))
        })
}

/// The operand of `cd`, `pushd` or `popd`: the first word after its options (`-L`, `-P`,
/// `-e`, `-@`, `-n`), `-` itself, or any word after `--`.
fn cd_operand(args: &[String]) -> Option<&String> {
    let mut words = args.iter();
    while let Some(a) = words.next() {
        if a == "--" {
            return words.next();
        }
        if a == "-" || !a.starts_with('-') || a[1..].bytes().all(|b| b.is_ascii_digit()) {
            return Some(a);
        }
    }
    None
}

/// One shell's directory as far as it can be followed: every directory it may be in and
/// whether those are all (`known`); `cd -`'s targets, `None` when unknown; the `pushd`
/// stack.
#[derive(Clone)]
struct ShellDir {
    curs: Vec<PathBuf>,
    known: bool,
    oldpwd: Option<Vec<PathBuf>>,
    stack: Vec<(Vec<PathBuf>, bool)>,
    /// The and-or spans the shell is in, outermost first ([`Span`]).
    spans: Vec<Span>,
}

/// The rest of an and-or list after a `cd X` that is certain within it: in
/// `cd X && R`, R runs only if the cd succeeded, so for R the shell is in X. `acc` holds
/// every directory the shell may have been in along the list, so that where the list
/// ends (it may have stopped at any element) the shell may be in any of them again.
#[derive(Clone)]
struct Span {
    list: u32,
    from: u32,
    acc: Vec<PathBuf>,
    acc_known: bool,
}

impl Span {
    /// Whether `c` runs only where the list got past the cd: it is in a later element of
    /// the same list, with no `||` from the cd up to it.
    fn holds_for(&self, c: &SimpleCommand) -> bool {
        c.lists.iter().any(|p| {
            p.list == self.list && p.elem > self.from && p.last_or.is_none_or(|o| o < self.from)
        })
    }
}

/// The state of shell `path`, made on its first command from its nearest enclosing shell
/// as that shell is at that point (a child shell starts where its parent is).
fn shell_dir<'a>(shells: &'a mut HashMap<Vec<u32>, ShellDir>, path: &[u32]) -> &'a mut ShellDir {
    if !shells.contains_key(path) {
        let parent = (0..path.len())
            .rev()
            .find_map(|n| shells.get(&path[..n]))
            .cloned()
            .expect("the outermost shell is always present");
        shells.insert(path.to_vec(), parent);
    }
    shells.get_mut(path).expect("just inserted")
}

fn track_cwds(cx: &Ctx, cmds: &[SimpleCommand], cwd: &Path) -> CwdTrack {
    let home = normalize(&cx.p.home);
    let start = normalize(cwd);
    // Each shell's directory (PR #53 review, G1): a `cd` moves only the shell it runs in,
    // and a child shell starts from its parent's directory at that point. The environment's
    // OLDPWD is not known. Where a move used to be read more loosely (`cd -` as `cd`,
    // `popd` and `pushd` as staying put), that reading stays among the possibilities, so no
    // verdict is looser than before.
    let mut shells: HashMap<Vec<u32>, ShellDir> = HashMap::new();
    shells.insert(
        Vec::new(),
        ShellDir {
            curs: vec![start.clone()],
            known: true,
            oldpwd: None,
            stack: Vec::new(),
            spans: Vec::new(),
        },
    );
    // Where the shell would be if every builtin `cd`, in a child shell too, moved one
    // shell: the reading before child shells were told apart, followed beside the shells
    // so no verdict loosens.
    let mut chain: Vec<PathBuf> = vec![start.clone()];
    let mut chain_known = true;
    let mut cwds = vec![start];
    let mut taint_after: Option<usize> = None;
    let mut taint_all = false;
    let mut unknown = Vec::with_capacity(cmds.len());
    let mut cdpath: Vec<PathBuf> = Vec::new();
    // CDPATH may have been set to a value not known here (PR #53 re-review): every
    // relative cd after that may go anywhere.
    let mut cdpath_unknown = false;
    let mut largest = 0;
    let anywhere = [home.clone(), PathBuf::from("/")];
    // `cd` may not be the builtin (a function, `enable -n cd`, an alias), or the shell may
    // follow paths physically (`set -P`): no cd after that is certain.
    let mut cd_overridden = false;
    let mut physical = false;
    for (i, c) in cmds.iter().enumerate() {
        // An and-or span ends at the first command that may run without the cd having
        // succeeded; the shell may then be anywhere the list could have left it.
        for sh in shells.values_mut() {
            if let Some(k) = sh.spans.iter().position(|sp| !sp.holds_for(c)) {
                for sp in sh.spans.drain(k..).rev() {
                    sh.curs.extend(sp.acc);
                    sh.known &= sp.acc_known;
                }
                sh.known &= bound(&mut sh.curs);
            }
        }
        cd_overridden |= overrides_cd(c);
        physical |= sets_physical(c);
        let sh = shell_dir(&mut shells, &c.shell);
        // A command tmux runs is in its session's directory (Ruling S33).
        unknown.push(c.elsewhere || !(sh.known && chain_known));
        // Once a shell's directory is unknown, its relative paths need approval whatever
        // its possible directories are, so they stop joining `cwds`; the chain's still do,
        // as at db18a23 (PR #53, Greptile round 6). Every relative path word would
        // otherwise be judged against a set that grows with each move.
        let was_known = sh.known;
        for (name, value) in &c.assignments {
            if name == "CDPATH" {
                taint_after.get_or_insert(i);
                for base in sh.curs.iter().chain(&chain) {
                    cdpath.extend(value.split(':').map(|d| {
                        normalize(&base.join(expand_home(d, &home).unwrap_or_else(|| d.to_owned())))
                    }));
                }
                cwds.extend(anywhere.iter().cloned());
            }
            if name == "OLDPWD" {
                taint_after.get_or_insert(i);
                sh.oldpwd = None;
            }
        }
        // OLDPWD set or unset without an assignment leaves `cd -` unknown (PR #53 review,
        // B4 and B5).
        if may_set(c, "OLDPWD") {
            taint_after.get_or_insert(i);
            sh.oldpwd = None;
        }
        if may_set(c, "CDPATH") {
            taint_after.get_or_insert(i);
            cdpath_unknown = true;
            cwds.extend(anywhere.iter().cloned());
        }
        // `.` and `source` run a file in this shell, and the file is not read here: it may
        // move the shell anywhere (PR #53 review, Greptile round 2).
        if strip_wrappers(&c.argv, Strip::All)
            .first()
            .is_some_and(|n| matches!(basename(n).as_str(), "." | "source"))
        {
            taint_after.get_or_insert(i);
            sh.known = false;
            cwds.extend(anywhere.iter().cloned());
            continue;
        }
        // Only a bare `cd`, `pushd` or `popd`, alone or behind `builtin` or `command`,
        // moves the shell it runs in (review Q4): `CD` is not the builtin, and any other
        // wrapper (`nohup`, `env`, `timeout`) execs an external `cd`. A name that is one
        // only otherwise may still be one: its target forks the possible directories and
        // nothing after it is approved automatically.
        let (exact, same) = shell_builtin(&c.argv);
        let builtin_cd = exact
            .first()
            .is_some_and(|n| matches!(n.as_str(), "cd" | "pushd" | "popd"));
        let argv = if builtin_cd {
            exact
        } else {
            strip_wrappers(&c.argv, Strip::All)
        };
        let Some((name, args)) = argv.split_first() else {
            continue;
        };
        let name = basename(name);
        if !matches!(name.as_str(), "cd" | "pushd" | "popd") {
            continue;
        }
        let target = cd_operand(args);
        // A literal target that names a directory (not `-` or a stack index).
        let literal = target
            .filter(|t| {
                name != "popd"
                    && !c.non_literal
                    && !is_dynamic(t)
                    && *t != "-"
                    && !t.starts_with('+')
                    && !(t.starts_with('-') && t.len() > 1)
            })
            .map(|t| expand_home(t, &home).unwrap_or_else(|| t.clone()));
        // Where `chain` goes: a literal target or `cd` alone; anything else leaves it.
        let chain_next: Option<Vec<PathBuf>> = match (&literal, name.as_str(), target) {
            (Some(t), _, _) if Path::new(t).is_absolute() => Some(vec![normalize(Path::new(t))]),
            (Some(t), _, _) => Some(
                chain
                    .iter()
                    .chain(&cdpath)
                    .map(|d| normalize(&d.join(t)))
                    .collect(),
            ),
            (None, "cd", None) => Some(vec![home.clone()]),
            _ => None,
        };
        // Where this shell may be next, and whether that is all.
        let (mut next, mut next_known): (Vec<PathBuf>, bool) = match (name.as_str(), target) {
            (_, Some(_)) if literal.is_some() => {
                let t = literal.as_deref().unwrap_or_default();
                if Path::new(t).is_absolute() {
                    (vec![normalize(Path::new(t))], true)
                } else {
                    // With CDPATH set, a relative target may resolve under any entry.
                    let mut d: Vec<PathBuf> =
                        sh.curs.iter().map(|d| normalize(&d.join(t))).collect();
                    d.extend(cdpath.iter().map(|base| normalize(&base.join(t))));
                    (d, sh.known && cdpath.is_empty() && !cdpath_unknown)
                }
            }
            ("cd", None) => (vec![home.clone()], true),
            // `cd -` was read as `cd`, so home stays possible.
            ("cd", Some(t)) if t == "-" => match &sh.oldpwd {
                Some(d) => (d.iter().cloned().chain([home.clone()]).collect(), true),
                None => (vec![home.clone()], false),
            },
            // `popd` and `pushd` with no operand were read as staying put.
            ("popd", None) => match sh.stack.pop() {
                Some((d, k)) => (
                    d.into_iter().chain(sh.curs.iter().cloned()).collect(),
                    k && sh.known,
                ),
                None => (sh.curs.clone(), false),
            },
            ("pushd", None) => match sh.stack.pop() {
                Some((d, k)) => {
                    sh.stack.push((sh.curs.clone(), sh.known));
                    (
                        d.into_iter().chain(sh.curs.iter().cloned()).collect(),
                        k && sh.known,
                    )
                }
                None => (sh.curs.clone(), false),
            },
            _ => (sh.curs.clone(), false),
        };
        // `pushd -n DIR` only adds DIR to the stack, and `popd -n` only drops an entry:
        // neither moves the shell (PR #53 review, B3).
        let no_move = matches!(name.as_str(), "pushd" | "popd")
            && args
                .iter()
                .take_while(|a| *a != "--")
                .any(|a| a.starts_with('-') && a.len() > 1 && a[1..].contains('n'));
        if no_move {
            if name == "pushd" && literal.is_some() {
                let mut entry = next.clone();
                let within = bound(&mut entry);
                sh.stack.push((entry, next_known && within));
            }
            next = sh.curs.clone();
            next_known = sh.known;
        }
        // A `cd` that may or may not move the shell (a folded name, a path, another
        // wrapper, or `builtin --`, which was read as not moving before) forks the
        // possible directories: those where it moved, and those where it did not (PR #50
        // review, G2).
        if !builtin_cd || !same {
            taint_after.get_or_insert(i);
            if was_known {
                cwds.extend(next.iter().cloned());
            }
            if !next_known {
                cwds.extend(anywhere.iter().cloned());
            }
            sh.curs.extend(next);
            sh.known &= next_known;
            sh.known &= bound(&mut sh.curs);
            chain.extend(chain_next.into_iter().flatten());
            chain_known &= bound(&mut chain);
            cwds.extend(chain.iter().cloned());
            continue;
        }
        // In a loop or function body, a `cd` that is not to a fixed directory in the
        // project may run any number of times: `cd ..` three times reaches home. Every
        // directory above, home and `/` become possible cwds.
        let fixed_inside = literal
            .as_ref()
            .map(PathBuf::from)
            .is_some_and(|t| t.is_absolute() && cx.inside_root(&t));
        if c.repeats && !fixed_inside {
            taint_all = true;
            for d in sh.curs.iter().chain(&chain) {
                cwds.extend(d.ancestors().map(Path::to_path_buf));
            }
            cwds.extend(anywhere.iter().cloned());
        }
        if name == "pushd" && literal.is_some() && !no_move {
            sh.stack.push((sh.curs.clone(), sh.known));
        }
        if name == "popd" && target.is_some() {
            // `popd +N` and `-N` drop an entry; which one is not followed.
            sh.stack.clear();
            next_known = false;
        }
        // `cd -`, `popd`, `pushd` without a directory and a target known only at run time
        // keep what they did before this was tracked: home and `/` may be the shell's
        // directory, and nothing after them is approved automatically.
        if literal.is_none() && !(name == "cd" && target.is_none()) {
            taint_after.get_or_insert(i);
            cwds.extend(anywhere.iter().cloned());
        }
        // With `-P` or `set -P` the shell goes where the kernel resolves the path: past a
        // symbolic link, `link/..` is not the folded path, so that directory is possible
        // too (PR #53 re-review).
        if let Some(t) = literal.as_deref()
            && !no_move
        {
            next.extend(physical_dirs(&sh.curs, t));
        }
        if !next_known
            || next.iter().any(|d| !cx.inside_root(d))
            || (name == "cd" && target.is_none())
        {
            taint_after.get_or_insert(i);
        }
        if !next_known {
            cwds.extend(anywhere.iter().cloned());
        }
        let mut seen = std::collections::HashSet::new();
        next.retain(|d| seen.insert(d.clone()));
        if was_known {
            cwds.extend(next.iter().cloned());
        }
        // A move may not run (`false && cd a`, a failed redirect) or may fail (a missing
        // or locked directory, a second operand), and whether it does is not known here:
        // the shell's possible directories only grow (PR #53 review, B1; re-review of
        // c86362e). OLDPWD is then where the shell was, or what it was before, the
        // environment's, which is not known: `cd -` after any move is unknown.
        sh.oldpwd = None;
        // And-or certainty: a `cd` that is a whole element of an and-or list, first or
        // after `&&`, makes every later element up to a `||` run only where it succeeded,
        // so for those the shell is in the target from each possible directory. Only a
        // plain builtin `cd` to a literal target, with no CDPATH and no physical mode,
        // ends up there; anything else adds as below.
        let span_at = c.lists.last().filter(|p| p.whole && p.op != ListOp::Or);
        let certain = name == "cd"
            && builtin_cd
            && same
            && literal.is_some()
            && plain_cd_options(args)
            && cdpath.is_empty()
            && !cdpath_unknown
            && !cd_overridden
            && !physical
            && !c.repeats;
        if let Some(p) = span_at.filter(|_| certain) {
            let before = std::mem::take(&mut sh.curs);
            match sh.spans.last_mut() {
                Some(sp) if sp.list == p.list => {
                    sp.acc.extend(before);
                    sp.acc_known &= sh.known && bound(&mut sp.acc);
                }
                _ => {
                    let mut acc = before;
                    let acc_known = sh.known && bound(&mut acc);
                    sh.spans.push(Span {
                        list: p.list,
                        from: p.elem,
                        acc,
                        acc_known,
                    });
                }
            }
            sh.curs = next;
            let within = bound(&mut sh.curs);
            sh.known = next_known && within;
        } else {
            // Every set is bounded on every move, known or not, so a long chain of moves
            // stays linear (PR #53, Greptile round 6).
            sh.curs.extend(next);
            let within = bound(&mut sh.curs);
            sh.known = sh.known && next_known && within;
        }
        if sh.stack.len() > MAX_CWDS {
            // The oldest entries go; a `popd` past them finds the stack unknown.
            sh.stack.drain(..sh.stack.len() - MAX_CWDS);
        }
        if let Some(d) = chain_next {
            chain = d;
        }
        chain_known &= bound(&mut chain);
        cwds.extend(chain.iter().cloned());
        largest = largest
            .max(sh.curs.len())
            .max(sh.stack.len())
            .max(sh.oldpwd.as_ref().map_or(0, Vec::len))
            .max(chain.len());
    }
    let mut seen = std::collections::HashSet::new();
    cwds.retain(|d| seen.insert(d.clone()));
    CwdTrack {
        cwds,
        taint_after,
        taint_all,
        unknown,
        largest,
    }
}

/// Removes repeats from `dirs` and keeps it to [`MAX_CWDS`]; `false` when there were
/// more, so the shell's directory is no longer known.
fn bound(dirs: &mut Vec<PathBuf>) -> bool {
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    let within = dirs.len() <= MAX_CWDS;
    dirs.truncate(MAX_CWDS);
    within
}

/// Whether `c` names a path relative to the shell's directory: a relative path word or
/// command name, or a relative redirect target.
fn names_relative_path(c: &SimpleCommand) -> bool {
    let relative = |w: &str| !w.is_empty() && !w.starts_with('/') && !w.starts_with('~');
    let (skip, _) = non_path_words(c);
    path_words(c, &skip).into_iter().any(relative)
        || c.redirects
            .iter()
            .filter(|r| !r.is_data())
            .filter_map(|r| r.output_file().or_else(|| r.input_file()))
            .any(|t| relative(t) && t != "/dev/null")
}

/// A path git reads, from one operand, and how git matches it.
struct GitPath {
    /// The operand as written.
    word: String,
    /// The path, magic removed as the policy has always read it.
    path: String,
    /// The path after the magic git reads (`:/!:x` is `x`).
    rest: String,
    magic: crate::git::Magic,
    /// Matched without regard to case: `icase` magic, `--icase-pathspecs` or
    /// `GIT_ICASE_PATHSPECS`.
    icase: bool,
    /// git may read it as a pathspec, which it matches as its own glob, not the shell's;
    /// a `REV:PATH` or index path is a literal path.
    pathspec: bool,
}

/// The paths git reads from its objects, index or work tree: `REV:PATH`, `:PATH` and
/// `:N:PATH` operands, `:/PATH` and `:(magic)PATH` pathspecs, every word after `--`, and,
/// for a subcommand that prints file contents, every operand (a revision such as `HEAD`
/// read as a path names nothing). An empty path is the top of the repository.
fn git_rev_paths(c: &SimpleCommand, vars: &[(String, Option<String>)]) -> Vec<GitPath> {
    let Some(args) = git_words(c) else {
        return Vec::new();
    };
    let args = &args[..];
    let g = git_args(args);
    let Some(sub) = g.sub else {
        return Vec::new();
    };
    let icase = g.globals.iter().any(|(f, _)| f == "--icase-pathspecs")
        || vars.iter().any(|(n, _)| n == "GIT_ICASE_PATHSPECS");
    let plain = |a: &str, path: String| GitPath {
        word: a.to_owned(),
        rest: path.clone(),
        path,
        magic: crate::git::Magic::default(),
        icase,
        pathspec: false,
    };
    // A word git may read as a pathspec without magic.
    let plain_spec = |a: &str| GitPath {
        pathspec: true,
        ..plain(a, a.to_owned())
    };
    // A pathspec `:/PATH` or `:(magic)PATH` is from the top of the repository.
    let pathspec = |a: &str| -> GitPath {
        let (magic, rest) = crate::git::pathspec_magic_of(a);
        let b = a.strip_prefix(':').unwrap_or(a);
        let b = match b.strip_prefix('(') {
            Some(magic) => magic.split_once(')').map_or("", |(_, p)| p),
            None => b,
        };
        GitPath {
            word: a.to_owned(),
            path: b.trim_start_matches(['/', '!', '^']).to_owned(),
            rest: rest.trim_start_matches('/').to_owned(),
            icase: icase || magic.icase,
            magic,
            pathspec: true,
        }
    };
    let mut out = Vec::new();
    let mut after_dashes = false;
    let content = crate::git::reads_content(args, vars);
    // Whether a word before `--` is certainly an operand of a subcommand that reads its
    // operands only as pathspecs: the word before it is no option, or an option known to
    // leave the next word alone. Otherwise it may be an option's value (`commit -m ':-)'`).
    let pathspec_only = crate::git::pathspec_operands(&args[sub]);
    let mut prev: Option<&str> = None;
    for a in &args[sub + 1..] {
        let operand = pathspec_only
            && prev
                .is_none_or(|w| !w.starts_with('-') || crate::git::takes_no_value(&args[sub], w));
        prev = Some(a);
        if a == "--" && !after_dashes {
            after_dashes = true;
        } else if after_dashes || (content && !a.starts_with('-') && !a.contains(':')) {
            out.push(if a.starts_with(':') {
                pathspec(a)
            } else {
                plain_spec(a)
            });
        } else if a.starts_with('-') || a.contains("://") {
            continue;
        } else if let Some(rest) = a.strip_prefix(':') {
            out.push(match rest.split_once(':') {
                Some(("0" | "1" | "2" | "3", path)) => plain(a, path.to_owned()),
                // Read as a revision first: with magic git refuses, the index entry is
                // the only reading that reads anything, and it is the old strip. So is
                // a word that may be an option's value.
                _ => match pathspec(a) {
                    gp if gp.magic.unknown && !operand => plain(a, gp.path),
                    gp => gp,
                },
            });
        } else if let Some((_, path)) = a.split_once(':') {
            out.push(plain(a, path.trim_start_matches('/').to_owned()));
        }
    }
    out
}

/// The words the secret check reads for one git path: the path as written and after its
/// magic; under `icase`, its lower and upper case and a pattern matching any case; and
/// for a pathspec pattern, magic or not, the readings git's own matching adds to a
/// glob's: a leading `*` or `?` that matches a leading `.`, and a `*` that reaches across
/// `/` (except under `glob` magic), so `:(icase)*.ENV` and `*.env` are read as `.env` at
/// any depth.
fn git_path_variants(gp: &GitPath) -> Vec<String> {
    let mut out = vec![gp.path.clone()];
    let mut push = |s: String| {
        if !out.contains(&s) {
            out.push(s);
        }
    };
    push(gp.rest.clone());
    let rest = gp.rest.as_str();
    if gp.icase {
        if !has_glob(rest) && rest.bytes().any(|b| b.is_ascii_alphabetic()) {
            let any_case: String = rest
                .chars()
                .map(|ch| {
                    if ch.is_ascii_alphabetic() {
                        format!("[{}{}]", ch.to_ascii_lowercase(), ch.to_ascii_uppercase())
                    } else {
                        ch.to_string()
                    }
                })
                .collect();
            push(any_case);
        }
        push(rest.to_lowercase());
        push(rest.to_uppercase());
    }
    if gp.pathspec && !gp.magic.literal && has_glob(rest) {
        let (dir, last) = match rest.rsplit_once('/') {
            Some((d, l)) => (Some(d), l),
            None => (None, rest),
        };
        // The last component a match ends in: the pattern's own, or, where a `*` may
        // reach across `/`, the rest of it from that `*`.
        let mut finals = vec![last.to_owned()];
        if !gp.magic.glob {
            finals.extend(
                last.match_indices('*')
                    .map(|(j, _)| format!("*{}", &last[j + 1..])),
            );
        }
        let wild_only = |s: &str| s.chars().all(|ch| matches!(ch, '*' | '?'));
        // A leading wildcard that matches a leading `.`; one made only of wildcards is
        // left to the glob as written, so `:(glob)docs/**` stays as it was.
        let dotted = |f: &str| -> Vec<String> {
            if let Some(after) = f.strip_prefix('*').map(|a| a.trim_start_matches('*'))
                && !wild_only(after)
            {
                vec![after.to_owned(), format!(".{f}")]
            } else if let Some(after) = f.strip_prefix('?')
                && !wild_only(after)
            {
                vec![format!(".{after}")]
            } else if f.starts_with('[')
                && let Some(k) = f.get(2..).and_then(|t| t.find(']'))
                && !wild_only(&f[k + 3..])
            {
                vec![format!(".{}", &f[k + 3..])]
            } else {
                Vec::new()
            }
        };
        let literal_dir: Vec<&str> = rest.split('/').take_while(|comp| !has_glob(comp)).collect();
        let deeper = |leaf: &str| match literal_dir.join("/") {
            d if d.is_empty() => format!("**/{leaf}"),
            d => format!("{d}/**/{leaf}"),
        };
        for (i, f) in finals.iter().enumerate() {
            for leaf in dotted(f) {
                if i == 0 {
                    push(match dir {
                        Some(d) => format!("{d}/{leaf}"),
                        None => leaf.clone(),
                    });
                }
                if !gp.magic.glob && rest.contains('*') {
                    push(deeper(&leaf));
                }
            }
        }
    }
    out
}

/// Whether `c` may print file contents from a repository: any git command but a quiet
/// form under quiet global options and variables (Task 13b).
fn reads_git_content(c: &SimpleCommand, vars: &[(String, Option<String>)]) -> bool {
    git_words(c).is_some_and(|args| crate::git::reads_content(&args, vars))
}

/// The words after `git` that `c` runs: its arguments for `git`, and for a `git-<sub>`
/// program run by its own name (`git-log -p`), `<sub>` and its arguments, as `git <sub>`
/// would run it.
fn git_words(c: &SimpleCommand) -> Option<Vec<String>> {
    let argv = strip_wrappers(&c.argv, Strip::All);
    let (name, args) = argv.split_first()?;
    let name = basename(name);
    if name == "git" {
        return Some(args.to_vec());
    }
    let sub = name.strip_prefix("git-").filter(|s| !s.is_empty())?;
    Some(
        std::iter::once(sub.to_owned())
            .chain(args.iter().cloned())
            .collect(),
    )
}

/// The variables a bare or declared assignment sets anywhere in the line (`export
/// GIT_PAGER=x; git log`), with their values where given.
fn line_vars(cmds: &[SimpleCommand]) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for d in cmds {
        let declares = match d.argv.first() {
            None => true,
            Some(name) => matches!(
                basename(name).as_str(),
                "export" | "declare" | "typeset" | "local" | "readonly"
            ),
        };
        if !declares {
            continue;
        }
        out.extend(
            d.assignments
                .iter()
                .map(|(n, v)| (n.clone(), Some(v.clone()))),
        );
        for w in d.argv.iter().skip(1).filter(|w| !w.starts_with('-')) {
            out.push(match w.split_once('=') {
                Some((n, v)) => (n.to_owned(), Some(v.to_owned())),
                None => (w.clone(), None),
            });
        }
    }
    out
}

/// The variables set for `c`: its prefix assignments, `NAME=value` words of the wrappers
/// before it (`env GIT_PAGER=x git log`), and `line`'s.
fn git_vars(c: &SimpleCommand, line: &[(String, Option<String>)]) -> Vec<(String, Option<String>)> {
    let stripped = strip_wrappers(&c.argv, Strip::All);
    let wrappers = &c.argv[..c.argv.len() - stripped.len()];
    let is_name = |n: &str| {
        !n.is_empty()
            && !n.starts_with(|ch: char| ch.is_ascii_digit())
            && n.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
    };
    c.assignments
        .iter()
        .map(|(n, v)| (n.clone(), Some(v.clone())))
        .chain(
            wrappers
                .iter()
                .filter_map(|w| w.split_once('='))
                .filter(|(n, _)| is_name(n))
                .map(|(n, v)| (n.to_owned(), Some(v.to_owned()))),
        )
        .chain(line.iter().cloned())
        .collect()
}

/// The directories a git command works in, normalized and as written, and why it needs a
/// person if one is outside the project or known only at run time.
#[derive(Default)]
struct GitDirs {
    dirs: Vec<PathBuf>,
    raw: Vec<PathBuf>,
    leaves: Option<String>,
}

/// The directories `git -C DIR`, `--work-tree=DIR` and `--git-dir=DIR` make `c` work in,
/// from each cwd,
/// and why `c` needs a person if one of them is outside the project or known only at
/// run time.
fn git_dirs(cx: &Ctx, c: &SimpleCommand, cwds: &[PathBuf]) -> GitDirs {
    let argv = strip_wrappers(&c.argv, Strip::All);
    let Some((name, args)) = argv.split_first() else {
        return GitDirs::default();
    };
    if basename(name) != "git" {
        return GitDirs::default();
    }
    let mut bases = cwds.to_vec();
    let mut raw_bases = cwds.to_vec();
    let mut dirs = Vec::new();
    let mut raw = Vec::new();
    for (flag, value) in git_args(args).globals {
        if !matches!(flag.as_str(), "-C" | "--work-tree" | "--git-dir") {
            continue;
        }
        let Some(v) = value else { continue };
        if is_dynamic(&v) {
            return GitDirs {
                dirs,
                raw,
                leaves: Some(format!(
                    "`{}` runs git in {v}, a directory known only at run time",
                    show(c)
                )),
            };
        }
        let v = expand_home(&v, &cx.p.home).unwrap_or(v);
        let here: Vec<PathBuf> = bases.iter().map(|b| normalize(&b.join(&v))).collect();
        // As written, so `link/..` resolves through the link as git's chdir does.
        let raw_here: Vec<PathBuf> = raw_bases.iter().map(|b| b.join(&v)).collect();
        dirs.extend(here.iter().cloned());
        raw.extend(raw_here.iter().cloned());
        // `-C` moves git's cwd, so later ones and `--work-tree` resolve from it.
        if flag == "-C" {
            bases = here;
            raw_bases = raw_here;
        }
    }
    let leaves = dirs.iter().find(|d| !cx.inside_root(d)).map(|d| {
        format!(
            "`{}` runs git in {}, outside the project",
            show(c),
            d.display()
        )
    });
    GitDirs { dirs, raw, leaves }
}

/// Whether a shell word may name a secret path, read as a path from each possible cwd,
/// with home expanded, and including the part after an `=` (`--key=~/.ssh/id`).
/// Brace expansions larger than this ask rather than being checked word by word.
const BRACE_LIMIT: usize = 1024;

fn word_secrecy(cx: &Ctx, word: &str, cwds: &[PathBuf]) -> Secrecy {
    // Brace expansion first: `.{e,x}nv` is `.env` and `.xnv`. A larger one asks (above).
    let Some(words) = expand_braces(word, BRACE_LIMIT) else {
        return Secrecy::Not;
    };
    words
        .iter()
        .map(|w| expanded_word_secrecy(cx, w, cwds))
        .max()
        .unwrap_or(Secrecy::Not)
}

fn expanded_word_secrecy(cx: &Ctx, word: &str, cwds: &[PathBuf]) -> Secrecy {
    let mut worst = Secrecy::Not;
    let mut candidates = vec![word.to_owned()];
    if let Some((_, after)) = word.split_once('=') {
        candidates.push(after.to_owned());
    }
    // Text attached to a short option, after any letter of the cluster: `grep -if.env`
    // and `file -bm.env` both read `.env`.
    if word.starts_with('-') && !word.starts_with("--") {
        candidates.extend(
            word.char_indices()
                .skip(2)
                .map(|(i, _)| word[i..].to_owned()),
        );
    }
    // `@FILE` and `<FILE` name files to read in curl and the like, anywhere in a value:
    // the rest is split on `,`, `;` and `"`, and `name=`, `type=`, `filename=` and
    // `headers=` prefixes are dropped, so every segment is checked as a path
    // (`-F 'f=@"a",".env"'`, `-F 'f=@a;filename=x,.env'`, `--variable x@.env`).
    let file_refs: Vec<String> = word
        .match_indices(['@', '<'])
        .flat_map(|(i, _)| {
            word[i + 1..]
                .split([',', ';', '"'])
                .map(|seg| {
                    ["name=", "type=", "filename=", "headers="]
                        .iter()
                        .find_map(|p| seg.strip_prefix(p))
                        .unwrap_or(seg)
                        .to_owned()
                })
                .collect::<Vec<_>>()
        })
        .filter(|f| !f.is_empty())
        .collect();
    candidates.extend(file_refs);
    // A word that substitutes its directory (`$(cmd)/.ssh/id_rsa`) could start at home or
    // at the Fusor directory, so each static tail after a `/` is tried from both; and from
    // each directory the command may run in and the project root, for `.fusorignore`
    // (`$(pwd)/secret.yaml`).
    let dynamic = word.contains(['$', '`']);
    if dynamic {
        for (i, _) in word.match_indices('/') {
            let tail = &word[i + 1..];
            if tail.is_empty() {
                continue;
            }
            for b in cwds.iter().chain([&cx.p.project_root]) {
                let found = if tail.contains(['$', '`']) {
                    dynamic_ignored(cx, tail, b)
                } else if has_glob(tail) {
                    cx.glob_ignored(&b.join(tail))
                } else if cx.ignored(&b.join(tail)) {
                    Secrecy::Ignored
                } else {
                    Secrecy::Not
                };
                worst = worst.max(found);
            }
        }
    }
    if dynamic {
        for (i, _) in word.match_indices('/') {
            let tail = &word[i + 1..];
            if tail.contains(['$', '`']) {
                continue;
            }
            for b in [&cx.p.home, &cx.p.fusor_dir] {
                worst = worst.max(expanded_word_secrecy(cx, tail, &[normalize(b)]));
                if worst == Secrecy::Secret {
                    return worst;
                }
            }
        }
    }
    for candidate in candidates {
        // `~+` and `~-` are the current and previous directories: any directory the
        // command may be in.
        let relative_to_cwd = candidate
            .strip_prefix("~+")
            .or_else(|| candidate.strip_prefix("~-"))
            .filter(|rest| rest.is_empty() || rest.starts_with('/'));
        let mut bases = cwds.to_vec();
        if candidate.starts_with("~-") {
            // The previous directory comes from the environment: it may be anywhere.
            bases.extend([normalize(&cx.p.home), PathBuf::from("/")]);
        }
        let candidate = match relative_to_cwd {
            Some(rest) => format!(".{rest}"),
            None => expand_home(&candidate, &cx.p.home).unwrap_or(candidate),
        };
        // Each expansion or substitution stands for any text.
        let raw = candidate;
        // A run-time part beside a literal secret name (`${x}.env`, `"$d"/.env`) is judged
        // by its literal part: with each expansion empty, as Bash reads an unset variable,
        // a word that names a secret is a secret read (Task 12b).
        if raw.contains(['$', '`']) {
            let empty = dynamic_as(&raw, None);
            if !empty.is_empty() {
                for cwd in &bases {
                    let path = cwd.join(&empty);
                    let found = if has_glob(&empty) {
                        cx.glob_secrecy(&path)
                    } else {
                        cx.secrecy(&path)
                    };
                    if found == Secrecy::Secret {
                        return found;
                    }
                }
            }
        }
        let candidate = dynamic_as_glob(&raw);
        if candidate.is_empty() {
            continue;
        }
        let globbed = candidate.contains(['*', '?', '[']);
        for cwd in &bases {
            // Joined as written: `link/..` must go through the link, so no lexical
            // normalization before the link walk.
            let path = cwd.join(&candidate);
            let found = if globbed {
                // A pattern is expanded for `.fusorignore`, quoted or not, after the word
                // as written is checked; a word known only at run time is read by its
                // static text, here and in its tails (above).
                let ignored = if dynamic {
                    dynamic_ignored(cx, &raw, cwd)
                } else {
                    cx.glob_ignored(&path)
                };
                cx.glob_secrecy(&path).max(ignored)
            } else {
                cx.secrecy(&path)
            };
            worst = worst.max(found);
            if worst == Secrecy::Secret {
                return worst;
            }
        }
    }
    worst
}

/// Whether a `git checkout`/`restore` operand names a revision rather than a path: `HEAD`,
/// `@`, any `*_HEAD` (`ORIG_HEAD`, `MERGE_HEAD`; `FETCH_HEAD` has its own rule), revision
/// syntax (`~`, `^`, `@{`), or a branch, tag or remote ref of the project's repository
/// (loose or in `packed-refs`). A name that also exists as a path from some cwd stays a
/// path, to fail safe.
fn is_git_revision(name: &str, project_root: &Path, cwds: &[PathBuf]) -> bool {
    if cwds
        .iter()
        .any(|d| std::fs::symlink_metadata(d.join(name)).is_ok())
    {
        return false;
    }
    if name == "HEAD" || name == "@" || name.ends_with("_HEAD") {
        return true;
    }
    if name.contains(['~', '^']) || name.contains("@{") {
        return true;
    }
    let git = project_root.join(".git");
    let loose = ["refs/heads", "refs/tags", "refs/remotes"]
        .iter()
        .any(|d| git.join(d).join(name).is_file());
    let packed = std::fs::read_to_string(git.join("packed-refs")).is_ok_and(|text| {
        text.lines().any(|l| {
            l.split_whitespace().nth(1).is_some_and(|r| {
                ["refs/heads/", "refs/tags/", "refs/remotes/"]
                    .iter()
                    .any(|p| r.strip_prefix(p) == Some(name))
            })
        })
    });
    loose || packed
}

/// What a command writes through its operands.
#[derive(Default)]
struct Writes {
    /// Paths it may write.
    targets: Vec<String>,
    /// Paths it copies, moves or links, whose own kind matters (a `.git` or git directory
    /// copied anywhere plants a repository; a moved protected path is changed).
    sources: Vec<String>,
}

/// The paths a command writes: for `cp`, `mv`, `install`, `ln` and `rsync`, every
/// non-option word (GNU options may follow the operands, so the destination need not be
/// last), the value of `t` in any short cluster (`-vt DIR`, `-at.git/hooks`), and of any
/// prefix of `--target-directory` down to `--t`, plus `DEST/basename(SOURCE)` for each
/// pair; the files of `tee`; `dd of=FILE`; the files `sed`/`perl` edit in place (`-i`
/// in a cluster or any prefix of `--in-place` down to `--i`; the script word is checked
/// too, which is harmless); and every non-option word of `rm`, `unlink`, `truncate` and
/// `shred`, which remove or empty what they name (an option's value, such as a size, is
/// checked too, which is harmless).
fn write_targets(argv: &[String]) -> Writes {
    let Some((name, args)) = argv.split_first() else {
        return Writes::default();
    };
    let operands = || {
        let mut out = Vec::new();
        let mut after_dashes = false;
        for a in args {
            if after_dashes || a == "-" || !a.starts_with('-') {
                out.push(a.clone());
            } else if a == "--" {
                after_dashes = true;
            }
        }
        out
    };
    let long_prefix = |a: &str, full: &str| {
        let word = a.split('=').next().unwrap_or(a);
        word.len() > 2 && full.starts_with(word)
    };
    let in_place = |flag: char| {
        args.iter().any(|a| {
            (is_short_cluster(a) && a.contains(flag))
                || (a.starts_with("--") && long_prefix(a, "--in-place"))
        })
    };
    let tool = basename(name);
    match tool.as_str() {
        "cp" | "mv" | "install" | "ln" | "rsync" => {
            let mut dirs = Vec::new();
            let mut rsync_dirs: Vec<String> = Vec::new();
            let mut i = 0;
            while let Some(a) = args.get(i) {
                i += 1;
                if a == "--" {
                    break;
                }
                // rsync writes backups, logs, temporary and partial files elsewhere.
                if tool == "rsync"
                    && a.starts_with("--")
                    && [
                        "--backup-dir",
                        "--log-file",
                        "--temp-dir",
                        "--partial-dir",
                        "--write-batch",
                        "--only-write-batch",
                    ]
                    .iter()
                    .any(|o| long_prefix(a, o))
                {
                    let value = match a.split_once('=') {
                        Some((_, v)) => Some(v.to_owned()),
                        None => args.get(i).cloned(),
                    };
                    if let Some(v) = value {
                        // A batch file also writes `PATH.sh`.
                        if a.contains("write-b") || a.contains("only-w") {
                            rsync_dirs.push(format!("{v}.sh"));
                        }
                        rsync_dirs.push(v);
                    }
                    continue;
                }
                // `-T DIR`, `-TDIR` or `-aTDIR`: the temporary directory.
                if tool == "rsync"
                    && is_short_cluster(a)
                    && let Some(k) = a[1..].find('T')
                {
                    let rest = &a[1 + k + 1..];
                    if rest.is_empty() {
                        rsync_dirs.extend(args.get(i).cloned());
                    } else {
                        rsync_dirs.push(rest.to_owned());
                    }
                    continue;
                }
                if a.starts_with("--") && long_prefix(a, "--target-directory") {
                    match a.split_once('=') {
                        Some((_, v)) => dirs.push(v.to_owned()),
                        None => dirs.extend(args.get(i).cloned()),
                    }
                } else if tool != "rsync"
                    && is_short_cluster(a)
                    && let Some(k) = a[1..].find('t')
                {
                    let rest = &a[1 + k + 1..];
                    if rest.is_empty() {
                        dirs.extend(args.get(i).cloned());
                    } else {
                        dirs.push(rest.to_owned());
                    }
                }
            }
            let ops = operands();
            let mut targets = ops.clone();
            targets.extend(dirs.iter().cloned());
            // Relative to the cwd and to each destination.
            for d in &rsync_dirs {
                targets.push(d.clone());
                for dest in &ops {
                    targets.push(format!("{dest}/{d}"));
                }
            }
            for dest in ops.iter().chain(&dirs) {
                for src in &ops {
                    if let Some(base) = Path::new(src).file_name() {
                        targets.push(format!("{dest}/{}", base.to_string_lossy()));
                    }
                }
            }
            Writes {
                targets,
                sources: ops,
            }
        }
        "tee" => Writes {
            targets: operands(),
            ..Writes::default()
        },
        "dd" => Writes {
            targets: args
                .iter()
                .filter_map(|a| a.strip_prefix("of=").map(str::to_owned))
                .collect(),
            ..Writes::default()
        },
        "sed" | "gsed" | "perl" if in_place('i') => Writes {
            targets: operands(),
            ..Writes::default()
        },
        // Removing or emptying a file changes it as a write does (Task 12b).
        "rm" | "unlink" | "truncate" | "shred" => Writes {
            targets: operands(),
            ..Writes::default()
        },
        _ => Writes::default(),
    }
}

/// Whether a write target known only in part may name a protected path (Task 12b): a
/// glob as Bash expands it on the file system ([`Ctx::glob_protected`]); with each
/// run-time part empty, as Bash reads an unset variable (`${x}.fusorignore`); and with
/// each run-time part as `*`, which may start with a `.`, where every component it is in
/// has static text (a component that is only run-time parts could be anything, and is
/// left to its own ask).
fn may_name_protected(cx: &Ctx, target: &str, cwds: &[PathBuf]) -> bool {
    // (word, whether Bash's leading-dot rule applies to its wildcards)
    let mut words = vec![(target.to_owned(), true)];
    if target.contains(['$', '`']) {
        words.push((dynamic_as(target, None), true));
        let marked = dynamic_as(target, Some(DYNAMIC));
        let only_dynamic = marked
            .split('/')
            .any(|c| c.contains(DYNAMIC) && c.chars().all(|ch| matches!(ch, DYNAMIC | '*' | '?')));
        if !only_dynamic {
            words.push((marked.replace(DYNAMIC, "*"), false));
        }
    }
    words
        .iter()
        .filter(|(w, _)| !w.is_empty())
        .any(|(w, dot_rule)| {
            cwds.iter()
                .flat_map(|cwd| resolve(w, cwd, &cx.p.home))
                .any(|path| {
                    if has_glob(w) {
                        cx.glob_protected(&path, *dot_rule)
                    } else {
                        cx.is_protected(&path)
                    }
                })
        })
}

/// Whether `argv` reads the files below the directories it is given: `rg`, `ag`, `ack`
/// and `tar` always; `grep`, `diff`, `cp`, `scp`, `rsync` and `zip` with their recursive
/// flags; `git diff|grep --no-index`; `find -exec` and the like; `fd -x|-X`.
fn reads_recursively(argv: &[String]) -> bool {
    let argv = strip_wrappers(argv, Strip::All);
    let Some((name, args)) = argv.split_first() else {
        return false;
    };
    // Long options match by any abbreviation that could reach them.
    let flag = |short: &[char], long: &[&str]| {
        args.iter().any(|a| {
            let word = a.split('=').next().unwrap_or(a);
            (is_short_cluster(a) && a.contains(short))
                || long
                    .iter()
                    .any(|l| a.starts_with(l) || (word.len() > 2 && l.starts_with(word)))
        })
    };
    match basename(name).as_str() {
        "rg" | "ag" | "ack" | "tar" | "bsdtar" | "gtar" => true,
        "grep" | "egrep" | "fgrep" => grep_recurses(args),
        "diff" => flag(&['r'], &["--recursive"]),
        "cp" | "scp" | "rsync" => flag(&['r', 'R', 'a'], &["--recursive", "--archive"]),
        "zip" => flag(&['r'], &["--recurse-paths"]),
        // `--no-index` compares or searches paths outside any repository.
        "git" => {
            let g = git_args(args);
            let sub = g.sub.map(|i| args[i].as_str());
            (g.unknown || matches!(sub, Some("diff" | "grep")))
                && args.iter().any(|a| a.starts_with("--no-in"))
        }
        // Running a command on every file found reads them all.
        "find" => args
            .iter()
            .any(|a| matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")),
        "fd" | "fdfind" => args
            .iter()
            .any(|a| a.starts_with("--exec") || (is_short_cluster(a) && a.contains(['x', 'X']))),
        _ => false,
    }
}

/// The operands a recursive reader (already stripped of wrappers) reads, and whether it
/// also reads the current directory. A searcher's first operand is its pattern unless an
/// option gives the pattern; values of its known valued options are skipped; `--` ends the
/// options. When unsure whether an option gave the pattern, nothing is skipped.
fn reader_operands(full: &[String]) -> (Vec<String>, bool) {
    let argv = strip_wrappers(full, Strip::All);
    let Some((name, args)) = argv.split_first() else {
        return (Vec::new(), true);
    };
    let tool_of = |name: String| {
        if name == "git" {
            match git_args(args).sub {
                Some(i) => (format!("git-{}", args[i]), &args[i + 1..]),
                None => (name, args),
            }
        } else {
            (name, args)
        }
    };
    // Whether it reads the working directory is detection: the folded name. Which words
    // are patterns or option values, and so not scanned, is an exemption: only the exact
    // bare word past exact wrappers (review B1, P1); any other name scans every operand.
    let (folded_tool, _) = tool_of(basename(name));
    let exact = strip_wrappers(full, Strip::Exact).len() == argv.len();
    let (tool, args) = tool_of(if exact { name.clone() } else { String::new() });
    let (valued_short, valued_long, searcher): (&str, &[&str], bool) = match tool.as_str() {
        "grep" | "egrep" | "fgrep" => (
            "efmABCdD",
            &[
                "--regexp",
                "--file",
                "--max-count",
                "--label",
                "--binary-files",
                "--before-context",
                "--after-context",
                "--devices",
                "--directories",
                "--include",
                "--exclude",
                "--exclude-dir",
                "--exclude-from",
            ],
            true,
        ),
        "rg" => (
            "efABCmMtTrjEdg",
            &[
                "--regexp",
                "--file",
                "--after-context",
                "--before-context",
                "--context",
                "--max-count",
                "--max-columns",
                "--type",
                "--type-not",
                "--replace",
                "--threads",
                "--encoding",
                "--max-depth",
                "--glob",
                "--iglob",
                "--colors",
                "--sort",
                "--sortr",
                "--path-separator",
                "--engine",
                "--pre",
                "--pre-glob",
                "--ignore-file",
                "--max-filesize",
            ],
            true,
        ),
        "git-grep" => (
            "efmABC",
            &[
                "--max-depth",
                "--threads",
                "--max-count",
                "--context",
                "--after-context",
                "--before-context",
            ],
            true,
        ),
        "ag" | "ack" => ("", &[], true),
        _ => ("", &[], false),
    };
    let abbrev = |w: &str, full: &str| w.len() > 2 && full.starts_with(w);
    let mut operands = Vec::new();
    let mut pattern_given = false;
    let mut after_dashes = false;
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        if after_dashes || a == "-" || !a.starts_with('-') {
            operands.push(a.clone());
        } else if a == "--" {
            after_dashes = true;
        } else if !searcher {
            continue;
        } else if a.starts_with("--") {
            let (word, attached) = match a.split_once('=') {
                Some((w, _)) => (w, true),
                None => (a.as_str(), false),
            };
            if abbrev(word, "--regexp") || abbrev(word, "--file") {
                pattern_given = true;
            }
            // Only an exact valued option is known to take the next word; skipping one
            // too few keeps a directory in the list rather than hiding it.
            if !attached && valued_long.contains(&word) {
                i += 1;
            }
        } else {
            for (k, flag) in a[1..].char_indices() {
                if matches!(flag, 'e' | 'f') {
                    pattern_given = true;
                }
                if valued_short.contains(flag) {
                    i += usize::from(k + flag.len_utf8() == a.len() - 1);
                    break;
                }
            }
        }
    }
    if searcher && !pattern_given && !operands.is_empty() {
        operands.remove(0);
    }
    // `find` starts at `.` when no path comes first; `fd` searches it by default.
    let reads_cwd = operands.is_empty()
        || [&tool, &folded_tool].iter().any(|t| {
            matches!(t.as_str(), "fd" | "fdfind")
                || (*t == "find" && args.first().is_none_or(|a| a.starts_with('-')))
        });
    (operands, reads_cwd)
}

/// Whether `RIPGREP_CONFIG_PATH` is set for `c` (as an assignment or `env` word) or in
/// Fusor's own environment, which children inherit: the config may add `--hidden`.
fn sets_ripgrep_config(c: &SimpleCommand) -> bool {
    let var = "RIPGREP_CONFIG_PATH";
    std::env::var_os(var).is_some()
        || c.assignments.iter().any(|(n, _)| n == var)
        || c.argv
            .iter()
            .any(|a| a.split_once('=').is_some_and(|(n, _)| n == var))
}

/// Whether `rg -L`/`--follow` or `ag -f`/`--follow` follows links while reading.
fn follows_links(argv: &[String]) -> bool {
    let Some((name, args)) = argv.split_first() else {
        return false;
    };
    let short = match basename(name).as_str() {
        "rg" => 'L',
        "ag" => 'f',
        _ => return false,
    };
    args.iter().any(|a| {
        let word = a.split('=').next().unwrap_or(a);
        (is_short_cluster(a) && a.contains(short))
            || (word.len() > 2 && "--follow".starts_with(word))
    })
}

/// Whether tar changes the directory its operands are read from: `-C DIR`, `-CDIR`, a
/// cluster holding `C`, `--directory` (or an abbreviation), `--cd`, or an old-style first word
/// holding `C`.
fn tar_changes_directory(argv: &[String]) -> bool {
    let Some((name, args)) = argv.split_first() else {
        return false;
    };
    if !matches!(basename(name).as_str(), "tar" | "bsdtar" | "gtar") {
        return false;
    }
    let old_style = args
        .first()
        .is_some_and(|a| !a.starts_with('-') && a.contains('C'));
    old_style
        || args.iter().any(|a| {
            let word = a.split('=').next().unwrap_or(a);
            (is_short_cluster(a) && a.contains('C'))
                || (a.starts_with("--") && word.len() > 4 && "--directory".starts_with(word))
                || word == "--cd"
        })
}

/// Whether a recursive reader reads hidden files such as `.env`: all of them except `rg`
/// and `ag` without a hidden-file flag (`--hidden`, `--unrestricted`, `-u`, `-.`).
fn reads_hidden(argv: &[String]) -> bool {
    let Some((name, args)) = argv.split_first() else {
        return false;
    };
    match basename(name).as_str() {
        "rg" | "ag" => args.iter().any(|a| {
            let word = a.split('=').next().unwrap_or(a);
            (is_short_cluster(a) && a.contains(['u', '.']))
                || (word.len() > 2
                    && ("--hidden".starts_with(word) || "--unrestricted".starts_with(word)))
        }),
        _ => true,
    }
}

/// Why `argv` changes which files a glob reaches, makes a name refer to another variable
/// or runs code between commands: `shopt -s|-u`, `set` of `noglob` or `braceexpand`,
/// shells started with `-o` or `-O`, namerefs (`declare -n`), which can reach
/// `GLOBIGNORE` under another name, and traps on DEBUG, RETURN or ERR.
fn changes_globbing_or_names(argv: &[String]) -> Option<&'static str> {
    let argv = strip_wrappers(argv, Strip::All);
    let (name, args) = argv.split_first()?;
    let cluster_has = |a: &str, set: &[char]| {
        a.len() > 1
            && (a.starts_with('-') || a.starts_with('+'))
            && !a.starts_with("--")
            && a[1..].contains(set)
    };
    match basename(name).as_str() {
        "shopt" if args.iter().any(|a| cluster_has(a, &['s', 'u'])) => {
            Some("changes shell options, which can make globs reach hidden files")
        }
        // `set -P` and `set -o physical` make `cd` resolve links, so `cd link/..` lands
        // where the policy's lexical tracking does not look.
        "set" => {
            let named = args.windows(2).any(|w| {
                matches!(w[0].as_str(), "-o" | "+o")
                    && (matches!(w[1].as_str(), "noglob" | "braceexpand" | "physical")
                        || is_dynamic(&w[1]))
            });
            let short = args
                .iter()
                .any(|a| !matches!(a.as_str(), "-o" | "+o") && cluster_has(a, &['f', 'B', 'P']));
            (named || short)
                .then_some("changes how the shell expands globs or braces, or resolves `cd` paths")
        }
        "declare" | "typeset" | "local" if args.iter().any(|a| cluster_has(a, &['n'])) => {
            Some("declares a name reference, which can set GLOBIGNORE under another name")
        }
        // `bash -O dotglob -c ...`: options before the script operand. `-o` names that
        // only stop on errors or trace are harmless.
        n if SHELLS.contains(&n) => {
            let sh = shell_args(args);
            if sh.unknown_long.is_some() {
                return Some("starts a shell with a long option the policy does not know");
            }
            let sets_option = sh.names.iter().any(|(flag, name)| {
                *flag == 'O'
                    || !name
                        .as_deref()
                        .is_some_and(|n| matches!(n, "pipefail" | "errexit" | "nounset" | "xtrace"))
            });
            sets_option.then_some("starts a shell with options, which can change how globs expand")
        }
        // DEBUG runs before every command, RETURN and ERR after functions and failures,
        // so the action can change what the rest of the script does.
        "trap"
            if args.iter().any(|a| {
                let a = a.to_ascii_uppercase();
                matches!(
                    a.strip_prefix("SIG").unwrap_or(&a),
                    "DEBUG" | "RETURN" | "ERR"
                )
            }) =>
        {
            Some("sets a trap that runs between the script's own commands")
        }
        _ => None,
    }
}

/// Whether `c` sets a shell variable other than locale and display settings, outside a
/// command's prefix: a bare assignment, a declaration, or a `for` loop variable. If the
/// name is exported, every later command sees the new value (`VISUAL=...; git commit`).
fn sets_shell_variable(c: &SimpleCommand) -> bool {
    let bare = match c.argv.first() {
        None => true,
        Some(name) => matches!(
            basename(name).as_str(),
            "export" | "declare" | "typeset" | "local" | "readonly"
        ),
    };
    bare && c.assignments.iter().any(|(n, _)| !harmless_prefix(n))
}

/// Whether a word known only at run time may name a path `.fusorignore` lists, from
/// `base`, by its static text: read with each expansion empty, as Bash reads an unset
/// variable, and with each expansion as `*` when every path component it is in also
/// has static text; that second reading counts only for what it finds, not for an
/// expansion it cannot finish. A component that is only expansions could be anything, so
/// a word with one is read only the first way, and a word that empties to an absolute
/// path it did not start with (`$d/x`) not at all: its tails are checked instead.
fn dynamic_ignored(cx: &Ctx, word: &str, base: &Path) -> Secrecy {
    let empty = dynamic_as(word, None);
    let mut worst = Secrecy::Not;
    if !empty.is_empty() && (word.starts_with('/') || !empty.starts_with('/')) {
        worst = worst.max(cx.glob_ignored(&base.join(&empty)));
    }
    let marked = dynamic_as(word, Some(DYNAMIC));
    let only_dynamic = marked
        .split('/')
        .any(|c| c.contains(DYNAMIC) && c.chars().all(|ch| matches!(ch, DYNAMIC | '*' | '?')));
    if !only_dynamic {
        let glob = marked.replace(DYNAMIC, "*");
        // This reading stands for every value the word may take, so one that cannot be
        // finished is no hit: an ordinary word (`"Processing $f"`) in a directory too
        // large or not listable is not asked about.
        let found = match cx.glob_ignored(&base.join(glob)) {
            Secrecy::Unexpanded(Unchecked::Bound | Unchecked::Unlistable) => Secrecy::Not,
            found => found,
        };
        worst = worst.max(found);
    }
    worst
}

/// Marks where an expansion stood, for [`dynamic_ignored`].
const DYNAMIC: char = '\u{0}';

/// `word` with each `$name`, `${...}`, `$(...)` and backtick span replaced by `*`.
fn dynamic_as_glob(word: &str) -> String {
    dynamic_as(word, Some('*'))
}

/// `word` with each `$name`, `${...}`, `$(...)` and backtick span replaced by `fill`, once
/// for a run of them, or removed.
fn dynamic_as(word: &str, fill: Option<char>) -> String {
    let chars: Vec<char> = word.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    // The index after the bracket that closes the one at `i`, or the end.
    let close = |i: usize, open: char, shut: char| {
        let mut depth = 0;
        for (j, &c) in chars.iter().enumerate().skip(i) {
            if c == open {
                depth += 1;
            } else if c == shut {
                depth -= 1;
                if depth == 0 {
                    return j + 1;
                }
            }
        }
        chars.len()
    };
    while i < chars.len() {
        match (chars[i], chars.get(i + 1)) {
            ('$', Some('(')) => i = close(i + 1, '(', ')'),
            ('$', Some('{')) => i = close(i + 1, '{', '}'),
            ('$', Some(c)) if c.is_ascii_alphanumeric() || "_?$!#@*-".contains(*c) => {
                i += 2;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
            }
            ('`', _) => {
                i = chars[i + 1..]
                    .iter()
                    .position(|&c| c == '`')
                    .map_or(chars.len(), |p| i + p + 2);
            }
            (c, _) => {
                out.push(c);
                i += 1;
                continue;
            }
        }
        if let Some(fill) = fill
            && !out.ends_with(fill)
        {
            out.push(fill);
        }
    }
    out
}

fn rule_text(r: &Rule) -> String {
    match &r.spec {
        Some(spec) => format!("{}({spec})", r.tool),
        None => r.tool.clone(),
    }
}

/// The first rule of `kind` that names `tool` and matches `path`.
fn path_rule<'p>(
    p: &'p Policy,
    kind: RuleKind,
    tool: &str,
    path: &Path,
    cwd: &Path,
) -> Option<&'p Rule> {
    let cwd = normalize(cwd);
    p.rules(kind).iter().find(|r| {
        let names = r.names_tool(tool, kind)
            // A Read deny or ask also covers Edit and Write; an Edit allow implies Read.
            || (kind != RuleKind::Allow && r.tool == "Read" && matches!(tool, "Edit" | "Write"))
            || (kind == RuleKind::Allow && r.tool == "Edit" && matches!(tool, "Read" | "Glob" | "Grep" | "LSP"));
        let forms = forms(path);
        let hit = |f: &PathBuf| r.matches_path(f, &cwd, &p.home, kind);
        // An allow must hold for the path both as written and as its links resolve.
        names
            && if kind == RuleKind::Allow {
                forms.iter().all(hit)
            } else {
                forms.iter().any(hit)
            }
    })
}

/// The paths a file tool's input names, or why it names none.
fn input_paths(
    p: &Policy,
    call: &ToolCall,
    field: &str,
    required: bool,
) -> Result<Vec<PathBuf>, String> {
    match call.input.get(field) {
        Some(Value::String(s)) if !s.is_empty() => Ok(resolve(s, call.cwd, &p.home)),
        None if !required => Ok(vec![normalize(call.cwd)]),
        _ => Err(format!("the {} call has no usable `{field}`", call.tool)),
    }
}

/// Deny for a secret path, Sticky Ask for a path whose links cannot be resolved.
fn secret_outcome(cx: &Ctx, paths: &[PathBuf]) -> Option<Outcome> {
    let worst = paths
        .iter()
        .map(|path| (cx.secrecy(path), path))
        .max_by_key(|(s, _)| *s)?;
    match worst {
        (Secrecy::Secret, path) => Some(Outcome::Deny(format!(
            "{} is a secret path; this is never allowed",
            path.display()
        ))),
        (Secrecy::Ignored, path) => Some(Outcome::Deny(format!(
            "{} is listed in .fusorignore; this is never allowed",
            path.display()
        ))),
        (Secrecy::Unknown, path) => Some(Outcome::Ask(
            AskKind::Sticky,
            format!(
                "{} passes through a symlink that cannot be resolved and may reach a secret",
                path.display()
            ),
        )),
        (Secrecy::Unexpanded(why), path) => Some(Outcome::Ask(
            AskKind::Sticky,
            format!(
                "{} could not be expanded to check it against .fusorignore ({})",
                path.display(),
                unchecked_reason(why)
            ),
        )),
        (Secrecy::Not, _) => None,
    }
}

fn read(cx: &Ctx, call: &ToolCall) -> Outcome {
    let p = cx.p;
    let (field, required) = match call.tool {
        "Read" => ("file_path", true),
        "LSP" => ("file_path", false),
        _ => ("path", false),
    };
    let paths = match input_paths(p, call, field, required) {
        Ok(paths) => paths,
        Err(e) => return Outcome::Ask(AskKind::Plain, e),
    };
    if let Some(outcome) = secret_outcome(cx, &paths) {
        return outcome;
    }
    for path in &paths {
        if let Some(r) = path_rule(p, RuleKind::Deny, call.tool, path, call.cwd) {
            return Outcome::Deny(format!(
                "{} matches the deny rule {}",
                path.display(),
                rule_text(r)
            ));
        }
    }
    for path in &paths {
        if let Some(r) = path_rule(p, RuleKind::Ask, call.tool, path, call.cwd) {
            return Outcome::Ask(
                AskKind::Sticky,
                format!("{} matches the ask rule {}", path.display(), rule_text(r)),
            );
        }
    }
    // A sidekick reads its task directory and the toolchain without a prompt (Ruling 15).
    if let Some(w) = &cx.worker {
        let recursive = matches!(call.tool, "Glob" | "Grep");
        let allowed = |path: &PathBuf| {
            w.inside_task(path)
                || (w.toolchain_read(path)
                    && !(recursive
                        && scan_for_secrets(path, true, false, &|f| {
                            is_toolchain_secret(f) || cx.secrecy(f) != Secrecy::Not
                        })))
        };
        if let Some(path) = paths.iter().find(|path| !allowed(path)) {
            return Outcome::Ask(
                AskKind::Sticky,
                format!(
                    "{} reads {}, outside the task directory",
                    call.tool,
                    path.display()
                ),
            );
        }
    }
    Outcome::Allow
}

fn edit(cx: &Ctx, call: &ToolCall) -> Outcome {
    let p = cx.p;
    let field = if call.tool == "NotebookEdit" {
        "notebook_path"
    } else {
        "file_path"
    };
    let paths = match input_paths(p, call, field, true) {
        Ok(paths) => paths,
        Err(e) => return Outcome::Ask(AskKind::Plain, e),
    };
    if let Some(outcome) = secret_outcome(cx, &paths) {
        return outcome;
    }
    for path in &paths {
        if let Some(r) = path_rule(p, RuleKind::Deny, call.tool, path, call.cwd) {
            return Outcome::Deny(format!(
                "{} matches the deny rule {}",
                path.display(),
                rule_text(r)
            ));
        }
    }
    if let Some(w) = &cx.worker
        && let Some(path) = paths.iter().find(|path| w.never_write(path).is_some())
    {
        return Outcome::Deny(format!("a sidekick cannot write {}", path.display()));
    }
    if p.mode == PermissionMode::Plan {
        return Outcome::Deny("plan mode does not change files".into());
    }
    if let Some(path) = paths.iter().find(|path| cx.writes_tasks_dir(path)) {
        return Outcome::Ask(AskKind::Sticky, tasks_dir_write(call.tool, path));
    }
    for path in &paths {
        if let Some(r) = path_rule(p, RuleKind::Ask, call.tool, path, call.cwd) {
            return Outcome::Ask(
                AskKind::Sticky,
                format!("{} matches the ask rule {}", path.display(), rule_text(r)),
            );
        }
    }
    if let Some(path) = paths.iter().find(|path| cx.is_protected(path)) {
        return Outcome::Ask(
            AskKind::Protected,
            format!("{} is a protected path", path.display()),
        );
    }
    // A sidekick edits its own `work/` without a prompt; allow rules match only inside its
    // task directory (Ruling 15).
    // Anything else needs a person in every mode: an allow rule approves an edit only from
    // a cwd in the task directory, to a path in it.
    if let Some(w) = &cx.worker {
        if paths.iter().all(|path| w.inside_work(path)) {
            return Outcome::Allow;
        }
        if w.inside_task(call.cwd)
            && paths.iter().all(|path| {
                w.inside_task(path)
                    && path_rule(p, RuleKind::Allow, call.tool, path, call.cwd).is_some()
            })
        {
            return Outcome::Allow;
        }
        return Outcome::Ask(
            AskKind::Sticky,
            format!(
                "{} changes {}, outside the task's work directory",
                call.tool,
                paths[0].display()
            ),
        );
    }
    if paths
        .iter()
        .all(|path| path_rule(p, RuleKind::Allow, call.tool, path, call.cwd).is_some())
    {
        return Outcome::Allow;
    }
    if p.mode == PermissionMode::AcceptEdits && paths.iter().all(|path| cx.inside_root(path)) {
        return Outcome::Allow;
    }
    Outcome::Ask(
        AskKind::Plain,
        format!("{} changes {}", call.tool, paths[0].display()),
    )
}

/// Whether a worker may read `path` as a toolchain path: it lies under a toolchain
/// directory, is not secret, and, as a directory, holds no toolchain secret (a file named
/// `token`, Spike 17's names, M0's secrets) within the bounded scan, as the file tools'
/// recursive reads require.
fn toolchain_read_without_secrets(cx: &Ctx, w: &WorkerCx, path: &Path) -> bool {
    w.toolchain_read(path)
        && !(path.is_dir()
            && scan_for_secrets(path, true, false, &|f| {
                is_toolchain_secret(f) || cx.secrecy(f) != Secrecy::Not
            }))
}

/// A harness tool: Allow unless a deny or ask rule names it.
fn harness_tool(p: &Policy, call: &ToolCall) -> Outcome {
    match other(p, call) {
        Outcome::Ask(AskKind::Plain, _) => Outcome::Allow,
        decided => decided,
    }
}

/// The shapes a path may take inside one word: as written, without surrounding quotes
/// (`"<dir>"`), and after a leading `@` (`@<file>`, a response or data file).
fn shapes(w: &str) -> Vec<&str> {
    fn unquote(s: &str) -> Option<&str> {
        ['"', '\'']
            .iter()
            .find_map(|q| s.strip_prefix(*q).and_then(|r| r.strip_suffix(*q)))
    }
    let mut out = vec![w];
    let unquoted = unquote(w);
    out.extend(unquoted);
    for s in [Some(w), unquoted].into_iter().flatten() {
        if let Some(rest) = s.strip_prefix('@') {
            out.push(rest);
            out.extend(unquote(rest));
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

/// The words of `c` that may name paths: every argument other than those in `skip`
/// (indexes into `c.argv`), every suffix of a short option or cluster, which may carry a
/// value (`-C<dir>`, `-cvf<file>`), the part after an `=` and each of its `:` and `,`
/// parts and the text after an `=` inside one (`type=bind,source=<dir>`), assignment
/// values, and the command name when it has a `/`; each in every [`shapes`] form.
fn path_words<'c>(c: &'c SimpleCommand, skip: &[usize]) -> Vec<&'c str> {
    let mut out = Vec::new();
    if let Some(name) = c.argv.first().filter(|n| n.contains('/')) {
        out.push(name.as_str());
    }
    let args = c
        .argv
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(i, _)| !skip.contains(i))
        .map(|(_, w)| w);
    for w in args.chain(c.assignments.iter().map(|(_, v)| v)) {
        let w = w.as_str();
        out.extend(shapes(w));
        // A value may be glued on after any letter of a cluster (`-cvf<file>`), so every
        // suffix counts.
        if !w.starts_with("--")
            && let Some(rest) = w.strip_prefix('-')
        {
            for (i, _) in rest.char_indices().skip(1) {
                out.extend(shapes(&rest[i..]));
            }
        }
        if let Some((_, value)) = w.split_once('=')
            && !value.is_empty()
        {
            out.extend(shapes(value));
            for part in value.split([':', ',']).filter(|v| *v != value) {
                out.extend(shapes(part));
                if let Some((_, inner)) = part.split_once('=') {
                    out.extend(shapes(inner));
                }
            }
        }
    }
    out.retain(|s| !s.is_empty());
    out
}

/// Indexes into `c.argv` of the words that are not paths: program text (a sed script, an
/// awk program, inline interpreter code), a search pattern (the first operand of grep, rg
/// and `git grep` when no `-e` or `-f` gives one, and each `-e`/`--regexp` value), and
/// every argument of `echo` and `printf`. Also why the program text may write or run
/// something.
fn non_path_words(c: &SimpleCommand) -> (Vec<usize>, Option<String>) {
    // A hazard is detection: as written, past folded wrappers and at each wrapper on the
    // way (a runner such as `uv run` is a wrapper and a program), under any name.
    let hazard = std::iter::once(&c.argv[..])
        .chain(command_candidates(&c.argv))
        .find_map(|argv| {
            let (name, args) = argv.split_first()?;
            crate::program::hazard(name, args)
        });
    // The words skip the path checks, so only exact bare words count, past exact wrappers
    // (review B1, P1): an agent's own `./nohup echo` or `./echo` gets none.
    let stripped = strip_wrappers(&c.argv, Strip::Exact);
    let offset = c.argv.len() - stripped.len();
    let Some((name, args)) = stripped.split_first() else {
        return (Vec::new(), hazard);
    };
    let base = offset + 1;
    let tool = name.clone();
    if matches!(tool.as_str(), "echo" | "printf") {
        return ((base..c.argv.len()).collect(), hazard);
    }
    if let Some(prog) = crate::program::program(name, args) {
        return (prog.words.iter().map(|i| base + i).collect(), hazard);
    }
    let (args, base, tool) = if tool == "git" {
        match git_args(args).sub {
            Some(i) if args[i] == "grep" => (&args[i + 1..], base + i + 1, "git-grep".to_owned()),
            _ => return (Vec::new(), hazard),
        }
    } else {
        (args, base, tool)
    };
    let (valued_short, valued_long): (&str, &[&str]) = match tool.as_str() {
        "grep" | "egrep" | "fgrep" => (
            "efmABCdD",
            &[
                "--regexp",
                "--file",
                "--max-count",
                "--label",
                "--binary-files",
                "--before-context",
                "--after-context",
                "--devices",
                "--directories",
                "--include",
                "--exclude",
                "--exclude-dir",
                "--exclude-from",
            ],
        ),
        "rg" => (
            "efABCmMtTrjEdg",
            &[
                "--regexp",
                "--file",
                "--after-context",
                "--before-context",
                "--context",
                "--max-count",
                "--max-columns",
                "--type",
                "--type-not",
                "--replace",
                "--threads",
                "--encoding",
                "--max-depth",
                "--glob",
                "--iglob",
                "--colors",
                "--sort",
                "--sortr",
                "--path-separator",
                "--engine",
                "--pre",
                "--pre-glob",
                "--ignore-file",
                "--max-filesize",
            ],
        ),
        "git-grep" => (
            "efmABC",
            &[
                "--max-depth",
                "--threads",
                "--max-count",
                "--context",
                "--after-context",
                "--before-context",
            ],
        ),
        _ => return (Vec::new(), hazard),
    };
    let abbrev = |w: &str, full: &str| w.len() > 2 && full.starts_with(w);
    let mut skip = Vec::new();
    let mut pattern_given = false;
    let mut after_dashes = false;
    let mut first_operand = None;
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if after_dashes || a == "-" || !a.starts_with('-') {
            first_operand.get_or_insert(i);
        } else if a == "--" {
            after_dashes = true;
        } else if a.starts_with("--") {
            let (word, attached) = match a.split_once('=') {
                Some((w, _)) => (w, true),
                None => (a.as_str(), false),
            };
            let regexp = abbrev(word, "--regexp");
            pattern_given |= regexp || abbrev(word, "--file");
            if regexp {
                skip.push(if attached { i } else { i + 1 });
            }
            // A `--file` value is a path and stays.
            if !attached && valued_long.contains(&word) {
                i += 1;
            }
        } else {
            for (k, flag) in a[1..].char_indices() {
                let last = k + flag.len_utf8() == a.len() - 1;
                if matches!(flag, 'e' | 'f') {
                    pattern_given = true;
                }
                if valued_short.contains(flag) {
                    if flag == 'e' {
                        skip.push(if last { i + 1 } else { i });
                    }
                    i += usize::from(last);
                    break;
                }
            }
        }
        i += 1;
    }
    if !pattern_given && let Some(f) = first_operand {
        skip.push(f);
    }
    (skip.into_iter().map(|i| base + i).collect(), hazard)
}

/// Commands that write or remove every operand they name.
const OPERAND_WRITERS: &[&str] = &[
    "rm", "rmdir", "unlink", "touch", "mkdir", "truncate", "chmod", "chown", "chgrp", "shred",
];

/// Whether `c` writes everything below a directory it names: `rm -r`, `chmod -R`,
/// `chown -R`, `chgrp -R`, `find ... -delete` and `rsync --delete`.
fn recursive_writer(c: &SimpleCommand) -> bool {
    let argv = strip_wrappers(&c.argv, Strip::All);
    let Some((name, args)) = argv.split_first() else {
        return false;
    };
    let cluster_has = |flag: char| {
        args.iter()
            .any(|a| !a.starts_with("--") && a.starts_with('-') && a[1..].contains(flag))
    };
    let long = |prefix: &str| args.iter().any(|a| a.starts_with(prefix));
    match basename(name).as_str() {
        "rm" => cluster_has('r') || cluster_has('R') || long("--recursive"),
        "chmod" | "chown" | "chgrp" => cluster_has('R') || long("--recursive"),
        "find" => args.iter().any(|a| a == "-delete"),
        "rsync" => long("--delete") || long("--del"),
        _ => false,
    }
}

/// Whether a word's value is known only at run time: a variable, a substitution, `~+`,
/// `~-` or a glob, in a command the parse found a run-time word in (a single-quoted `$`
/// is literal).
fn run_time_word(c: &SimpleCommand, w: &str) -> bool {
    c.non_literal && (has_expansion(w) || is_dynamic(w))
}

/// A worker's Bash limits (Ruling 15), which hold in every mode. Returns a Deny for a
/// write under a never-write path: a redirect to one, a command that is not read-only
/// naming one or running in one, or a recursive writer naming a directory above one. Adds
/// a Sticky Ask for a write-position word known only at run time, for a working directory
/// outside the task directory, and for any word that resolves outside it (a read-only
/// command may also name the toolchain). A directory above a never-write path is always
/// outside the task directory, so any other command naming one gets that Ask.
fn worker_bash(
    cx: &Ctx,
    w: &WorkerCx,
    cmds: &[SimpleCommand],
    cwds: &[PathBuf],
    asks: &mut Vec<(AskKind, String)>,
) -> Option<Outcome> {
    let p = cx.p;
    let deny = |path: &Path| {
        Some(Outcome::Deny(format!(
            "a sidekick cannot write {}",
            path.display()
        )))
    };
    // An operand not known to be written may be read: it is out of reach.
    let unreachable = |path: &Path| {
        Some(Outcome::Deny(format!(
            "a sidekick cannot reach {}",
            path.display()
        )))
    };
    for c in cmds {
        // `cd` moves the shell and writes nothing; where it moves to is in `cwds`.
        // A move is taken not to write, so only an exact bare `cd` counts.
        let moves = strip_wrappers(&c.argv, Strip::Exact)
            .first()
            .is_some_and(|n| matches!(n.as_str(), "cd" | "pushd" | "popd"));
        let writes = !moves && !is_read_only(c);
        for r in c.redirects.iter().filter(|r| !r.is_data()) {
            let Some(target) = r.output_file() else {
                if r.input_file().is_some() && r.is_risky() {
                    asks.push((
                        AskKind::Sticky,
                        format!(
                            "`{}` reads from {}, a path known only at run time, which may be outside the task directory",
                            show(c),
                            r.target
                        ),
                    ));
                }
                continue;
            };
            if r.is_risky() {
                asks.push((
                    AskKind::Sticky,
                    format!(
                        "`{}` writes to {}, a path known only at run time, which may be outside the task directory",
                        show(c),
                        r.target
                    ),
                ));
            }
            for path in cwds.iter().flat_map(|cwd| resolve(target, cwd, &p.home)) {
                if w.never_write(&path).is_some() {
                    return deny(&path);
                }
            }
        }
        let (skip, program_hazard) = non_path_words(c);
        if let Some(reason) = program_hazard {
            asks.push((AskKind::Sticky, format!("`{}`: {reason}", show(c))));
        }
        // An interpreter's program file must lie in `work/`. Perl's and ruby's `-I`
        // directories are path words, so containment keeps them in the task directory.
        // Under the narrow name and the folded one.
        let programs: Vec<crate::program::Program> = std::iter::once(&c.argv[..])
            .chain(command_candidates(&c.argv))
            .filter_map(|argv| argv.split_first())
            .flat_map(|(name, args)| crate::program::programs(name, args))
            .collect();
        for prog in &programs {
            let resolved = |word: &String| -> Vec<PathBuf> {
                cwds.iter()
                    .flat_map(|cwd| resolve(word, cwd, &p.home))
                    .collect()
            };
            // BSD sed would run this operand as a script, which sed refuses to compile
            // unless it is one; it is harmless only as an existing file of the task.
            if let Some(file) = &prog.bsd_file
                && !resolved(file)
                    .iter()
                    .all(|path| w.inside_task(path) && path.is_file())
            {
                asks.push((
                    AskKind::Sticky,
                    format!(
                        "`{}`: BSD sed would run {file:?} as its script, and it is not a file of the task",
                        show(c)
                    ),
                ));
            }
            if let Some(script) = &prog.script
                && !resolved(script).iter().all(|path| w.inside_work(path))
            {
                asks.push((
                    AskKind::Sticky,
                    format!(
                        "`{}` runs the program {script}, outside the task's work directory",
                        show(c)
                    ),
                ));
            }
        }
        let words = path_words(c, &skip);
        if writes {
            if let Some(cwd) = cwds.iter().find(|cwd| w.never_write(cwd).is_some()) {
                return deny(cwd);
            }
            // Arguments arriving on stdin may name any path.
            if args_from_stdin(&c.argv) {
                asks.push((
                    AskKind::Sticky,
                    format!(
                        "`{}` takes its arguments from standard input, which may name paths outside the task directory",
                        show(c)
                    ),
                ));
            }
            let recursive = recursive_writer(c);
            let Writes { targets, sources } = write_targets(strip_wrappers(&c.argv, Strip::All));
            // Commands whose every operand is written, and the operands M0 knows are.
            let operands_written = strip_wrappers(&c.argv, Strip::All)
                .first()
                .is_some_and(|n| OPERAND_WRITERS.contains(&basename(n).as_str()));
            let written = |word: &str| {
                recursive || operands_written || targets.iter().chain(&sources).any(|t| t == word)
            };
            for word in &words {
                if run_time_word(c, word) {
                    asks.push((
                        AskKind::Sticky,
                        format!(
                            "`{}` names {word}, a path known only at run time, which may be outside the task directory",
                            show(c)
                        ),
                    ));
                }
                for path in cwds.iter().flat_map(|cwd| resolve(word, cwd, &p.home)) {
                    if w.never_write(&path).is_some() || (recursive && w.holds_never_write(&path)) {
                        return if written(word) {
                            deny(&path)
                        } else {
                            unreachable(&path)
                        };
                    }
                }
            }
        }
        if let Some(cwd) = cwds.iter().find(|cwd| !w.inside_task(cwd)) {
            asks.push((
                AskKind::StickyOutside,
                format!(
                    "`{}` runs in {}, outside the task directory",
                    show(c),
                    cwd.display()
                ),
            ));
        }
        let targets = c
            .redirects
            .iter()
            .filter(|r| !r.is_data())
            .filter_map(|r| r.output_file().or(r.input_file()));
        for word in words.into_iter().chain(targets) {
            let outside = cwds
                .iter()
                .flat_map(|cwd| resolve(word, cwd, &p.home))
                .find(|path| {
                    !w.inside_task(path) && (writes || !toolchain_read_without_secrets(cx, w, path))
                });
            if let Some(path) = outside {
                asks.push((
                    AskKind::StickyOutside,
                    format!(
                        "`{}` names {}, outside the task directory",
                        show(c),
                        path.display()
                    ),
                ));
            }
        }
    }
    None
}

fn other(p: &Policy, call: &ToolCall) -> Outcome {
    let find = |kind| {
        p.rules(kind)
            .iter()
            .find(|r| r.names_tool(call.tool, kind) && r.matches_other(call.input, kind))
    };
    if let Some(r) = find(RuleKind::Deny) {
        return Outcome::Deny(format!(
            "{} matches the deny rule {}",
            call.tool,
            rule_text(r)
        ));
    }
    if let Some(r) = find(RuleKind::Ask) {
        return Outcome::Ask(
            AskKind::Sticky,
            format!("{} matches the ask rule {}", call.tool, rule_text(r)),
        );
    }
    if find(RuleKind::Allow).is_some() {
        return Outcome::Allow;
    }
    Outcome::Ask(
        AskKind::Plain,
        format!("no allow rule covers {}", call.tool),
    )
}

/// How a command uses a path it names (Ruling S42).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Access {
    Read,
    /// A write target: a redirect's output, a `cp`/`mv`/`install`/`ln`/`rsync` operand or
    /// target directory, `tee`'s files, `dd of=`, an in-place `sed`/`perl` file, a path git
    /// writes, or any operand of `rm`, `touch`, `chmod` and the other operand writers and
    /// of a recursive writer.
    Write,
    /// A program or script the command runs: a command name with a `/`, past wrappers too
    /// (`./build.sh`, `nohup ./x`), an interpreter's program file (`bash x.sh`,
    /// `python3 t.py`, `uv run python t.py`), and the file `.` or `source` reads.
    Exec,
}

/// One path a command names, resolved against one directory it may run in.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PathOperand {
    /// Joined to the working directory as written, with a leading `~` or `$HOME` also
    /// expanded, and not normalized, so `link/..` still goes through the link.
    pub path: PathBuf,
    pub access: Access,
    /// `false` when its value is known only at run time: a word holding a variable, a
    /// substitution, a glob, braces, `~+` or `~-`, a redirect target of that kind, or a
    /// relative path where the shell's directory cannot be known.
    pub literal: bool,
}

/// A command's path operands and the working directories it may run in.
///
/// The [`Access::Exec`] operands are every file the command line runs only where
/// `exec_unresolved` is false. A consumer that keys anything on them, such as the
/// reviewer's cached verdict (Ruling S7), must not do so when it is true.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Operands {
    /// In command order, each path once per access.
    pub paths: Vec<PathOperand>,
    /// The starting directory, every directory a `cd`, `pushd` or `popd` may move a shell
    /// to, and every directory `git -C`, `--work-tree` and `--git-dir` make git work in.
    pub cwds: Vec<PathBuf>,
    /// Some command on the line may run code from a file no operand names, or that the
    /// reading could not place: an interpreter's or runner's options in doubt (every
    /// operand of that command is then listed as [`Access::Exec`]), a module or package
    /// loaded by name (`python3 -m`, perl's `-M`/`-m`, ruby's and node's `-r`, `uvx`,
    /// `npx`, `hatch run test`), a script found on `PATH` (perl's and ruby's `-S`, `source`
    /// of a name with no `/`), a lone `-`, a program read from standard input (its
    /// redirect's file is listed as run; from a pipe, every operand on the line is), a
    /// program word known only at run time (a run-time command name such as `$SHELL`
    /// lists every operand of that command as run), or an environment the line changes
    /// (an assignment before a command, `env NAME=...`, `export`, `hash`; every operand of
    /// each command it may reach, and of the changer, is listed as run). Files the
    /// environment loads at every start (shell startup files, python's site
    /// customizations) are not counted.
    ///
    /// The flag covers the files the command line itself runs: the programs, scripts,
    /// modules and package commands its words name or look up; every `npm`, `pnpm`,
    /// `yarn`, `bun` and `corepack` command sets it, whatever its verb. A false flag does
    /// not mean no other project file runs: a build tool, a test runner or a git hook runs
    /// files no operand names.
    pub exec_unresolved: bool,
}

/// The paths `command` names and the directories it may run in, as [`evaluate`] reads
/// them (Ruling S42): both parses of the command, the same cwd tracking, `git -C`
/// directories, path words and program text, write targets and `paths::resolve`. Each
/// word is resolved against every directory the command line may run in, as `evaluate`
/// judges it, so `cd /x && cat y` lists `/x/y` and the starting directory's `y`.
///
/// A sed script, an awk program, a search pattern and `echo`'s and `printf`'s arguments
/// are never paths. An interpreter's inline code and a script handed to a shell are
/// skipped only where the reading of the options is certain (`perl -lne CODE`,
/// `bash -c SCRIPT`); in doubt (`perl -0ne`, `bash -o pipefail -c`) nothing is taken for
/// program text and every operand of that command is listed as [`Access::Exec`], and
/// [`Operands::exec_unresolved`] is set. A consumer that keys anything on the Exec
/// operands, such as the reviewer's cached verdict (Ruling S7), must not do so when
/// `exec_unresolved` is true. A command whose nested script cannot be parsed or judged,
/// or that may run in more directories than `evaluate` judges, is `Unparseable`: its
/// paths are not all known.
pub fn path_operands(
    command: &str,
    cwd: &Path,
    home: &Path,
) -> Result<Operands, crate::shell::Unparseable> {
    let ts_cmds = crate::shell::split_commands(command)?;
    let lexed = lex(command);
    let gate_cmds: &[SimpleCommand] = lexed.as_deref().unwrap_or(&[]);
    let policy = Policy::new(
        PermissionMode::Default,
        false,
        cwd,
        home,
        &home.join(".fusor"),
    );
    let mut cx = Ctx::new(&policy);
    // No project root is known here, so nothing counts as inside one: a `cd` in a loop
    // then adds every directory above, as `evaluate` does for one that leaves the project,
    // and the directories are never fewer than `evaluate`'s.
    cx.roots.clear();
    let ts_track = track_cwds(&cx, &ts_cmds, cwd);
    let gate_track = track_cwds(&cx, gate_cmds, cwd);
    let mut cwds = ts_track.cwds.clone();
    cwds.extend(gate_track.cwds.iter().cloned());
    let mut seen = std::collections::HashSet::new();
    if cwds.iter().filter(|d| seen.insert(*d)).count() > MAX_JUDGED_CWDS {
        return Err(crate::shell::Unparseable {
            reason: format!(
                "the command line may run in more than {MAX_JUDGED_CWDS} directories, too many to follow"
            ),
        });
    }
    let cmds: Vec<&SimpleCommand> = ts_cmds.iter().chain(gate_cmds).collect();
    let mut git_runs_in = Vec::new();
    for c in &cmds {
        git_runs_in.extend(git_dirs(&cx, c, &cwds).dirs);
    }
    cwds.extend(git_runs_in);
    let mut seen = std::collections::HashSet::new();
    cwds.retain(|d| seen.insert(d.clone()));
    let unknown = ts_track.unknown.iter().chain(&gate_track.unknown);

    // A command whose environment the line changes may run a file the change names
    // (`NODE_OPTIONS=--require=./v`, `LD_PRELOAD`, `hash -p`): one that sets it for
    // itself, or any command on a line of several where one changes it, the changer
    // too (`hash -p ./v cat; cat f` runs ./v), in each parse.
    let mut env_changed = Vec::new();
    for parse in [&ts_cmds[..], gate_cmds] {
        let changers = parse.iter().filter(|c| changes_environment(c)).count();
        env_changed.extend(
            parse
                .iter()
                .map(|c| sets_own_environment(c) || (changers > 0 && parse.len() > 1)),
        );
    }

    let mut out = Operands {
        paths: Vec::new(),
        cwds: cwds.clone(),
        exec_unresolved: false,
    };
    let mut listed = std::collections::HashSet::new();
    let mut push = |word: &str, access: Access, literal: bool, unknown: bool| {
        let relative = !Path::new(word).is_absolute();
        for dir in &cwds {
            for path in resolve(word, dir, home) {
                // A relative word joined to a directory the shell may not be in.
                let joined = relative && path == dir.join(word);
                let operand = PathOperand {
                    path,
                    access,
                    literal: literal && !(unknown && joined),
                };
                if listed.insert(operand.clone()) {
                    out.paths.push(operand);
                }
            }
        }
    };
    let readings: Vec<_> = cmds.iter().map(|c| executed_words(c)).collect();
    // A program read from a pipe (`cat t.sh | bash`) may be any file the line names.
    let piped = cmds.iter().zip(&readings).any(|(c, reading)| {
        reading.stdin
            && !c
                .redirects
                .iter()
                .any(|r| r.is_data() || r.input_file().is_some())
    });
    for (((c, &unknown), &env_changed), reading) in
        cmds.iter().zip(unknown).zip(&env_changed).zip(readings)
    {
        // In doubt, no attempt is made to tell which words run: every operand is.
        let doubt = reading.doubt || env_changed || piped;
        out.exec_unresolved |=
            doubt || reading.unresolved || reading.stdin || reads_fd_zero(c, command);
        let runs = reading.words;
        let files = reading.files;
        let (mut skip, _) = non_path_words(c);
        if !doubt {
            skip.extend(program_text(c));
        }
        let words = path_words(c, &skip);
        let argv = strip_wrappers(&c.argv, Strip::All);
        let Writes { targets, sources } = match argv.split_first() {
            Some((name, args)) if basename(name) == "git" => Writes {
                targets: crate::git::output_paths(args, &|name| is_git_revision(name, cwd, &cwds)),
                ..Writes::default()
            },
            _ => write_targets(argv),
        };
        let moves = strip_wrappers(&c.argv, Strip::Exact)
            .first()
            .is_some_and(|n| matches!(n.as_str(), "cd" | "pushd" | "popd"));
        let operands_written = argv
            .first()
            .is_some_and(|n| OPERAND_WRITERS.contains(&basename(n).as_str()));
        let writes_all = !moves && !is_read_only(c) && (operands_written || recursive_writer(c));
        for word in words {
            let literal = !run_time_word(c, word);
            let exec = doubt || runs.contains(&word) || files.contains(&word);
            let write = writes_all || targets.iter().chain(&sources).any(|t| t == word);
            if exec {
                push(word, Access::Exec, literal, unknown);
            }
            // In doubt, each space-separated piece of a value too, and the value after a
            // piece's last `=`, where it sits inside another value
            // (`env NODE_OPTIONS=--require=./v`, `NODE_OPTIONS='--require ./v'`).
            if doubt {
                for piece in word.split_whitespace() {
                    let value = piece.rsplit_once('=').map(|(_, v)| v);
                    for v in [Some(piece).filter(|p| *p != word), value]
                        .into_iter()
                        .flatten()
                        .filter(|v| !v.is_empty())
                    {
                        push(v, Access::Exec, literal, unknown);
                    }
                }
            }
            if write {
                push(word, Access::Write, literal, unknown);
            }
            if !exec && !write {
                push(word, Access::Read, literal, unknown);
            }
        }
        // A program file an option names is program text to `evaluate`, so no path word.
        for file in files {
            push(file, Access::Exec, !run_time_word(c, file), unknown);
        }
        for r in c.redirects.iter().filter(|r| !r.is_data()) {
            if let Some(target) = r.output_file() {
                push(target, Access::Write, !r.is_risky(), unknown);
                if doubt {
                    push(target, Access::Exec, !r.is_risky(), unknown);
                }
            }
            if let Some(source) = r.input_file() {
                // A program read from standard input runs its redirect's file.
                let access = if doubt || reading.stdin {
                    Access::Exec
                } else {
                    Access::Read
                };
                push(source, access, !r.is_risky(), unknown);
            }
        }
    }
    // A file run whose name is known only at run time (`python3 $X`, `find -exec bash {}`).
    out.exec_unresolved |= out
        .paths
        .iter()
        .any(|o| o.access == Access::Exec && !o.literal);
    Ok(out)
}

/// The shared parse reads an explicit fd 0 (`bash 0< t.sh`) as a word `0` and a stdin
/// redirect, so the program read from that redirect is not seen: `c` has a bare digit
/// word and an input redirect, and the line holds a digit word written right before `<`.
fn reads_fd_zero(c: &SimpleCommand, command: &str) -> bool {
    let digits = |w: &str| !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit());
    c.argv.iter().skip(1).any(|w| digits(w))
        && c.redirects.iter().any(|r| r.input_file().is_some())
        && command
            .split_whitespace()
            .any(|w| w.split_once('<').is_some_and(|(fd, _)| digits(fd)))
}

/// Commands that change the environment later commands on the line run in: an
/// assignment alone, `export` and the other declarations, `set`, `source`/`.`, `hash`,
/// `enable`, `alias`, `shopt` and `unset`.
fn changes_environment(c: &SimpleCommand) -> bool {
    let argv = strip_wrappers(&c.argv, Strip::Exact);
    match argv.first() {
        None => !c.assignments.is_empty(),
        Some(name) => matches!(
            basename(name).as_str(),
            "export"
                | "declare"
                | "typeset"
                | "local"
                | "readonly"
                | "set"
                | "source"
                | "."
                | "hash"
                | "enable"
                | "alias"
                | "shopt"
                | "unset"
        ),
    }
}

/// A command run with its own environment: an assignment before it, or one handed to a
/// wrapper such as `env NAME=VALUE`.
fn sets_own_environment(c: &SimpleCommand) -> bool {
    if c.argv.is_empty() {
        return false;
    }
    if !c.assignments.is_empty() {
        return true;
    }
    wrapper_words(c).iter().any(|w| {
        w.split_once('=').is_some_and(|(name, _)| {
            name.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_')
                && name
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        })
    })
}

/// The words of `c` before the latest place its command may start: its wrappers.
fn wrapper_words(c: &SimpleCommand) -> &[String] {
    let start = command_candidates(&c.argv)
        .iter()
        .map(|argv| c.argv.len() - argv.len())
        .max()
        .unwrap_or(0);
    &c.argv[..start]
}

/// Indexes into `c.argv` of program text [`non_path_words`] leaves as path words because
/// the policy reads it as a hazard: an interpreter's inline code, wherever the command
/// may start ([`command_candidates`]), and a script handed to a shell, whose commands are
/// read as their own.
fn program_text(c: &SimpleCommand) -> Vec<usize> {
    let mut out = Vec::new();
    for argv in std::iter::once(&c.argv[..]).chain(command_candidates(&c.argv)) {
        let at = c.argv.len() - argv.len();
        if c.argv[at..] != *argv {
            continue;
        }
        if let Some((name, args)) = argv.split_first() {
            out.extend(
                crate::program::inline_code(name, args)
                    .code
                    .into_iter()
                    .map(|i| at + 1 + i),
            );
        }
    }
    let (scripts, _) = nested_scripts(&c.argv);
    for (i, w) in c.argv.iter().enumerate().skip(1) {
        if scripts.iter().any(|(s, _)| s == w) {
            out.push(i);
        }
    }
    out
}

/// What a command runs, as [`executed_words`] reads it.
#[derive(Default)]
struct Executed<'a> {
    /// The words it runs as a program file.
    words: Vec<&'a str>,
    /// The program files its options name (`sed -f F`, `awk --file=F`), a value glued
    /// on taken from inside its word.
    files: Vec<&'a str>,
    /// Some reading's options are in doubt: every operand may be run.
    doubt: bool,
    /// It may run a file no word names (a module by name, a `PATH` lookup, a lone `-`).
    unresolved: bool,
    /// It may read its program from standard input.
    stdin: bool,
}

/// The words of `c` it runs as a program: the command name with a `/`, as written and
/// wherever the command may start past wrappers; an interpreter's program file, under
/// any name it may be, and every word that may be it where the options leave it in doubt
/// ([`crate::program::inline_code`]); the program files sed's and awk's options name;
/// and the file `.` or `source` reads, which is found on `PATH` when its name has no `/`.
fn executed_words(c: &SimpleCommand) -> Executed<'_> {
    let mut out = Executed::default();
    for argv in std::iter::once(&c.argv[..]).chain(command_candidates(&c.argv)) {
        let Some((name, args)) = argv.split_first() else {
            continue;
        };
        // A package runner finds its command by name (`npx eslint`, `npm exec eslint`),
        // as the policy's wrapper reading takes it, also with the package manager's own
        // options or a workspace before the verb (`pnpm --filter a exec eslint`).
        out.unresolved |= crate::shell::package_runner(argv).is_some()
            || args
                .iter()
                .any(|w| crate::shell::package_exec_verb(&basename(name), w));
        // A package manager under any verb may run a package's command, a script or a
        // lifecycle hook that no word names (`npm create vite`, `npm install`).
        out.unresolved |= matches!(
            basename(name).as_str(),
            "npm" | "pnpm" | "yarn" | "bun" | "corepack"
        );
        // A program known only at run time (`$SHELL t.sh`) may run any operand.
        out.doubt |= run_time_word(c, name);
        if name.contains('/') {
            out.words.push(name.as_str());
        }
        if matches!(basename(name).as_str(), "." | "source")
            && let Some(file) = args.first()
        {
            out.words.push(file.as_str());
            out.unresolved |= !file.contains('/');
        }
        for prog in crate::program::programs(name, args) {
            if let Some(script) = prog.script
                && let Some(word) = args.iter().find(|a| **a == script)
            {
                out.words.push(word.as_str());
            }
            // A place outside the words is doubt, never a panic.
            for &(i, off) in &prog.files.at {
                match args.get(i).and_then(|w| w.get(off..)) {
                    Some(file) => out.files.push(file),
                    None => out.doubt = true,
                }
            }
            out.doubt |= prog.files.doubt;
            out.unresolved |= prog.files.unresolved;
            out.stdin |= prog.files.stdin;
        }
        // Every word that may be the program file, where the options leave it in doubt.
        let found = crate::program::inline_code(name, args);
        out.words.extend(
            found
                .runs
                .into_iter()
                .filter_map(|i| args.get(i).map(String::as_str)),
        );
        out.doubt |= found.doubt;
        out.unresolved |= found.unresolved;
        out.stdin |= found.stdin;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Ctx, MAX_CWDS, may_set, track_cwds};
    use crate::shell::split_commands_marked as split_commands;
    use crate::{PermissionMode, Policy};
    use fusor_config::PermissionSettings;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    // Task 12b review: what the protected check's glob expansion cannot settle counts as
    // reaching a protected path. The Bash path also asks a person for these through the
    // secret check, so only a direct call shows the expansion's own reading.
    #[test]
    fn a_glob_the_protected_check_cannot_settle_is_protected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let home = dir.path().join("home");
        std::fs::create_dir_all(root.join("build/sub")).unwrap();
        std::fs::write(root.join("build/out.o"), "").unwrap();
        std::fs::create_dir_all(root.join("locked")).unwrap();
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o000))
            .unwrap();
        let p = Policy::from_settings(
            &PermissionSettings::default(),
            PermissionMode::Default,
            false,
            &root,
            &home,
            &home.join(".fusor"),
        );
        let cx = Ctx::new(&p);
        assert!(!cx.glob_protected(&root.join("build/*"), true));
        assert!(cx.glob_protected(&root.join("build/*/.."), true));
        assert!(cx.glob_protected(&root.join("locked/*"), true));
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }

    /// A call of the protected check on a fresh context, for a directory.
    type Check<'a> = &'a dyn Fn(&Ctx, &Path) -> bool;

    /// A directory `depth` components of `q` below `root`, holding `files` files and
    /// `dirs` directories of three files each.
    fn deep_dir(root: &Path, depth: usize, files: usize, dirs: usize) -> std::path::PathBuf {
        let d = (0..depth).fold(root.to_path_buf(), |d, _| d.join("q"));
        std::fs::create_dir_all(&d).unwrap();
        for i in 0..files {
            std::fs::write(d.join(format!("f{i}")), "").unwrap();
        }
        for i in 0..dirs {
            let sub = d.join(format!("d{i}"));
            std::fs::create_dir(&sub).unwrap();
            for j in 0..3 {
                std::fs::write(sub.join(format!("g{j}")), "").unwrap();
            }
        }
        d
    }

    // Task 12b review round 2 (N1): an entry the protected check reads costs a bounded
    // number of file-system calls whatever its depth, and what the check charges covers
    // the path components those calls pass. Counted, not timed: before the fix each entry
    // walked its whole path twice, so 200 entries at depth 5 made some 12,600 calls.
    #[test]
    fn the_protected_check_costs_the_same_per_entry_at_any_depth() {
        use super::ENTRY_WORK;
        use crate::paths::{FS_CALLS, WHOLE_NAME_CHECKS, path_work};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let home = dir.path().join("home");
        let p = Policy::from_settings(
            &PermissionSettings::default(),
            PermissionMode::Default,
            false,
            &root,
            &home,
            &home.join(".fusor"),
        );
        let n = 200;
        for depth in [5, 60] {
            // The same check of a directory of n entries and of one of 2n: what the n more
            // entries add is what n entries cost.
            let measure = |count: usize, check: &dyn Fn(&Ctx, &Path) -> bool, dirs: bool| {
                let at = root.join(format!("{depth}-{count}-{dirs}"));
                let d = if at.exists() {
                    (0..depth).fold(at, |d, _| d.join("q"))
                } else if dirs {
                    deep_dir(&at, depth, 0, count)
                } else {
                    deep_dir(&at, depth, count, 0)
                };
                let cx = Ctx::new(&p);
                FS_CALLS.with(|c| c.set(0));
                WHOLE_NAME_CHECKS.with(|c| c.set(0));
                let before = path_work();
                assert!(!check(&cx, &d), "depth {depth}");
                let walked = path_work() - before;
                let charged = cx.protect_work.get();
                assert!(walked <= charged, "{walked} walked, {charged} charged");
                // An entry's names are judged by its own name: only the paths walked in
                // full are read whole.
                let whole = WHOLE_NAME_CHECKS.with(std::cell::Cell::get);
                assert!(whole <= 4, "depth {depth}: {whole} whole-path checks");
                (
                    FS_CALLS.with(std::cell::Cell::get),
                    charged,
                    d.components().count(),
                )
            };
            let checks: [(&str, Check, bool); 4] = [
                (
                    "rm -f D/*",
                    &|cx, d| cx.glob_protected(&d.join("*"), true),
                    false,
                ),
                ("rm -rf D", &|cx, d| cx.dir_holds_protected(d), false),
                (
                    "rm -rf D/*",
                    &|cx, d| cx.glob_protected(&d.join("*"), true),
                    true,
                ),
                (
                    "rm -rf D/d*/g*",
                    &|cx, d| cx.glob_protected(&d.join("d*/g*"), true),
                    true,
                ),
            ];
            for (what, check, dirs) in checks {
                let (calls, charged, len) = measure(n, check, dirs);
                let (calls2, charged2, _) = measure(2 * n, check, dirs);
                let (more_calls, more_work) = (calls2 - calls, charged2 - charged);
                if dirs {
                    // A directory entry is listed and its git reading made for each of its
                    // two forms (the temporary directory is under a link on macOS), a
                    // call each on its path, and its three entries read.
                    assert!(
                        more_calls <= 3 * n,
                        "{what} at depth {depth}: {more_calls} calls"
                    );
                    assert!(
                        more_work <= n * (4 * ENTRY_WORK + 3 * (len + 2)),
                        "{what} at depth {depth}: {more_work} more work for {n} more entries"
                    );
                } else {
                    // A file entry makes no call of its own.
                    assert_eq!(more_calls, 0, "{what} at depth {depth}");
                    assert_eq!(more_work, n * ENTRY_WORK, "{what} at depth {depth}");
                }
            }
        }
    }

    // Task 12b review round 2: the bound charges work, path components walked included,
    // and past it a target counts as protected.
    #[test]
    fn past_the_work_bound_a_target_is_protected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let home = dir.path().join("home");
        let p = Policy::from_settings(
            &PermissionSettings::default(),
            PermissionMode::Default,
            false,
            &root,
            &home,
            &home.join(".fusor"),
        );
        let deep = deep_dir(&root, 40, 30, 0);
        let checks: [(&str, Check); 2] = [
            ("rm -f D/*", &|cx, d| cx.glob_protected(&d.join("*"), true)),
            ("rm -rf D", &|cx, d| cx.dir_holds_protected(d)),
        ];
        for (what, check) in checks {
            let cx = Ctx::new(&p);
            assert!(!check(&cx, &deep), "{what}");
            let need = cx.protect_work.get();
            // Below the deep path's own depth its walk alone is past the bound.
            for (bound, protected) in [(need, false), (need - 1, true), (40, true)] {
                let mut cx = Ctx::new(&p);
                cx.protect_bound = bound;
                assert_eq!(
                    check(&cx, &deep),
                    protected,
                    "{what}, bound {bound} of {need}"
                );
            }
        }
        // A literal path deeper than the bound is protected too.
        let mut cx = Ctx::new(&p);
        cx.protect_bound = 10;
        assert!(cx.is_protected(&deep.join("f0")));
    }

    // PR #53, Greptile round 6: once a shell's directory is unknown its possible
    // directories are still bounded, so a long chain of cds stays linear.
    #[test]
    fn possible_directories_stay_bounded() {
        let root = Path::new("/nonexistent/repo");
        let p = Policy::from_settings(
            &PermissionSettings::default(),
            PermissionMode::BypassPermissions,
            false,
            root,
            Path::new("/nonexistent/home"),
            Path::new("/nonexistent/home/.fusor"),
        );
        let cx = Ctx::new(&p);
        for n in [12, 30, 200] {
            for (step, tail) in [
                ("cd d{i}; ", "rm f"),
                ("cd d{i} || true; ", "rm f"),
                ("pushd d{i} && ", "popd; rm f"),
            ] {
                let cmd: String = (0..n)
                    .map(|i| step.replace("{i}", &i.to_string()))
                    .collect();
                let cmds = split_commands(&format!("{cmd}{tail}")).unwrap();
                let t = std::time::Instant::now();
                let track = track_cwds(&cx, &cmds, root);
                assert!(
                    t.elapsed() < std::time::Duration::from_secs(2),
                    "{n}: {:?}",
                    t.elapsed()
                );
                assert!(track.largest <= MAX_CWDS, "{n} {step}: {}", track.largest);
                // Once the shell is unknown only the chain adds: linear in the moves.
                assert!(
                    track.cwds.len() <= 2 * n + 4 * MAX_CWDS,
                    "{n}: {}",
                    track.cwds.len()
                );
                assert!(track.unknown.last().copied().unwrap_or(false), "{n} {step}");
            }
            // Certain cds in an and-or list keep one directory each.
            let cmd: String = (0..n).map(|i| format!("cd d{i} && ")).collect();
            let cmds = split_commands(&format!("{cmd}rm f")).unwrap();
            let track = track_cwds(&cx, &cmds, root);
            assert!(track.largest <= MAX_CWDS, "{n} &&: {}", track.largest);
            assert!(track.cwds.len() <= n + 4, "{n} &&: {}", track.cwds.len());
        }
    }

    fn sets(cmd: &str) -> bool {
        split_commands(cmd)
            .unwrap()
            .iter()
            .any(|c| may_set(c, "OLDPWD"))
    }

    // PR #53, Greptile round 4: an option word known only at run time may be `-v`, so the
    // options of a builtin that sets a variable are read only where every word is literal.
    #[test]
    fn run_time_options_may_set_oldpwd() {
        // `${x:--v}` is refused, and the command it stands in is still read (Task 12b).
        let cmds = split_commands("printf ${x:--v} OLDPWD %s /x").unwrap();
        assert!(cmds.iter().any(|c| c.refused.is_some()));
        for cmd in [
            "printf ${x:--v} OLDPWD %s /x",
            "opt=-v; printf \"$opt\" OLDPWD %s ../..",
            "printf $opt OLDPWD %s /x",
            "printf \"$fmt\" OLDPWD",
            "printf $opt \"$v\" %s /x",
            "printf {-v,OLDPWD} %s /x",
            "printf -v OLDPWD %s /x",
            "printf -vOLDPWD %s /x",
            "printf -v \"$v\" %s /x",
            "read $flags OLDPWD",
            "declare $opts OLDPWD=/x",
            "export $opts OLDPWD=/x",
            "mapfile $opts OLDPWD",
            "local $opts OLDPWD",
            "getopts $o x OLDPWD",
            "compgen -V OLDPWD -d /x",
            "compgen -dV OLDPWD /x",
            "compgen -VOLDPWD -d /x",
        ] {
            assert!(sets(cmd), "{cmd}");
        }
        // Any setter naming OLDPWD or with a word known only at run time counts, its
        // options unread (PR #53, Greptile round 5).
        for cmd in [
            "printf -v x -v OLDPWD %s ../..",
            "printf {-v,OLDPWD} %s ../..",
            "printf %n OLDPWD",
            "printf '%s%n' x OLDPWD",
            "printf '%*n' 1 OLDPWD",
            "printf '%-3.2ln' OLDPWD",
            "printf '%5hn' OLDPWD",
            "printf 'a\\045n' OLDPWD",
            "printf '%' OLDPWD",
            "printf \"$opt\" OLDPWD %s ../..",
            "read -r x OLDPWD",
            "declare -x OLDPWD=/x",
            "compgen -d OLDPWD",
            "/bin/echo OLDPWD",
        ] {
            assert!(sets(cmd), "{cmd}");
        }
        // Only a literal, bare name outside the setters is read as setting nothing.
        for cmd in [
            "echo OLDPWD",
            "grep OLDPWD f",
            "cat OLDPWD",
            "ls -la OLDPWD",
            // A literal format first: `printf` reads no option after it.
            "printf '%s\\n' OLDPWD",
            "printf '%s\\n' \"$HOME\"",
            "printf x -v OLDPWD",
            "printf '%%n' OLDPWD",
            "printf 'n%s\\n' OLDPWD",
        ] {
            assert!(!sets(cmd), "{cmd}");
        }
        // CDPATH is read the same way.
        for cmd in [
            "printf -v CDPATH ..",
            "read CDPATH",
            "export CDPATH=..",
            "printf $opt CDPATH ..",
            "compgen -V CDPATH -W ..",
        ] {
            assert!(
                split_commands(cmd)
                    .unwrap()
                    .iter()
                    .any(|c| may_set(c, "CDPATH")),
                "{cmd}"
            );
        }
        assert!(
            !split_commands("echo CDPATH")
                .unwrap()
                .iter()
                .any(|c| may_set(c, "CDPATH"))
        );
    }
}
