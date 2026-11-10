//! Bash: runs a command with `/bin/bash -c` in its own session and process group.
//!
//! Timeouts, cancellation and session end signal the command's process group. A process
//! that leaves the group with `setsid` or `setpgid` is not reached; containing that is the
//! OS sandbox's job.

use std::io;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use fusor_protocol::ToolSpec;
use rustix::process::{Pid, Signal, kill_process_group};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;
use tokio::net::unix::pipe;
use tokio::process::{Child, Command};
use tokio::time::{Sleep, sleep};

use crate::cap::{Captured, cap_output};
use crate::env::child_env;
use crate::process::{GRACE, POLL, ProcessGroups, alive, terminate};
use crate::{Tool, ToolCtx, ToolOutput, lock, parse};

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

pub(crate) struct Bash;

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
        match run(
            &input.command,
            Duration::from_millis(timeout_ms),
            ctx,
            &mut notes,
        )
        .await
        {
            Ok(mut out) => {
                if let Some(r) = &out.pointer {
                    ctx.remember_blob(r);
                }
                for note in notes {
                    if !out.content.is_empty() && !out.content.ends_with('\n') {
                        out.content.push('\n');
                    }
                    out.content.push_str(&note);
                }
                out
            }
            Err(e) => ToolOutput::error(format!("Bash: {e}")),
        }
    }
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

    let (reader, writer) = io::pipe()?;
    let mut cmd = Command::new("/bin/bash");
    cmd.arg("-c")
        .arg(script(command, &cwd_file.0))
        .current_dir(&cwd)
        .env_clear()
        .envs(child_env(&ctx.parent_env()))
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .kill_on_drop(true);
    // A new session: its process group id is the shell's pid, as with `process_group(0)`, and
    // it has no controlling terminal, so a read from /dev/tty fails at once instead of
    // stopping the command.
    // SAFETY: setsid is async-signal-safe and touches no memory of the parent.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = cmd.spawn()?;
    // The command holds the pipe's write ends; drop them so end of file comes when the
    // command's processes close theirs.
    drop(cmd);
    let pgid = child
        .id()
        .and_then(|id| Pid::from_raw(id as i32))
        .ok_or_else(|| io::Error::other("the shell has no process id"))?;
    let group = Group::new(ctx.groups.clone(), pgid);
    let mut rx = pipe::Receiver::from_owned_fd(OwnedFd::from(reader))?;

    let mut captured =
        Captured::new(ctx.store.clone(), ctx.lock.clone()).with_limit(ctx.store_limit);
    let mut buf = vec![0u8; READ_BYTES];
    let mut eof = false;
    let mut status: Option<ExitStatus> = None;
    let mut linger: Option<Pin<Box<Sleep>>> = None;
    let deadline = sleep(timeout);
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
    carry_cwd(ctx, &root, &cwd_file.0, notes);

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

    let mut out = cap_output(captured, is_error, ctx.cap_chars, &ctx.store, &ctx.lock);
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
/// project root, and resets to the root otherwise.
fn carry_cwd(ctx: &ToolCtx, root: &Path, cwd_file: &Path, notes: &mut Vec<String>) {
    let Ok(text) = std::fs::read_to_string(cwd_file) else {
        return;
    };
    let Some(line) = text.strip_suffix('\n').filter(|l| !l.is_empty()) else {
        return;
    };
    let new = PathBuf::from(line);
    if new.starts_with(root) {
        *lock(&ctx.cwd) = new;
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

/// A command's process group, registered with the session while it may be running. If the
/// call is dropped before it ends, the group is killed at once.
struct Group {
    groups: Arc<ProcessGroups>,
    pgid: Pid,
    armed: bool,
}

impl Group {
    fn new(groups: Arc<ProcessGroups>, pgid: Pid) -> Self {
        groups.register(pgid);
        Self {
            groups,
            pgid,
            armed: true,
        }
    }

    /// SIGTERM and SIGCONT, up to 2 seconds for the group to exit while reaping the shell,
    /// then SIGKILL.
    async fn kill(&self, child: &mut Child) {
        terminate(&[self.pgid]);
        let end = Instant::now() + GRACE;
        while Instant::now() < end {
            // An exited shell stays a zombie, and keeps the group alive, until reaped.
            let _ = child.try_wait();
            if !alive(self.pgid) {
                return;
            }
            sleep(POLL).await;
        }
        let _ = kill_process_group(self.pgid, Signal::KILL);
        let _ = child.wait().await;
    }

    /// The command has ended and its group has been stopped.
    fn done(mut self) {
        self.armed = false;
        self.groups.unregister(self.pgid);
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        if self.armed {
            let _ = kill_process_group(self.pgid, Signal::KILL);
            self.groups.unregister(self.pgid);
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
