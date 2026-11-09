#[test]
fn version_prints_name_and_semver() {
    let out = assert_cmd::Command::cargo_bin("fusor")
        .unwrap()
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(
        String::from_utf8(out.stdout)
            .unwrap()
            .starts_with("fusor 0.0.")
    );
}
