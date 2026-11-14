//! SWE-bench tasks: the instance's prebuilt image as the testbed, a prediction from the
//! agent's diff, and grading by the official harness.
//!
//! The harness is pinned: `swebench==5.0.2`. The run checks the installed version before it
//! starts. Its images are x86_64, so they run under emulation on Apple silicon.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use fusor_tools::child_env;
use serde_json::{Value, json};

use crate::manifest::{Task, TaskKind};
use crate::results::{ResultRow, apply_swebench_report};
use crate::runner::{
    AgentSpec, Exit, Testbed, failed_before_agent, failure_class, home_vars, run_agent,
    run_to_files,
};

/// The official harness version results are graded with.
pub const SWEBENCH_VERSION: &str = "5.0.2";
/// Where the Linux x86_64 `fusor` build is mounted, read-only, in the container.
pub const CONTAINER_FUSOR: &str = "/opt/fusor/fusor";
/// The longest the history strip or the diff may take, and the least a local task's clone
/// or setup step is given.
pub(crate) const STEP_TIMEOUT: Duration = Duration::from_secs(3600);
/// The longest the harness may take to grade a run.
const HARNESS_TIMEOUT: Duration = Duration::from_secs(48 * 3600);

/// Where SWE-bench images keep the repo.
pub const TESTBED_DIR: &str = "/testbed";
/// The platform SWE-bench images are built for.
pub const PLATFORM: &str = "linux/amd64";
/// The agent's home inside the container, outside `/testbed` so it is not in the diff.
const CONTAINER_HOME: &str = "/tmp/fusor-eval";

/// Removes every ref but a detached `HEAD` at the testbed's tip, the remotes, stale worktree
/// records and the rerere cache, expires the reflog and prunes, so the fix cannot be found
/// in git history; then checks that `git log --all` ends at the tip.
///
/// The tip is `HEAD`. It must be the base commit, or the one setup commit SWE-bench images
/// add on top of it: its only parent is the base commit, its message is `SWE-bench`, its
/// author and committer addresses are both `setup@swebench.com` or `setup@swebench.config`,
/// and it changes the content of none of the protected files (a mode change is allowed).
/// Anything else after the base commit is refused. A repo that borrows objects through
/// alternates is refused, since pruning cannot remove what another repo holds.
///
/// `$1` is the base commit: a sha, abbreviated or not, or any name git resolves to one.
/// The rest are the protected files, paths relative to the repo's root.
const PREPARE_HISTORY: &str = r#"set -eu
base=$(git rev-parse --verify --quiet "$1^{commit}") || {
    echo "$1 is not a commit in this repo" >&2
    exit 1
}
alternates=$(git rev-parse --git-path objects/info/alternates)
if [ -s "$alternates" ]; then
    echo "the repo borrows objects from another repo through $alternates (alternates)," \
        "which pruning cannot remove" >&2
    exit 1
fi
head=$(git rev-parse HEAD)
if [ "$head" != "$base" ]; then
    if ! git merge-base --is-ancestor "$base" "$head"; then
        echo "HEAD is $head, not the base commit $base or a commit after it" >&2
        exit 1
    fi
    n=$(git rev-list --count "$base..$head")
    if [ "$n" != 1 ]; then
        echo "HEAD is $head, $n commits after the base commit $base; only one SWE-bench" \
            "setup commit may follow it" >&2
        exit 1
    fi
    parents=$(git rev-parse "$head^@")
    message=$(git log -1 --format=%B "$head")
    author=$(git log -1 --format=%ae "$head")
    committer=$(git log -1 --format=%ce "$head")
    setup=yes
    [ "$parents" = "$base" ] || setup=no
    [ "$message" = "SWE-bench" ] || setup=no
    case "$author" in setup@swebench.com|setup@swebench.config) ;; *) setup=no ;; esac
    case "$committer" in setup@swebench.com|setup@swebench.config) ;; *) setup=no ;; esac
    if [ "$setup" != yes ]; then
        echo "HEAD is $head, after the base commit $base, and is not the SWE-bench setup" \
            "commit (author $author, committer $committer)" >&2
        exit 1
    fi
    shift
    # By content: a mode-only change (some images make every file executable) is kept.
    for f in "$@"; do
        before=$(git rev-parse --quiet --verify "$base:$f" || true)
        after=$(git rev-parse --quiet --verify "$head:$f" || true)
        if [ "$before" != "$after" ]; then
            echo "the SWE-bench setup commit $head changes $f, which the task's patches" \
                "touch" >&2
            exit 1
        fi
    done
