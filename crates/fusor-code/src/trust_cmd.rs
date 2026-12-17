//! `fusor trust [DIR]`, and the trust decision every other command shares.

use std::fs;
use std::path::{Path, PathBuf};

use fusor_config::{ConfigPaths, TrustError, TrustStore, TrustView, too_broad};
use fusor_tui::shown_safely;

use crate::{Launch, exit};

fn shown(path: &Path) -> String {
    shown_safely(&path.to_string_lossy())
}

/// Trusts the project root found from `dir` (or the working directory) and writes it to
/// `trust.json`.
pub fn run(dir: Option<PathBuf>) -> u8 {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => {
            eprintln!("fusor: cannot read the working directory: {e}");
            return exit::FAILED;
        }
    };
    let target = dir.map_or_else(|| cwd.clone(), |d| cwd.join(d));
    let target = match fs::canonicalize(&target) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("fusor: {}: {e}", shown(&target));
            return exit::FAILED;
        }
    };
    let Launch { paths, .. } = Launch::at(&target);
    let root = &paths.project_root;
    if root != &target {
        println!(
            "{} is inside the project at {}; trusting the project.",
            shown(&target),
            shown(root)
        );
    }
    let mut store = match TrustStore::load(&paths.fusor_dir, &paths.home) {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "fusor: {}\n{}",
                shown_safely(&e.to_string()),
                fix_hint(&e, &paths)
            );
            return exit::FAILED;
        }
    };
    if let Err(e) = store.trust_dir(root) {
        eprintln!("fusor: {}", shown_safely(&e.to_string()));
        return exit::FAILED;
    }
    println!("Trusted {} and everything below it.", shown(root));
    exit::OK
}

pub(crate) fn canonical_paths(paths: &ConfigPaths) -> Result<(PathBuf, PathBuf), u8> {
    let root = fs::canonicalize(&paths.project_root).map_err(|e| {
        eprintln!("fusor: {}: {e}", shown(&paths.project_root));
        exit::UNTRUSTED
    })?;
    let home = fs::canonicalize(&paths.home).unwrap_or_else(|_| paths.home.clone());
    Ok((root, home))
}

/// The trust for a run in the project at `paths.project_root`: a one-run grant
/// with `--trust` (never persisted, and `trust.json` is not read), otherwise the persisted
/// trust. On error, prints why and returns the exit code.
pub fn for_run(paths: &ConfigPaths, run_grant: bool) -> Result<TrustView, u8> {
    if run_grant {
        let (canonical, home) = canonical_paths(paths)?;
        if too_broad(&canonical, &home) {
            let error = TrustError::TooBroad { dir: canonical };
            eprintln!("fusor: {}", shown_safely(&error.to_string()));
            return Err(exit::UNTRUSTED);
        }
        eprintln!(
            "fusor: trusting {} and everything below it for this run only",
            shown(&canonical)
        );
        return Ok(TrustView::run_grant_only(&canonical));
    }
    match TrustStore::load(&paths.fusor_dir, &paths.home) {
        Ok(store) => Ok(store.view()),
        Err(e) => {
            eprintln!(
                "fusor: {}\n{}\nTo run once without it, pass --trust, or pass --no-trust to \
                 start without this folder's files.",
                shown_safely(&e.to_string()),
                fix_hint(&e, paths)
            );
            Err(exit::UNTRUSTED)
        }
    }
}

/// The persisted trust for reporting, or why it could not be read.
pub fn persisted(paths: &ConfigPaths) -> Result<TrustView, String> {
    TrustStore::load(&paths.fusor_dir, &paths.home)
        .map(|s| s.view())
        .map_err(|e| format!("{}\n{}", shown_safely(&e.to_string()), fix_hint(&e, paths)))
}

/// How to repair a `trust.json` that could not be loaded.
fn fix_hint(e: &TrustError, paths: &ConfigPaths) -> String {
    let file = paths.fusor_dir.join("trust.json");
    match e {
        TrustError::Corrupt { .. } => format!(
            "Fix the JSON in {f}, or delete {f} (which forgets every trusted directory) and \
             run `fusor trust` again.",
            f = shown(&file)
        ),
        TrustError::Insecure { .. } => format!(
            "Make {} (mode 700) and {} (mode 600) owned by you and writable only by you, and \
             check that no one else added entries.",
            shown(&paths.fusor_dir),
            shown(&file),
        ),
        _ => format!("Check that {} can be read and written.", shown(&file)),
    }
}
