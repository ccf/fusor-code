//! Terminal ownership between process start and each interactive chat.

use std::fs::File;
use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use fusor_tui::ask::{Answer, Question, ask};
use fusor_tui::{Input, in_background, modes};
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};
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
        assert!(fusor_tools::poll_input(&io::stdin(), Duration::from_secs(60)).unwrap());
    }
}

/// Stop here for the time in `switch`, to widen a moment that a test aims at.
#[cfg(all(feature = "test-rig", debug_assertions))]
pub(crate) fn rig_pause(switch: &str, stage: &str) {
    if let Some(ms) = std::env::var(switch).ok().and_then(|s| s.parse().ok()) {
        eprintln!("[rig {stage}]");
        std::thread::sleep(Duration::from_millis(ms));
    }
}

/// Reads the terminal only when there is input. A read in the background stops the process,
/// so one that a signal has continued would stop again before the signal's handler ran.
/// Ctrl+C is an error here, because the password reader would raise the signal too early.
struct WhenTyped(File);

impl Read for WhenTyped {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // An error is for the read to report.
        while let Ok(false) = fusor_tools::poll_input(&io::stdin(), Duration::from_secs(60)) {}
        let n = self.0.read(buf)?;
        if buf[..n].contains(&0x03) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(n)
    }
}

/// Ask `prompt` on the terminal and read one line that is not shown. The reader gets plain
/// files, so it changes no settings: they change here, under the lock, and a signal that is
/// ending the process keeps the prompt from opening and from returning.
pub(crate) fn read_hidden(prompt: &str) -> io::Result<String> {
    struct PutBack<'a>(&'a File, Termios);
    impl Drop for PutBack<'_> {
        fn drop(&mut self) {
            let _modes = modes();
            let _ = tcsetattr(self.0, OptionalActions::Now, &self.1);
        }
    }
    let mut tty = File::options().read(true).write(true).open("/dev/tty")?;
    let config = rpassword::ConfigBuilder::new()
        .input_reader(WhenTyped(tty.try_clone()?))
        .output_writer(tty.try_clone()?)
        .build();
    let found = tcgetattr(&tty)?;
    let mut hidden = found.clone();
    // Ctrl+C is read as a character.
    hidden
        .local_modes
        .remove(LocalModes::ECHO | LocalModes::ECHONL | LocalModes::ICANON | LocalModes::ISIG);
    hidden.special_codes[SpecialCodeIndex::VMIN] = 1;
    hidden.special_codes[SpecialCodeIndex::VTIME] = 0;
    #[cfg(all(feature = "test-rig", debug_assertions))]
    rig_pause("FUSOR_RIG_HOLD_AT_PROMPT_MS", "at prompt");
    let changing = modes();
    tcsetattr(&tty, OptionalActions::Now, &hidden)?;
    drop(changing);
    let put_back = PutBack(&tty, found);
    let read = rpassword::prompt_password_with_config(prompt, config);
    drop(put_back);
    let interrupted = read
        .as_ref()
        .is_err_and(|e| e.kind() == io::ErrorKind::Interrupted && e.raw_os_error().is_none());
    // The Enter or Ctrl+C that ended the line was not shown either.
    if read.is_ok() || interrupted {
        let _ = tty.write_all(b"\n");
    }
    if interrupted {
        // The listener ends the process on this.
        nix::sys::signal::raise(Signal::SIGINT)?;
    }
    read
}

