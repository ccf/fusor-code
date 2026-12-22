//! Bash: runs a command with `/bin/bash -c` in its own session and process group.
//!
//! Timeouts, cancellation and session end signal the command's process group. A process
//! that leaves the group with `setsid` or `setpgid` is not reached; containing that is the
//! OS sandbox's job.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use fusor_protocol::ToolSpec;
use rustix::process::Pid;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::net::unix::pipe;
use tokio::process::Command;
use tokio::time::{Sleep, sleep};

use crate::cap::{Captured, cap_observed};
use crate::env::child_env;
use crate::process::{Running, alive};
use crate::review::{BashInvocation, CommandStatus, RecordedCommand};
use crate::{Tool, ToolCtx, ToolOutput, lock, parse};

/// Scouts always get the restricted environment. Other commands get [`child_env`], stripped as a
/// sidekick's is (remote credentials kept only with `keepRemoteCredentials`, as for gate
/// children) when the command may run in the tasks root (review D2), with `PWD` set to
/// `cwd`.
fn command_env(
    ctx: &ToolCtx,
    command: &str,
    cwd: &Path,
) -> std::collections::BTreeMap<String, String> {
    let parent = ctx.parent_env();
    let mut env = match ctx.tasks_dir() {
        _ if ctx.is_scout() => {
            crate::task_env::scout_env(&parent, &ctx.project_root, ctx.keep_remote())
        }
        Some(tasks) if in_tasks_dir(command, cwd, &tasks, &parent) => {
            crate::task_env::stripped_env(&parent, ctx.keep_remote())
        }
        _ => child_env(&parent),
    };
    // Bash starts in the directory `PWD` names if that is the one it runs in, and a
    // logical `cd ..` then follows that name; the policy judged the command from `cwd`
    // (PR #55 review).
    env.insert("PWD".into(), cwd.to_string_lossy().into_owned());
    env
}

/// Whether `command`, run from `cwd`, may run in the tasks root, erring toward yes:
/// - its working directory is there;
/// - a word of it (an argument, the command name, a redirect target or an assignment
///   value, taken after an `=`), each brace alternative taken as a word, with a leading
///   `~` and each `$NAME` or `${NAME}` the parent environment sets expanded, resolves there
///   from `cwd`, lexically or with its links resolved as the kernel does (a bare-name link
///   included, and a `..` after a link going to the target's parent), or passes through a
///   link that cannot be resolved;
/// - a `cd`, `pushd` or `-C` argument, or a word with a `/`, still holds a `$` or a
///   backtick after that, and the literal text before it is empty or itself resolves
///   there (review m-D2 and n2: `cd "$X"` does, `refs/heads/$BR` does not);
/// - a `$(...)` or backtick substitution does, read as a command of its own;
/// - it does not parse, or a word has more brace alternatives than are checked.
fn in_tasks_dir(
    command: &str,
    cwd: &Path,
    tasks: &Path,
    env: &std::collections::BTreeMap<String, String>,
) -> bool {
    reaches(command, cwd, tasks, env, false)
}

