//! Terminal ownership between process start and each interactive chat.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fusor_tui::Input;
use fusor_tui::ask::{Answer, Question, ask};
use rustix::termios::{
    LocalModes, OptionalActions, QueueSelector, SpecialCodeIndex, Termios, tcflush, tcgetattr,
    tcsetattr,
};
use tokio::signal::unix::{SignalKind, signal};

use crate::exit;

/// Wait for a complete line in cooked mode. Leave it queued for the real
/// input drain. A timeout fails the test instead of releasing the hold.
#[cfg(all(feature = "test-rig", debug_assertions))]
pub(crate) fn rig_wait(switch: &str, stage: &str) {
    if std::env::var_os(switch).is_some() {
        eprintln!("[rig {stage}]");
        assert!(fusor_tools::poll_input(&io::stdin(), std::time::Duration::from_secs(60)).unwrap());
    }
}

/// One per interactive process, including across /clear and /resume.
pub(crate) struct Prechat {
    signals: Signals,
    pub folder: Option<crate::first_run::Folder>,
    pub models: Option<crate::launch_plan::Answered>,
    /// Whether the chat being launched is this process's first. The chat's loop sets it.
    pub first_chat: bool,
    /// True only when the program was invoked with no arguments.
    pub bare: bool,
}

/// An unattended launch has no asker.
pub(crate) struct Asker<'a> {
    pub pre: &'a mut Prechat,
    pub input: &'a mut Input,
}

#[derive(Clone)]
struct Signals {
    armed: Arc<AtomicBool>,
    saved: Termios,
}

impl Signals {
    // A hidden prompt can turn echo off without ever entering raw mode.
    fn restore(&self) -> io::Result<()> {
        tcsetattr(io::stdin(), OptionalActions::Now, &self.saved)?;
        Ok(())
    }
}

impl Prechat {
    /// Register the signals before returning. Tokio keeps its handlers installed,
    /// so there must be a listener even between prompts and during blocking work.
    /// A hangup while a chat owns the terminal is passed on as the termination signal,
    /// so the chat ends the way SIGTERM ends it.
    pub(crate) fn new() -> io::Result<Self> {
        let signals = Signals {
            armed: Arc::new(AtomicBool::new(true)),
            saved: tcgetattr(io::stdin())?,
        };
        let mut int = signal(SignalKind::interrupt())?;
        let mut term = signal(SignalKind::terminate())?;
        let mut hup = signal(SignalKind::hangup())?;
        let listener = signals.clone();
        tokio::spawn(async move {
            loop {
                // A shell reports a death by signal as 128 plus the signal's number.
                let code = tokio::select! {
                    _ = int.recv() => i32::from(exit::INTERRUPTED),
                    _ = term.recv() => i32::from(exit::INTERRUPTED),
                    _ = hup.recv() => 128 + 1,
                };
                if listener.armed.load(Ordering::Acquire) {
                    // The rig holds the listener here, so a launch that should end by
                    // itself after Ctrl+C at a prompt is seen to print nothing more.
                    #[cfg(all(feature = "test-rig", debug_assertions))]
                    if let Some(ms) = std::env::var("FUSOR_RIG_HOLD_AT_SIGNAL_MS")
                        .ok()
                        .and_then(|s| s.parse().ok())
                    {
                        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                    }
                    fusor_tui::restore_terminal();
                    let _ = listener.restore();
                    std::process::exit(code);
                }
                // Only this listener hears a hangup, and tokio's handler has replaced
                // the default action for good. The chat's own handler takes SIGTERM.
                if code == 128 + 1 {
                    let me = rustix::process::getpid();
                    let _ = rustix::process::kill_process(me, rustix::process::Signal::TERM);
                }
            }
        });
        Ok(Self {
            signals,
            folder: None,
            models: None,
            first_chat: true,
            bare: false,
        })
    }

    pub(crate) async fn ask(&mut self, question: Question, input: &mut Input) -> Answer {
        ask(question, input).await.unwrap_or_else(|e| {
            eprintln!("fusor: cannot ask the question: {e}");
            Answer::Interrupt
        })
    }

