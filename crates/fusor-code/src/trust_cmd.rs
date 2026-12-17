//! `fusor trust [DIR]`, and the trust decision every other command shares.

use std::fs;
use std::io::ErrorKind::{NotADirectory, NotFound};
use std::path::{Component, Path, PathBuf};

use fusor_config::{ConfigPaths, TrustError, TrustStore, TrustView, folder_rules, too_broad};
use fusor_tui::shown_safely;

use crate::{Launch, exit, first_run};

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
        Err(e) => return command_error(&paths, e),
    };
    if let Err(e) = store.trust_dir(root) {
        return command_error(&paths, e);
    }
    println!("Trusted {} and everything below it.", shown(root));
    exit::OK
}

pub fn list() -> u8 {
    let Launch { mut paths, fs, .. } = match Launch::here() {
        Ok(launch) => launch,
        Err(code) => return code,
    };
    let store = match TrustStore::load(&paths.fusor_dir, &paths.home) {
        Ok(store) => store,
        Err(e) => return command_error(&paths, e),
    };
    for entry in store.entries() {
        let covers = if entry.trust.is_tree() {
            "and everything below"
        } else {
            "this folder"
        };
        paths.project_root = entry.path;
        let state = match paths.project_root.metadata() {
            Err(e) if matches!(e.kind(), NotFound | NotADirectory) => "  missing",
            // Not known to be there or gone: a directory above it cannot be searched.
            Err(_) => "  unreadable",
            // Only a record is compared, so only a record's settings are read.
            Ok(_) => entry.trust.rules().map_or("", |accepted| {
                let now = folder_rules(&paths, &fs);
                if !first_run::gained(&now.counted(), accepted).is_empty() {
                    "  new rules"
                } else if !now.unread.is_empty() {
                    // What such a file holds is not known, so neither is "no new rules".
                    "  unreadable"
                } else {
                    ""
                }
            }),
        };
        println!("{}  {covers}{state}", shown(&paths.project_root));
    }
    exit::OK
}

/// Forgets the folder DIR names (or the working directory) and the project root found
/// from it. Both, since a saved folder can stop being a project root: a `.git` that
/// appears above it moves the root, and its own entry would stay and keep granting trust.
pub fn forget(dir: Option<PathBuf>) -> u8 {
    let launch = match Launch::here() {
        Ok(launch) => launch,
        Err(code) => return code,
    };
    let paths = &launch.paths;
    let target = dir.map_or_else(|| paths.cwd.clone(), |d| paths.cwd.join(d));
    // The project root first, then the folder itself when it is another path.
    let mut folders = match fs::canonicalize(&target) {
        Ok(dir) => vec![
            ConfigPaths::from_env(&launch.env, &dir, &launch.fs).project_root,
            dir,
        ],
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => vec![as_stored(&target)],
        Err(e) => {
            eprintln!("fusor: {}: {e}", shown(&target));
            return exit::FAILED;
        }
    };
    folders.dedup();
    let mut store = match TrustStore::load(&paths.fusor_dir, &paths.home) {
        Ok(store) => store,
        Err(e) => return command_error(paths, e),
    };
    let mut still = None;
    for folder in &folders {
        let forgotten = match store.forget(folder) {
            Ok(forgotten) => forgotten,
            Err(e) => return command_error(paths, e),
        };
        let name = shown(folder);
        if forgotten.removed {
            println!("Forgot {name}.");
        } else {
            println!("{name} was not remembered.");
        }
        // Said once: for the project root, or else for the folder below it.
        if still.is_none() {
            still = forgotten.parent.map(|parent| (name, parent));
        }
    }
    if let Some((name, parent)) = still {
        println!("{name} is still trusted through {}.", shown(&parent));
    }
    exit::OK
}