/// [`in_tasks_dir`], and with `above` also when a place it names holds `tasks`, or the
/// directory before a glob, brace or run-time part (`$`, a backtick) in a word does, or one
/// above it that the word may climb to through a part that can expand to `..`: a search
/// from there may descend into it (Ruling S34).
pub(crate) fn reaches(
    command: &str,
    cwd: &Path,
    tasks: &Path,
    env: &std::collections::BTreeMap<String, String>,
    above: bool,
) -> bool {
    let roots: Vec<PathBuf> = std::iter::once(tasks.to_path_buf())
        .chain(std::fs::canonicalize(tasks).ok())
        .collect();
    // `p` lexically, with the lexical form's links resolved, and as the kernel resolves it,
    // where `link/..` is the link target's parent (PR #78 bot round 1). A link that cannot
    // be resolved leaves where `p` leads unknown, so it counts.
    let under = |p: &Path| {
        let Some(walked) = fusor_policy::resolve_links(p) else {
            return true;
        };
        let lexical = normalize(p);
        let real = std::fs::canonicalize(&lexical).ok();
        [lexical, walked].into_iter().chain(real).any(|f| {
            roots
                .iter()
                .any(|r| f.starts_with(r) || (above && r.starts_with(&f)))
        })
    };
    if under(cwd) {
        return true;
    }
    // The parser descends into command substitutions, so each is checked as a command of
    // its own; in the word holding it, it is a run-time part.
    let Ok(cmds) = fusor_policy::split_commands(command) else {
        return true;
    };
    // Only names the command cannot assign are expanded from the parent environment.
    let fixed: std::collections::BTreeMap<String, String> = match assigned_names(command) {
        Some(names) => env
            .iter()
            .filter(|(k, _)| !names.contains(k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        None => Default::default(),
    };
    let env = &fixed;
    // Every directory the command may be in by now: its cwd, and where each `cd` or `pushd`
    // so far leads from any of them (PRRT_kwDOVnmkic63JT0c). A union, so a `cd` inside a
    // subshell or a failed branch only adds places.
    let mut dirs: Vec<PathBuf> = vec![cwd.to_path_buf()];
    let in_any = |dirs: &[PathBuf], w: &str| dirs.iter().any(|d| under(&d.join(w)));
    for c in &cmds {
        let name = c.argv.first().map(|n| n.rsplit('/').next().unwrap_or(n));
        let mover = matches!(name, Some("cd" | "pushd"));
        // `popd`, `cd -` and the like go back to a place not tracked here.
        if matches!(name, Some("popd")) {
            return true;
        }
        let mut after_c = false;
        let words = c
            .argv
            .iter()
            .enumerate()
            .map(|(i, w)| (w.as_str(), mover && i > 0))
            .chain(c.redirects.iter().map(|r| (r.target.as_str(), false)))
            .chain(c.assignments.iter().map(|(_, v)| (v.as_str(), false)));
        for (word, cd_arg) in words {
            let dir_arg = cd_arg || after_c;
            after_c = word == "-C";
            // Bash expands braces first, and each alternative is a word of its own
            // (`{x,/w/tasks/a}`); too many to check fails closed. The word as written is
            // checked too, so a brace still counts as a part that may climb.
            let word = substitutions(word);
            let Some(alternatives) = fusor_policy::expand_braces(&word, BRACES) else {
                return true;
            };
            for word in std::iter::once(word).chain(alternatives) {
                let value = word.rsplit_once('=').map_or(word.as_str(), |(_, v)| v);
                if word_reaches(&expand(value, env), dir_arg, above, |p| in_any(&dirs, p)) {
                    return true;
                }
            }
        }
        if mover {
            // The target: the first operand, or home with none.
            let target = c.argv[1..]
                .iter()
                .find(|a| !a.starts_with('-') || a.as_str() == "-")
                .map(|a| expand(&substitutions(a), env))
                .or_else(|| env.get("HOME").cloned());
            let Some(target) = target.filter(|t| t != "-" && !t.contains(['$', '`'])) else {
                return true;
            };
            let reached: Vec<PathBuf> = dirs
                .iter()
                .filter_map(|d| std::fs::canonicalize(d.join(&target)).ok())
                .collect();
            // A target that resolves from none of them leaves where later words lead
            // unknown.
            if reached.is_empty() {
                return true;
            }
            for r in reached {
                if !dirs.contains(&r) {
                    dirs.push(r);
                }
            }
            // More places than this, and where a later word lands is not worth tracking
            // (PRRT_kwDOVnmkic63J15L).
            if dirs.len() > MAX_TRACKED_DIRS {
                return true;
            }
        }
    }
    false
}

/// The most directories [`in_tasks_dir`] tracks a command in; past it, it strips.
const MAX_TRACKED_DIRS: usize = 64;

/// The most brace alternatives [`in_tasks_dir`] checks in one word; past it, it strips.
const BRACES: usize = 1024;

/// Whether the expanded word `w` of a command reaches the tasks root, as [`reaches`] says,
/// where `reached` tells whether a path, taken from each place the command may be, does.
fn word_reaches(w: &str, dir_arg: bool, above: bool, reached: impl Fn(&str) -> bool) -> bool {
    match w.find(['$', '`']) {
        Some(at) => {
            let prefix = &w[..at];
            if (dir_arg || w.contains('/')) && (prefix.is_empty() || reached(prefix)) {
                return true;
            }
        }
        None => {
            if !w.is_empty() && reached(w) {
                return true;
            }
        }
    }
    // `/w/ta*/x`, `/w/{a,tasks}` or `..$X`: the directory before the pattern, and each one
    // above it the word may climb to. A part may expand to `..` when it starts with `.`
    // (`.*` matches `..` under bash 3.2), holds a brace or an extglob group (`{..,x}`), or
    // holds a run-time part, which may be empty beside a `.` or be `..` itself, so each such
    // part climbs a level (PR #78 bot round 1).
    if above && let Some(at) = w.find(['*', '?', '[', '{', '(', '$', '`']) {
        let (prefix, pattern) = w.split_at(w[..at].rfind('/').map_or(0, |s| s + 1));
        let climbs = pattern
            .split('/')
            .filter(|p| p.starts_with('.') || p.contains(['{', '(', '$', '`']))
            .count();
        let mut dir = prefix.to_string();
        for _ in 0..=climbs {
            if reached(&dir) {
                return true;
            }
            dir.push_str("../");
        }
    }
    false
}

/// The names `command` could assign anywhere, read from its text and failing closed
/// (review n2 follow-up): `NAME=` as a word or word prefix (after `export`, `declare` and
/// the like too), `for NAME`, the names after `read`, `getopts`, `declare`, `local`,
/// `typeset`, `readonly` and `export`, and `printf -v NAME`. `None` when it could assign
/// any name: `eval`, `source` or `.` as a command, `set --`, or `unset`.
fn assigned_names(command: &str) -> Option<std::collections::BTreeSet<String>> {
    let ident = |t: &str| {
        let mut ch = t.chars();
        ch.next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && ch.all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    // Words, with `None` for a command separator; quotes are dropped, which only adds
    // words.
    let mut tokens: Vec<Option<String>> = vec![None];
    let mut cur = String::new();
    for c in command.chars() {
        match c {
            ';' | '&' | '|' | '(' | ')' | '\n' | '`' | '{' | '}' => {
                if !cur.is_empty() {
                    tokens.push(Some(std::mem::take(&mut cur)));
                }
                tokens.push(None);
            }
            '"' | '\'' => {}
            c if c.is_whitespace() => {
                if !cur.is_empty() {
                    tokens.push(Some(std::mem::take(&mut cur)));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(Some(cur));
    }
    let mut names = std::collections::BTreeSet::new();
    for (i, t) in tokens.iter().enumerate() {
        let Some(t) = t else { continue };
        let at_command = matches!(tokens.get(i.wrapping_sub(1)), Some(None))
            || tokens
                .get(i.wrapping_sub(1))
                .and_then(|p| p.as_deref())
                .is_some_and(|p| matches!(p, "do" | "then" | "else" | "!" | "time"));
        let word = |k: usize| tokens.get(k).and_then(|w| w.as_deref());
        match t.as_str() {
            "eval" | "source" | "unset" if at_command => return None,
            "." if at_command => return None,
            "set"
                if at_command
                    && word(i + 1).is_some_and(|w| w.starts_with('-') || w.starts_with('+')) =>
            {
                return None;
            }
            "for" | "select" => {
                if let Some(n) = word(i + 1) {
                    names.insert(n.to_owned());
                }
            }
            "read" | "getopts" | "declare" | "local" | "typeset" | "readonly" | "export"
            | "mapfile" | "readarray" => {
                for w in tokens[i + 1..].iter().map_while(|w| w.as_deref()) {
                    let n = w.split_once('=').map_or(w, |(n, _)| n);
                    if ident(n) {
                        names.insert(n.to_owned());
                    }
                }
            }
            "printf" => {
                let mut it = tokens[i + 1..].iter().map_while(|w| w.as_deref());
                while let Some(w) = it.next() {
                    if w == "-v" {
                        if let Some(n) = it.next() {
                            names.insert(n.to_owned());
                        }
                    } else if let Some(n) = w.strip_prefix("-v") {
                        names.insert(n.to_owned());
                    }
                }
            }
            _ => {}
        }
        // `NAME=` as a word or word prefix, `+=` included.
        if let Some((n, _)) = t.split_once('=') {
            let n = n.strip_suffix('+').unwrap_or(n);
            if ident(n) {
                names.insert(n.to_owned());
            }
        }
    }
    Some(names)
}

/// `word` with each `$(...)` and backtick substitution replaced by a lone `$`, a run-time
/// part. An unclosed one is left in place.
fn substitutions(word: &str) -> String {
    let mut out = String::new();
    let mut rest = word;
    loop {
        let paren = rest.find("$(");
        let tick = rest.find('`');
        let (at, close) = match (paren, tick) {
            (Some(p), Some(t)) if t < p => (t, None),
            (Some(p), _) => (p, Some(())),
            (None, Some(t)) => (t, None),
            (None, None) => break,
        };
        out.push_str(&rest[..at]);
        let body_start = if close.is_some() { at + 2 } else { at + 1 };
        let end = if close.is_some() {
            let mut level = 1;
            rest[body_start..]
                .char_indices()
                .find(|(_, ch)| {
                    match ch {
                        '(' => level += 1,
                        ')' => level -= 1,
                        _ => {}
                    }
                    level == 0
                })
                .map(|(i, _)| body_start + i)
        } else {
            rest[body_start..].find('`').map(|i| body_start + i)
        };
        let Some(end) = end else {
            out.push_str(&rest[at..]);
            rest = "";
            break;
        };
        out.push('$');
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// `w` unquoted, with a leading `~` and every `$NAME` and `${NAME}` that `env` sets
/// replaced by its value; others are left as they are.
fn expand(w: &str, env: &std::collections::BTreeMap<String, String>) -> String {
    let w = w.trim_matches(|c| c == '"' || c == '\'');
    let mut w = w.to_owned();
    if let Some(home) = env.get("HOME")
        && let Some(rest) = w.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with('/'))
    {
        w = format!("{home}{rest}");
    }
    let mut out = String::new();
    let mut rest = w.as_str();
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let (name, len) = if let Some(b) = after.strip_prefix('{') {
            match b.find('}') {
                Some(e) => (&b[..e], e + 2),
                None => ("", 0),
            }
        } else {
            let n = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            (&after[..n], n)
        };
        match env.get(name).filter(|_| !name.is_empty()) {
            Some(v) => {
                out.push_str(v);
                rest = &after[len..];
            }
            None => {
                out.push('$');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `p` with `.` and `..` removed lexically.
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// The timeout when none is given, in milliseconds.
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
/// The longest timeout; longer requests are reduced to it.
const MAX_TIMEOUT_MS: u64 = 600_000;
/// How long output may keep arriving after the shell exits, from processes it left running.
const LINGER: Duration = Duration::from_millis(200);
/// How long to collect output still buffered once a command's group has been killed.
const DRAIN: Duration = Duration::from_secs(1);
/// Bytes read from the pipe at a time.
const READ_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub(crate) struct Bash {
    pub(crate) git_object_reads: Vec<fusor_policy::Rule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    command: String,
    #[allow(dead_code)]
    description: Option<String>,
    timeout: Option<u64>,
    #[serde(default)]
    run_in_background: bool,
}

#[async_trait]
impl Tool for Bash {
    /// On legacy Git, an object read needs a separate permission for the
    /// possible fetch. Keep the original Bash call in every decision. Its
    /// deny rules still apply independently of this more specific diagnosis.
    fn canonical(&self, input: &Value) -> Option<Vec<(&'static str, Value)>> {
        if self.git_object_reads.is_empty() {
            return None;
        }
        let commands = fusor_policy::split_commands(input.get("command")?.as_str()?).ok()?;
        commands
            .iter()
            .any(|c| {
                self.git_object_reads
                    .iter()
                    .any(|r| r.matches_command(c, fusor_policy::RuleKind::Deny))
            })
            .then(|| vec![("GitObjectRead", json!({})), ("Bash", input.clone())])
    }

    fn name(&self) -> &'static str {
        "Bash"
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "Bash".into(),
            description: "Runs a command with `/bin/bash -c` and returns its output, stdout \
                and stderr merged. The working directory carries over between calls while it \
                stays inside the project; otherwise it resets to the project root. Provider \
                keys and secret-named variables are not in the environment. The timeout \
                defaults to 120000 ms and is at most 600000 ms; on timeout the command and \
                every process it started are killed, as are processes it leaves running when \
                it exits. A non-zero exit is an error. Output over the result cap is \
                truncated and stored; pass the pointer to ReadStored to read the rest. \
                `run_in_background` is not supported."
                .into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "command": {"type": "string", "description": "The command to run."},
                    "description": {"type": "string", "description": "What the command does, in a few words."},
                    "timeout": {"type": "integer", "minimum": 1, "description": "Milliseconds before the command is killed (default 120000, at most 600000; longer is reduced)."},
                    "run_in_background": {"type": "boolean", "description": "Not supported."}
                },
                "required": ["command"],
                "additionalProperties": false
            }),
        }
    }

    async fn call(&self, input: Value, ctx: &ToolCtx) -> ToolOutput {
        let input: Input = match parse("Bash", input) {
            Ok(i) => i,
            Err(e) => return e,
        };
        if input.run_in_background {
            return ToolOutput::error("Bash: run_in_background is not supported in M0");
        }
        let mut notes = Vec::new();
        let timeout_ms = match input.timeout {
            None => DEFAULT_TIMEOUT_MS,
            Some(0) => return ToolOutput::error("Bash: `timeout` must be at least 1 ms"),
            Some(t) if t > MAX_TIMEOUT_MS => {
                notes.push(format!("[timeout reduced to {MAX_TIMEOUT_MS} ms]"));
                MAX_TIMEOUT_MS
            }
            Some(t) => t,
        };
        let mut timeout = Duration::from_millis(timeout_ms);
        // The step's remaining wall-clock time (Ruling 44), so expiry lands at a safe point.
        if let Some(cap) = ctx.timeout_cap() {
            if cap.is_zero() {
                return ToolOutput::error("Bash: the step's time has run out; nothing was run");
            }
            if cap < timeout {
                notes.push(format!(
                    "[timeout reduced to {} ms, the step's remaining time]",
                    cap.as_millis()
                ));
                timeout = cap;
            }
        }
        // The deadline is fixed here, so setting the command up (its guard included) comes
        // out of its time rather than adding to the step's.
        let deadline = tokio::time::Instant::now() + timeout;
        match run(&input.command, timeout, deadline, ctx, &mut notes).await {
            Ok(mut out) => {
                if let Some(r) = &out.pointer {
                    ctx.remember_blob(r);
                }
                for note in notes {
                    if !out.content.is_empty() && !out.content.ends_with('\n') {
                        out.content.push('\n');
                    }
                    if ctx.is_scout() && out.pointer.is_none() {
                        let room = ctx.cap_chars.saturating_sub(out.content.chars().count());
                        out.content.push_str(crate::truncate_chars(&note, room));
                    } else {
                        out.content.push_str(&note);
                    }
                }
                if let Some(recording) = &ctx.bash_recording
                    && let Some(record) = lock(&recording.completed).as_mut()
                {
                    crate::cap::recap(record, &out, ctx.cap_chars);
                }
                out
            }
            Err(e) => ToolOutput::error(format!("Bash: {e}")),
        }
    }
}

/// Resolve the per-worktree Git directory as in UserRepo discovery, without
/// requiring a commit or reading any objects. The same guarded environment
/// (including the filtered PATH and disabled hooks) applies to discovery,
/// config lookup and the scout's command.
async fn prepare_scout_git(
    cwd: &Path,
    env: &mut std::collections::BTreeMap<String, String>,
    spill: &Path,
) -> io::Result<Option<tempfile::TempDir>> {
    use std::os::unix::ffi::OsStrExt;
    if cwd.ancestors().all(|p| {
        matches!(p.join(".git").symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
    }) {
        return Ok(None);
    }
    let git = || {
        let mut cmd = Command::new("git");
        cmd.current_dir(cwd)
            .env_clear()
            .envs(&*env)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        cmd
    };
    let out = git()
        .args(["rev-parse", "--absolute-git-dir"])
        .output()
        .await?;
    let dir = Path::new(std::ffi::OsStr::from_bytes(
        out.stdout.strip_suffix(b"\n").unwrap_or_default(),
    ));
    if !out.status.success() || !dir.is_absolute() {
        return Err(io::Error::other(
            "cannot safely locate the worktree's Git index",
        ));
    }
    // GIT_CONFIG redirects just 'git config', not the reader it guards.
    let keys = git()
        .env_remove("GIT_CONFIG")
        .args([
            "config",
            "--null",
            "--name-only",
            "--get-regexp",
            r"^diff\..+\.cachetextconv$",
        ])
        .output()
        .await
        .map_err(|e| io::Error::other(format!("cannot read Git textconv cache settings: {e}")))?;
    match keys.status.code() {
        Some(0) => crate::env::disable_textconv_cache(env, &keys.stdout)?,
        Some(1) if keys.stdout.is_empty() && keys.stderr.is_empty() => {} // no matches
        _ => return Err(io::Error::other("cannot read Git textconv cache settings")),
    }
    let index = dir.join("index");
    let spill = spill.to_owned();
    tokio::task::spawn_blocking(move || copy_index(&index, &spill)).await?
}

/// A Git refresh can write even with optional locks disabled. Only a missing
/// index is harmless. Never fall back to the original on a failed copy.
fn copy_index(index: &Path, spill: &Path) -> io::Result<Option<tempfile::TempDir>> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;
    let mut source = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(index)
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let meta = source.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("the Git index is not a regular file"));
    }
    let dir = tempfile::Builder::new()
        .prefix(fusor_store::SCOUT_INDEX_PREFIX)
        .tempdir_in(spill)?;
    let mut private = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(dir.path().join("index"))?;
    io::copy(&mut source, &mut private)?;
    // Git rechecks same-size files whose timestamps are at least as new as
    // the index ("racy clean"). A new timestamp here can hide a live edit.
    private.set_modified(meta.modified()?)?;
    Ok(Some(dir))
}

/// How the wait for a command ended.
#[derive(PartialEq)]
enum End {
    /// The shell exited and its output reached end of file.
    Finished,
    /// The shell exited, but processes it left running still hold its output open.
    Lingering,
    TimedOut,
    Cancelled,
}

async fn run(
    command: &str,
    timeout: Duration,
    deadline: tokio::time::Instant,
    ctx: &ToolCtx,
    notes: &mut Vec<String>,
) -> io::Result<ToolOutput> {
    let root = std::fs::canonicalize(&ctx.project_root)?;
    let mut cwd = lock(&ctx.cwd).clone();
    if !cwd.is_dir() {
        notes.push(format!(
            "[working directory reset to {}: {} no longer exists]",
            root.display(),
            cwd.display()
        ));
        cwd = root.clone();
        *lock(&ctx.cwd) = cwd.clone();
    }
    let (_, cwd_file) = ctx.store.spill_file(&ctx.lock).map_err(io::Error::other)?;
    let cwd_file = TempPath(cwd_file);
    // A lead's command that may run in the tasks root during a takeover (Ruling S34).
    let enveloped = ctx.command_taken_over(command, &cwd);

    let mut env = command_env(ctx, command, &cwd);
    // The plan grammar allows Git only as a literal command name. Check
    // each pipeline and list member, leaving ordinary reads free of Git I/O.
    let uses_git = ctx.is_scout()
        && fusor_policy::split_commands(command)
            .map_err(|_| io::Error::other("cannot identify scout commands safely"))?
            .iter()
            .any(|c| c.argv.first().is_some_and(|name| name == "git"));
    // Keep the private directory alive until the command group is gone. On
    // cancellation its Drop also removes a lock left by a killed Git.
    let index = if uses_git {
        let spill = cwd_file.0.parent().expect("session spill file");
        tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => return Ok(ToolOutput::error("command cancelled")),
            _ = tokio::time::sleep_until(deadline) => return Ok(ToolOutput::error("command timed out preparing Git for the scout")),
            index = prepare_scout_git(&cwd, &mut env, spill) => index?,
        }
    } else {
        None
    };
    let (reader, writer) = io::pipe()?;
    let mut cmd = Command::new("/bin/bash");
    cmd.arg("-c")
        .arg(script(command, &cwd_file.0))
        .current_dir(&cwd)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .kill_on_drop(true);
    if let Some(dir) = &index {
        cmd.env("GIT_INDEX_FILE", dir.path().join("index"))
            .env("GIT_OPTIONAL_LOCKS", "0");
    }
    // A new session: its process group id is the shell's pid, as with `process_group(0)`, and
    // it has no controlling terminal, so a read from /dev/tty fails at once instead of
    // stopping the command.
    // A sidekick's command also gets its task's marker (Ruling 73), and joins its task's
    // cgroup where it has one (Ruling S26): a command that cannot join does not run.
    let mark_fd = ctx.task_mark_fd();
    let cgroup_fd = ctx.task_cgroup_fd();
    // SAFETY: setsid, write, dup2 and fcntl are async-signal-safe and touch no memory of the
    // parent.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            if let Some(fd) = cgroup_fd {
                crate::cgroup::join(fd)?;
            }
            if let Some(fd) = mark_fd {
                crate::reap::install_mark(fd)?;
            }
            Ok(())
        });
    }
    let invocation = ctx
        .bash_recording
        .as_ref()
        .map(|recording| BashInvocation::capture(command, &cwd, &recording.policy));
    let mut child = cmd.spawn()?;
    // The caller can drop this call at any await below. The command has
    // already started then and may have changed files.
    if let Some((recording, invocation)) = ctx.bash_recording.as_ref().zip(invocation) {
        *lock(&recording.completed) = Some(RecordedCommand {
            invocation,
            status: CommandStatus::Interrupted,
            output: String::new(),
        });
    }
    // The command holds the pipe's write ends; drop them so end of file comes when the
    // command's processes close theirs.
    drop(cmd);
    let pgid = child
        .id()
        .and_then(|id| Pid::from_raw(id as i32))
        .ok_or_else(|| io::Error::other("the shell has no process id"))?;
    let group = match Running::new(&ctx.groups, pgid) {
        Ok(g) => g,
        // The session closed while the command was being spawned: its group has been killed
        // (Ruling S32). Reap the shell before reporting.
        Err(e) if e.kind() == io::ErrorKind::Interrupted => {
            let _ = child.wait().await;
            notes.push("[command cancelled; its processes were killed]".into());
            return Ok(ToolOutput::error(String::new()));
        }
        Err(e) => return Err(e),
    };
    let mut rx = pipe::Receiver::from_owned_fd(OwnedFd::from(reader))?;

    let mut captured =
        Captured::new(ctx.store.clone(), ctx.lock.clone()).with_limit(ctx.store_limit);
    if let Some(scanner) = ctx.scanner() {
        captured = captured.with_scanner(scanner);
    }
    let mut buf = vec![0u8; READ_BYTES];
    let mut eof = false;
    let mut status: Option<ExitStatus> = None;
    let mut linger: Option<Pin<Box<Sleep>>> = None;
    ctx.report_deadline(deadline.into_std());
    let deadline = tokio::time::sleep_until(deadline);
    tokio::pin!(deadline);
    let end = loop {
        if eof && status.is_some() {
            break End::Finished;
        }
        tokio::select! {
            _ = ctx.cancel.cancelled() => break End::Cancelled,
            _ = &mut deadline => break End::TimedOut,
            _ = async { linger.as_mut().expect("guarded").await }, if linger.is_some() => {
                break End::Lingering
            }
            n = rx.read(&mut buf), if !eof => match n {
                Ok(0) => eof = true,
                Ok(n) => captured.write(&buf[..n])?,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            },
            s = child.wait(), if status.is_none() => {
                status = Some(s?);
                if !eof {
                    linger = Some(Box::pin(sleep(LINGER)));
                }
            }
        }
    };

    // Processes the shell started and left running are stopped with it: M0 has no
    // background commands, and a group must not outlive its registration.
    let left_running = end == End::Lingering || (end == End::Finished && alive(pgid));
    if end != End::Finished || left_running {
        group.kill(&mut child).await;
        if !eof {
            drain(&mut rx, &mut buf, &mut captured).await?;
        }
    }
    let status = match status {
        Some(s) => Some(s),
        None => child.try_wait()?,
    };
    group.done();
    carry_cwd(ctx, &root, &cwd_file.0, notes, enveloped);

    let mut is_error = true;
    match end {
        End::TimedOut => notes.push(format!(
            "[command timed out after {} ms; its processes were killed]",
            timeout.as_millis()
        )),
        End::Cancelled => notes.push("[command cancelled; its processes were killed]".into()),
        End::Finished | End::Lingering => {
            if left_running {
                notes.push(
                    "[processes the command left running were signalled to stop; \
                     run_in_background is not supported in M0]"
                        .into(),
                );
            }
            match status.and_then(|s| s.code()) {
                Some(0) => is_error = false,
                Some(code) => notes.push(format!("exit code: {code}")),
                None => notes.push("[the shell was killed by a signal]".into()),
            }
        }
    }

    let mut record = ctx
        .bash_recording
        .as_ref()
        .and_then(|recording| lock(&recording.completed).take());
    if let Some(record) = &mut record {
        record.status = match end {
            End::TimedOut => CommandStatus::TimedOut,
            End::Cancelled => CommandStatus::Interrupted,
            End::Finished | End::Lingering => status
                .and_then(|s| {
                    s.code()
                        .map(CommandStatus::Exit)
                        .or_else(|| s.signal().map(CommandStatus::Signal))
                })
                .unwrap_or(CommandStatus::Interrupted),
        };
    }
    let mut out = if let Some(book) = &ctx.evidence {
        captured.end_redaction()?;
        let mut sample = crate::evidence::Sample::command(
            command,
            &cwd,
            status.and_then(|s| s.code()),
            captured.dropped(),
        );
        if end != End::Finished || left_running {
            sample
                .omissions
                .push("command interrupted or processes stopped".into());
        }
        let out = cap_observed(
            captured,
            is_error,
            crate::evidence::body_cap(ctx.cap_chars),
            &ctx.store,
            &ctx.lock,
            Some(&mut sample),
            None,
        );
        book.record(ctx, sample, out)
    } else if enveloped {
        crate::takeover::command_output(ctx, captured, is_error, record.as_mut())
    } else {
        cap_observed(
            captured,
            is_error,
            ctx.cap_chars,
            &ctx.store,
            &ctx.lock,
            None,
            record.as_mut(),
        )
    };
    // Keep the bounded output paired with the exact pre-spawn record.
    // The tool's human-readable status notes have not been appended yet.
    if let Some(recording) = &ctx.bash_recording {
        *lock(&recording.completed) = record;
    }
    if out.content.is_empty() && notes.is_empty() {
        out.content = "(no output)".into();
    }
    Ok(out)
}

