//! The task manifest: JSONL, one task per line, tagged by `runtime`.
//!
//! A local task names a repo, a commit, a prompt, setup commands and acceptance commands. A
//! SWE-bench task names a dataset instance and its prebuilt image; the prompt, repo and base
//! commit come from the dataset row at run time, and the official harness grades it.

use std::collections::HashSet;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

#[derive(Debug, Clone)]
pub struct Task {
    pub id: String,
    pub source: String,
    pub licence: String,
    pub kind: TaskKind,
}

#[derive(Debug, Clone)]
pub enum TaskKind {
    Local(LocalTask),
    Swebench(SwebenchRef),
}

#[derive(Debug, Clone)]
pub struct LocalTask {
    /// A clone URL, or a path resolved against the manifest's directory.
    pub repo: String,
    pub commit: String,
    pub prompt: String,
    /// Shell commands run in the fresh clone before the agent starts.
    pub setup: Vec<String>,
    /// Shell commands that must all exit 0 for the task to count as resolved. Never empty.
    pub acceptance: Vec<Acceptance>,
    /// Files copied into the clone after the agent exits and before acceptance runs.
    pub acceptance_files: Vec<AcceptanceFile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Acceptance {
    pub command: String,
    pub timeout_s: u64,
}

#[derive(Debug, Clone)]
pub struct AcceptanceFile {
    /// Where the file goes, relative to the clone's root.
    pub path: PathBuf,
    /// Where it comes from: absolute, or relative to the manifest's directory.
    pub from: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwebenchRef {
    pub dataset: String,
    pub instance_id: String,
    pub image: String,
}

#[derive(Debug)]
pub struct ManifestError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "manifest line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ManifestError {}

/// One manifest line as written, before the per-runtime checks.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    id: String,
    source: String,
    licence: String,
    runtime: Runtime,
    repo: Option<String>,
    commit: Option<String>,
    prompt: Option<String>,
    setup: Option<Vec<String>>,
    acceptance: Option<Vec<Acceptance>>,
    acceptance_files: Option<Vec<FileLine>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Runtime {
    Local,
    Swebench(SwebenchRef),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileLine {
    path: PathBuf,
    from: PathBuf,
}

/// Reads the manifest at `path`; `acceptance_files` sources resolve against its directory.
pub fn load_manifest(path: &Path) -> Result<Vec<Task>, ManifestError> {
    let text = std::fs::read_to_string(path).map_err(|e| ManifestError {
        line: 0,
        message: format!("cannot read {}: {e}", path.display()),
    })?;
    let base = path.parent().unwrap_or(Path::new("."));
    parse_manifest(&text, base)
}

/// The longest timeout a manifest or the command line may set: one day.
pub const MAX_TIMEOUT_S: u64 = 86_400;

/// Parses manifest text. Blank lines are skipped. Ids must be unique and usable as a file
/// name, since each task's logs go in a directory named after it. A SWE-bench task's id must
/// be its instance id, since the harness reports by instance id. No value that reaches a
/// command line may start with `-`, where a command would read it as an option.
pub fn parse_manifest(text: &str, base_dir: &Path) -> Result<Vec<Task>, ManifestError> {
    let mut tasks = Vec::new();
    let mut ids = HashSet::new();
    let mut instances = HashSet::new();
    for (i, raw) in text.lines().enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        let line = i + 1;
        let err = |message: String| ManifestError { line, message };
        let parsed: Line = serde_json::from_str(raw).map_err(|e| err(e.to_string()))?;
        let task = check(parsed, base_dir).map_err(err)?;
        if let TaskKind::Swebench(s) = &task.kind
            && !instances.insert(s.instance_id.clone())
        {
            return Err(err(format!("duplicate instance_id {:?}", s.instance_id)));
        }
        if !ids.insert(task.id.clone()) {
            return Err(err(format!("duplicate id {:?}", task.id)));
        }
        tasks.push(task);
    }
    Ok(tasks)
}

/// Fails when `value`, which reaches a command line as `name`, starts with `-`.
fn no_dash(name: &str, value: &str) -> Result<(), String> {
    if value.starts_with('-') {
        Err(format!("`{name}` {value:?} must not start with '-'"))
    } else {
        Ok(())
    }
}

fn check(l: Line, base_dir: &Path) -> Result<Task, String> {
    let id_ok = !l.id.is_empty()
        && !l.id.starts_with(['.', '-'])
        && l.id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if !id_ok {
        return Err(format!(
            "id {:?} must be letters, digits, '.', '_' or '-', not starting with '.' or '-'",
            l.id
        ));
    }
    let kind = match l.runtime {
        Runtime::Local => {
            let need = |v: Option<String>, name: &str| {
                v.filter(|s| !s.is_empty())
                    .ok_or_else(|| format!("a local task needs `{name}`"))
            };
            let acceptance = l
                .acceptance
                .filter(|a| !a.is_empty())
                .ok_or("a local task needs at least one `acceptance` command")?;
            if let Some(a) = acceptance
                .iter()
                .find(|a| !(1..=MAX_TIMEOUT_S).contains(&a.timeout_s))
            {
                return Err(format!(
                    "acceptance `timeout_s` {} must be between 1 and {MAX_TIMEOUT_S}",
                    a.timeout_s
                ));
            }
            let setup = l
                .setup
                .ok_or("a local task needs `setup` (it may be empty)")?;
            let acceptance_files = l
                .acceptance_files
                .unwrap_or_default()
                .into_iter()
                .map(|f| file(f, base_dir))
                .collect::<Result<_, _>>()?;
            let repo = need(l.repo, "repo")?;
            let commit = need(l.commit, "commit")?;
            no_dash("repo", &repo)?;
            no_dash("commit", &commit)?;
            let repo = resolve_repo(&repo, base_dir);
            TaskKind::Local(LocalTask {
                repo,
                commit,
                prompt: need(l.prompt, "prompt")?,
                setup,
                acceptance,
                acceptance_files,
            })
        }
        Runtime::Swebench(r) => {
            let local_only = [
                ("repo", l.repo.is_some()),
                ("commit", l.commit.is_some()),
                ("prompt", l.prompt.is_some()),
                ("setup", l.setup.is_some()),
                ("acceptance", l.acceptance.is_some()),
                ("acceptance_files", l.acceptance_files.is_some()),
            ];
            if let Some((name, _)) = local_only.iter().find(|(_, set)| *set) {
                return Err(format!(
                    "a SWE-bench task takes `{name}` from its dataset row or harness, not the \
                     manifest"
                ));
            }
            no_dash("dataset", &r.dataset)?;
            no_dash("instance_id", &r.instance_id)?;
            no_dash("image", &r.image)?;
            if r.instance_id != l.id {
                return Err(format!(
                    "a SWE-bench task's id {:?} must equal its instance_id {:?}, which the \
                     harness reports by",
                    l.id, r.instance_id
                ));
            }
            TaskKind::Swebench(r)
        }
    };
    Ok(Task {
        id: l.id,
        source: l.source,
        licence: l.licence,
        kind,
    })
}

/// Whether git reads `repo` as a remote: a URL (`scheme://...`) or scp-style
/// `[user@]host:path`, where a `:` comes before any `/`.
fn is_remote(repo: &str) -> bool {
    repo.contains("://")
        || repo
            .split_once(':')
            .is_some_and(|(host, _)| !host.is_empty() && !host.contains('/'))
}

/// A local `repo` path resolved against the manifest's directory, as `acceptance_files`
/// sources are, and canonicalized when it exists; a remote is kept as written. The clone
/// runs in a scratch directory, where a relative path would mean nothing.
fn resolve_repo(repo: &str, base_dir: &Path) -> String {
    if is_remote(repo) {
        return repo.to_owned();
    }
    let path = base_dir.join(repo);
    std::fs::canonicalize(&path)
        .unwrap_or(path)
        .to_string_lossy()
        .into_owned()
}

fn file(f: FileLine, base_dir: &Path) -> Result<AcceptanceFile, String> {
    no_dash("acceptance_files.path", &f.path.to_string_lossy())?;
    no_dash("acceptance_files.from", &f.from.to_string_lossy())?;
    let inside = f.path.is_relative()
        && f.path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if !inside {
        return Err(format!(
            "acceptance file path {:?} must be relative and inside the repo",
            f.path
        ));
    }
    Ok(AcceptanceFile {
        path: f.path,
        from: base_dir.join(f.from),
    })
}
