//! The tree walk Glob and Grep share. It never yields, opens or descends into a secret
//! path, `.git` or a path `.fusorignore` lists, and it does not follow links, so it stays
//! inside the search root.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use fusor_git::fusorignore::SessionIgnore;
use fusor_policy::IgnoredPaths;
use ignore::WalkBuilder;
use tokio_util::sync::CancellationToken;

/// The session's `.fusorignore` matcher as the policy and the tools ask it (Rulings S12 and
/// S13), over the session's one [`SessionIgnore`], so a refresh at a snapshot reaches every
/// reader holding it. A path under the user root is checked relative to it, and one under
/// `<tasks root>/<session>/<task>/work/` relative to that `work/`, which is laid out as the
/// user's tree. Broad: a path is checked as a file and as a directory, as written and with
/// its links resolved (any link on the way into a listed path, dangling or not, and a link
/// loop or an unreadable link, count as listed), under every tasks root known and every
/// session's tasks. A tasks root not yet made when the matcher was built, as on a first
/// run, is canonicalized once it exists.
#[derive(Debug)]
pub struct IgnoreMatcher {
    ignore: Arc<SessionIgnore>,
    /// The user root as given at load and canonical.
    user_roots: Vec<PathBuf>,
    /// The tasks roots, as given and canonical.
    tasks_roots: Vec<PathBuf>,
    /// Tasks roots that could not be canonicalized when given, each with its canonical
    /// path once it can be.
    later_roots: Vec<(PathBuf, OnceLock<PathBuf>)>,
}

impl IgnoreMatcher {
    /// The matcher over `ignore`, mapping the tasks root it was loaded with, if any.
    pub fn new(ignore: Arc<SessionIgnore>) -> IgnoreMatcher {
        let mut m = IgnoreMatcher {
            user_roots: Vec::new(),
            tasks_roots: Vec::new(),
            later_roots: Vec::new(),
            ignore,
        };
        let user = m.ignore.user_root().to_path_buf();
        push_forms(&mut m.user_roots, &user);
        if let Some(t) = m.ignore.tasks_root().map(Path::to_path_buf) {
            m.push_tasks_root(&t);
        }
        m
    }

    /// The shared search walk for file completion under a canonical project root.
    /// Honour git's excludes as well as the session's `.fusorignore` matcher.
    pub fn completion_files(
        root: &Path,
        home: &Path,
        fusor_dir: &Path,
        ignored: Option<&Arc<dyn IgnoredPaths>>,
        cancel: &CancellationToken,
    ) -> Vec<PathBuf> {
        files(root, Ignores::Honour, home, fusor_dir, ignored, cancel)
    }

    /// Maps `root` as given and canonical, or canonical later when it does not exist yet.
    fn push_tasks_root(&mut self, root: &Path) {
        if !push_forms(&mut self.tasks_roots, root)
            && !self.later_roots.iter().any(|(r, _)| r == root)
        {
            self.later_roots.push((root.to_path_buf(), OnceLock::new()));
        }
    }

    /// The canonical forms of the tasks roots that did not exist when given, as far as
    /// they exist now.
    fn later_canonical(&self) -> impl Iterator<Item = &PathBuf> {
        self.later_roots.iter().filter_map(|(given, canonical)| {
            if let Some(c) = canonical.get() {
                return Some(c);
            }
            let c = std::fs::canonicalize(given).ok()?;
            Some(canonical.get_or_init(|| c))
        })
    }

    /// Also maps the task trees under `root`: the tasks root a supervisor opened, which a
    /// matcher loaded without one does not know.
    pub fn with_tasks_root(mut self, root: &Path) -> IgnoreMatcher {
        self.push_tasks_root(root);
        self
    }

    /// Whether `rel`, in the tree at `tree`, passes through a link that points into a listed
    /// path, or one whose text cannot be read.
    fn link_on_the_way(&self, tree: &Path, rel: &Path) -> bool {
        let mut prefix = PathBuf::new();
        for c in rel.components() {
            prefix.push(c);
            let full = tree.join(&prefix);
            let Ok(meta) = std::fs::symlink_metadata(&full) else {
                // Nothing below a missing entry exists.
                return false;
            };
            if meta.file_type().is_symlink() {
                match std::fs::read_link(&full) {
                    Ok(target) if !self.ignore.link_listed(tree, &prefix, &target) => {}
                    _ => return true,
                }
            }
        }
        false
    }