/// The script bash runs: `command`, with an exit trap that records the final working
/// directory in `cwd_file`, so `exit` inside the command still records it.
fn script(command: &str, cwd_file: &Path) -> String {
    let quoted = cwd_file.to_string_lossy().replace('\'', r"'\''");
    format!("__fusor_cwd() {{ builtin pwd -P > '{quoted}'; }}\ntrap __fusor_cwd EXIT\n{command}\n")
}

/// Carries the command's final working directory over to the next call if it is inside the
/// project root, and resets to the root otherwise. The reset of an `enveloped` command does
/// not name where it ended, a name a sidekick may have chosen.
fn carry_cwd(
    ctx: &ToolCtx,
    root: &Path,
    cwd_file: &Path,
    notes: &mut Vec<String>,
    enveloped: bool,
) {
    let Ok(text) = std::fs::read_to_string(cwd_file) else {
        return;
    };
    let Some(line) = text.strip_suffix('\n').filter(|l| !l.is_empty()) else {
        return;
    };
    let new = PathBuf::from(line);
    if new.starts_with(root) {
        *lock(&ctx.cwd) = new;
    } else if enveloped {
        notes.push(format!(
            "[working directory reset to {}: the command ended outside the project]",
            root.display()
        ));
        *lock(&ctx.cwd) = root.to_path_buf();
    } else {
        notes.push(format!(
            "[working directory reset to {}: {} is outside the project]",
            root.display(),
            new.display()
        ));
        *lock(&ctx.cwd) = root.to_path_buf();
    }
}

