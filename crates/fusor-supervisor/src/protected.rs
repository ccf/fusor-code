//! Protected paths: the classes of path whose change the runtime flags for review (Ruling 21).
//!
//! Every pattern matches at any depth and without regard to case, over names folded by
//! [`fold_name`]: full Unicode case folding, as APFS compares names (`build.r\u{17f}` with a
//! long s opens `build.rs`, `Ma\u{212A}efile` with a Kelvin sign opens `Makefile`), and
//! compatibility normalization (NFKC) on top. A false match only adds a flag, and a
//! case-insensitive filesystem or tool (`makefile`, `Claude.md`) reads a name in any case. A path can fall in more than one class (`tests/Makefile`, `tox.ini`);
//! [`classify`] returns every one, executable classes first.

use std::path::{Component, Path};

use fusor_protocol::task::ProtectedClass;
use unicode_normalization::UnicodeNormalization;

/// `name` as the protected-path tables compare it: in NFKC, fully case-folded (as APFS
/// folds names), and in NFKC again. It folds more names together than any file system does,
/// which only adds flags; an ASCII name folds to its ASCII lowercase.
pub fn fold_name(name: &str) -> String {
    let compat: String = name.nfkc().collect();
    fusor_policy::fold(&compat).nfkc().collect()
}

/// Whether the folded forms of `a` and `b` are equal.
pub fn same_name(a: &str, b: &str) -> bool {
    fold_name(a) == fold_name(b)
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
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(fold_name(&n.to_string_lossy())),
            _ => None,
        })
        .collect();
    let Some((name, dirs)) = parts.split_last() else {
        return Vec::new();
    };
    let mut found: Vec<ProtectedClass> = Vec::new();
    for dir in dirs {
        found.extend(DIRS.iter().filter(|(d, _)| d == dir).map(|(_, c)| *c));
    }
    found.extend(NAMES.iter().filter(|(n, _)| n == name).map(|(_, c)| *c));
    found.extend(by_pattern(name));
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
/// directory, in any case.
pub fn is_test_setup(path: &Path) -> bool {
    let Some(name) = path.file_name().map(|n| fold_name(&n.to_string_lossy())) else {
        return false;
    };
    let in_test_dir = path.parent().and_then(Path::file_name).is_some_and(|d| {
        let d = fold_name(&d.to_string_lossy());
        ["test", "tests", "__tests__"].contains(&d.as_str())
    });
    name == CONFTEST
        || ["setuptests.", "jest.setup.", "vitest.setup.", "test-setup."]
            .iter()
            .any(|p| name.starts_with(p))
        || (in_test_dir && name.starts_with("setup."))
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
