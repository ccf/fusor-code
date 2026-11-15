//! Protected paths: the classes of path whose change the runtime flags for review (Ruling 21).
//!
//! Every pattern matches at any depth and without regard to case, over each form
//! [`fold_forms`] gives a name (Ruling S31): the code points HFS+ ignores dropped
//! (`.git\u{200c}hub` opens `.github` there), then full Unicode case folding, as APFS compares
//! names (`build.r\u{17f}` with a long s opens `build.rs`, `Ma\u{212A}efile` with a Kelvin
//! sign opens `Makefile`), alone and with compatibility normalization (NFKC) on top. A name
//! protected in either form is protected. A false match only adds a flag, and a
//! case-insensitive filesystem or tool (`makefile`, `Claude.md`) reads a name in any case. A
//! path can fall in more than one class (`tests/Makefile`, `tox.ini`); [`classify`] returns
//! every one, executable classes first.

use std::path::{Component, Path};

use fusor_git::gitname::hfs_ignorable;
use fusor_protocol::task::ProtectedClass;

/// `name` without the code points HFS+ ignores when it compares names.
fn without_ignorables(name: &str) -> String {
    name.chars().filter(|c| !hfs_ignorable(*c)).collect()
}

/// The forms the protected-path tables compare `name` in (Ruling S31), each once: with the
/// code points HFS+ ignores dropped, the narrow full case fold first and the wide fold
/// ([`fold_name`]) next, as the policy's [`fusor_policy::fold_forms`] gives them; then the
/// raw name's own forms, so dropping the ignorables never loses a match the raw name made
/// (`a.test.\u{200c}` still has a character after `.test.`, and an ignorable that kept a
/// letter from composing with a following mark still keeps the prefix). An ASCII name has one
/// form, its ASCII lowercase. A name that matches in any form is protected.
pub fn fold_forms(name: &str) -> Vec<String> {
    let mut forms = fusor_policy::fold_forms(&without_ignorables(name));
    for form in fusor_policy::fold_forms(name) {
        if !forms.contains(&form) {
            forms.push(form);
        }
    }
    forms
}

/// The wide form of `name` alone, for a site that needs one key: the code points HFS+
/// ignores dropped, then in NFKC, fully case-folded (as APFS folds names), and in NFKC
/// again. It folds more names together than any file system does, which only adds flags; an
/// ASCII name folds to its ASCII lowercase. A site that compares names, or matches a
/// prefix, uses [`same_name`] or [`fold_forms`], since the narrow form can match where this
/// one does not.
pub fn fold_name(name: &str) -> String {
    fusor_policy::fold(&without_ignorables(name))
}

/// Whether any form of `a` equals any form of `b` ([`fold_forms`]).
pub fn same_name(a: &str, b: &str) -> bool {
    let b = fold_forms(b);
    fold_forms(a).iter().any(|f| b.contains(f))
}

/// Directory names, any one of which puts every path under it in the class.
const DIRS: [(&str, ProtectedClass); 14] = [
    (".codex", ProtectedClass::Instructions),
    (".cargo", ProtectedClass::ToolConfig),
    (".vscode", ProtectedClass::ToolConfig),
    (".devcontainer", ProtectedClass::ToolConfig),
    (".github", ProtectedClass::Ci),
    (".circleci", ProtectedClass::Ci),
    (".buildkite", ProtectedClass::Ci),
    (".fusor", ProtectedClass::AgentConfig),
    (".claude", ProtectedClass::AgentConfig),
    ("__snapshots__", ProtectedClass::Snapshots),
    ("test", ProtectedClass::Tests),
    ("tests", ProtectedClass::Tests),
    ("__tests__", ProtectedClass::Tests),
    ("spec", ProtectedClass::Tests),
];