fi
for r in $(git remote); do git remote remove "$r"; done
git worktree prune
git update-ref --no-deref HEAD "$head"
git for-each-ref --format='%(refname)' | while read -r ref; do git update-ref -d "$ref"; done
gitdir=$(git rev-parse --git-dir)
rm -f "$gitdir/ORIG_HEAD" "$gitdir/FETCH_HEAD" "$gitdir/MERGE_HEAD" "$gitdir/CHERRY_PICK_HEAD"
rm -rf "$gitdir/rr-cache"
git reflog expire --expire=now --all
git gc --prune=now --quiet
if [ -n "$(git rev-list --all --not "$head")" ]; then
    echo "commits after $head remain" >&2
    exit 1
fi
last=$(git log --all -1 --format=%H)
if [ "$last" != "$head" ]; then
    echo "git log --all ends at $last, not $head" >&2
    exit 1
fi
"#;

/// Every change in the work tree against `$1`, the testbed's tip before the agent ran, new
/// and binary files included, in a form `git apply` takes whatever the user's git config says.
const DIFF: &str = r#"set -eu
git add -A
git -c core.quotepath=false diff --cached --binary --no-color --no-ext-diff --no-renames \
    --src-prefix=a/ --dst-prefix=b/ "$1"
"#;

/// Stops a timed-out or interrupted agent in its container: SIGTERM to every
/// [`CONTAINER_FUSOR`] process, about 5 seconds' grace, then SIGKILL to every process but
/// PID 1 and this shell.
const KILL_AGENT: &str = r#"for d in /proc/[0-9]*; do
    case "$(tr '\0' ' ' < "$d/cmdline" 2>/dev/null)" in
        "/opt/fusor/fusor "*) kill -TERM "${d#/proc/}" 2>/dev/null || true ;;
    esac
done
sleep 5
kill -KILL -1 2>/dev/null || true
"#;

fn sh(script: &str, args: &[&str]) -> Vec<String> {
    ["sh", "-c", script, "sh"]
        .iter()
        .chain(args)
        .map(|s| (*s).to_owned())
        .collect()
}

/// The agent's prompt for a dataset row: its problem statement and nothing else, no hints
/// and no test patch.
pub fn prompt(row: &Value) -> Result<String, String> {
    row_str(row, "problem_statement").map(str::to_owned)
}

fn row_str<'a>(row: &'a Value, field: &str) -> Result<&'a str, String> {
    row.get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("the dataset row has no string `{field}`"))
}

/// Strips the testbed repo's history back to its tip, which is `base` or the image's setup
/// commit on it (see [`PREPARE_HISTORY`]), with its output appended to `log`. A setup commit
/// that changes any of `protected` is refused. It runs in its own process group and stops when the run is
/// interrupted; the caller tells that apart with [`crate::runner::interrupted`].
pub fn prepare_history(
    tb: &dyn Testbed,
    base: &str,
    protected: &[String],
    log: &Path,
) -> Result<(), String> {
    let args: Vec<&str> = std::iter::once(base)
        .chain(protected.iter().map(String::as_str))
        .collect();
    let cmd = tb.command(&sh(PREPARE_HISTORY, &args), &[], &[]);
    match run_to_files(cmd, log, log, STEP_TIMEOUT) {
        Exit::Exited(Some(0)) => Ok(()),
        Exit::Interrupted => Err("interrupted while preparing the history".into()),
        Exit::TimedOut => Err(format!("preparing the history took over {STEP_TIMEOUT:?}")),
        Exit::SpawnFailed(e) => Err(format!("cannot run git: {e}")),
        Exit::Exited(_) => {
            let text = fs::read_to_string(log).unwrap_or_default();
            let last = text.lines().last().unwrap_or("").trim().to_owned();
            Err(format!("preparing the history failed: {last}"))
        }
    }
}

