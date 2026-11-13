//! Protected paths: the classes of path whose change the runtime flags for review (Ruling 21).
//!
//! Every pattern matches at any depth and without regard to ASCII case: a false match only
//! adds a flag, and a case-insensitive filesystem or tool (`makefile`, `Claude.md`) reads a
//! name in any case. When a path falls in more than one class, the executable classes win,
//! because they decide the merge-time approval (Ruling 53).

use std::path::{Component, Path};

use fusor_protocol::task::ProtectedClass;

/// Directory names, any one of which puts every path under it in the class.
const DIRS: [(&str, ProtectedClass); 10] = [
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
const NAMES: [(&str, ProtectedClass); 23] = [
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

/// The order in which classes win when a path matches more than one.
const PRECEDENCE: [ProtectedClass; 8] = [
    ProtectedClass::Ci,
    ProtectedClass::AgentConfig,
    ProtectedClass::GitMeta,
    ProtectedClass::BuildScripts,
    ProtectedClass::Instructions,
    ProtectedClass::LintConfig,
    ProtectedClass::Snapshots,
    ProtectedClass::Tests,
];

/// The protected class of the repo-relative `path`, or `None`.
pub fn classify(path: &Path) -> Option<ProtectedClass> {
    let parts: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    let (name, dirs) = parts.split_last()?;
    let mut found: Vec<ProtectedClass> = Vec::new();
    for dir in dirs {
        found.extend(DIRS.iter().filter(|(d, _)| d == dir).map(|(_, c)| *c));
    }
    found.extend(NAMES.iter().filter(|(n, _)| n == name).map(|(_, c)| *c));
    found.extend(by_pattern(name));
    PRECEDENCE.into_iter().find(|c| found.contains(c))
}

/// The classes a lowercased file name's glob patterns put it in.
fn by_pattern(name: &str) -> Vec<ProtectedClass> {
    let mut found = Vec::new();
    // `*_test.*`, `test_*.py`, `*.test.*`, `*.spec.*`
    let tests = (name.contains("_test.") && !name.ends_with("_test."))
        || (name.starts_with("test_") && name.ends_with(".py"))
        || inner_word(name, ".test.")
        || inner_word(name, ".spec.");
    if tests {
        found.push(ProtectedClass::Tests);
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

/// Whether a change to `class` at `path` is reset to its base version in the gate commit
/// (Ruling 21): tests and snapshots unless `may_edit_tests`, and lint and type config always,
/// except `pyproject.toml`, which also carries build metadata and dependencies.
pub fn resets_in_gates(path: &Path, class: ProtectedClass, may_edit_tests: bool) -> bool {
    match class {
        ProtectedClass::Tests | ProtectedClass::Snapshots => !may_edit_tests,
        ProtectedClass::LintConfig => !path
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("pyproject.toml")),
        _ => false,
    }
}
