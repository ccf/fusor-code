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

/// Fusor's ChatGPT sign-in token file and its temporary. A policy test pins
/// `SECRET_NAMES` to the policy's own copy, so these names stay separate.
pub const TOKEN_FILE_NAMES: [&str; 2] = ["chatgpt-auth.json", "chatgpt-auth.json.tmp"];

/// Private SSH key names; `<name>.pub` is the public half and is not a secret.
pub const SSH_KEYS: [&str; 4] = ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];

/// Directories everything under which is secret, compared case-insensitively.
pub const SECRET_DIRS: [&str; 4] = [".ssh", ".gnupg", ".aws", ".docker"];

/// `name` is folded and detects; `lower` is the same name only lowercased, and is all the
/// `.pub` exemption reads, so the fold can widen what is secret but never what is exempt
/// (`id_rsa.\u{ff50}\u{ff55}\u{ff42}` folds to `id_rsa.pub` yet is another file).
fn secret_file_name(name: &str, lower: &str) -> bool {
    if SECRET_NAMES.contains(&name) || TOKEN_FILE_NAMES.contains(&name) || name.starts_with(".env.")
    {
        return true;
    }
    if SSH_KEYS.iter().any(|k| name.starts_with(k)) && !lower.ends_with(".pub") {
        return true;
    }
    name.rsplit_once('.')
        .is_some_and(|(_, ext)| SECRET_EXTENSIONS.contains(&ext))
}

/// Whether `path` (relative to the tree's root) is named like a secret: by its file name, or
/// by lying under a secret directory at any depth. Each name is compared folded
/// ([`crate::fold::fold_bytes`]), so `.aw\u{17f}` with APFS's long s is `.aws`, and also only
/// lowercased, as before the fold: NFKC composes `id_rsa` and a combining accent into another
/// word, and the fold may only widen what is secret. The `.pub` exemption reads only the
/// lowercased name, so the fold never widens what is exempt.
pub fn is_secret_name(path: &Path) -> bool {
    let names = |f: fn(&[u8]) -> String| -> Vec<String> {
        path.components()
            .filter_map(|c| match c {
                Component::Normal(n) => Some(f(n.as_bytes())),
                _ => None,
            })
            .collect()
    };
    let lowered = names(|n| String::from_utf8_lossy(n).to_lowercase());
    let Some(lower) = lowered.last() else {
        return false;
    };
    [names(crate::fold::fold_bytes), lowered.clone()]
        .iter()
        .any(|parts| match parts.split_last() {
            Some((name, dirs)) => {
                secret_file_name(name, lower)
                    || dirs.iter().any(|d| SECRET_DIRS.contains(&d.as_str()))
            }
            None => false,
        })
}

/// The `.env` names that hold no secret, compared case-folded, as the policy's
/// `ENV_EXCEPTIONS` are.
const ENV_EXCEPTIONS: [&str; 3] = [".env.example", ".env.sample", ".env.template"];

/// Whether some component of `path` is a `.env`-family name, as `fusor_policy::is_secret_path`
/// reads one (Ruling S16): `.env` or `.env.*` case-folded or in the wide fold
/// ([`crate::fold::fold_name`]), other than the example, sample and template names in the
/// case-folded form only, so a look-alike such as a fullwidth `.env.\u{ff45}xample` stays in
/// the family. A task or gate checkout leaves these out when they are tracked.
pub fn is_env_family(path: &Path) -> bool {
    path.components().any(|c| match c {
        Component::Normal(n) => {
            let name = String::from_utf8_lossy(n.as_bytes());
            let folded = caseless::default_case_fold_str(&name);
            let wide = crate::fold::fold_name(&name);
            let env = [&folded, &wide]
                .iter()
                .any(|f| f.as_str() == ".env" || f.starts_with(".env."));
            env && !ENV_EXCEPTIONS.contains(&folded.as_str())
        }
        _ => false,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{is_env_family, is_secret_name};

    #[test]
    fn both_token_file_names_are_secret_names() {
        for p in [
            "chatgpt-auth.json",
            "a/b/chatgpt-auth.json.tmp",
            "ChatGPT-Auth.JSON",
        ] {
            assert!(is_secret_name(Path::new(p)), "{p}");
        }
        for p in ["chatgpt-auth.lock", "host-id", "chatgpt-models.json"] {
            assert!(!is_secret_name(Path::new(p)), "{p}");
        }
    }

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
            // Greptile on PR #48: the fold must not widen the `.pub` exemption. A fullwidth
            // `.\u{ff50}\u{ff55}\u{ff42}` is another file on every filesystem and may hold a key.
            "id_rsa.\u{ff50}\u{ff55}\u{ff42}",
            "id_ed25519.\u{ff30}\u{ff35}\u{ff22}",
            "id_r\u{17f}a.\u{ff50}ub",
            // NFKC composes `a` and U+0300 into `\u{e0}`; the name still starts with `id_rsa`.
            "id_rsa\u{300}",
        ] {
            assert!(is_secret_name(Path::new(p)), "{p}");
        }
        for p in [
            "id_rsa.pub",
            "id_ed25519.pub",
            // The exemption still reads the name as before: ASCII `.pub` in any case, with the
            // key name matched folded (APFS opens `id_r\u{17f}a.pub` as `id_rsa.pub`).
            "id_rsa.PUB",
            "id_r\u{17f}a.pub",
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

    #[test]
    fn env_family_matches_the_policys_names() {
        for p in [
            ".env",
            "a/b/.env",
            ".ENV.local",
            ".env.production",
            ".env/keys",
            ".env.\u{ff45}xample",
            ".\u{ff45}nv",
        ] {
            assert!(is_env_family(Path::new(p)), "{p}");
        }
        for p in [
            ".env.example",
            "a/.ENV.Sample",
            ".env.template",
            ".envrc",
            "env",
            "src/env.rs",
            "x.env",
        ] {
            assert!(!is_env_family(Path::new(p)), "{p}");
        }
    }
}