    /// Stop the terminal showing what is typed, and stop Ctrl+Z, Ctrl+Y and Ctrl+\ from
    /// suspending or killing the launch with a key half typed. Ctrl+C still reaches the
    /// listener. This is called before a question that can lead to a key prompt, so that
    /// leaving the question's raw mode returns to these settings and echo is never on
    /// between that answer and the prompt. `cooked`, `show_typing` and the listener each
    /// put the saved settings back.
    pub(crate) fn hide_typing(&self) -> io::Result<()> {
        // What a terminal takes as "no key does this".
        #[cfg(any(target_os = "linux", target_os = "android"))]
        const OFF: u8 = 0;
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        const OFF: u8 = 0xff;
        let mut hidden = self.signals.saved.clone();
        hidden
            .local_modes
            .remove(LocalModes::ECHO | LocalModes::ECHONL);
        hidden.special_codes[SpecialCodeIndex::VSUSP] = OFF;
        hidden.special_codes[SpecialCodeIndex::VQUIT] = OFF;
        #[cfg(any(
            target_os = "macos",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly"
        ))]
        {
            hidden.special_codes[SpecialCodeIndex::VDSUSP] = OFF;
        }
        tcsetattr(io::stdin(), OptionalActions::Now, &hidden)?;
        Ok(())
    }

    /// Undo `hide_typing` when no key prompt follows.
    pub(crate) fn show_typing(&self) {
        if let Err(e) = self.signals.restore() {
            eprintln!("fusor: cannot restore the terminal: {e}");
            std::process::exit(i32::from(exit::FAILED));
        }
    }

    /// Discard any extra keystrokes before a cooked prompt. Restore echo even
    /// when the blocking work panics, before propagating the failure.
    pub(crate) async fn cooked<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        self.clear_input();
        let result = tokio::task::spawn_blocking(work).await;
        // Typing during the final check must not reach chat or the shell.
        self.clear_input();
        self.show_typing();
        result.expect("pre-chat work failed")
    }

    pub(crate) fn clear_input(&self) {
        if let Err(e) = tcflush(io::stdin(), QueueSelector::IFlush) {
            let _ = self.signals.restore();
            eprintln!("fusor: cannot clear terminal input: {e}");
            std::process::exit(i32::from(exit::FAILED));
        }
    }

    /// From here the session handles the first signal as cancellation.
    pub(crate) fn hand_over(&self) {
        self.signals.armed.store(false, Ordering::Release);
    }

    pub(crate) fn take_back(&self) {
        self.signals.armed.store(true, Ordering::Release);
    }
}

/// Every way out of the interactive process that returns or unwinds passes here, so no
/// exit leaves echo off or the suspend and quit keys disabled, whichever question or
/// prompt was the last. The listener covers the exits that a signal makes.
impl Drop for Prechat {
    fn drop(&mut self) {
        let _ = self.signals.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::Prechat;
    use std::io::{self, BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    #[tokio::test]
    async fn typing_during_the_last_key_check_is_discarded() {
        const CHILD: &str = "FUSOR_TEST_COOKED";
        if std::env::var_os(CHILD).is_some() {
            let mut pre = Prechat::new().unwrap();
            pre.hide_typing().unwrap();
            pre.cooked(|| {
                // Hold the check until the terminal has queued a complete line.
                println!("checking key");
                assert!(fusor_tools::poll_input(&io::stdin(), Duration::from_secs(5)).unwrap());
            })
            .await;
            assert_eq!(
                rustix::io::ioctl_fionread(io::stdin()).unwrap(),
                0,
                "typed-ahead line would reach chat"
            );
            println!("input cleared");
            return;
        }

        let mut script = Command::new("script");
        let run = r#"exec "$EXE" --exact "$FUSOR_TEST_COOKED" --nocapture"#;
        #[cfg(target_os = "macos")]
        script.args(["-q", "/dev/null", "sh", "-c", run]);
        #[cfg(target_os = "linux")]
        script.args(["-qec", run, "/dev/null"]);
        let mut child = script
            .env("SHELL", "/bin/sh")
            .env("EXE", std::env::current_exe().unwrap())
            .env(CHILD, std::thread::current().name().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = String::new();
        for line in BufReader::new(child.stdout.take().unwrap()).lines() {
            let line = line.unwrap();
            if line.ends_with("checking key") {
                writeln!(child.stdin.as_mut().unwrap(), "typed ahead").unwrap();
            }
            output.push_str(&line);
            output.push('\n');
        }
        assert!(
            child.wait().unwrap().success() && output.contains("input cleared"),
            "{output}"
        );
    }
}
