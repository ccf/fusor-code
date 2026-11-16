#[test]
fn version_prints_name_and_semver() {
    let out = assert_cmd::Command::cargo_bin("fusor")
        .unwrap()
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.starts_with("fusor 0.0."));
    assert!(
        is_version_line(&stdout),
        "expected `fusor 0.0.1 (<12 hex>|unknown)\\n`, got {stdout:?}"
    );
}

/// Matches `^fusor 0\.0\.1 \(([0-9a-f]{12}|unknown)\)\n$`.
fn is_version_line(s: &str) -> bool {
    let Some(sha) = s
        .strip_prefix("fusor 0.0.1 (")
        .and_then(|rest| rest.strip_suffix(")\n"))
    else {
        return false;
    };
    sha == "unknown"
        || (sha.len() == 12 && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

#[test]
fn version_line_pattern() {
    assert!(is_version_line("fusor 0.0.1 (3da15ec39978)\n"));
    assert!(is_version_line("fusor 0.0.1 (unknown)\n"));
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
