//! `fusor trust [DIR]`, and the trust decision every other command shares.

use std::fs;
use std::path::{Path, PathBuf};

use fusor_config::{ConfigPaths, TrustError, TrustStore, TrustView};

use crate::{Launch, exit};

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
            eprintln!("fusor: {}: {e}", target.display());
            return exit::FAILED;
        }
    };
    let Launch { paths, .. } = Launch::at(&target);
    let root = &paths.project_root;
    if root != &target {
        println!(
            "{} is inside the project at {}; trusting the project.",
            target.display(),
            root.display()
        );
    }
    let mut store = match TrustStore::load(&paths.fusor_dir, &paths.home) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("fusor: {e}\n{}", fix_hint(&e, &paths));
            return exit::FAILED;
        }
    };
    if let Err(e) = store.trust_dir(root) {
        eprintln!("fusor: {e}");
        return exit::FAILED;
    }
    println!("Trusted {} and everything below it.", root.display());
    exit::OK
}

/// The trust for a headless run in the project at `paths.project_root`: a one-run grant
/// with `--trust` (never persisted, and `trust.json` is not read), otherwise the persisted
/// trust. On error, prints why and returns the exit code.
pub fn for_run(paths: &ConfigPaths, run_grant: bool) -> Result<TrustView, u8> {
    let root = &paths.project_root;
    if run_grant {
        let canonical = fs::canonicalize(root).map_err(|e| {
            eprintln!("fusor: {}: {e}", root.display());
            exit::UNTRUSTED
        })?;
        if too_broad(&canonical, &paths.home) {
            eprintln!("fusor: {}", TrustError::TooBroad { dir: canonical });
            return Err(exit::UNTRUSTED);
        }
        eprintln!(
            "fusor: trusting {} and everything below it for this run only",
            canonical.display()
        );
        return Ok(TrustView::run_grant_only(&canonical));
    }
    match TrustStore::load(&paths.fusor_dir, &paths.home) {
        Ok(store) => Ok(store.view()),
        Err(e) => {
            eprintln!(
                "fusor: {e}\n{}\nTo run once without it, pass --trust.",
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
        .map_err(|e| format!("{e}\n{}", fix_hint(&e, paths)))
}

/// Whether trusting `dir` (canonical) would trust `/`, the home directory or an ancestor
/// of it: the rule `TrustStore::trust_dir` applies.
fn too_broad(dir: &Path, home: &Path) -> bool {
    let home = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    dir.parent().is_none() || home.starts_with(dir)
}

/// How to repair a `trust.json` that could not be loaded.
fn fix_hint(e: &TrustError, paths: &ConfigPaths) -> String {
    let file = paths.fusor_dir.join("trust.json");
    match e {
        TrustError::Corrupt { .. } => format!(
            "Fix the JSON in {f}, or delete {f} (which forgets every trusted directory) and \
             run `fusor trust` again.",
            f = file.display()
        ),
        TrustError::Insecure { .. } => format!(
            "Make {} (mode 700) and {} (mode 600) owned by you and writable only by you, and \
             check that no one else added entries.",
            paths.fusor_dir.display(),
            file.display(),
        ),
        _ => format!("Check that {} can be read and written.", file.display()),
    }
}
