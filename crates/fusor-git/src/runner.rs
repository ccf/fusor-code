//! The git runners (Ruling 47). One invocation shape cannot run every git command Fusor needs,
//! so there are three, each with its own environment:
//!
//! - [`HarnessGit`] runs bare-repo plumbing and `fetch` against a harness repo under
//!   `<fusor_dir>/repos/` or `<fusor_dir>/folders/<hash>/`, with no system or global
//!   config and an empty `HOME`.
//! - `BorrowerGit` (in `borrower.rs`, crate-private) runs Spike 17's checkout recipe in a fresh
//!   task directory, with the same isolation, before the directory is handed over.
//! - [`UserGit`] reads the user's repo with its real `HOME`, `XDG_CONFIG_HOME` and system config,
//!   so global settings count, and exposes only plumbing that loads no work tree.
//!
//! Every runner clears the environment except `PATH`, sets `GIT_TERMINAL_PROMPT=0` and passes
//! `-c core.hooksPath=/dev/null -c core.fsmonitor=false`. Errors carry argv and stderr, never
//! environment values.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use fusor_protocol::task::GitSha;

mod config;

/// `-c` hardening every runner passes before the subcommand.
pub(crate) const HARDENING: [&str; 4] = [
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
];

/// A failed or refused git operation.
#[derive(Debug)]
pub enum GitError {
    /// git could not be started.
    Spawn {
        argv: Vec<String>,
        source: io::Error,
    },
    /// git exited unsuccessfully.
    Failed {
        argv: Vec<String>,
        code: Option<i32>,
        stderr: String,
    },
    /// git succeeded but printed something Fusor could not read.
    Output {
        argv: Vec<String>,
        detail: String,
    },
    /// Fusor refused the operation before running it, with the reason.
    Refused(String),
    /// Discovery failed and the project root has no `.git` entry.
    NotAWorkTree(String),
    /// Delegation needs a commit to start from.
    NoCommits(String),
    Io(io::Error),
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GitError::Spawn { argv, source } => {
                write!(f, "could not run git {}: {source}", argv.join(" "))
            }
            GitError::Failed { argv, code, stderr } => {
                let code = code.map_or_else(|| "a signal".to_owned(), |c| c.to_string());
                write!(
                    f,
                    "git {} failed with {code}: {}",
                    argv.join(" "),
                    stderr.trim_end()
                )
            }
            GitError::Output { argv, detail } => {
                write!(f, "git {}: unexpected output: {detail}", argv.join(" "))
            }
            GitError::Refused(reason)
            | GitError::NotAWorkTree(reason)
            | GitError::NoCommits(reason) => f.write_str(reason),
            GitError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for GitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            GitError::Spawn { source, .. } => Some(source),
            GitError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for GitError {
    fn from(e: io::Error) -> Self {
        GitError::Io(e)
    }
}

/// The oldest git Fusor's delegation runs on: `check-attr --source` arrived in 2.40.
pub const MIN_GIT_VERSION: (u32, u32) = (2, 40);

/// Refuses a git older than [`MIN_GIT_VERSION`]. The verdict of the first `git --version`
/// that runs and prints a version is kept for the process; a failure to run it is not, so a
/// transient error is retried next time.
pub(crate) fn require_git_version() -> Result<(), GitError> {
    static VERDICT: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    if let Some(verdict) = VERDICT.get() {
        return verdict.clone().map_err(GitError::Refused);
    }
    let mut cmd = Command::new("git");
    cmd.env_clear().arg("--version");
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    let out = run_checked(cmd, None)?;
    let verdict = VERDICT.get_or_init(|| check_git_version(&String::from_utf8_lossy(&out.stdout)));
    verdict.clone().map_err(GitError::Refused)
}

/// Checks `git --version` output, such as `git version 2.54.0 (Apple Git-157)` or
/// `git version 2.40.0.windows.1`, against [`MIN_GIT_VERSION`].
pub(crate) fn check_git_version(output: &str) -> Result<(), String> {
    let (min_major, min_minor) = MIN_GIT_VERSION;
    let version = output
        .trim()
        .strip_prefix("git version ")
        .and_then(|v| v.split_whitespace().next())
        .unwrap_or("");
    let mut parts = version.split('.').map(|p| p.parse::<u32>());
    let found = match (parts.next(), parts.next()) {
        (Some(Ok(major)), Some(Ok(minor))) => (major, minor),
        _ => {
            return Err(format!(
                "cannot read the git version from {:?}; delegation needs git {min_major}.{min_minor} \
                 or newer",
                output.trim()
            ));
        }
    };
    if found >= MIN_GIT_VERSION {
        Ok(())
    } else {
        Err(format!(
            "git {version} is too old: delegation needs git {min_major}.{min_minor} or newer. \
             Install a newer git (from https://git-scm.com/downloads, or your package manager's \
             backports, such as the git-core PPA on Ubuntu) and put it first on PATH"
        ))
    }
}

/// Whether a config entry is one of [`HARDENING`]'s own values.
fn is_hardening(scope: &str, key: &str, value: &str) -> bool {
    scope == "command"
        && matches!(
            (key, value),
            ("core.hookspath", "/dev/null") | ("core.fsmonitor", "false")
        )
}

/// A git command with a cleared environment (only `PATH` kept), no prompts, the hardening
/// flags, and `cwd` as its working directory.
pub(crate) fn base_command(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(cwd)
        .args(HARDENING);
    cmd
}

/// No system or global config, and an empty `HOME` (Spike 17, "Git's side").
///
/// Also passes [`ISOLATED_HARDENING`]: no transport but local files (so no remote helper,
/// `ssh` or `ext::` command can run) and no signing (so no `gpg` runs). Command-line `-c`
/// values outrank every config file, so repo config cannot undo them.
pub(crate) fn isolate(cmd: &mut Command, empty_home: &Path) {
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", empty_home)
        .args(ISOLATED_HARDENING);
}

/// `-c` hardening for the isolated runners (`HarnessGit`, `BorrowerGit` and the clone).
pub(crate) const ISOLATED_HARDENING: [&str; 16] = [
    "-c",
    "protocol.allow=never",
    "-c",
    "protocol.file.allow=always",
    "-c",
    "commit.gpgSign=false",
    "-c",
    "tag.gpgSign=false",
    "-c",
    "gpg.program=false",
    "-c",
    "gpg.ssh.program=false",
    "-c",
    "gpg.x509.program=false",
    "-c",
    "core.sshCommand=false",
];

fn argv(cmd: &Command) -> Vec<String> {
    cmd.get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// Runs `cmd`, feeding it `stdin`, and returns its output whatever its exit status.
pub(crate) fn output(mut cmd: Command, stdin: Option<&[u8]>) -> Result<Output, GitError> {
    let argv = argv(&cmd);
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|source| GitError::Spawn {
        argv: argv.clone(),
        source,
    })?;
    // Write stdin on its own thread so a large input cannot deadlock against a full stdout pipe.
    let writer = match (stdin, child.stdin.take()) {
        (Some(bytes), Some(mut pipe)) => {
            let bytes = bytes.to_vec();
            Some(std::thread::spawn(move || pipe.write_all(&bytes)))
        }
        _ => None,
    };
    let out = child.wait_with_output().map_err(|source| GitError::Spawn {
        argv: argv.clone(),
        source,
    })?;
    if let Some(w) = writer {
        // A broken pipe means git stopped reading early; its exit status says why.
        match w.join() {
            Ok(Err(e)) if e.kind() != io::ErrorKind::BrokenPipe => return Err(GitError::Io(e)),
            _ => {}
        }
    }
    Ok(out)
}

/// Runs `cmd` and turns a non-zero exit into [`GitError::Failed`].
pub(crate) fn run_checked(cmd: Command, stdin: Option<&[u8]>) -> Result<Output, GitError> {
    let argv = argv(&cmd);
    let out = output(cmd, stdin)?;
    if out.status.success() {
        Ok(out)
    } else {
        Err(failed(argv, &out))
    }
}

pub(crate) fn failed(argv: Vec<String>, out: &Output) -> GitError {
    GitError::Failed {
        argv,
        code: out.status.code(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// stdout as UTF-8 with the trailing newline removed.
pub(crate) fn stdout_line(out: &Output, what: &str) -> Result<String, GitError> {
    String::from_utf8(out.stdout.clone())
        .map(|s| s.trim_end_matches('\n').to_owned())
        .map_err(|_| GitError::Output {
            argv: vec![what.to_owned()],
            detail: "not UTF-8".into(),
        })
}

/// Runs git against one harness repo: `--git-dir=<git_dir>`, no system or global config, an
/// empty `HOME`, and `git_dir` as the working directory.
///
/// Its `run` is crate-private: other crates reach the harness repo only through
/// [`HarnessRepo`](crate::HarnessRepo)'s typed operations, each of which builds its own argv,
/// so no caller can pass an option, refspec or URL that makes git run a program or write
/// outside the harness repo.
///
/// ```compile_fail
/// # fn f(h: &fusor_git::HarnessRepo) {
/// h.git().run(&[std::ffi::OsStr::new("push")], None); // `run` is not public
/// # }
/// ```
///
/// ```compile_fail
/// # fn f(h: &fusor_git::HarnessRepo) {
/// h.git().output(&[std::ffi::OsStr::new("push")], None); // `output` is not public
/// # }
/// ```
///
/// ```compile_fail
/// # fn f(h: &fusor_git::HarnessRepo) {
/// h.git().run_str(&["push"]); // `run_str` is not public
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct HarnessGit {
    git_dir: PathBuf,
    empty_home: PathBuf,
    /// For a private history the path is for display only. All subprocesses
    /// start in this verified directory, even after an ancestor is renamed.
    pub(crate) pinned: Option<std::sync::Arc<crate::walk::Dir>>,
}

impl HarnessGit {
    /// Refuses any `git_dir` that is not a directory directly under `<fusor_dir>/repos/`,
    /// compared by canonical path, so a link out of `repos/` is refused too. Its name must be a
    /// harness repo's (`<hash>.git`) or a temp clone's (`.tmp-*`).
    pub fn new(fusor_dir: &Path, git_dir: &Path) -> Result<HarnessGit, GitError> {
        let repos = fusor_dir.join("repos").canonicalize()?;
        let refuse = || {
            GitError::Refused(format!(
                "{} is not a harness repo under {}",
                git_dir.display(),
                repos.display()
            ))
        };
        let canonical = git_dir.canonicalize().map_err(|_| refuse())?;
        let name = canonical.file_name().and_then(OsStr::to_str).unwrap_or("");
        let named = name.ends_with(".git") || name.starts_with(".tmp-");
        if canonical.parent() != Some(&repos) || !named || !canonical.is_dir() {
            return Err(refuse());
        }
        let empty_home = home_in(&repos)?;
        Ok(HarnessGit {
            git_dir: canonical,
            empty_home,
            pinned: None,
        })
    }

    pub(crate) fn pinned(path: PathBuf, dir: crate::walk::Dir) -> Self {
        Self {
            empty_home: path.with_file_name(".home"),
            git_dir: path,
            pinned: Some(std::sync::Arc::new(dir)),
        }
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// The empty directory every isolated runner uses as `HOME`.
    pub fn empty_home(&self) -> &Path {
        &self.empty_home
    }

    fn command(&self, args: &[&OsStr]) -> Command {
        if let Some(dir) = self.pinned.clone() {
            use std::os::fd::AsRawFd;
            use std::os::unix::process::CommandExt;
            let mut cmd = base_command(Path::new("/"));
            isolate(&mut cmd, Path::new("../.home"));
            // SAFETY: the closure owns the directory for the lifetime of
            // Command. fchdir is async-signal-safe and the fd is CLOEXEC.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::fchdir(dir.as_raw_fd()) == -1 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            cmd.env("GIT_OBJECT_DIRECTORY", "objects")
                .arg("--git-dir=.")
                .args(args);
            return cmd;
        }
        let mut cmd = base_command(&self.git_dir);
        isolate(&mut cmd, &self.empty_home);
        cmd.arg(git_dir_arg(&self.git_dir)).args(args);
        cmd
    }

    /// Runs `git --git-dir=<git_dir> <args>`; a non-zero exit is an error. Crate-private:
    /// callers in this crate pass only argv they built themselves.
    pub(crate) fn run(&self, args: &[&OsStr], stdin: Option<&[u8]>) -> Result<Output, GitError> {
        run_checked(self.command(args), stdin)
    }

    /// As [`HarnessGit::run`], but returns the output whatever the exit status.
    pub(crate) fn output(&self, args: &[&OsStr], stdin: Option<&[u8]>) -> Result<Output, GitError> {
        output(self.command(args), stdin)
    }

    /// Starts `git --git-dir=<git_dir> <args>` with stdin and stderr piped and stdout
    /// discarded, for a caller that streams its input. Crate-private, like `run`.
    pub(crate) fn spawn(
        &self,
        args: &[&OsStr],
        stdout: Stdio,
    ) -> Result<std::process::Child, GitError> {
        let mut cmd = self.command(args);
        let argv = argv(&cmd);
        cmd.stdin(Stdio::piped())
            .stdout(stdout)
            .stderr(Stdio::piped());
        cmd.spawn()
            .map_err(|source| GitError::Spawn { argv, source })
    }

    /// Starts `git --git-dir=<git_dir> <args>` with stdout and stderr piped and no stdin, for
    /// a caller in this crate that reads its output as it comes. Returns the argv too, for
    /// errors. Crate-private, like `run`.
    pub(crate) fn spawn_reader(
        &self,
        args: &[&OsStr],
    ) -> Result<(std::process::Child, Vec<String>), GitError> {
        let mut cmd = self.command(args);
        let argv = argv(&cmd);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = cmd.spawn().map_err(|source| GitError::Spawn {
            argv: argv.clone(),
            source,
        })?;
        Ok((child, argv))
    }

    /// [`HarnessGit::run`] with string arguments, returning trimmed stdout.
    pub(crate) fn run_str(&self, args: &[&str]) -> Result<String, GitError> {
        let args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
        let out = self.run(&args, None)?;
        stdout_line(&out, args.first().map_or("", |a| a.to_str().unwrap_or("")))
    }
}

pub(crate) fn git_dir_arg(dir: &Path) -> OsString {
    let mut a = OsString::from("--git-dir=");
    a.push(dir);
    a
}

/// `<fusor_dir>/repos/.home`, an empty directory used as `HOME` by the isolated runners.
pub(crate) fn empty_home(fusor_dir: &Path) -> io::Result<PathBuf> {
    home_in(&fusor_dir.join("repos"))
}

fn home_in(repos: &Path) -> io::Result<PathBuf> {
    let home = repos.join(".home");
    match std::fs::DirBuilder::new().mode(0o700).create(&home) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    home.canonicalize()
}

/// Where the user's git looks for global and system config. Captured from the process at
/// [`UserRepo::discover`](crate::UserRepo::discover); tests pass an isolated one.
#[derive(Debug, Clone)]
pub struct UserEnv {
    /// `HOME`, `XDG_CONFIG_HOME` and the user's git config variables, as set.
    vars: Vec<(OsString, OsString)>,
}

/// The variables that decide which config the user's own git reads. Everything else, such as
/// `GIT_DIR`, `GIT_WORK_TREE` or `GIT_INDEX_FILE`, is cleared.
const USER_CONFIG_VARS: [&str; 6] = [
    "HOME",
    "XDG_CONFIG_HOME",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_PARAMETERS",
];

impl UserEnv {
    /// The process's `HOME`, `XDG_CONFIG_HOME` and git config variables (`GIT_CONFIG_GLOBAL`,
    /// `GIT_CONFIG_SYSTEM`, `GIT_CONFIG_NOSYSTEM`, `GIT_CONFIG_PARAMETERS` and
    /// `GIT_CONFIG_COUNT` with its keys and values), so Fusor reads the config the user's own
    /// git reads.
    pub fn from_process() -> UserEnv {
        let mut vars: Vec<(OsString, OsString)> = USER_CONFIG_VARS
            .iter()
            .filter_map(|k| std::env::var_os(k).map(|v| (OsString::from(k), v)))
            .collect();
        if let Some(count) = std::env::var_os("GIT_CONFIG_COUNT") {
            let n = count
                .to_str()
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);
            vars.push(("GIT_CONFIG_COUNT".into(), count));
            for i in 0..n {
                for k in [
                    format!("GIT_CONFIG_KEY_{i}"),
                    format!("GIT_CONFIG_VALUE_{i}"),
                ] {
                    if let Some(v) = std::env::var_os(&k) {
                        vars.push((k.into(), v));
                    }
                }
            }
        }
        UserEnv { vars }
    }

    /// `home` as `HOME`, no `XDG_CONFIG_HOME` and no system config, for tests.
    #[cfg(any(test, feature = "test-util"))]
    pub fn isolated(home: &Path) -> UserEnv {
        UserEnv {
            vars: vec![
                ("HOME".into(), home.as_os_str().to_owned()),
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ],
        }
    }

    fn var(&self, key: &str) -> Option<&OsStr> {
        self.vars
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_os_str())
    }

    pub(crate) fn home(&self) -> Option<&Path> {
        self.var("HOME").map(Path::new)
    }

    /// `XDG_CONFIG_HOME`, ignored when relative, as the XDG spec says.
    pub(crate) fn xdg_config_home(&self) -> Option<&Path> {
        self.var("XDG_CONFIG_HOME")
            .map(Path::new)
            .filter(|p| p.is_absolute())
    }

    fn apply(&self, cmd: &mut Command) {
        cmd.envs(self.vars.iter().map(|(k, v)| (k, v)))
            .env("GIT_NO_LAZY_FETCH", "1");
    }

    /// Outside a repository, Git still reads the person's global and system config.
    pub(crate) fn folder_config(
        &self,
        root: &Path,
        key: &str,
        ty: &str,
    ) -> Result<Option<String>, GitError> {
        let mut cmd = base_command(root);
        self.apply(&mut cmd);
        cmd.arg("config");
        config_get(cmd, key, Some(ty))
    }
}

fn config_get(mut cmd: Command, key: &str, ty: Option<&str>) -> Result<Option<String>, GitError> {
    if let Some(ty) = ty {
        cmd.arg(format!("--type={ty}"));
    }
    // A configured pathname may itself end in a newline.
    cmd.args(["--null", "--get", key]);
    let argv = argv(&cmd);
    let mut out = output(cmd, None)?;
    match out.status.code() {
        Some(0) if out.stdout.pop() == Some(0) => {
            String::from_utf8(out.stdout)
                .map(Some)
                .map_err(|_| GitError::Output {
                    argv,
                    detail: "not UTF-8".into(),
                })
        }
        Some(1) if out.stdout.is_empty() => Ok(None),
        _ => Err(failed(argv, &out)),
    }
}

/// Reads the user's repo. Keeps the user's `HOME`, `XDG_CONFIG_HOME` and system config, so
/// global settings count (rule 4, R4-2), passes `--git-dir=<git_dir>` and never `--work-tree`,
/// and runs from `git_dir`. It exposes only the plumbing the Global Constraints allow; none of
/// it loads, reads or writes the work tree or the index.
#[derive(Debug, Clone)]
pub struct UserGit {
    git_dir: PathBuf,
    folder: Option<PathBuf>,
    env: UserEnv,
}

impl UserGit {
    pub(crate) fn new(git_dir: PathBuf, env: UserEnv) -> UserGit {
        UserGit {
            git_dir,
            env,
            folder: None,
        }
    }

    /// No metadata exists. Resolve global and system configuration in the
    /// live folder and keep repository-specific commands tied to its .git.
    pub(crate) fn folder(root: &Path, env: UserEnv) -> UserGit {
        UserGit {
            git_dir: root.join(".git"),
            env,
            folder: Some(root.to_owned()),
        }
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    pub(crate) fn env(&self) -> &UserEnv {
        &self.env
    }

    /// The command used before the git dir is known: `rev-parse` discovery from `cwd`.
    pub(crate) fn discovery(env: &UserEnv, cwd: &Path, args: &[&str]) -> Result<String, GitError> {
        #[cfg(any(test, feature = "test-util"))]
        crate::land::DISCOVERIES.with(|n| n.set(n.get() + 1));
        let mut cmd = base_command(cwd);
        env.apply(&mut cmd);
        cmd.arg("rev-parse").args(args);
        let out = run_checked(cmd, None)?;
        stdout_line(&out, "rev-parse")
    }

    fn command(&self, sub: &str) -> Command {
        if sub == "config"
            && let Some(root) = &self.folder
        {
            let mut cmd = base_command(root);
            self.env.apply(&mut cmd);
            cmd.arg(sub);
            return cmd;
        }
        let mut cmd = base_command(&self.git_dir);
        self.env.apply(&mut cmd);
        cmd.arg(git_dir_arg(&self.git_dir)).arg(sub);
        cmd
    }

    /// `git rev-parse <args>`, trimmed stdout.
    pub fn rev_parse(&self, args: &[&str]) -> Result<String, GitError> {
        let mut cmd = self.command("rev-parse");
        cmd.args(args);
        stdout_line(&run_checked(cmd, None)?, "rev-parse")
    }

    /// `git symbolic-ref -q HEAD`: `None` when `HEAD` is detached.
    pub fn symbolic_head(&self) -> Result<Option<String>, GitError> {
        self.symbolic_ref("HEAD", true)
    }

    pub(crate) fn symbolic_ref(
        &self,
        name: &str,
        recursive: bool,
    ) -> Result<Option<String>, GitError> {
        let mut cmd = self.command("symbolic-ref");
        cmd.arg("-q");
        if !recursive {
            cmd.arg("--no-recurse");
        }
        cmd.args(["--", name]);
        let argv = argv(&cmd);
        let out = output(cmd, None)?;
        match out.status.code() {
            Some(0) => Ok(Some(stdout_line(&out, "symbolic-ref")?)),
            Some(1) => Ok(None),
            _ => Err(failed(argv, &out)),
        }
    }

    /// Check the direct target, without following a second symbolic ref. A broken
    /// object, a malformed ref or an error reading the ref store is not absence.
    pub(crate) fn unborn_branch(&self, common_dir: &Path) -> Result<String, GitError> {
        let mut cmd = self.command("symbolic-ref");
        cmd.args(["--no-recurse", "HEAD"]);
        let branch = stdout_line(&run_checked(cmd, None)?, "symbolic-ref")?;
        let mut check = self.command("check-ref-format");
        check.arg(&branch);
        if !branch.starts_with("refs/heads/") || !output(check, None)?.status.success() {
            return Err(GitError::Refused(
                "HEAD does not name a valid branch".into(),
            ));
        }
        // show-ref --exists distinguishes a missing ref (2) from a failed lookup (1).
        // Git 2.40-2.42 has only --verify, which also calls a broken loose ref missing.
        let mut show = self.command("show-ref");
        show.args(["--exists", &branch]);
        let out = output(show, None)?;
        let missing = match out.status.code() {
            Some(2) => true,
            Some(129) => {
                let mut verify = self.command("show-ref");
                verify.args(["--verify", "--quiet", "--", &branch]);
                output(verify, None)?.status.code() == Some(1)
            }
            _ => false,
        };
        if !missing
            || !matches!(common_dir.join(&branch).symlink_metadata(),
            Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            return Err(GitError::Refused(
                "cannot verify that the branch is absent".into(),
            ));
        }
        Ok(branch)
    }

    /// `git config [--type=<ty>] --null --get <key>`: `None` when unset. The value is the last one
    /// git finds across system, global, repo and worktree config. For `core.hooksPath` and
    /// `core.fsmonitor` that is the runner's own `-c` value; read those with
    /// [`UserGit::config_get_regexp`], which leaves those values out.
    pub fn config_get(&self, key: &str, ty: Option<&str>) -> Result<Option<String>, GitError> {
        config_get(self.command("config"), key, ty)
    }

    /// `git config --null --show-scope --get-regexp <regex>` as `(scope, key, value)`, leaving
    /// out the runner's own `-c` hardening values but keeping the user's own command-scope
    /// settings (from `GIT_CONFIG_COUNT` or `GIT_CONFIG_PARAMETERS`).
    pub fn config_get_regexp(
        &self,
        regex: &str,
    ) -> Result<Vec<(String, String, String)>, GitError> {
        let mut cmd = self.command("config");
        cmd.args(["--null", "--show-scope", "--get-regexp", regex]);
        let argv = argv(&cmd);
        let out = output(cmd, None)?;
        match out.status.code() {
            Some(0) => {}
            Some(1) => return Ok(Vec::new()),
            _ => return Err(failed(argv, &out)),
        }
        let text = String::from_utf8_lossy(&out.stdout);
        let mut fields = text.split('\0');
        let mut entries = Vec::new();
        while let (Some(scope), Some(kv)) = (fields.next(), fields.next()) {
            let (key, value) = kv.split_once('\n').unwrap_or((kv, ""));
            if !is_hardening(scope, key, value) {
                entries.push((scope.to_owned(), key.to_owned(), value.to_owned()));
            }
        }
        Ok(entries)
    }

    /// `git check-attr --source=<source> -z --stdin <attrs>` for `paths`, as
    /// `(path, attribute, value)`. `source` is a commit ID, never a ref the user can move.
    pub fn check_attr(
        &self,
        attrs: &[&str],
        paths: &[PathBuf],
        source: &GitSha,
    ) -> Result<Vec<(PathBuf, String, String)>, GitError> {
        check_attr_with(self.check_attr_command(attrs, source), paths)
    }

    /// `git check-attr --source=<source> -z --stdin <attrs>`, with `GIT_NO_LAZY_FETCH=1` so a
    /// partial clone never fetches a missing attributes blob from its promisor remote.
    pub(crate) fn check_attr_command(&self, attrs: &[&str], source: &GitSha) -> Command {
        let mut cmd = self.command("check-attr");
        attr_args(&mut cmd, attrs, source);
        cmd
    }

    /// A running `git check-attr --source=<source> -z --stdin <attrs>` that answers one path
    /// at a time, for a caller that learns its paths as it goes (the snapshot walk's new files).
    pub fn attr_checker(&self, attrs: &[&str], source: &GitSha) -> Result<AttrChecker, GitError> {
        AttrChecker::spawn(self.check_attr_command(attrs, source), attrs.len())
    }

    /// `git count-objects -v`: the loose and packed object sizes in bytes (`size` plus
    /// `size-pack`, which git reports in KiB).
    pub fn object_bytes(&self) -> Result<u64, GitError> {
        let mut cmd = self.command("count-objects");
        cmd.arg("-v");
        let out = stdout_line(&run_checked(cmd, None)?, "count-objects")?;
        let mut kib = 0u64;
        for line in out.lines() {
            if let Some(v) = line
                .strip_prefix("size: ")
                .or_else(|| line.strip_prefix("size-pack: "))
            {
                kib += v.trim().parse::<u64>().map_err(|_| GitError::Output {
                    argv: vec!["count-objects".into(), "-v".into()],
                    detail: line.to_owned(),
                })?;
            }
        }
        Ok(kib * 1024)
    }
}

/// The `check-attr` arguments: `--source=<source> -z --stdin <attrs>`, and
/// `GIT_NO_LAZY_FETCH=1`.
fn attr_args(cmd: &mut Command, attrs: &[&str], source: &GitSha) {
    cmd.arg(format!("--source={source}"))
        .args(["-z", "--stdin"])
        .args(attrs)
        .env("GIT_NO_LAZY_FETCH", "1");
}

/// Runs a `check-attr -z --stdin` command over `paths`, as `(path, attribute, value)`.
fn check_attr_with(
    cmd: Command,
    paths: &[PathBuf],
) -> Result<Vec<(PathBuf, String, String)>, GitError> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let mut input = Vec::new();
    for p in paths {
        input.extend_from_slice(p.as_os_str().as_bytes());
        input.push(0);
    }
    let out = run_checked(cmd, Some(&input))?;
    let mut fields = out.stdout.split(|b| *b == 0);
    let mut result = Vec::new();
    while let (Some(path), Some(attr), Some(value)) = (fields.next(), fields.next(), fields.next())
    {
        result.push((
            PathBuf::from(OsString::from_vec(path.to_vec())),
            String::from_utf8_lossy(attr).into_owned(),
            String::from_utf8_lossy(value).into_owned(),
        ));
    }
    Ok(result)
}

impl HarnessGit {
    /// `git --git-dir=<harness> check-attr --source=<source> -z --stdin <attrs>` for `paths`:
    /// the attributes at a harness commit, such as a task's base, with the harness repo's
    /// `info/attributes` (copied from the user's at feed) and `global` as its
    /// `core.attributesFile`.
    pub fn check_attr(
        &self,
        attrs: &[&str],
        paths: &[PathBuf],
        source: &GitSha,
        global: &Path,
    ) -> Result<Vec<(PathBuf, String, String)>, GitError> {
        check_attr_with(self.check_attr_command(attrs, source, global), paths)
    }

    /// `check-attr` with `global`, a copy of the user's global attributes file, as its
    /// `core.attributesFile`, so it ranks below every `.gitattributes` as in git (review N3).
    fn check_attr_command(&self, attrs: &[&str], source: &GitSha, global: &Path) -> Command {
        let mut setting = std::ffi::OsString::from("core.attributesFile=");
        setting.push(global);
        let mut cmd = self.command(&[OsStr::new("-c"), &setting, OsStr::new("check-attr")]);
        attr_args(&mut cmd, attrs, source);
        cmd
    }

    /// As [`UserGit::attr_checker`], at a harness commit, with `global` as its
    /// `core.attributesFile`.
    pub fn attr_checker(
        &self,
        attrs: &[&str],
        source: &GitSha,
        global: &Path,
    ) -> Result<AttrChecker, GitError> {
        AttrChecker::spawn(self.check_attr_command(attrs, source, global), attrs.len())
    }
}

/// A running `git check-attr --stdin` (see [`UserGit::attr_checker`]). Dropping it closes its
/// input and reaps it.
pub struct AttrChecker {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    stdout: Option<std::io::BufReader<std::process::ChildStdout>>,
    n_attrs: usize,
}

impl AttrChecker {
    /// Starts `cmd`, a `check-attr -z --stdin` asking for `n_attrs` attributes. `GIT_FLUSH=1`
    /// makes git answer each path as soon as it is read.
    fn spawn(mut cmd: Command, n_attrs: usize) -> Result<AttrChecker, GitError> {
        cmd.env("GIT_FLUSH", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let argv = vec!["check-attr".to_owned(), "--stdin".to_owned()];
        let mut child = cmd
            .spawn()
            .map_err(|source| GitError::Spawn { argv, source })?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().map(std::io::BufReader::new);
        Ok(AttrChecker {
            child,
            stdin,
            stdout,
            n_attrs,
        })
    }

    /// The attributes of `path`, as `(attribute, value)` for each attribute asked for.
    pub fn check(&mut self, path: &Path) -> Result<Vec<(String, String)>, GitError> {
        use std::io::BufRead;
        use std::os::unix::ffi::OsStrExt;
        let bad = |detail: String| GitError::Output {
            argv: vec!["check-attr".into(), "--stdin".into()],
            detail,
        };
        let (Some(input), Some(output)) = (self.stdin.as_mut(), self.stdout.as_mut()) else {
            return Err(bad("the process has stopped".into()));
        };
        let mut line = path.as_os_str().as_bytes().to_vec();
        line.push(0);
        input.write_all(&line)?;
        input.flush()?;
        let mut out = Vec::with_capacity(self.n_attrs);
        for _ in 0..self.n_attrs {
            let mut field = |what: &str| -> Result<Vec<u8>, GitError> {
                let mut buf = Vec::new();
                output.read_until(0, &mut buf)?;
                if buf.pop() != Some(0) {
                    return Err(bad(format!("check-attr stopped before the {what}")));
                }
                Ok(buf)
            };
            let echoed = field("path")?;
            if echoed != path.as_os_str().as_bytes() {
                return Err(bad(String::from_utf8_lossy(&echoed).into_owned()));
            }
            let attr = String::from_utf8_lossy(&field("attribute")?).into_owned();
            let value = String::from_utf8_lossy(&field("value")?).into_owned();
            out.push((attr, value));
        }
        Ok(out)
    }
}

impl Drop for AttrChecker {
    fn drop(&mut self) {
        drop(self.stdin.take());
        drop(self.stdout.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::check_git_version;

    #[test]
    fn config_lookup_uses_status_and_nul_output_even_when_git_warns() {
        let get = |response| {
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", response]);
            super::config_get(cmd, "core.excludesFile", Some("path"))
        };
        let set = get("echo warning >&2; printf 'path\\0'").unwrap();
        assert_eq!(set.as_deref(), Some("path"));
        assert_eq!(get("echo warning >&2; exit 1").unwrap(), None);
        assert!(get("echo error >&2; exit 128").is_err());
        assert!(get("echo unframed").is_err());
    }

    #[test]
    fn check_attr_never_fetches_lazily() {
        // A partial clone would fetch missing .gitattributes blobs from its promisor remote.
        let tmp = tempfile::tempdir().unwrap();
        let git = super::UserGit::new(
            tmp.path().join(".git"),
            super::UserEnv::isolated(tmp.path()),
        );
        let source = fusor_protocol::task::GitSha::parse(&"a".repeat(40)).unwrap();
        let cmd = git.check_attr_command(&["filter"], &source);
        let lazy = cmd
            .get_envs()
            .find(|(k, _)| *k == std::ffi::OsStr::new("GIT_NO_LAZY_FETCH"))
            .and_then(|(_, v)| v);
        assert_eq!(lazy, Some(std::ffi::OsStr::new("1")));
        let args: Vec<_> = cmd.get_args().collect();
        assert!(args.contains(&std::ffi::OsStr::new("--stdin")), "{args:?}");
    }

    #[test]
    fn git_version_parses_each_vendor_form() {
        for ok in [
            "git version 2.54.0 (Apple Git-157)\n",
            "git version 2.40.0.windows.1",
            "git version 2.41.0 (Apple Git-146)",
            "git version 2.40.0",
            "git version 3.0.0",
        ] {
            assert!(check_git_version(ok).is_ok(), "{ok}");
        }
        for old in [
            "git version 2.39.5",
            "git version 2.34.1",
            "git version 1.99.0",
        ] {
            let msg = check_git_version(old).unwrap_err();
            assert!(msg.contains("2.40") && msg.contains("too old"), "{msg}");
        }
        assert!(check_git_version("hub version 1").is_err());
        assert!(check_git_version("").is_err());
    }
}