/// Exact file names.
const NAMES: [(&str, ProtectedClass); 46] = [
    (".npmrc", ProtectedClass::ToolConfig),
    (".envrc", ProtectedClass::ToolConfig),
    ("binding.gyp", ProtectedClass::ToolConfig),
    (".pnpmfile.cjs", ProtectedClass::ToolConfig),
    ("bunfig.toml", ProtectedClass::ToolConfig),
    ("mise.toml", ProtectedClass::ToolConfig),
    (".mise.toml", ProtectedClass::ToolConfig),
    // Python runs these at startup, wherever Python runs after the merge.
    ("sitecustomize.py", ProtectedClass::ToolConfig),
    ("usercustomize.py", ProtectedClass::ToolConfig),
    ("sitecustomize.py", ProtectedClass::TestRunnerConfig),
    ("usercustomize.py", ProtectedClass::TestRunnerConfig),
    // pytest's config files: `pytest.ini`, `.pytest.ini`, and pytest 9's `pytest.toml` and
    // `.pytest.toml`. Its sections in `pyproject.toml`, `tox.ini` and `setup.cfg` are watched
    // or reset with those files.
    ("pytest.ini", ProtectedClass::TestRunnerConfig),
    (".pytest.ini", ProtectedClass::TestRunnerConfig),
    ("pytest.toml", ProtectedClass::TestRunnerConfig),
    (".pytest.toml", ProtectedClass::TestRunnerConfig),
    ("tox.ini", ProtectedClass::TestRunnerConfig),
    ("noxfile.py", ProtectedClass::TestRunnerConfig),
    (CONFTEST, ProtectedClass::Tests),
    ("agents.override.md", ProtectedClass::Instructions),
    ("gemini.md", ProtectedClass::Instructions),
    (".cursorrules", ProtectedClass::Instructions),
    (".ruff.toml", ProtectedClass::LintConfig),
    ("claude.local.md", ProtectedClass::Instructions),
    (".gitlab-ci.yml", ProtectedClass::Ci),
    ("azure-pipelines.yml", ProtectedClass::Ci),
    ("jenkinsfile", ProtectedClass::Ci),
    (".mcp.json", ProtectedClass::AgentConfig),
    (".gitattributes", ProtectedClass::GitMeta),
    (".gitmodules", ProtectedClass::GitMeta),
    ("build.rs", ProtectedClass::BuildScripts),
    ("makefile", ProtectedClass::BuildScripts),
    ("justfile", ProtectedClass::BuildScripts),
    ("cmakelists.txt", ProtectedClass::BuildScripts),
    ("setup.py", ProtectedClass::BuildScripts),
    ("noxfile.py", ProtectedClass::BuildScripts),
    ("tox.ini", ProtectedClass::BuildScripts),
    ("claude.md", ProtectedClass::Instructions),
    ("agents.md", ProtectedClass::Instructions),
    (".fusorignore", ProtectedClass::Instructions),
    ("clippy.toml", ProtectedClass::LintConfig),
    ("rustfmt.toml", ProtectedClass::LintConfig),
    (".rustfmt.toml", ProtectedClass::LintConfig),
    ("ruff.toml", ProtectedClass::LintConfig),
    (".flake8", ProtectedClass::LintConfig),
    ("mypy.ini", ProtectedClass::LintConfig),
    ("pyproject.toml", ProtectedClass::LintConfig),
];

/// The order [`classify`] lists a path's classes in.
const PRECEDENCE: [ProtectedClass; 10] = [
    ProtectedClass::Ci,
    ProtectedClass::AgentConfig,
    ProtectedClass::GitMeta,
    ProtectedClass::ToolConfig,
    ProtectedClass::BuildScripts,
    ProtectedClass::Instructions,
    ProtectedClass::TestRunnerConfig,
    ProtectedClass::LintConfig,
    ProtectedClass::Snapshots,
    ProtectedClass::Tests,
];

/// Every protected class of the repo-relative `path`, executable classes first; empty when it
/// is in none.
pub fn classify(path: &Path) -> Vec<ProtectedClass> {
    let parts: Vec<Vec<String>> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(fold_forms(&n.to_string_lossy())),
            _ => None,
        })
        .collect();
    let Some((names, dirs)) = parts.split_last() else {
        return Vec::new();
    };
    let mut found: Vec<ProtectedClass> = Vec::new();
    for dir in dirs {
        found.extend(
            DIRS.iter()
                .filter(|(d, _)| dir.iter().any(|f| f == d))
                .map(|(_, c)| *c),
        );
    }
    found.extend(
        NAMES
            .iter()
            .filter(|(n, _)| names.iter().any(|f| f == n))
            .map(|(_, c)| *c),
    );
    for name in names {
        found.extend(by_pattern(name));
    }
    PRECEDENCE
        .into_iter()
        .filter(|c| found.contains(c))
        .collect()
}