    /// `abs` as `(work tree, path in it)` when it lies in a task's `work/`.
    fn in_work(&self, abs: &Path) -> Option<(PathBuf, PathBuf)> {
        self.tasks_roots
            .iter()
            .chain(self.later_canonical())
            .find_map(|root| {
                let rest = abs.strip_prefix(root).ok()?;
                let comps: Vec<_> = rest.components().collect();
                let normal =
                    |i: usize| matches!(comps.get(i), Some(std::path::Component::Normal(_)));
                if !(normal(0) && normal(1) && normal(2)) || comps[2].as_os_str() != "work" {
                    return None;
                }
                let tree: PathBuf = std::iter::once(root.as_path())
                    .chain(comps[..3].iter().map(|c| Path::new(c.as_os_str())))
                    .collect();
                Some((tree, comps[3..].iter().collect()))
            })
    }
}

/// Adds `p` and its canonical path, when that differs, to `roots`; false when `p` cannot be
/// canonicalized.
fn push_forms(roots: &mut Vec<PathBuf>, p: &Path) -> bool {
    let canonical = std::fs::canonicalize(p).ok();
    let found = canonical.is_some();
    for f in [Some(p.to_path_buf()), canonical].into_iter().flatten() {
        if !roots.contains(&f) {
            roots.push(f);
        }
    }
    found
}

impl IgnoredPaths for IgnoreMatcher {
    fn lists_nothing(&self) -> bool {
        !self.ignore.has_patterns()
    }

    fn is_ignored(&self, abs: &Path) -> bool {
        let ig = &self.ignore;
        if !ig.has_patterns() {
            return false;
        }
        let listed = |tree: &Path, rel: &Path| {
            !rel.as_os_str().is_empty()
                && (ig.matches_as_written(rel, false)
                    || ig.matches_as_written(rel, true)
                    || self.link_on_the_way(tree, rel))
        };
        if let Some((tree, rel)) = self.in_work(abs)
            && listed(&tree, &rel)
        {
            return true;
        }
        // The user's tree, where `matches` also resolves the path's links.
        self.user_roots.iter().any(|root| {
            abs.strip_prefix(root).is_ok_and(|rel| {
                listed(root, rel) || ig.matches(rel, false) || ig.matches(rel, true)
            })
        })
    }
}

/// Whether a search must not open or list `p`: a secret path under home, Fusor's trust
/// file, a `.env` file, or a file whose name marks it a key or credential. A copy of a home
/// layout elsewhere counts too: `p` is also checked with each of its ancestors as home, so
/// a planted `.ssh/` or `.aws/` directory is skipped whole wherever it is.
///
/// This is the full check, which costs a case fold of the whole path per ancestor; the
/// walk uses it for the root only and [`child_is_secret`] below it.
pub(crate) fn is_secret(p: &Path, home: &Path, fusor_dir: &Path) -> bool {
    fusor_policy::is_secret_path(p, home, fusor_dir)
        || p.file_name()
            .is_some_and(|n| fusor_policy::is_secret_name(&n.to_string_lossy()))
        || p.ancestors()
            .skip(1)
            .any(|a| fusor_policy::is_secret_path(p, a, fusor_dir))
}

/// A stand-in home for checking the last components of a path against the home-relative
/// secret list, and a Fusor directory nothing under it can match.
const PROBE_HOME: &str = "/fusor-probe-home";
const PROBE_FUSOR: &str = "/fusor-probe-none";
/// The longest home-relative secret, in components (`.config/gh/hosts.yml`).
const SECRET_DEPTH: usize = 3;

/// The folded names in the policy's `FUSOR_SECRET_FILES` that
/// `fusor_policy::is_secret_name` doesn't already match (all but `credentials.json`).
/// That constant is private, so no test ties the lists together. When adding a name
/// there, add it here by hand too.
const FUSOR_SECRET_NAMES: &[&str] = &[
    "trust.json",
    "chatgpt-auth.json",
    "chatgpt-auth.json.tmp",
    "credentials.json.bad",
];

/// [`is_secret`] for an entry whose parent the walk has already checked and entered.
/// Only the entry's last components can make it secret. Check the name and the last
/// 1 to 3 components as if under home. For a possible Fusor secret or a `/proc` entry,
/// also check against the real home and Fusor directory. The cost stays bounded at any depth.
fn child_is_secret(p: &Path, home: &Path, fusor_dir: &Path) -> bool {
    let Some(name) = p.file_name() else {
        return is_secret(p, home, fusor_dir);
    };
    let name = name.to_string_lossy();
    if fusor_policy::is_secret_name(&name) {
        return true;
    }
    if (FUSOR_SECRET_NAMES.contains(&fusor_policy::fold(&name).as_str()) || p.starts_with("/proc"))
        && fusor_policy::is_secret_path(p, home, fusor_dir)
    {
        return true;
    }
    let comps: Vec<_> = p.components().collect();
    let probe = Path::new(PROBE_HOME);
    (1..=SECRET_DEPTH.min(comps.len())).any(|k| {
        let tail = &comps[comps.len() - k..];
        // Every home-relative secret starts with a dot-component, and case folding never
        // makes a `.` from another character, so other tails cannot match.
        tail[0].as_os_str().to_string_lossy().starts_with('.')
            && fusor_policy::is_secret_path(
                &probe.join(tail.iter().collect::<PathBuf>()),
                probe,
                Path::new(PROBE_FUSOR),
            )
    })
}