/// Collects output still buffered in the pipe, for up to [`DRAIN`].
async fn drain(rx: &mut pipe::Receiver, buf: &mut [u8], captured: &mut Captured) -> io::Result<()> {
    let end = Instant::now() + DRAIN;
    loop {
        match tokio::time::timeout_at(end.into(), rx.read(buf)).await {
            Err(_) | Ok(Ok(0)) => return Ok(()),
            Ok(Ok(n)) => captured.write(&buf[..n])?,
            Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {}
            Ok(Err(e)) => return Err(e),
        }
    }
}

/// A file removed when dropped.
struct TempPath(PathBuf);

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::in_tasks_dir;
    use std::path::Path;

    /// A command whose nested script cannot be parsed may run in the tasks root (PR #50,
    /// Greptile round 4): the policy's parser refuses it, so this errs toward yes.
    #[test]
    fn an_unparseable_nested_script_may_run_in_the_tasks_root() {
        let env = Default::default();
        let (cwd, tasks) = (Path::new("/w/repo"), Path::new("/w/tasks"));
        assert!(!in_tasks_dir("ls", cwd, tasks, &env));
        for command in [
            "sh -c 'x; ('",
            "sh -c 'rm -rf /w/tasks/s1/t2/work; ('",
            "bash -c 'cd /w/tasks/t2/work; ./run <(true)'",
        ] {
            assert!(in_tasks_dir(command, cwd, tasks, &env), "{command}");
        }
    }

    /// The env check resolves a word's links before its `..` as the kernel does, counts a
    /// link it cannot resolve, and checks each brace alternative (PR #78 bot round 1).
    #[test]
    fn links_before_dotdot_loops_and_brace_alternatives_may_run_in_the_tasks_root() {
        let tmp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(tmp.path()).unwrap();
        let (cwd, tasks) = (base.join("repo"), base.join("tasks"));
        let work = tasks.join("t1/work");
        std::fs::create_dir_all(work.join("sub")).unwrap();
        std::fs::create_dir(&cwd).unwrap();
        std::fs::write(cwd.join("s.sh"), "").unwrap();
        std::os::unix::fs::symlink(work.join("sub"), cwd.join("link")).unwrap();
        std::os::unix::fs::symlink(cwd.join("loop"), cwd.join("loop")).unwrap();
        let env = Default::default();
        assert!(!in_tasks_dir("bash s.sh", &cwd, &tasks, &env));
        assert!(!in_tasks_dir("bash {a,b}.sh", &cwd, &tasks, &env));
        for command in [
            "bash link/../s.sh".to_string(),
            "bash loop/s.sh".to_string(),
            format!("bash {{nothing,{}/s.sh}}", work.display()),
        ] {
            assert!(in_tasks_dir(&command, &cwd, &tasks, &env), "{command}");
        }
    }
}