/// The path a folder that is gone was stored under, as near as can be told. The path is
/// walked from the root as the kernel walks it: each part that exists is resolved before
/// the next is applied, so a `..` after a link climbs from where the link leads, and
/// `/tmp/x/gone` finds a stored `/private/tmp/x/gone`. From the first part that does not
/// exist, nothing can be resolved: `.` and `..` are taken out as written, each `..`
/// against the missing part before it, and one that has none climbs the resolved part.
fn as_stored(path: &Path) -> PathBuf {
    let mut real = PathBuf::new();
    let mut missing: Vec<&std::ffi::OsStr> = Vec::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                // `real` holds no link, so its parent is the directory above it.
                if missing.pop().is_none() {
                    real.pop();
                }
            }
            Component::Normal(name) if missing.is_empty() => {
                match fs::canonicalize(real.join(name)) {
                    Ok(next) => real = next,
                    // Gone, a link to nothing, or not to be searched: as written from here.
                    Err(_) => missing.push(name),
                }
            }
            Component::Normal(name) => missing.push(name),
            part => real.push(part),
        }
    }
    real.extend(missing);
    real
}

/// `text` as one word of a POSIX shell command: as it is when it holds nothing a shell
/// reads, and otherwise in single quotes, with each single quote written `'\''`.
fn shell_word(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+:@%,=".contains(c);
    if !text.is_empty() && !text.starts_with('-') && text.chars().all(plain) {
        return text.to_owned();
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// One line for a launch whose Fusor home someone else can change, or nothing. The home
/// stops a launch only once it holds a trust file, and settings are read from it all the
/// same, so the launch goes on and says so.
pub(crate) fn home_warning(paths: &ConfigPaths) -> Option<String> {
    let open = TrustStore::open_home(&paths.fusor_dir)?;
    let (home, mode) = (shown(&paths.fusor_dir), open.mode);
    // Made safe for the terminal first, then quoted: the command holds no control
    // character, and a name that held one does not name the directory, so pasting it
    // fails and runs nothing. Nothing in the name is read by the shell either way.
    let word = shell_word(&home);
    Some(match open.owner {
        Some(uid) => format!(
            "warning: {home} (mode {mode:o}) is owned by uid {uid}, not by you, and your \
             settings and keys are read from it; make it your own, then run `chmod 700 {word}`."
        ),
        None => format!(
            "warning: other users can write {home} (mode {mode:o}), where your settings and \
             keys are read from; run `chmod 700 {word}`."
        ),
    })
}

/// [`home_warning`] on error output, before anything else a launch says.
pub fn warn_about_home() {
    if let Ok(cwd) = std::env::current_dir()
        && let Some(line) = home_warning(&Launch::at(&cwd).paths)
    {
        eprintln!("fusor: {line}");
    }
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
pub fn for_run(paths: &ConfigPaths, run_grant: Option<&Option<PathBuf>>) -> Result<TrustView, u8> {
    if let Some(path) = run_grant {
        let (canonical, home) = canonical_paths(paths)?;
        if too_broad(&canonical, &home) {
            let error = TrustError::TooBroad { dir: canonical };
            eprintln!("fusor: {}", shown_safely(&error.to_string()));
            return Err(exit::UNTRUSTED);
        }
        if let Some(path) = path {
            first_run::check_trust_path(&paths.cwd.join(path), &canonical, &home)?;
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

fn command_error(paths: &ConfigPaths, e: TrustError) -> u8 {
    eprintln!("fusor: {}", shown_safely(&e.to_string()));
    match &e {
        TrustError::Insecure { .. } => eprintln!(
            "{}\nTo run once without it, pass --trust, or pass --no-trust to \
             start without this folder's files.",
            fix_hint(&e, paths)
        ),
        TrustError::Corrupt { .. } => eprintln!("{}", fix_hint(&e, paths)),
        TrustError::Io { path, .. } if path == &paths.fusor_dir.join("trust.json") => {
            eprintln!("{}", fix_hint(&e, paths));
        }
        _ => {}
    }
    exit::FAILED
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
