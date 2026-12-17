#[test]
fn version_prints_name_and_semver() {
    let out = assert_cmd::Command::cargo_bin("fusor")
        .unwrap()
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        is_version_line(&stdout, env!("CARGO_PKG_VERSION")),
        "expected the package version and an optional commit, got {stdout:?}"
    );
}

fn is_version_line(s: &str, version: &str) -> bool {
    let Some(suffix) = s
        .strip_prefix("fusor ")
        .and_then(|s| s.strip_prefix(version))
    else {
        return false;
    };
    if suffix == "\n" {
        return true;
    }
    let Some(sha) = suffix
        .strip_prefix(" (")
        .and_then(|rest| rest.strip_suffix(")\n"))
    else {
        return false;
    };
    sha.len() == 12 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[test]
fn version_line_pattern() {
    let is_version_line = |s| is_version_line(s, "0.0.1");
    assert!(is_version_line("fusor 0.0.1 (3da15ec39978)\n"));
    assert!(is_version_line("fusor 0.0.1\n"));
    assert!(!is_version_line("fusor 0.0.1 (unknown)\n"));
    assert!(!is_version_line("fusor 0.0.1 (3da15ec)\n"));
    assert!(!is_version_line("fusor 0.0.1 (3DA15EC39978)\n"));
    assert!(!is_version_line("fusor 0.0.1 (3da15ec39978)"));
    assert!(!is_version_line("fusor 0.0.1 (3da15ec39978)\n\n"));
    assert!(!is_version_line("fusor 0.0.2 (unknown)\n"));
    assert!(!is_version_line("fusor 0.0.1 ()\n"));
}

/// Ruling T14: with no prompt and no terminal there is nobody to chat with, so `fusor`
/// prints the usage and changes nothing.
#[test]
fn no_terminal_prints_usage() {
    let home = tempfile::tempdir().unwrap();
    let out = assert_cmd::Command::cargo_bin("fusor")
        .unwrap()
        .env("HOME", home.path())
        .current_dir(home.path())
        .write_stdin("")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("needs a terminal"), "{stderr}");
    assert!(
        stderr.contains("fusor -p PROMPT --land in-place"),
        "{stderr}"
    );
    assert!(out.stdout.is_empty());
    assert!(!home.path().join(".fusor").exists(), "nothing was set up");
}

#[test]
fn no_terminal_never_asks() {
    let home = tempfile::tempdir().unwrap();
    let project = home.path().join("repo");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    let out = assert_cmd::Command::cargo_bin("fusor")
        .unwrap()
        .env_clear()
        .env("HOME", home.path())
        .current_dir(project)
        .write_stdin("1\n")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8(out.stderr).unwrap(),
        "fusor: the interactive session needs a terminal. To run one prompt without one, \
         use `fusor -p PROMPT --land in-place` (or `--land hold`).\n"
    );
    assert!(out.stdout.is_empty());
    assert!(!home.path().join(".fusor/trust.json").exists());
}
