//! Secret paths, protected paths and path resolution.
//!
//! Comparisons ignore ASCII case, because the default macOS file system does: `~/.SSH/id_rsa`
//! is the same file as `~/.ssh/id_rsa`.

use std::path::{Component, Path, PathBuf};

use globset::GlobBuilder;

/// Directories under home whose contents are secret.
const SECRET_DIRS: &[&str] = &[".ssh", ".aws", ".gnupg", ".config/gcloud"];
/// Files under home that are secret.
const SECRET_FILES: &[&str] = &[
    ".kube/config",
    ".docker/config.json",
    ".netrc",
    ".claude/.credentials.json",
    ".codex/auth.json",
];
/// `.env.*` files that hold no secrets by convention.
const ENV_EXCEPTIONS: &[&str] = &[".env.example", ".env.sample", ".env.template"];

/// Directories whose contents Edit and Write never change without asking.
const PROTECTED_DIRS: &[&str] = &[
    ".git",
    ".vscode",
    ".idea",
    ".husky",
    ".cargo",
    ".devcontainer",
    ".yarn",
    ".mvn",
    ".claude",
    ".fusor",
];
/// Files Edit and Write never change without asking, at any depth.
const PROTECTED_FILES: &[&str] = &[
    ".gitconfig",
    ".gitmodules",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_aliases",
    ".bash_logout",
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".zlogin",
    ".zlogout",
    ".profile",
    ".envrc",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pnp.cjs",
    ".pnp.loader.mjs",
    ".pnpmfile.cjs",
    "bunfig.toml",
    ".bunfig.toml",
    ".bazelrc",
    ".bazelversion",
    ".bazeliskrc",
    ".pre-commit-config.yaml",
    "lefthook.yml",
    "lefthook.yaml",
    "lefthook.json",
    "lefthook.toml",
    ".lefthook.yml",
    ".lefthook.yaml",
    ".lefthook.json",
    ".lefthook.toml",
    "lefthook-local.yml",
    "lefthook-local.yaml",
    ".lefthook-local.yml",
    ".lefthook-local.yaml",
    "gradle-wrapper.properties",
    "maven-wrapper.properties",
    ".devcontainer.json",
    ".ripgreprc",
    "pyrightconfig.json",
    ".mcp.json",
    ".claude.json",
    "remote-settings.json",
];

fn lower(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_lowercase())
}

/// Whether `p` is a secret every tool is denied: credentials under home, Fusor's trust
/// file under `fusor_dir`, and `.env` files other than the example, sample and template.
/// `p` is compared lexically after removing `.` and `..`.
pub fn is_secret_path(p: &Path, home: &Path, fusor_dir: &Path) -> bool {
    let p = lower(&normalize(p));
    let home = lower(&normalize(home));
    if SECRET_DIRS.iter().any(|d| p.starts_with(home.join(d))) {
        return true;
    }
    if SECRET_FILES.iter().any(|f| p == home.join(f)) {
        return true;
    }
    if p == lower(&normalize(fusor_dir)).join("trust.json") {
        return true;
    }
    p.components()
        .any(|c| is_env_name(&c.as_os_str().to_string_lossy()))
}

fn is_env_name(name: &str) -> bool {
    let name = name.to_lowercase();
    name == ".env" || (name.starts_with(".env.") && !ENV_EXCEPTIONS.contains(&name.as_str()))
}

/// Whether a glob such as `~/.ss*/id_rsa` (already resolved to an absolute pattern) could
/// name a secret path. Bash globs do not match a leading dot unless the pattern has one.
pub(crate) fn glob_may_hit_secret(pattern: &Path, home: &Path, fusor_dir: &Path) -> bool {
    let comps: Vec<String> = normalize(pattern)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    // The literal prefix before the first glob component.
    let literal: PathBuf = comps.iter().take_while(|c| !has_glob(c)).collect();
    if is_secret_path(&literal, home, fusor_dir) {
        return true;
    }
    let home = normalize(home);
    let comps_of = |p: PathBuf| -> Vec<String> {
        p.components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect()
    };
    let dirs = SECRET_DIRS.iter().map(|d| (comps_of(home.join(d)), true));
    let files = SECRET_FILES
        .iter()
        .map(|f| home.join(f))
        .chain([normalize(fusor_dir).join("trust.json")])
        .map(|f| (comps_of(f), false));
    for (target, is_dir) in dirs.chain(files) {
        // `**` can reach anything below the components before it.
        if let Some(k) = comps.iter().position(|c| c == "**")
            && k <= target.len()
            && comps[..k]
                .iter()
                .zip(&target)
                .all(|(p, t)| component_matches(p, t))
        {
            return true;
        }
        let long_enough = if is_dir {
            comps.len() >= target.len()
        } else {
            comps.len() == target.len()
        };
        if long_enough
            && target
                .iter()
                .zip(&comps)
                .all(|(t, p)| component_matches(p, t))
        {
            return true;
        }
    }
    comps.last().is_some_and(|last| {
        [".env", ".env.local", ".env.production"]
            .iter()
            .any(|n| component_matches(last, n))
    })
}

