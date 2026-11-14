//! `gitname::classify`: the union of git's HFS and NTFS `.git` rules, on every platform.

use fusor_git::gitname::{GitName, classify};

#[test]
fn gitname_rejects_every_documented_variant() {
    assert_eq!(classify(b".git"), GitName::Exact);
    for name in [
        ".GIT",
        ".Git",
        ".git\u{200c}",
        ".g\u{200d}it",
        "\u{feff}.git",
        ".git\u{206f}",
        "git~1",
        "GIT~1",
        ".git.",
        ".git ",
        ".git. . ",
        ".git::$INDEX_ALLOCATION",
        ".git:stream",
        "git~1 .",
        "GiT~1:x",
        // NTFS treats a backslash as a separator, so any part may be the `.git`.
        "x\\.git",
        ".git\\x",
        "a\\GIT~1\\b",
    ] {
        assert_eq!(classify(name.as_bytes()), GitName::Variant, "{name:?}");
    }
    for name in [
        ".gitx",
        "..git",
        ".gi",
        "git",
        "git~10",
        "git~2",
        ".git\u{ff}",
        ".gitignore",
        ".gitattributes",
        "a\\b",
        "x.git",
    ] {
        assert_eq!(classify(name.as_bytes()), GitName::No, "{name:?}");
    }
}

#[test]
fn gitmodules_forms_are_their_own_class() {
    for name in [
        ".gitmodules",
        ".GITMODULES",
        ".gitmodules.",
        ".gitmodules :x",
        ".gitmodules\u{200c}",
        "gitmod~1",
        "GITMOD~4",
        "gi7eba~1",
        "x\\.gitmodules",
        // APFS folds case fully, so `.gitmodule\u{17f}` (the long s) opens `.gitmodules`.
        ".gitmodule\u{17f}",
        ".GITMODULE\u{17f}",
        "gitmod~1\\.gitmodule\u{17f}",
    ] {
        assert_eq!(classify(name.as_bytes()), GitName::Gitmodules, "{name:?}");
    }
    assert_eq!(classify(b".gitmodulesx"), GitName::No);
}

#[test]
fn names_that_are_not_utf8_are_classified_by_their_bytes() {
    assert_eq!(classify(b".git\xff"), GitName::No);
    assert_eq!(classify(b"\xff.git"), GitName::No);
    assert_eq!(classify(b"x\\.GIT"), GitName::Variant);
}
