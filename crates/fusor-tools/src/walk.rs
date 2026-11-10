//! The tree walk Glob and Grep share. It never yields, opens or descends into a secret
//! path or `.git`, and it does not follow links, so it stays inside the search root.

use std::path::{Path, PathBuf};

use ignore::WalkBuilder;
use tokio_util::sync::CancellationToken;

/// Whether a search must not open or list `p`: a secret path under home, Fusor's trust
/// file, a `.env` file, or a file whose name marks it a key or credential. A copy of a home
/// layout elsewhere counts too: `p` is also checked with each of its ancestors as home, so
/// a planted `.ssh/` or `.aws/` directory is skipped whole wherever it is.
pub(crate) fn is_secret(p: &Path, home: &Path, fusor_dir: &Path) -> bool {
    fusor_policy::is_secret_path(p, home, fusor_dir)
        || p.file_name()
            .is_some_and(|n| fusor_policy::is_secret_name(&n.to_string_lossy()))
        || p.ancestors()
            .skip(1)
            .any(|a| fusor_policy::is_secret_path(p, a, fusor_dir))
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
    /// Grep: `.gitignore`, `.ignore` and git's excludes apply, as `rg` applies them.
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
        .require_git(false)
        .filter_entry(move |e| !is_git(e.path()) && !is_secret(e.path(), &home_owned, &fusor_owned))
        .build();
    let mut out = Vec::new();
    for entry in walk {
        if cancel.is_cancelled() {
            break;
        }
        let Ok(entry) = entry else { continue };
        // The filter also sees the root, but check again: nothing secret leaves here.
        if entry.file_type().is_some_and(|t| t.is_file())
            && !is_git(entry.path())
            && !is_secret(entry.path(), home, fusor_dir)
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
