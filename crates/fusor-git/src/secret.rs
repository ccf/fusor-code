//! The harness's secret-name rule (Spike 17 rule 2, "Secret rule"): whatever the ignore rules
//! say, a capture refuses an untracked file whose name looks like a secret, and flags a change
//! to a tracked one. A name rule finds no secret written into any other file.

use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path};

/// Extensions of key and credential files, compared case-insensitively.
pub const SECRET_EXTENSIONS: [&str; 8] = [
    "pem", "key", "p12", "pfx", "jks", "keystore", "ppk", "tfvars",
];

/// Exact names, compared case-insensitively.
pub const SECRET_NAMES: [&str; 8] = [
    ".env",
    ".envrc",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    "credentials",
    "credentials.json",
];

/// Private SSH key names; `<name>.pub` is the public half and is not a secret.
pub const SSH_KEYS: [&str; 4] = ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];

/// Directories everything under which is secret, compared case-insensitively.
pub const SECRET_DIRS: [&str; 4] = [".ssh", ".gnupg", ".aws", ".docker"];

fn secret_file_name(name: &str) -> bool {
    if SECRET_NAMES.contains(&name) || name.starts_with(".env.") {
        return true;
    }
    if SSH_KEYS.iter().any(|k| name.starts_with(k)) && !name.ends_with(".pub") {
        return true;
    }
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| SECRET_EXTENSIONS.contains(&ext))
}

/// Whether `path` (relative to the tree's root) is named like a secret: by its file name, or
/// by lying under a secret directory at any depth. Each name is compared folded
/// ([`crate::fold::fold_bytes`]), so `.aw\u{17f}` with APFS's long s is `.aws`.
pub fn is_secret_name(path: &Path) -> bool {
    let mut parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(crate::fold::fold_bytes(n.as_bytes())),
            _ => None,
        })
        .collect();
    let Some(name) = parts.pop() else {
        return false;
    };
    secret_file_name(&name) || parts.iter().any(|d| SECRET_DIRS.contains(&d.as_str()))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::is_secret_name;

    #[test]
    fn spike_17_list() {
        for p in [
            ".env",
            "a/.ENV",
            ".env.local",
            ".envrc",
            "certs/server.pem",
            ".pem",
            "x.KEY",
            "a.p12",
            "a.pfx",
            "a.jks",
            "a.keystore",
            "a.ppk",
            "prod.tfvars",
            "id_rsa",
            "home/id_ed25519",
            "id_ecdsa_work",
            ".netrc",
            ".npmrc",
            ".pypirc",
            ".git-credentials",
            "credentials",
            "aws/credentials.json",
            "h/.ssh/config",
            "h/.gnupg/pubring.kbx",
            ".aws/config",
            "x/.docker/config.json",
            // APFS folds case fully, so it opens these as the ASCII names: the long s is `s`,
            // the Kelvin sign `k`, `\u{df}` is `ss` and the `\u{fb06}` ligature `st`.
            ".git-credential\u{17f}",
            "id_r\u{17f}a",
            ".aw\u{17f}/config",
            "h/.\u{17f}sh/config",
            "x.\u{212A}EY",
            "a.\u{212A}ey\u{17f}tore",
            "x/.doc\u{212A}er/config.json",
            ".\u{df}h/config",
            "a.key\u{fb06}ore",
        ] {
            assert!(is_secret_name(Path::new(p)), "{p}");
        }
        for p in [
            "id_rsa.pub",
            "id_ed25519.pub",
            "src/env.rs",
            "environment",
            "README.md",
            "keys/readme.md",
            "ssh/config",
            "monkey",
        ] {
            assert!(!is_secret_name(Path::new(p)), "{p}");
        }
    }
}