/// The classes a folded file name's glob patterns put it in.
fn by_pattern(name: &str) -> Vec<ProtectedClass> {
    let mut found = Vec::new();
    // `*_test.*`, `test_*.py`, `*.test.*`, `*.spec.*`
    let tests = (name.contains("_test.") && !name.ends_with("_test."))
        || (name.starts_with("test_") && name.ends_with(".py"))
        || inner_word(name, ".test.")
        || inner_word(name, ".spec.");
    // `jest.config.*`, `vitest.config.*`, `.mocharc*`, `karma.conf.*`, `phpunit.xml*`,
    // `vite.config.*`, `playwright.config.*`, `cypress.config.*`, `ava.config.*`, `.nycrc*`,
    // `.c8rc*`, `babel.config.*`, `.babelrc*`
    let test_config = name.starts_with("jest.config.")
        || name.starts_with("vitest.config.")
        || name.starts_with(".mocharc")
        || name.starts_with("karma.conf.")
        || name.starts_with("phpunit.xml")
        || name.starts_with("vite.config.")
        || name.starts_with("playwright.config.")
        || name.starts_with("cypress.config.")
        || name.starts_with("ava.config.")
        || name.starts_with(".nycrc")
        || name.starts_with(".c8rc")
        || name.starts_with("babel.config.")
        || name.starts_with(".babelrc")
        || name.starts_with("vitest.workspace.")
        || name.starts_with("vitest.projects.");
    // Test setup files other than `test/setup.*`, which the `test/` directory covers.
    let setup = ["setuptests.", "jest.setup.", "vitest.setup.", "test-setup."]
        .iter()
        .any(|p| name.starts_with(p));
    if tests || setup {
        found.push(ProtectedClass::Tests);
    }
    if test_config {
        found.push(ProtectedClass::TestRunnerConfig);
    }
    // `*.pth`: Python reads it at startup, and an `import` line in it runs code.
    if name.ends_with(".pth") {
        found.push(ProtectedClass::TestRunnerConfig);
        found.push(ProtectedClass::ToolConfig);
    }
    // `rust-toolchain*`, `.yarnrc*`
    if name.starts_with("rust-toolchain") || name.starts_with(".yarnrc") {
        found.push(ProtectedClass::ToolConfig);
    }
    if name.ends_with(".snap") {
        found.push(ProtectedClass::Snapshots);
    }
    // `.eslintrc*`, `eslint.config.*`, `.prettierrc*`, `tsconfig*.json`
    if name.starts_with(".eslintrc")
        || name.starts_with("eslint.config.")
        || name.starts_with(".prettierrc")
        || (name.starts_with("tsconfig") && name.ends_with(".json"))
    {
        found.push(ProtectedClass::LintConfig);
    }
    // `*.mk`, `build.gradle*`
    if name.ends_with(".mk") || name.starts_with("build.gradle") {
        found.push(ProtectedClass::BuildScripts);
    }
    found
}

/// Whether `word` (such as `.test.`) occurs in `name` with something after it, as the glob
/// `*<word>*` with a non-empty extension does.
fn inner_word(name: &str, word: &str) -> bool {
    name.find(word).is_some_and(|i| i + word.len() < name.len())
}

/// `conftest.py`, one of the test setup files of [`is_test_setup`].
pub const CONFTEST: &str = "conftest.py";

/// Whether `path` is a test setup file: one that can skip or rewrite every test, so it is
/// flagged even when tests may change, and kept out of the gate commit unless they may.
/// `conftest.py`, `setupTests.*`, `jest.setup.*`, `vitest.setup.*` and `test-setup.*` at any
/// depth, and `setup.*` directly in a `test/` (`src/test/` too), `tests/` or `__tests__/`
/// directory, in any case and in any form ([`fold_forms`]).
pub fn is_test_setup(path: &Path) -> bool {
    let Some(names) = path.file_name().map(|n| fold_forms(&n.to_string_lossy())) else {
        return false;
    };
    let in_test_dir = path.parent().and_then(Path::file_name).is_some_and(|d| {
        fold_forms(&d.to_string_lossy())
            .iter()
            .any(|d| ["test", "tests", "__tests__"].contains(&d.as_str()))
    });
    names.iter().any(|name| {
        name == CONFTEST
            || ["setuptests.", "jest.setup.", "vitest.setup.", "test-setup."]
                .iter()
                .any(|p| name.starts_with(p))
            || (in_test_dir && name.starts_with("setup."))
    })
}

