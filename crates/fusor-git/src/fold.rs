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

/// Whether `a` and `b` fold to the same name.
pub fn same_name(a: &[u8], b: &[u8]) -> bool {
    fold_bytes(a) == fold_bytes(b)
}

#[cfg(test)]
mod tests {
    use super::{fold_bytes, fold_name, same_name};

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
        }
        assert_eq!(fold_name("Ma\u{212A}efile"), "makefile");
        assert_eq!(fold_name(".GITATTRIBUTES"), ".gitattributes");
        assert!(same_name(b".gitattribute\xc5\xbf", b".gitattributes"));
        assert!(!same_name(b".gitattributes", b".gitattribute"));
        assert_eq!(fold_bytes(b"\xff"), "\u{fffd}");
    }
}