/// Runs one SWE-bench instance in `tb` and appends its prediction to `predictions`. The
/// row stays unresolved until [`grade_rows`] reads the harness's report.
pub fn run_instance(
    spec: &AgentSpec,
    arm: &str,
    task: &Task,
    row: &Value,
    tb: &mut dyn Testbed,
    logs: &Path,
    predictions: &Path,
) -> ResultRow {
    let mut r = spec.row(&task.id, arm);
    let TaskKind::Swebench(s) = &task.kind else {
        failed_before_agent(&mut r, "not_a_swebench_task");
        return r;
    };
    if let Err(e) = fs::create_dir_all(logs) {
        eprintln!(
            "fusor-eval: {}: cannot make {}: {e}",
            task.id,
            logs.display()
        );
        failed_before_agent(&mut r, "testbed_failed");
        return r;
    }
    let base = row_str(row, "base_commit").and_then(|b| {
        // A full sha, so it reaches git as a commit and never as an option.
        let sha = matches!(b.len(), 40 | 64) && b.bytes().all(|c| c.is_ascii_hexdigit());
        sha.then_some(b)
            .ok_or_else(|| format!("base_commit {b:?} is not a full commit sha"))
    });
    let (base, prompt) = match (base, prompt(row)) {
        (Ok(b), Ok(p)) => (b.to_owned(), p),
        (Err(e), _) | (_, Err(e)) => {
            eprintln!("fusor-eval: {}: {e}", task.id);
            failed_before_agent(&mut r, "dataset_row_invalid");
            return r;
        }
    };
    // The image's setup commit must not change a file the test patch or the gold patch
    // touches.
    let protected = match (row_str(row, "test_patch"), row_str(row, "patch")) {
        (Ok(test), Ok(gold)) => patch_files(&format!("{test}\n{gold}")),
        (Err(e), _) | (_, Err(e)) => Err(e),
    };
    let protected = match protected {
        Ok(files) => files,
        Err(e) => {
            eprintln!("fusor-eval: {}: {e}", task.id);
            failed_before_agent(&mut r, "dataset_row_invalid");
            return r;
        }
    };
    if let Err(e) = prepare_history(tb, &base, &protected, &logs.join("prepare.log")) {
        eprintln!("fusor-eval: {}: {e}", task.id);
        failed_before_agent(&mut r, failure_class("testbed_failed"));
        return r;
    }
    // The prediction is diffed against the tip the harness applies it to: the base commit,
    // or the image's setup commit after it.
    let tip = match testbed_head(tb) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("fusor-eval: {}: {e}", task.id);
            failed_before_agent(&mut r, failure_class("testbed_failed"));
            return r;
        }
    };
    if !run_agent(spec, tb, &prompt, logs, &mut r) {
        return r;
    }
    let patch_path = logs.join("model.patch");
    let _ = fs::remove_file(&patch_path);
    let diff = run_to_files(
        tb.command(&sh(DIFF, &[&tip]), &[], &[]),
        &patch_path,
        &logs.join("diff.log"),
        STEP_TIMEOUT,
    );
    let patch = match (diff.success(), fs::read(&patch_path)) {
        (true, Ok(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        (_, read) => {
            eprintln!(
                "fusor-eval: {}: cannot diff the testbed: {diff:?} {:?}",
                task.id,
                read.err()
            );
            r.error_class = Some(failure_class("diff_failed").into());
            return r;
        }
    };
    let line = json!({
        "instance_id": s.instance_id,
        "model_name_or_path": crate::runner::model_name(arm),
        "model_patch": patch,
    });
    let appended = OpenOptions::new()
        .create(true)
        .append(true)
        .open(predictions)
        .and_then(|mut f| writeln!(f, "{line}"));
    if let Err(e) = appended {
        eprintln!("fusor-eval: {}: cannot write the prediction: {e}", task.id);
        r.error_class = Some("diff_failed".into());
    }
    r
}

/// The full sha of the testbed's `HEAD`.
fn testbed_head(tb: &dyn Testbed) -> Result<String, String> {
    let argv: Vec<String> = ["git", "rev-parse", "--verify", "HEAD^{commit}"]
        .map(str::to_owned)
        .into();
    let out = tb
        .command(&argv, &[], &[])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run git: {e}"))?;
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let full = matches!(sha.len(), 40 | 64) && sha.bytes().all(|c| c.is_ascii_hexdigit());
    if out.status.success() && full {
        Ok(sha)
    } else {
        Err(format!("cannot read the testbed's HEAD: {:?}", out.status))
    }
}

/// The paths a git patch changes, before and after. Fails rather than guess: a header it
/// cannot read unambiguously is an error, so no protected file is silently dropped.
///
/// A `diff --git a/X b/X` header names one path; a path holding ` b/` is read by requiring
/// both sides to be equal, and more than one way to split is an error. A header whose sides
/// differ is a rename or copy, read from its `rename from`/`rename to` (or `copy`) lines,
/// which must match the header exactly. Quoted paths are an error.
pub fn patch_files(patch: &str) -> Result<Vec<String>, String> {
    let lines: Vec<&str> = patch.lines().collect();
    let mut files: Vec<String> = Vec::new();
    let mut add = |f: &str| {
        if !files.iter().any(|x| x == f) {
            files.push(f.to_owned());
        }
    };
    for (i, line) in lines.iter().enumerate() {
        let Some(rest) = line.strip_prefix("diff --git ") else {
            continue;
        };
        let bad = || format!("cannot read the patch header {line:?}");
        let sides = rest.strip_prefix("a/").ok_or_else(bad)?;
        let same: Vec<&str> = sides
            .match_indices(" b/")
            .map(|(at, _)| (&sides[..at], &sides[at + 3..]))
            .filter(|(a, b)| a == b)
            .map(|(a, _)| a)
            .collect();
        match same.as_slice() {
            [path] => add(path),
            [] => {
                // A rename or copy: its extended headers, before the hunks, name both paths.
                let headers = lines[i + 1..]
                    .iter()
                    .take_while(|l| !l.starts_with("diff --git ") && !l.starts_with("--- "));
                let (mut from, mut to) = (None, None);
                for h in headers {
                    for kind in ["rename", "copy"] {
                        if let Some(f) = h.strip_prefix(&format!("{kind} from ")) {
                            from = Some(f);
                        }
                        if let Some(t) = h.strip_prefix(&format!("{kind} to ")) {
                            to = Some(t);
                        }
                    }
                }
                match (from, to) {
                    (Some(f), Some(t)) if format!("{f} b/{t}") == sides => {
                        add(f);
                        add(t);
                    }
                    _ => return Err(bad()),
                }
            }
            _ => return Err(bad()),
        }
    }
    Ok(files)
}

/// A SWE-bench instance's prebuilt image, running with the Linux `fusor` build mounted.
pub struct DockerTestbed {
    container: String,
    host: BTreeMap<String, String>,
}

/// The `docker run` arguments for a testbed. `--init` gives the container a PID 1 that reaps
/// orphans: Fusor's process guards are orphaned on purpose (they are double-forked so that
/// init reaps them), and under `sleep infinity` as PID 1 they would stay zombies, and every
/// group kill would wait out its full grace period.
fn run_args(image: &str, platform: Option<&str>, src: &str, name: &str) -> Vec<String> {
    let mut args: Vec<String> = ["run", "-d", "--init", "--name", name]
        .map(String::from)
        .to_vec();
    if let Some(p) = platform {
        args.extend(["--platform".into(), p.into()]);
    }
    args.push("--mount".into());
    args.push(format!(
        "type=bind,src={src},dst={CONTAINER_FUSOR},readonly"
    ));
    args.extend(["--entrypoint", "sleep", image, "infinity"].map(String::from));
    args
}

impl DockerTestbed {
    /// Starts `image` as container `name`, idle, with `fusor_bin` mounted read-only at
    /// [`CONTAINER_FUSOR`].
    pub fn start(
        image: &str,
        platform: Option<&str>,
        fusor_bin: &Path,
        name: &str,
    ) -> Result<Self, String> {
        let bin = fs::canonicalize(fusor_bin)
            .map_err(|e| format!("cannot find {}: {e}", fusor_bin.display()))?;
        let host = crate::runner::host_env();
        let mut cmd = docker(&host);
        let src = bin.to_string_lossy();
        if src.contains(',') {
            return Err(format!("{src} cannot be mounted: its path holds a ','"));
        }
        cmd.args(run_args(image, platform, &src, name));
        // From here the container may exist, so dropping the testbed removes it.
        let tb = Self {
            container: name.to_owned(),
            host,
        };
        let out = cmd
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("cannot run docker: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "cannot start {image}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(tb)
    }
}

/// `cmd` in its own process group, so a further Ctrl-C at the terminal does not kill the
/// cleanup it does.
fn cleanup(mut cmd: Command) -> Command {
    cmd.process_group(0);
    cmd
}

/// `docker` with the scrubbed host environment.
fn docker(host: &BTreeMap<String, String>) -> Command {
    let mut cmd = Command::new("docker");
    cmd.env_clear().envs(child_env(host));
    cmd
}

impl Testbed for DockerTestbed {
    fn command(&self, argv: &[String], env: &[(String, String)], pass: &[&str]) -> Command {
        let mut cmd = docker(&self.host);
        cmd.args(["exec", "-i", "-w", TESTBED_DIR]);
        for (k, v) in env {
            cmd.arg("-e").arg(format!("{k}={v}"));
        }
        for name in pass {
            // `-e NAME` takes the value from docker's own environment, not the command line.
            if let Some(v) = self.host.get(*name) {
                cmd.args(["-e", name]).env(name, v);
            }
        }
        cmd.arg(&self.container).args(argv);
        cmd
    }

    fn install_home(&mut self, profile: &[u8]) -> io::Result<Vec<(String, String)>> {
        let fusor = format!("{CONTAINER_HOME}/fusor");
        let claude = format!("{CONTAINER_HOME}/claude");
        let script = format!(
            "umask 077 && rm -rf {CONTAINER_HOME} && mkdir -p {fusor} {claude} \
             && cat > {fusor}/settings.json"
        );
        let mut child = self
            .command(&sh(&script, &[]), &[], &[])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .expect("stdin is piped")
            .write_all(profile)?;
        let out = child.wait_with_output()?;
        if !out.status.success() {
            return Err(io::Error::other(format!(
                "cannot write the settings in the container: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(home_vars(&fusor, &claude))
    }

    fn save_home(&self, dest: &Path) -> io::Result<()> {
        let status = cleanup(docker(&self.host))
            .args(["cp", &format!("{}:{CONTAINER_HOME}/fusor", self.container)])
            .arg(dest)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other("docker cp failed"))
        }
    }

    fn kill_leftovers(&self) {
        // SIGTERM to the agent, so it can stop its tools and finish its log; after the grace
        // period, SIGKILL to everything but the container's idle PID 1.
        let _ = cleanup(self.command(&sh(KILL_AGENT, &[]), &[], &[]))
            .stdin(Stdio::null())
            .output();
    }
}

impl Drop for DockerTestbed {
    fn drop(&mut self) {
        let _ = cleanup(docker(&self.host))
            .args(["rm", "-f", "-v", &self.container])
            .stdin(Stdio::null())
            .output();
    }
}

/// The interpreter `python` (from `--python`) with the scrubbed host environment.
fn python(python: &str, host: &BTreeMap<String, String>) -> Command {
    let mut cmd = Command::new(python);
    cmd.env_clear().envs(child_env(host)).stdin(Stdio::null());
    cmd
}

/// Fails unless the installed harness is [`SWEBENCH_VERSION`].
pub fn check_harness_version(
    python_bin: &str,
    host: &BTreeMap<String, String>,
) -> Result<(), String> {
    let out = python(python_bin, host)
        .args([
            "-c",
            "import importlib.metadata as m; print(m.version('swebench'))",
        ])
        .output()
        .map_err(|e| format!("cannot run {python_bin}: {e}"))?;
    let found = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if out.status.success() && found == SWEBENCH_VERSION {
        Ok(())
    } else {
        Err(format!(
            "SWE-bench tasks are graded with swebench=={SWEBENCH_VERSION}; found {:?}. \
             Install it with `pip install swebench=={SWEBENCH_VERSION}`.",
            if found.is_empty() { "none" } else { &found }
        ))
    }
}

/// The dataset rows for `ids`, by instance id, loaded with the harness's own loader.
pub fn load_rows(
    python_bin: &str,
    dataset: &str,
    ids: &[String],
    host: &BTreeMap<String, String>,
) -> Result<HashMap<String, Value>, String> {
    const LOADER: &str = "import json, sys\n\
        from swebench.harness.utils import load_swebench_dataset\n\
        for r in load_swebench_dataset(sys.argv[1], 'test', sys.argv[2:]):\n    \
        print(json.dumps(dict(r)))\n";
    let out = python(python_bin, host)
        .args(["-c", LOADER, dataset])
        .args(ids)
        .output()
        .map_err(|e| format!("cannot run {python_bin}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cannot load {dataset}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let mut rows = HashMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let v: Value = serde_json::from_str(line).map_err(|e| format!("bad dataset row: {e}"))?;
        let id = row_str(&v, "instance_id")?.to_owned();
        rows.insert(id, v);
    }
    Ok(rows)
}

/// Grades `predictions` with the official harness and sets `resolved` on the rows it
/// reports. A row with a prediction the report does not cover gets error class
/// `not_graded`. Removes the run's harness containers afterwards.
#[allow(clippy::too_many_arguments)]
pub fn grade_rows(
    python_bin: &str,
    rows: &mut [ResultRow],
    dataset: &str,
    predictions: &Path,
    run_id: &str,
    model_name: &str,
    out: &Path,
    host: &BTreeMap<String, String>,
) {
    let predicted = predicted_ids(predictions);
    let report = grade(
        python_bin,
        dataset,
        predictions,
        run_id,
        model_name,
        out,
        host,
    );
    remove_run_containers(run_id, host);
    let report = match report {
        Ok(r) => r,
        Err(e) => {
            eprintln!("fusor-eval: grading failed: {e}");
            Value::Null
        }
    };
    apply_swebench_report(rows, &report);
    mark_not_graded(rows, &predicted, &report);
}

/// The instance ids in `predictions`.
pub fn predicted_ids(predictions: &Path) -> Vec<String> {
    fs::read_to_string(predictions)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| v["instance_id"].as_str().map(str::to_owned))
        .collect()
}

/// Gives every row in `predicted` that `report` does not list error class `not_graded`,
/// since its resolved state means nothing. A class it already had moves to its `note`.
pub fn mark_not_graded(rows: &mut [ResultRow], predicted: &[String], report: &Value) {
    let listed = |id: &str| {
        [
            "resolved_ids",
            "unresolved_ids",
            "error_ids",
            "empty_patch_ids",
        ]
        .iter()
        .any(|k| {
            report[*k]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == id))
        })
    };
    for r in rows.iter_mut() {
        if predicted.contains(&r.id) && !listed(&r.id) {
            if let Some(c) = r.error_class.replace("not_graded".into()) {
                r.prior_error_class = Some(c);
            }
            r.resolved = false;
        }
    }
}

/// Runs the harness and reads its report, `<model>.<run_id>.json` in `out`.
fn grade(
    python_bin: &str,
    dataset: &str,
    predictions: &Path,
    run_id: &str,
    model_name: &str,
    out: &Path,
    host: &BTreeMap<String, String>,
) -> Result<Value, String> {
    let log = out.join("logs").join("harness.log");
    let predictions: PathBuf =
        fs::canonicalize(predictions).map_err(|e| format!("cannot find predictions: {e}"))?;
    let mut cmd = python(python_bin, host);
    cmd.args([
        "-m",
        "swebench.harness.run_evaluation",
        "--dataset_name",
        dataset,
    ])
    .arg("--predictions_path")
    .arg(&predictions)
    .args(["--run_id", run_id])
    .current_dir(out);
    // In its own process group, so Ctrl-C reaches the runner, which stops the harness.
    match run_to_files(cmd, &log, &log, HARNESS_TIMEOUT) {
        Exit::Exited(Some(0)) => {}
        Exit::Interrupted => return Err("interrupted while grading".into()),
        Exit::SpawnFailed(e) => return Err(format!("cannot run the harness: {e}")),
        other => {
            return Err(format!(
                "the harness failed ({other:?}); see {}",
                log.display()
            ));
        }
    }
    let report = out.join(format!("{}.{run_id}.json", model_name.replace('/', "__")));
    let text = fs::read_to_string(&report)
        .map_err(|e| format!("cannot read {}: {e}", report.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("bad report {}: {e}", report.display()))
}

/// Removes every container whose name holds `run_id`, volumes included.
fn remove_run_containers(run_id: &str, host: &BTreeMap<String, String>) {
    let Ok(out) = cleanup(docker(host))
        .args(["ps", "-aq", "--filter", &format!("name={run_id}")])
        .stdin(Stdio::null())
        .output()
    else {
        return;
    };
    let ids: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    if !ids.is_empty() {
        let _ = cleanup(docker(host))
            .args(["rm", "-f", "-v"])
            .args(&ids)
            .stdin(Stdio::null())
            .output();
    }
}

#[cfg(test)]
mod run_args_tests {
    use super::*;

    #[test]
    fn testbed_runs_with_an_init_that_reaps_orphans() {
        let args = run_args("img", Some("linux/amd64"), "/bin/fusor", "tb");
        let init = args.iter().position(|a| a == "--init").expect("no --init");
        let image = args.iter().position(|a| a == "img").unwrap();
        assert!(init < image, "{args:?}");
        assert_eq!(&args[image..], ["img", "infinity"]);
    }
}
