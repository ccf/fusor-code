//! Names as a case-folding filesystem compares them.
//!
//! APFS ignores case with full Unicode case folding and normalizes names, so thirteen
//! non-ASCII code points open ASCII names: `\u{df}` and `\u{1e9e}` (`ss`), the long s
//! `\u{17f}` (`s`), the Kelvin sign `\u{212A}` (`k`), the ligatures `\u{fb00}` to `\u{fb06}`
//! (`ff`, `fi`, `fl`, `ffi`, `ffl`, `st`, `st`), and through normalization U+037E (`;`) and
//! U+1FEF (`` ` ``). So `build.r\u{17f}` opens `build.rs` and `Ma\u{212A}efile` opens
//! `Makefile`. An ASCII-only comparison (`eq_ignore_ascii_case`) misses every one.

use unicode_normalization::UnicodeNormalization;

/// `name` in NFKC, fully case-folded (CaseFolding.txt statuses C and F, as APFS folds
/// names), and in NFKC again: the same fold as the supervisor's protected-path tables. It
/// folds more names together than any filesystem does, so a check built on it can only
/// over-match; an ASCII name folds to its ASCII lowercase.
pub fn fold_name(name: &str) -> String {
    let compat: String = name.nfkc().collect();
    caseless::default_case_fold_str(&compat).nfkc().collect()
}

/// [`fold_name`] of raw name bytes. Bytes that are not UTF-8 stay as U+FFFD, which no ASCII
/// name folds to.
pub fn fold_bytes(name: &[u8]) -> String {
    fold_name(&String::from_utf8_lossy(name))
}

/// `name` as a case-insensitive filesystem may resolve it, and no wider: canonically
/// decomposed (NFD), fully case-folded, and composed again (NFC). Unlike [`fold_name`] it
/// applies no compatibility mapping, so the fullwidth `\u{ff0e}gitignore` stays itself, as on
/// every filesystem. U+037E and U+1FEF still fold, being canonical singletons. Use it to
/// pick the file whose rules a filesystem would serve, where a wider match could block a
/// capture; detecting a risky name uses [`fold_name`].
pub fn fs_fold_name(name: &str) -> String {
    let canon: String = name.nfd().collect();
    caseless::default_case_fold_str(&canon).nfc().collect()
}

/// [`fs_fold_name`] of raw name bytes, with bytes that are not UTF-8 as U+FFFD.
pub fn fs_fold_bytes(name: &[u8]) -> String {
    fs_fold_name(&String::from_utf8_lossy(name))
}

/// [`fs_fold_bytes`] with the code points HFS+ ignores when it compares names (TN1150) dropped
/// first, as [`crate::gitname`] drops them: there `.gitignore\u{feff}` opens `.gitignore`. It
/// picks the entries whose rules a filesystem serves under a rules file's name.
pub fn rules_fold_bytes(name: &[u8]) -> String {
    let kept: String = String::from_utf8_lossy(name)
        .chars()
        .filter(|c| !crate::gitname::hfs_ignorable(*c))
        .collect();
    fs_fold_name(&kept)
}

/// Whether `a` and `b` fold to the same name.
pub fn same_name(a: &[u8], b: &[u8]) -> bool {
    fold_bytes(a) == fold_bytes(b)
}

#[cfg(test)]
mod tests {
    use super::{fold_bytes, fold_name, fs_fold_name, same_name};

    #[test]
    fn the_apfs_ascii_aliases_fold_to_ascii() {
        assert_eq!(fold_name("build.r\u{17f}"), "build.rs");
        for (alias, ascii) in [
            ("\u{df}", "ss"),
            ("\u{1e9e}", "ss"),
            ("\u{17f}", "s"),
            ("\u{212A}", "k"),
            ("\u{fb00}", "ff"),
            ("\u{fb01}", "fi"),
            ("\u{fb02}", "fl"),
            ("\u{fb03}", "ffi"),
            ("\u{fb04}", "ffl"),
            ("\u{fb05}", "st"),
            ("\u{fb06}", "st"),
            ("\u{37e}", ";"),
            ("\u{1fef}", "`"),
        ] {
            assert_eq!(fold_name(alias), ascii, "{alias:?}");
            assert_eq!(fs_fold_name(alias), ascii, "{alias:?}");
        }
        assert_eq!(fold_name("Ma\u{212A}efile"), "makefile");
        assert_eq!(fold_name(".GITATTRIBUTES"), ".gitattributes");
        assert!(same_name(b".gitattribute\xc5\xbf", b".gitattributes"));
        assert!(!same_name(b".gitattributes", b".gitattribute"));
        assert_eq!(fold_bytes(b"\xff"), "\u{fffd}");
    }

    #[test]
    fn the_filesystem_fold_applies_no_compatibility_mapping() {
        assert_eq!(fold_name("\u{ff0e}gitignore"), ".gitignore");
        assert_eq!(fs_fold_name("\u{ff0e}gitignore"), "\u{ff0e}gitignore");
        assert_eq!(fs_fold_name(".GITIGNORE"), ".gitignore");
        assert_eq!(fs_fold_name(".gitattribute\u{17f}"), ".gitattributes");
        assert_eq!(fs_fold_name("e\u{301}"), "\u{e9}");
    }
}
