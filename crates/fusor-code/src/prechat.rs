//! Terminal ownership between process start and each interactive chat.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fusor_tui::Input;
use fusor_tui::ask::{Answer, Question, ask};
use rustix::termios::{OptionalActions, QueueSelector, Termios, tcflush, tcgetattr, tcsetattr};
use tokio::signal::unix::{SignalKind, signal};

use crate::exit;

/// One per interactive process, including across /clear and /resume.
pub(crate) struct Prechat {
    signals: Signals,
    pub models: Option<crate::launch_plan::Answered>,
}

/// An unattended launch has no asker.
pub(crate) struct Asker<'a> {
    pub pre: &'a mut Prechat,
    #[allow(dead_code)] // Part 1b-2 passes this to the trust question.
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
    /// Register both signals before returning. Tokio keeps its handlers installed,
    /// so there must be a listener even between prompts and during blocking work.
    pub(crate) fn new() -> io::Result<Self> {
        let signals = Signals {
            armed: Arc::new(AtomicBool::new(true)),
            saved: tcgetattr(io::stdin())?,
        };
        let mut int = signal(SignalKind::interrupt())?;
        let mut term = signal(SignalKind::terminate())?;
        let listener = signals.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = int.recv() => {}
                    _ = term.recv() => {}
                }
                if listener.armed.load(Ordering::Acquire) {
                    fusor_tui::restore_terminal();
                    let _ = listener.restore();
                    std::process::exit(i32::from(exit::INTERRUPTED));
                }
            }
        });
        Ok(Self {
            signals,
            models: None,
        })
    }

    #[allow(dead_code)] // Part 1b-2 asks the trust question.
    pub(crate) async fn ask(&mut self, question: Question, input: &mut Input) -> Answer {
        ask(question, input).await.unwrap_or_else(|e| {
            eprintln!("fusor: cannot ask the question: {e}");
            Answer::Interrupt
        })
    }

    /// Discard any extra keystrokes before a cooked prompt. Restore echo even
    /// when the blocking work panics, before propagating the failure.
    pub(crate) async fn cooked<T: Send + 'static>(
        &mut self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        if let Err(e) = tcflush(io::stdin(), QueueSelector::IFlush) {
            eprintln!("fusor: cannot clear terminal input: {e}");
            std::process::exit(i32::from(exit::FAILED));
        }
        let result = tokio::task::spawn_blocking(work).await;
        if let Err(e) = self.signals.restore() {
            eprintln!("fusor: cannot restore the terminal: {e}");
            std::process::exit(i32::from(exit::FAILED));
        }
        result.expect("pre-chat work failed")
    }

    /// From here the session handles the first signal as cancellation.
    pub(crate) fn hand_over(&self) {
        self.signals.armed.store(false, Ordering::Release);
    }

    pub(crate) fn take_back(&self) {
        self.signals.armed.store(true, Ordering::Release);
    }
}