fn has_glob(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

fn component_matches(pattern: &str, name: &str) -> bool {
    if !has_glob(pattern) {
        return pattern.eq_ignore_ascii_case(name);
    }
    if name.starts_with('.') && !pattern.starts_with('.') {
        return false;
    }
    match GlobBuilder::new(pattern)
        .case_insensitive(true)
        .literal_separator(true)
        .build()
    {
        Ok(g) => g.compile_matcher().is_match(name),
        // A pattern globset cannot read might still match in Bash.
        Err(_) => true,
    }
}

/// Whether Edit and Write must ask before changing `p`: a protected directory or file name
/// at any depth below the project root (or anywhere in the path outside it), or anything
/// under `fusor_dir`.
pub(crate) fn is_protected_path(p: &Path, project_root: &Path, fusor_dir: &Path) -> bool {
    let p = lower(&normalize(p));
    if p.starts_with(lower(&normalize(fusor_dir))) {
        return true;
    }
    let root = lower(&normalize(project_root));
    let rel = p.strip_prefix(&root).unwrap_or(&p);
    let comps: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if comps.iter().any(|c| PROTECTED_DIRS.contains(&c.as_str())) {
        return true;
    }
    if comps.windows(2).any(|w| w[0] == ".config" && w[1] == "git") {
        return true;
    }
    comps
        .last()
        .is_some_and(|f| PROTECTED_FILES.contains(&f.as_str()))
}

/// `p` without `.` and `..` components. `..` at the root stays at the root.
pub(crate) fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !p.is_absolute() {
                    out.push("..");
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// `~`, `~/x`, `$HOME` and `${HOME}` with home substituted, if `s` starts with one of them.
/// `~user` counts as home too, since the user may be the current one.
pub(crate) fn expand_home(s: &str, home: &Path) -> Option<String> {
    let home = home.to_string_lossy();
    if let Some(rest) = s.strip_prefix('~') {
        let (user, tail) = match rest.split_once('/') {
            Some((user, tail)) => (user, Some(tail)),
            None => (rest, None),
        };
        // `~+` and `~-` are directories, not homes.
        if user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
            && !user.starts_with('-')
        {
            return Some(match tail {
                Some(tail) => format!("{home}/{tail}"),
                None => home.into_owned(),
            });
        }
        return None;
    }
    for prefix in ["$HOME/", "${HOME}/"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            return Some(format!("{home}/{rest}"));
        }
    }
    matches!(s, "$HOME" | "${HOME}").then(|| home.into_owned())
}

/// The absolute paths a path argument may name: as written against `cwd`, and with a
/// leading `~` or `$HOME` expanded.
pub(crate) fn resolve(s: &str, cwd: &Path, home: &Path) -> Vec<PathBuf> {
    let mut out = vec![normalize(&cwd.join(s))];
    if let Some(expanded) = expand_home(s, home) {
        let p = normalize(&cwd.join(expanded));
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// `p` itself and, when it differs, `p` with symlinks resolved in its longest existing
/// ancestor, so `/tmp/x` on macOS also reads as `/private/tmp/x`.
pub(crate) fn forms(p: &Path) -> Vec<PathBuf> {
    let p = normalize(p);
    let mut out = vec![p.clone()];
    let mut base = p.as_path();
    let mut tail = Vec::new();
    loop {
        if let Ok(mut real) = std::fs::canonicalize(base) {
            for t in tail.iter().rev() {
                real.push(t);
            }
            if real != p {
                out.push(real);
            }
            break;
        }
        match (base.file_name(), base.parent()) {
            (Some(name), Some(parent)) => {
                tail.push(name.to_owned());
                base = parent;
            }
            _ => break,
        }
    }
    out
}