/// Wait, stopped as a shell expects, until this job has the terminal. Before that the
/// terminal's settings are the ones the shell edits its own line with.
fn wait_for_foreground() -> io::Result<()> {
    // A job without a shell to continue it cannot be stopped, so this gives up.
    for _ in 0..10 {
        if !in_background() {
            return Ok(());
        }
        let _ = rustix::process::kill_current_process_group(rustix::process::Signal::TTIN);
        // The signal can land on another thread, a moment later.
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(io::Error::other("another program is using it"))
}

/// One per interactive process, including across /clear and /resume.
pub(crate) struct Prechat {
    signals: Signals,
    pub folder: Option<crate::first_run::Folder>,
    pub models: crate::held::Held,
    /// Whether the chat being launched is this process's first. The chat's loop sets it.
    pub first_chat: bool,
    pub starts: fusor_tui::StartHistory,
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
    /// End by the signal itself instead of an exit code.
    by_signal: Arc<AtomicBool>,
    /// Whether `hide_typing` is in force.
    hidden: Arc<AtomicBool>,
    saved: Termios,
}

impl Signals {
    // A hidden prompt can turn echo off without ever entering raw mode.
    fn restore(&self) -> io::Result<()> {
        tcsetattr(io::stdin(), OptionalActions::Now, &self.saved)?;
        Ok(())
    }

    /// End the process inside the signal's handler when it is a background job. The terminal
    /// is the shell's then, so there is nothing to restore. The listener would be too late:
    /// continued only for this signal, the process stops again at its next read.
    fn end_in_background(&self, signal: SignalKind, code: i32) -> io::Result<()> {
        let (armed, by_signal) = (self.armed.clone(), self.by_signal.clone());
        let signal = signal.as_raw_value();
        let end = move || {
            if armed.load(Ordering::Acquire) && in_background() {
                if by_signal.load(Ordering::Acquire) {
                    let _ = signal_hook::low_level::emulate_default_handler(signal);
                }
                signal_hook::low_level::exit(code);
            }
        };
        // SAFETY: `end` only loads atomics and makes system calls that are allowed in a
        // signal handler. It takes no lock and allocates nothing.
        unsafe { signal_hook::low_level::register(signal, end) }?;
        Ok(())
    }

    /// Restore the terminal for the shell. What was typed while typing was hidden goes, as
    /// the shell would show it and could run it.
    fn restore_for_shell(&self) {
        if in_background() {
            return;
        }
        if self.hidden.load(Ordering::Acquire) {
            let _ = tcflush(io::stdin(), QueueSelector::IFlush);
        }
        let _ = self.restore();
    }

    /// Restore the terminal, then end with this code or as if nothing had caught the signal.
    fn end(&self, signal: SignalKind, code: i32) -> ! {
        // A stopped thread can hold the lock in the background.
        let _modes = (!in_background()).then(|| {
            let mut modes = modes();
            modes.restore_to_end();
            self.restore_for_shell();
            modes
        });
        #[cfg(all(feature = "test-rig", debug_assertions))]
        rig_pause("FUSOR_RIG_HOLD_AFTER_RESTORE_MS", "after restore");
        if self.by_signal.load(Ordering::Acquire) {
            let _ = signal_hook::low_level::emulate_default_handler(signal.as_raw_value());
        }
        std::process::exit(code)
    }
}

impl Prechat {
    /// Register the signals before returning. Tokio keeps its handlers installed,
    /// so there must be a listener even between prompts and during blocking work.
    /// A hangup while a chat owns the terminal is passed on as the termination signal,
    /// so the chat ends the way SIGTERM ends it.
    pub(crate) fn new() -> io::Result<Self> {
        wait_for_foreground()?;
        let signals = Signals {
            armed: Arc::new(AtomicBool::new(true)),
            by_signal: Arc::default(),
            hidden: Arc::default(),
            saved: tcgetattr(io::stdin())?,
        };
        let mut int = signal(SignalKind::interrupt())?;
        let mut term = signal(SignalKind::terminate())?;
        let mut hup = signal(SignalKind::hangup())?;
        // A shell reports a death by signal as 128 plus the signal's number.
        const HUNG_UP: i32 = 128 + 1;
        let interrupted = i32::from(exit::INTERRUPTED);
        signals.end_in_background(SignalKind::interrupt(), interrupted)?;
        signals.end_in_background(SignalKind::terminate(), interrupted)?;
        signals.end_in_background(SignalKind::hangup(), HUNG_UP)?;
        let listener = signals.clone();
        tokio::spawn(async move {
            loop {
                let (signal, code) = tokio::select! {
                    _ = int.recv() => (SignalKind::interrupt(), interrupted),
                    _ = term.recv() => (SignalKind::terminate(), interrupted),
                    _ = hup.recv() => (SignalKind::hangup(), HUNG_UP),
                };
                if listener.armed.load(Ordering::Acquire) {
                    // The rig holds the listener here, so a launch that should end by
                    // itself after Ctrl+C at a prompt is seen to print nothing more.
                    #[cfg(all(feature = "test-rig", debug_assertions))]
                    if let Some(ms) = std::env::var("FUSOR_RIG_HOLD_AT_SIGNAL_MS")
                        .ok()
                        .and_then(|s| s.parse().ok())
                    {
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                    }
                    listener.end(signal, code);
                }
                // Only this listener hears a hangup, and tokio's handler has replaced
                // the default action for good. The chat's own handler takes SIGTERM.
                if code == HUNG_UP {
                    let me = rustix::process::getpid();
                    let _ = rustix::process::kill_process(me, rustix::process::Signal::TERM);
                }
            }
        });
        Ok(Self {
            signals,
            folder: None,
            models: Default::default(),
            first_chat: true,
            starts: Default::default(),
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
        let _modes = modes();
        tcsetattr(io::stdin(), OptionalActions::Now, &hidden)?;
        self.signals.hidden.store(true, Ordering::Release);
        Ok(())
    }

    /// Undo `hide_typing` when no key prompt follows.
    pub(crate) fn show_typing(&self) {
        let changing = modes();
        let restored = self.signals.restore();
        drop(changing);
        if let Err(e) = restored {
            eprintln!("fusor: cannot restore the terminal: {e}");
            std::process::exit(i32::from(exit::FAILED));
        }
        self.signals.hidden.store(false, Ordering::Release);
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

    /// Discard what was typed before a question of `fusor setup`, but not a Ctrl+C: one
    /// pressed right after the Enter at a key prompt is queued as a character.
    pub(crate) fn discard_typing(&self) {
        let changing = modes();
        let read = || -> io::Result<bool> {
            let now = tcgetattr(io::stdin())?;
            let mut all = now.clone();
            // Take all that is queued, whole lines or not, and wait for nothing.
            all.local_modes.remove(LocalModes::ICANON);
            all.special_codes[SpecialCodeIndex::VMIN] = 0;
            all.special_codes[SpecialCodeIndex::VTIME] = 0;
            tcsetattr(io::stdin(), OptionalActions::Now, &all)?;
            let mut interrupted = false;
            let mut typed = [0; 256];
            let read = loop {
                match rustix::io::read(io::stdin(), &mut typed) {
                    Ok(0) => break Ok(()),
                    Ok(n) => interrupted |= typed[..n].contains(&0x03),
                    Err(rustix::io::Errno::INTR) => {}
                    Err(e) => break Err(e),
                }
            };
            tcsetattr(io::stdin(), OptionalActions::Now, &now)?;
            read?;
            Ok(interrupted)
        };
        let read = read();
        drop(changing);
        match read {
            Ok(false) => {}
            Ok(true) => self.interrupt(),
            Err(e) => {
                let _ = self.signals.restore();
                eprintln!("fusor: cannot clear terminal input: {e}");
                std::process::exit(i32::from(exit::FAILED));
            }
        }
    }

    /// Run `ask`, a question of `fusor setup` with the terminal as it was found. There is
    /// nothing to restore, so signals have their default action, which on macOS also ends a
    /// job that Ctrl+Z has stopped. Changing the action takes the lock: a signal that is
    /// ending the process counts on it.
    pub(crate) fn with_default_signals<T>(&self, ask: impl FnOnce() -> T) -> T {
        struct PutBack(Vec<(Signal, SigAction)>);
        impl Drop for PutBack {
            fn drop(&mut self) {
                let _modes = modes();
                for (signal, action) in &self.0 {
                    // SAFETY: this is the action that was in force before.
                    let _ = unsafe { sigaction(*signal, action) };
                }
            }
        }
        let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
        let changing = modes();
        let caught = [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP]
            .into_iter()
            // SAFETY: the default action runs no code of this process.
            .filter_map(|signal| Some((signal, unsafe { sigaction(signal, &default) }.ok()?)))
            .collect();
        drop(changing);
        let _put_back = PutBack(caught);
        ask()
    }

    /// Whether a signal ends the process as a signal, which is how `fusor setup` ends
    /// outside its model screen, or with the launch's exit codes.
    pub(crate) fn end_by_signal(&self, yes: bool) {
        self.signals.by_signal.store(yes, Ordering::Release);
    }

    /// Ctrl+C that `fusor setup` read as a character.
    pub(crate) fn interrupt(&self) -> ! {
        self.signals
            .end(SignalKind::interrupt(), i32::from(exit::INTERRUPTED))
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
        let _modes = modes();
        self.signals.restore_for_shell();
    }
}

#[cfg(test)]
mod tests {
    use super::{LocalModes, Prechat, tcgetattr};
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

        on_a_terminal(CHILD, "input cleared");
    }

    #[tokio::test]
    async fn a_panic_with_typing_hidden_turns_echo_back_on() {
        const CHILD: &str = "FUSOR_TEST_PANIC";
        if std::env::var_os(CHILD).is_some() {
            let echoes = || {
                let modes = tcgetattr(io::stdin()).unwrap().local_modes;
                modes.contains(LocalModes::ECHO)
            };
            assert!(echoes());
            let ended = std::panic::catch_unwind(|| {
                let pre = Prechat::new().unwrap();
                pre.hide_typing().unwrap();
                assert!(!echoes());
                std::panic::panic_any("hidden");
            });
            assert_eq!(ended.unwrap_err().downcast_ref(), Some(&"hidden"));
            assert!(echoes());
            println!("echo is back");
            return;
        }
        on_a_terminal(CHILD, "echo is back");
    }

    /// Run the current test again on a terminal with `child` set, until it prints `done`.
    fn on_a_terminal(child: &str, done: &str) {
        let mut script = Command::new("script");
        let run = r#"exec "$EXE" --exact "$FUSOR_TEST_NAME" --nocapture"#;
        #[cfg(target_os = "macos")]
        script.args(["-q", "/dev/null", "sh", "-c", run]);
        #[cfg(target_os = "linux")]
        script.args(["-qec", run, "/dev/null"]);
        let mut process = script
            .env("SHELL", "/bin/sh")
            .env("EXE", std::env::current_exe().unwrap())
            .env(child, "1")
            .env("FUSOR_TEST_NAME", std::thread::current().name().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = String::new();
        for line in BufReader::new(process.stdout.take().unwrap()).lines() {
            let line = line.unwrap();
            if line.ends_with("checking key") {
                writeln!(process.stdin.as_mut().unwrap(), "typed ahead").unwrap();
            }
            output.push_str(&line);
            output.push('\n');
        }
        assert!(
            process.wait().unwrap().success() && output.contains(done),
            "{output}"
        );
    }
}