fn is_git(p: &Path) -> bool {
    p.file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(".git"))
}

/// How a walk treats ignore files.
#[derive(Clone, Copy)]
pub(crate) enum Ignores {
    /// Glob: every file is a candidate.
    None,
    /// Grep: inside a git repository, `.gitignore`, `.ignore` and git's excludes apply as
    /// `rg` applies them by default; outside one, only `.ignore` files do.
    Honour,
}

/// The regular files under `root` (or `root` itself if it is a file), with secrets and
/// `.git` left out. Hidden files are included. `root` must already be canonical; links
/// below it are not followed. Stops early, returning what it has, once `cancel` fires.
pub(crate) fn files(
    root: &Path,
    ignores: Ignores,
    home: &Path,
    fusor_dir: &Path,
    ignored: Option<&Arc<dyn IgnoredPaths>>,
    cancel: &CancellationToken,
) -> Vec<PathBuf> {
    if is_secret(root, home, fusor_dir) || ignored.is_some_and(|m| m.is_ignored(root)) {
        return Vec::new();
    }
    let listed = ignored.cloned();
    let skip = move |p: &Path| listed.as_ref().is_some_and(|m| m.is_ignored(p));
    let skip_out = skip.clone();
    let honour = matches!(ignores, Ignores::Honour);
    let (home_owned, fusor_owned) = (home.to_path_buf(), fusor_dir.to_path_buf());
    let walk = WalkBuilder::new(root)
        .standard_filters(false)
        .hidden(false)
        .follow_links(false)
        .git_ignore(honour)
        .git_exclude(honour)
        .git_global(honour)
        .ignore(honour)
        .parents(honour)
        .require_git(true)
        .filter_entry(move |e| {
            e.depth() == 0
                || !(is_git(e.path())
                    || child_is_secret(e.path(), &home_owned, &fusor_owned)
                    || skip(e.path()))
        })
        .build();
    let mut out = Vec::new();
    for entry in walk {
        if cancel.is_cancelled() {
            break;
        }
        let Ok(entry) = entry else { continue };
        // The filter has seen every entry below the root; checking again is cheap, and
        // nothing secret leaves here even if the filter is bypassed.
        if entry.file_type().is_some_and(|t| t.is_file())
            && (entry.depth() == 0
                || !(is_git(entry.path()) || child_is_secret(entry.path(), home, fusor_dir)))
            && !skip_out(entry.path())
        {
            out.push(entry.into_path());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_never_yields_secrets_git_or_links_out() {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("p");
        let home = root.join("home");
        let write = |rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        };
        for rel in [
            "ok.rs",
            ".env",
            ".ENV.local",
            ".env.example",
            ".ssh/id_rsa",
            "keys/server.pem",
            "home/.aws/config",
            "home/.ssh/known_hosts",
            "copy/.ssh/my_key",
            "copy/.aws/config",
            "fusor/trust.json",
            "fusor/chatgpt-auth.json",
            "fusor/chatgpt-auth.json.tmp",
            "fusor/credentials.json.bad",
            ".git/config",
            ".GIT/HEAD",
            "ignored.rs",
        ] {
            write(rel);
        }
        std::fs::write(root.join(".gitignore"), "ignored.rs\n").unwrap();
        std::fs::create_dir(base.join("outside")).unwrap();
        std::fs::write(base.join("outside/o.rs"), "x").unwrap();
        std::os::unix::fs::symlink(base.join("outside"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(base.join("outside/o.rs"), root.join("o.rs")).unwrap();

        let cancel = CancellationToken::new();
        let rel = |ignores| {
            let mut v: Vec<String> =
                files(&root, ignores, &home, &root.join("fusor"), None, &cancel)
                    .iter()
                    .map(|p| {
                        p.strip_prefix(&root)
                            .unwrap()
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect();
            v.sort();
            v
        };
        assert_eq!(
            rel(Ignores::None),
            [".env.example", ".gitignore", "ignored.rs", "ok.rs"]
        );
        assert_eq!(
            rel(Ignores::Honour),
            [".env.example", ".gitignore", "ok.rs"]
        );

        // A secret root yields nothing.
        assert!(
            files(
                &root.join(".env"),
                Ignores::None,
                &home,
                &home,
                None,
                &cancel
            )
            .is_empty()
        );
        assert!(
            files(
                &home.join(".aws"),
                Ignores::None,
                &home,
                &home,
                None,
                &cancel
            )
            .is_empty()
        );
    }
}
