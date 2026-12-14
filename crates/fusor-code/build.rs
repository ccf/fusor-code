//! Stamp the version with Cargo's packaged revision or the workspace's own HEAD.

use std::path::Path;

#[cfg(not(test))]
fn git(args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (!text.is_empty()).then_some(text)
}

// Cargo writes a flat "git" object with a hex sha1 and an optional dirty flag.
// Accept only that SHA format without adding a build dependency.
fn packaged_sha(info: &str) -> Option<&str> {
    let (_, fields) = info.split_once("\"git\"")?;
    let fields = fields
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('{')?;
    let (fields, _) = fields.split_once('}')?;
    let sha = fields.split(',').find_map(|field| {
        let (key, value) = field.split_once(':')?;
        (key.trim() == "\"sha1\"").then_some(value.trim())
    })?;
    let sha = sha.strip_prefix('"')?.strip_suffix('"')?;
    if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(&sha[..12])
}

fn commit(
    manifest: &Path,
    package: Option<&str>,
    source_sha: Option<String>,
    git: impl Fn(&[&str]) -> Option<String>,
) -> Option<String> {
    if let Some(info) = package {
        return packaged_sha(info).map(str::to_owned);
    }
    // An unpacked crate can live under an unrelated repository (e.g. dotfiles).
    if !manifest.ends_with("crates/fusor-code") {
        return None;
    }
    // A mounted worktree may not have access to its Git directory.
    if let Some(sha) = source_sha.filter(|s| !s.is_empty()) {
        return Some(sha);
    }
    let root = manifest.parent()?.parent()?;
    if Path::new(&git(&["rev-parse", "--show-toplevel"])?) != root {
        return None;
    }

    // Rebuild when HEAD moves. `logs/HEAD` changes on every commit, checkout and
    // reset, even when HEAD names a loose branch ref. Watch only paths that exist:
    // cargo treats a missing watched file as always stale and reruns this script.
    for name in ["HEAD", "logs/HEAD", "packed-refs"] {
        if let Some(path) = git(&["rev-parse", "--path-format=absolute", "--git-path", name])
            && Path::new(&path).exists()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    git(&["rev-parse", "--short=12", "HEAD"])
}

#[cfg(not(test))]
fn main() {
    println!("cargo:rerun-if-env-changed=FUSOR_GIT_SHA");
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let vcs = manifest.join(".cargo_vcs_info.json");
    let package = vcs.exists().then(|| {
        println!("cargo:rerun-if-changed={}", vcs.display());
        std::fs::read_to_string(vcs).unwrap_or_default()
    });
    let mut version = env!("CARGO_PKG_VERSION").to_owned();
    let source_sha = std::env::var("FUSOR_GIT_SHA").ok();
    if let Some(sha) = commit(manifest, package.as_deref(), source_sha, git) {
        version.push_str(&format!(" ({sha})"));
    }
    println!("cargo:rustc-env=FUSOR_VERSION={version}");
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "/home/user/project/crates/fusor-code";

    #[test]
    fn packaged_revision_takes_precedence_without_git() {
        let info = r#"{"git": {"sha1": "0123456789abcdef0123456789abcdef01234567", "dirty":true}}"#;
        let sha = commit(
            Path::new(SOURCE),
            Some(info),
            Some("override".into()),
            |_| panic!(),
        );
        assert_eq!(sha.as_deref(), Some("0123456789ab"));
    }

    #[test]
    fn no_fallback_for_invalid_metadata_or_unpacked_sources() {
        let info = r#"{"git":{"sha1":"bad"}}"#;
        assert_eq!(
            commit(Path::new(SOURCE), Some(info), None, |_| panic!()),
            None
        );
        let crate_dir = Path::new("/home/user/.cargo/registry/src/index/fusor-code-0.0.1");
        assert_eq!(commit(crate_dir, None, None, |_| panic!()), None);
    }

    #[test]
    fn only_read_head_in_the_workspace_repository() {
        let source = Path::new(SOURCE);
        assert_eq!(
            commit(source, None, None, |args| {
                assert_eq!(args, ["rev-parse", "--show-toplevel"]);
                Some("/home/user".into())
            }),
            None
        );
        let sha = commit(source, None, None, |args| match args {
            ["rev-parse", "--show-toplevel"] => Some("/home/user/project".into()),
            ["rev-parse", "--short=12", "HEAD"] => Some("0123456789ab".into()),
            _ => None,
        });
        assert_eq!(sha.as_deref(), Some("0123456789ab"));
    }
}
