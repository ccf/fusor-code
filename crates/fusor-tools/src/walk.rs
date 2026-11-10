//! The tree walk Glob and Grep share. It never yields, opens or descends into a secret
//! path or `.git`, and it does not follow links, so it stays inside the search root.

use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use tokio_util::sync::CancellationToken;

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

/// [`is_secret`] for an entry whose parent the walk has already checked and entered: the
/// parent and every ancestor up to the root are not secret, so only the entry's last
/// components can make it one. Each of its last 1 to 3 components is checked as if under
/// home, and its name against the secret names; a `trust.json` or a `/proc` entry is also
/// checked against the real home and Fusor directory. The cost does not grow with depth.
fn child_is_secret(p: &Path, home: &Path, fusor_dir: &Path) -> bool {
    let Some(name) = p.file_name() else {
        return is_secret(p, home, fusor_dir);
    };
    let name = name.to_string_lossy();
    if fusor_policy::is_secret_name(&name) {
        return true;
    }
    if (fusor_policy::fold(&name) == "trust.json" || p.starts_with("/proc"))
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
    cancel: &CancellationToken,
) -> Vec<PathBuf> {
    if is_secret(root, home, fusor_dir) {
        return Vec::new();
    }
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
                || !(is_git(e.path()) || child_is_secret(e.path(), &home_owned, &fusor_owned))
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
            let mut v: Vec<String> = files(&root, ignores, &home, &root.join("fusor"), &cancel)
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
        assert!(files(&root.join(".env"), Ignores::None, &home, &home, &cancel).is_empty());
        assert!(files(&home.join(".aws"), Ignores::None, &home, &home, &cancel).is_empty());
    }
}