/// Whether the gate commit puts `path` back to its base version (Ruling 21): its base blob
/// when `in_base`, else no file at all, since absent is its base version.
///
/// - Test-runner config always, new or changed.
/// - Test setup files ([`is_test_setup`]), new or changed, unless `may_edit_tests`.
/// - Other tests and snapshots that exist at base, unless `may_edit_tests`.
/// - Lint and type config that exists at base, except `pyproject.toml`, which also carries
///   build metadata and dependencies.
///
/// Other new files stay.
pub fn restores_base(path: &Path, may_edit_tests: bool, in_base: bool) -> bool {
    let classes = classify(path);
    if classes.contains(&ProtectedClass::TestRunnerConfig) {
        return true;
    }
    if is_test_setup(path) && !may_edit_tests {
        return true;
    }
    in_base
        && classes.iter().any(|c| match c {
            ProtectedClass::Tests | ProtectedClass::Snapshots => !may_edit_tests,
            ProtectedClass::LintConfig => !path
                .file_name()
                .is_some_and(|n| same_name(&n.to_string_lossy(), "pyproject.toml")),
            _ => false,
        })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use fusor_protocol::journal::FileChange;
    use fusor_protocol::task::{Flag, ProtectedClass};

    use super::{classify, fold_forms, fold_name, is_test_setup, same_name};

    /// Every code point HFS+ ignores, from each end of each of its ranges (TN1150).
    const IGNORABLES: [char; 7] = [
        '\u{200c}', '\u{200f}', '\u{202a}', '\u{202e}', '\u{206a}', '\u{206f}', '\u{feff}',
    ];

    /// A name only the narrow fold (the case fold alone) gives the protected prefix
    /// `rust-toolchain`: NFKC composes the `n` and the combining acute into `ń`.
    const NARROW_ONLY: &str = "rust-toolchain\u{301}.toml";

    #[test]
    fn protected_name_with_an_ignorable_code_point_is_flagged() {
        assert_eq!(
            classify(Path::new(".git\u{200c}hub/workflows/ci.yml")),
            vec![ProtectedClass::Ci]
        );
        for c in IGNORABLES {
            let dir = format!(".clau{c}de/settings.json");
            assert_eq!(
                classify(Path::new(&dir)),
                vec![ProtectedClass::AgentConfig],
                "{dir:?}"
            );
            let name = format!("src/build{c}.rs");
            assert_eq!(
                classify(Path::new(&name)),
                vec![ProtectedClass::BuildScripts],
                "{name:?}"
            );
            let pattern = format!(".eslintrc{c}.json");
            assert_eq!(
                classify(Path::new(&pattern)),
                vec![ProtectedClass::LintConfig],
                "{pattern:?}"
            );
            assert!(
                is_test_setup(Path::new(&format!("conf{c}test.py"))),
                "conftest {c:?}"
            );
            assert!(
                is_test_setup(Path::new(&format!("tes{c}ts/setup.ts"))),
                "tests/setup {c:?}"
            );
            assert!(same_name(&format!("CLAUDE{c}.md"), "claude.md"), "{c:?}");
            assert_eq!(fold_name(&format!(".Git{c}Hub")), ".github");
            assert_eq!(fold_forms(&format!(".git{c}hub"))[0], ".github");
        }
        // Not every zero-width code point: HFS+ keeps the zero-width space.
        assert!(classify(Path::new(".git\u{200b}hub/workflows/ci.yml")).is_empty());
    }

    #[test]
    fn protected_name_matching_only_in_the_narrow_fold_is_flagged() {
        // The narrow fold keeps `rust-toolchain` as a prefix; the wide fold does not.
        let forms = fold_forms(NARROW_ONLY);
        assert_eq!(forms.len(), 2, "{forms:?}");
        assert!(forms[0].starts_with("rust-toolchain"), "{forms:?}");
        assert!(!fold_name(NARROW_ONLY).starts_with("rust-toolchain"));
        assert_eq!(
            classify(Path::new(NARROW_ONLY)),
            vec![ProtectedClass::ToolConfig]
        );
        assert_eq!(
            classify(Path::new("a/.eslintrc\u{301}.json")),
            vec![ProtectedClass::LintConfig]
        );
        // Two non-ASCII names equal only in the narrow fold: NFKC moves the iota subscript
        // past the accent in one and composes the iota with it in the other.
        assert!(same_name("\u{345}\u{301}\u{DF}", "\u{3B9}\u{301}ss"));
        assert_ne!(
            fold_name("\u{345}\u{301}\u{DF}"),
            fold_name("\u{3B9}\u{301}ss")
        );
        // Every exact table entry (`.claude` among them) is ASCII, and no code point has a
        // narrow fold that is ASCII and a wide fold that is not the same: so no name equals
        // an exact entry in the narrow fold alone, and only the prefix patterns above can
        // match narrowly.
        // The policy's forms: this module's also carry the raw form, so a bare ignorable
        // has two (`""` and itself).
        for c in (0..=0x10FFFF).filter_map(char::from_u32) {
            let forms = fusor_policy::fold_forms(&c.to_string());
            assert!(
                !(forms.len() > 1 && forms[0].is_ascii()),
                "U+{:04X}: {forms:?}",
                c as u32
            );
        }
    }

    /// Dropping the ignorables must not lose a match the raw name made in its own wide form
    /// (as main compared it): a pattern that needs a character after the match, and a prefix
    /// whose last letter composes with a following mark once the ignorable between them goes.
    #[test]
    fn a_name_protected_in_its_raw_form_stays_protected() {
        for (name, class) in [
            ("a.test.\u{200c}", ProtectedClass::Tests),
            ("a_test.\u{feff}", ProtectedClass::Tests),
            ("x.spec.\u{200f}", ProtectedClass::Tests),
            (
                "rust-toolchai\u{FF4E}\u{200c}\u{301}",
                ProtectedClass::ToolConfig,
            ),
            (
                ".eslintr\u{FF43}\u{200c}\u{301}",
                ProtectedClass::LintConfig,
            ),
        ] {
            assert_eq!(classify(Path::new(name)), vec![class], "{name:?}");
        }
        assert!(crate::manifest::is_manifest(Path::new(
            "build.gradl\u{ff45}\u{200c}\u{301}"
        )));
    }

    /// `same_name` compares every form of one name with every form of the other, so a name
    /// equal to its target only in the wide form (a fullwidth full stop) matches either way.
    #[test]
    fn same_name_matches_across_forms() {
        assert!(same_name("CLAUDE.md", "CLAUDE\u{ff0e}md"));
        assert!(same_name("CLAUDE\u{ff0e}md", "CLAUDE.md"));
    }

    fn change(path: &str) -> FileChange {
        let id = "0".repeat(40);
        FileChange {
            path: path.into(),
            before: Some((0o100644, id.clone())),
            after: Some((0o100644, id)),
        }
    }

    /// The sites that fold names outside this module (`landing.rs`, `manifest.rs`) take both
    /// inputs: a name with an HFS-ignorable code point and a name that matches only in the
    /// narrow fold. Landing's names are exact ASCII names, which no name matches in the
    /// narrow fold alone (see the test above), so it takes the ignorable input and the
    /// narrow-fold pair through `same_name`.
    #[test]
    fn every_fold_name_site_compares_in_both_forms() {
        // landing.rs: `landing_flags` over `INSTRUCTION_NAMES`.
        let changes = vec![
            change("CLAUDE\u{200c}.md"),
            change("sub/AGENTS\u{feff}.md"),
            change(".fusor\u{206a}ignore"),
            change("a/.git\u{202e}attributes"),
            // Equal to `CLAUDE.md` in the wide form alone (a fullwidth full stop).
            change("x/CLAUDE\u{ff0e}md"),
        ];
        let flags = crate::landing::landing_flags(&[], &changes);
        let flagged: Vec<String> = flags
            .iter()
            .filter_map(|f| match f {
                Flag::ProtectedPath { path, .. } => Some(path.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        for c in &changes {
            assert!(
                flagged.contains(&c.path.to_string_lossy().into_owned()),
                "{:?} not flagged: {flags:?}",
                c.path
            );
        }
        // manifest.rs: `is_manifest`, both inputs.
        assert!(crate::manifest::is_manifest(Path::new(
            "Cargo\u{200c}.toml"
        )));
        assert!(crate::manifest::is_manifest(Path::new(
            "sub/package\u{feff}.json"
        )));
        assert!(crate::manifest::is_manifest(Path::new(
            "app/build.gradle\u{301}.kts"
        )));
        // manifest.rs: `kind`, through `gated_classes`: a changed build script key.
        let before = b"[package]\nname = \"a\"\n".to_vec();
        let after = b"[package]\nname = \"a\"\nbuild = \"evil.rs\"\n".to_vec();
        assert_eq!(
            crate::manifest::gated_classes(
                Path::new("Cargo\u{200c}.toml"),
                Some(Some(before)),
                Some(Some(after)),
                1 << 20,
            ),
            vec![ProtectedClass::BuildScripts]
        );
    }
}
