//! Sign-in command arguments and terminal I/O.

use std::io::{self, IsTerminal, Write};
use std::sync::Arc;

use clap::Args;
use fusor_config::{ConfigPaths, OpenAiSettings};
use fusor_secrets::Scanner;
use fusor_tui::Input;
use fusor_tui::ask::{self, Answer, Question, Row};

use crate::{Launch, exit};

#[derive(Args, Default)]
#[command(
    about = "Sign in with ChatGPT for OpenAI requests.",
    after_help = "Fusor saves your sign-in to ~/.fusor/chatgpt-auth.json.\nRun fusor logout to remove it."
)]
pub(crate) struct LoginArgs {
    /// Show the saved sign-in and which access a launch would use.
    #[arg(long, exclusive = true, verbatim_doc_comment)]
    pub status: bool,
    #[arg(long, help = "Sign in to another ChatGPT account.")]
    pub switch: bool,
    #[arg(long, help = "Ask ChatGPT for consent again.")]
    pub reconsent: bool,
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..), help = "Listen on this loopback port for the browser to return.")]
    pub port: Option<u16>,
    /// Print the sign-in page without opening a browser. This is the default.
    #[arg(long, verbatim_doc_comment)]
    pub no_browser: bool,
}

/// Personal settings and credentials for an in-process sign-in.
pub(crate) struct LoginContext<'a> {
    pub paths: &'a ConfigPaths,
    pub home: OpenAiSettings,
    pub has_key: bool,
    pub scanner: Arc<Scanner>,
}

#[derive(Args)]
#[command(about = "Revoke and remove the ChatGPT sign-in.")]
pub(crate) struct LogoutArgs {
    /// Delete the sign-in file and registered clients without revoking tokens.
    #[arg(long, verbatim_doc_comment)]
    pub forget: bool,
}

pub(crate) fn can_ask() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && ask::can_ask(std::env::var("TERM").ok().as_deref())
}

// Both settings print the page. Never pass the URL to a process or a redirected stream.
pub(crate) fn present(page: &str, _no_browser: bool) -> bool {
    let mut out = io::stdout().lock();
    out.is_terminal() && writeln!(out, "{page}").and_then(|()| out.flush()).is_ok()
}

fn account_question(mut text: Vec<String>) -> Question {
    text.push("Is this your account?".into());
    Question {
        text,
        rows: ["Yes, keep this sign-in", "No, discard it"]
            .map(|label| Row {
                label: label.into(),
                detail: None,
                not_offered: None,
            })
            .into(),
        marked: None,
        footer: "No row is marked. Press ↑ ↓ or 1 to 2, then Enter.".into(),
    }
}

pub(crate) async fn confirm(lines: Vec<String>) -> bool {
    confirm_with(lines, &mut Input::default()).await
}

pub(crate) async fn confirm_with(lines: Vec<String>, input: &mut Input) -> bool {
    matches!(
        ask::ask(account_question(lines), input).await,
        Ok(Answer::Row(0))
    )
}

pub(crate) type Outcome = (u8, String);

pub(crate) fn run(command: impl AsyncFnOnce(&Launch) -> Outcome) -> u8 {
    let launch = match Launch::here() {
        Ok(launch) => launch,
        Err(code) => return code,
    };
    let (code, text) = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(command(&launch)),
        Err(error) => (exit::FAILED, format!("fusor: {error}")),
    };
    if code == exit::OK {
        if writeln!(io::stdout(), "{text}").is_err() {
            return exit::FAILED;
        }
    } else {
        let _ = writeln!(io::stderr(), "{text}");
    }
    code
}
