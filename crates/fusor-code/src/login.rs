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
    /// Print the sign-in page without opening a browser.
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

pub(crate) const SIGNED_IN: &str = "Signed in with ChatGPT.";

/// Use the chat's runtime and input. Only the verified subject and already
/// open store are needed after reporting the outcome.
pub(crate) async fn at_start(
    args: LoginArgs,
    command: &LoginContext<'_>,
    input: &mut Input,
    #[cfg(test)] issuer: Option<tests::TestIssuer<'_>>,
) -> Result<(String, fusor_store::SessionStore), u8> {
    #[cfg(all(feature = "test-rig", debug_assertions))]
    if crate::signin_rig::scripted() {
        return crate::signin_rig::register(command, input).await;
    }
    let attempt = args.sign_in(command, can_ask(), present_login_page, async |lines| {
        confirm_with(lines, input).await
    });
    #[cfg(test)]
    let attempt = args.with_test_issuer(command, issuer, attempt);
    let success = attempt.await.map_err(|(code, text)| {
        eprintln!("{text}");
        code
    })?;
    report_start(&success.message(), success.plan_usage)?;
    Ok((success._sub, success._store))
}

/// A saved grant without plan usage has its own reconsent remedy. End
/// this launch there, before checking models or asking for a key.
pub(crate) fn report_start(message: &str, plan_usage: bool) -> Result<(), u8> {
    writeln!(io::stdout(), "{message}").map_err(|_| exit::FAILED)?;
    plan_usage.then_some(()).ok_or(exit::USAGE)
}

#[cfg(all(feature = "test-rig", debug_assertions))]
pub(crate) fn rig_page(url: &str, open: impl FnOnce(&str) -> bool) -> bool {
    show(
        &mut io::stdout().lock(),
        None,
        url,
        || page_mode(false),
        open,
    )
}

pub(crate) fn can_ask() -> bool {
    io::stdin().is_terminal()
        && io::stdout().is_terminal()
        && ask::can_ask(std::env::var("TERM").ok().as_deref())
}

pub(crate) fn present_login_page(warning: Option<&str>, url: &str, no_browser: bool) -> bool {
    present_with(warning, url, no_browser, crate::opener::open)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Print,
    Remote,
    Local,
}

fn route(
    no_browser: bool,
    stdin: bool,
    stdout: bool,
    linux: bool,
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Option<Page> {
    if !stdout {
        return None;
    }
    if no_browser
        || !stdin
        || !ask::can_ask(var("TERM").as_deref().and_then(|s| s.to_str()))
        || var("FUSOR_TASK").is_some()
    {
        return Some(Page::Print);
    }
    let display = |key| var(key).is_some_and(|value| !value.is_empty());
    if var("SSH_CONNECTION").is_some()
        || var("SSH_TTY").is_some()
        || (linux && !display("DISPLAY") && !display("WAYLAND_DISPLAY"))
    {
        return Some(Page::Remote);
    }
    Some(Page::Local)
}

fn present_with(
    warning: Option<&str>,
    url: &str,
    no_browser: bool,
    open: impl FnOnce(&str) -> bool,
) -> bool {
    let mut out = io::stdout().lock();
    show(&mut out, warning, url, || page_mode(no_browser), open)
}

fn page_mode(no_browser: bool) -> Option<Page> {
    route(
        no_browser,
        io::stdin().is_terminal(),
        io::stdout().is_terminal(),
        cfg!(target_os = "linux"),
        |name| std::env::var_os(name),
    )
}

fn callback_port(url: &str) -> Option<u16> {
    let url = url::Url::parse(url).ok()?;
    let (_, redirect) = url.query_pairs().find(|(key, _)| key == "redirect_uri")?;
    url::Url::parse(&redirect).ok()?.port_or_known_default()
}

fn show(
    out: &mut impl Write,
    warning: Option<&str>,
    url: &str,
    mode: impl Fn() -> Option<Page>,
    open: impl FnOnce(&str) -> bool,
) -> bool {
    let Some(page) = mode() else { return false };
    let mut print = || {
        if let Some(warning) = warning {
            writeln!(out, "{warning}")?;
        }
        match page {
            Page::Print => writeln!(out, "Open this page in a browser to sign in:")?,
            Page::Local => writeln!(
                out,
                "Opening your browser. If it does not open, use this page:"
            )?,
            Page::Remote => {
                writeln!(out, "No browser on this machine.")?;
                if warning.is_none()
                    && let Some(port) = callback_port(url)
                {
                    writeln!(
                        out,
                        "Forward port {port} or move your sign-in. See docs/setup.md."
                    )?;
                }
            }
        }
        writeln!(out, "{url}")?;
        out.flush()
    };
    if print().is_err() {
        return false;
    }
    // Once the URL is visible, keep listening even if the launcher fails.
    if page == Page::Local && mode() == Some(Page::Local) && !open(url) {
        let _ = writeln!(
            out,
            "Fusor couldn't open the page. Copy the URL above into your browser."
        )
        .and_then(|()| out.flush());
    }
    true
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

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStrExt;

    pub(crate) struct TestIssuer<'a> {
        pub client: crate::chatgpt::issuer::IssuerClient,
        pub page: tokio::sync::oneshot::Sender<String>,
        pub asked: &'a mut bool,
    }

    const URL: &str = "https://example.test/?state=a&redirect_uri=http%3A%2F%2F127.0.0.1%3A8081%2Fauth%2Fcallback";
    const OPEN: &str = "Opening your browser. If it does not open, use this page:";
    const PRINT: &str = "Open this page in a browser to sign in:";
    const REMOTE: &str = "No browser on this machine.";
    const HINT: &str = "Forward port 8081 or move your sign-in. See docs/setup.md.";

    pub(crate) fn local_page(
        warning: Option<&str>,
        url: &str,
        no_browser: bool,
        open: impl FnOnce(&str) -> bool,
    ) -> String {
        let mut out = Vec::new();
        let mode = || {
            route(no_browser, true, true, false, |key| {
                (key == "TERM").then(|| "xterm".into())
            })
        };
        assert!(show(&mut out, warning, url, mode, open));
        String::from_utf8(out).unwrap()
    }

    pub(crate) fn without_opener(warning: Option<&str>, url: &str, flag: bool) -> bool {
        present_with(warning, url, flag, |_| panic!("unexpected browser attempt"))
    }

    pub(crate) fn check_account(lines: Vec<String>) {
        let question = account_question(lines);
        assert_eq!(
            question.text,
            [
                "Signed in to ChatGPT as a@example.test.",
                "Is this your account?"
            ]
        );
        assert_eq!(question.marked, None);
        assert_eq!(question.rows[0].label, "Yes, keep this sign-in");
        assert_eq!(question.rows[1].label, "No, discard it");
    }

    #[test]
    fn opening_needs_an_explicit_local_terminal_choice() {
        let local = format!("{OPEN}\n{URL}\n");
        let manual = format!("{PRINT}\n{URL}\n");
        let remote = format!("{REMOTE}\n{HINT}\n{URL}\n");
        let check = |linux, stdin, stdout, no_browser, vars: &[(&str, &OsStr)], expected: &str| {
            let mode = || {
                route(no_browser, stdin, stdout, linux, |key| {
                    vars.iter()
                        .find(|(k, _)| *k == key)
                        .map(|(_, v)| OsString::from(v))
                        .or_else(|| (key == "TERM").then(|| "xterm".into()))
                })
            };
            let mut out = Vec::new();
            let mut calls = 0;
            let shown = show(&mut out, None, URL, mode, |url| {
                assert_eq!(url, URL);
                calls += 1;
                true
            });
            assert_eq!(shown, stdout);
            assert_eq!(out, expected.as_bytes());
            assert_eq!(calls, usize::from(expected == local));
        };
        for linux in [false, true] {
            for stdin in [false, true] {
                for stdout in [false, true] {
                    for flag in [false, true] {
                        let expected = if !stdout {
                            ""
                        } else if flag || !stdin {
                            &manual
                        } else {
                            &local
                        };
                        check(
                            linux,
                            stdin,
                            stdout,
                            flag,
                            &[("DISPLAY", ":0".as_ref())],
                            expected,
                        );
                    }
                }
            }
        }
        let empty = OsStr::new("");
        let bytes = OsStr::from_bytes(b"\xff");
        for linux in [false, true] {
            for key in ["SSH_CONNECTION", "SSH_TTY", "FUSOR_TASK"] {
                for value in [empty, bytes] {
                    let vars = [(key, value), ("DISPLAY", ":0".as_ref())];
                    let expected = if key == "FUSOR_TASK" {
                        &manual
                    } else {
                        &remote
                    };
                    check(linux, true, true, false, &vars, expected);
                    check(linux, true, true, true, &vars, &manual);
                }
            }
        }
        for term in [empty, bytes, "dumb".as_ref()] {
            check(false, true, true, false, &[("TERM", term)], &manual);
        }
        assert!(matches!(
            route(false, true, true, false, |_| None),
            Some(Page::Print)
        ));
        check(false, true, true, false, &[], &local);
        check(true, true, true, false, &[], &remote);
        check(true, true, true, true, &[], &manual);
        for (display, wayland, expected) in [
            (empty, empty, &remote),
            (empty, bytes, &local),
            (bytes, empty, &local),
        ] {
            check(
                true,
                true,
                true,
                false,
                &[("DISPLAY", display), ("WAYLAND_DISPLAY", wayland)],
                expected,
            );
        }
        for (mode, expected) in [
            (Page::Remote, format!("warning\n{REMOTE}\n{URL}\n")),
            (Page::Print, format!("warning\n{manual}")),
            (Page::Local, format!("warning\n{local}")),
        ] {
            let mut out = Vec::new();
            assert!(show(
                &mut out,
                Some("warning"),
                URL,
                || Some(mode),
                |_| mode == Page::Local
            ));
            assert_eq!(out, expected.as_bytes());
        }

        struct Writer<'a>(&'a Cell<bool>, bool);
        impl Write for Writer<'_> {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                Ok(bytes.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                self.0.set(true);
                if self.1 {
                    Err(io::ErrorKind::BrokenPipe.into())
                } else {
                    Ok(())
                }
            }
        }
        for fail in [true, false] {
            let flushed = Cell::new(false);
            let mut out = Writer(&flushed, fail);
            let mut opened = false;
            assert_eq!(
                show(
                    &mut out,
                    None,
                    URL,
                    || Some(Page::Local),
                    |_| {
                        assert!(flushed.get());
                        opened = true;
                        true
                    }
                ),
                !fail
            );
            assert_eq!(opened, !fail);
        }
        let first = Cell::new(true);
        let mode = || first.replace(false).then_some(Page::Local);
        assert!(show(&mut Vec::new(), None, URL, mode, |_| panic!(
            "lost terminal"
        )));
        assert!(!show(
            &mut &mut [][..],
            None,
            URL,
            || Some(Page::Local),
            |_| panic!("failed write")
        ));
    }

    #[test]
    fn the_opener_gets_no_terminal_and_is_not_run_over_ssh_or_without_a_display() {
        use crate::opener::tests::{reaped, script, stand_in};
        use std::{env, fs, path::PathBuf, process::Command, time::Instant};

        const CHILD: &str = "FUSOR_TEST_PAGE_CHILD";
        const QUERY: &str = "&x=$(echo bad)&quote=';echo $HOME | cat";
        let url = format!("{URL}{QUERY}");
        if let Some(program) = env::var_os(CHILD) {
            let program = PathBuf::from(program);
            let flag = env::var_os("PRINT_ONLY").is_some();
            let stdin = env::var_os("REDIRECT_STDIN").is_none();
            assert_eq!(io::stdin().is_terminal(), stdin);
            assert_eq!(can_ask(), stdin && env::var("TERM").unwrap() != "dumb");
            println!("begin page");
            let start = Instant::now();
            assert!(present_with(None, &url, flag, |arg| {
                println!("starting child");
                stand_in(&program, arg)
            }));
            if env::var_os("TIMEOUT").is_some() {
                reaped(&program.with_extension("pid"), start);
            }
            println!("end page");
            return;
        }

        let home = tempfile::tempdir().unwrap();
        let program = home.path().join("stand-in");
        let record = program.with_extension("args");
        script(
            &program,
            r#"
            printf '%s\n' "$#" "$1" >> "$0.args"
            echo child-stdout
            echo child-stderr >&2
            if [ -t 0 ] || [ -t 1 ] || [ -t 2 ] || ( : </dev/tty ) 2>/dev/null; then exit 1; fi
            [ "$(pwd)" = / ] || exit 2
            env > "$0.env"
        "#,
        );
        let run = |extra: &[(&str, &str)], display: bool| {
            let mut child = Command::new("script");
            let cmd = r#"if [ "$REDIRECT_STDIN" ]; then exec </dev/null; fi
                exec "$EXE" --exact "$NAME" --nocapture"#;
            #[cfg(target_os = "macos")]
            child.args(["-q", "/dev/null", "sh", "-c", cmd]);
            #[cfg(target_os = "linux")]
            child.args(["-qec", cmd, "/dev/null"]);
            child
                .env_clear()
                .env(CHILD, &program)
                .env("EXE", env::current_exe().unwrap())
                .env("NAME", std::thread::current().name().unwrap())
                .env("HOME", home.path())
                .env("TERM", "xterm")
                .env("SHELL", "/bin/sh")
                .env("PATH", "/bin:/usr/bin:/unsafe")
                .env("BROWSER", "ignore-me")
                .env("XDG_DATA_DIRS", "/unsafe/data")
                .env("XDG_DATA_HOME", "/unsafe/home")
                .env("XDG_CONFIG_HOME", "/unsafe/config")
                .env("XDG_CONFIG_DIRS", "/unsafe/dirs")
                .env("OPENAI_API_KEY", "fake-key")
                .env("HTTPS_PROXY", "fake-proxy")
                .env("XAUTHORITY", "auth")
                .env("XDG_RUNTIME_DIR", "runtime")
                .env("DBUS_SESSION_BUS_ADDRESS", "bus")
                .env("XDG_CURRENT_DESKTOP", "KDE")
                .env("XDG_SESSION_TYPE", "x11")
                .env("DESKTOP_SESSION", "plasma")
                .env("KDE_FULL_SESSION", "true")
                .env("KDE_SESSION_VERSION", "6")
                .env("LANG", "C")
                .env("LC_ALL", "C")
                .env("LC_CTYPE", "C")
                .envs(extra.iter().copied());
            if display {
                child.env("DISPLAY", ":0").env("WAYLAND_DISPLAY", "wayland");
            }
            let out = child.output().unwrap();
            let text = String::from_utf8(out.stdout).unwrap().replace('\r', "");
            assert!(
                out.status.success() && out.stderr.is_empty(),
                "{text} {:?}",
                out.stderr
            );
            assert!(!text.contains("child-"), "{text}");
            text.split_once("begin page\n")
                .unwrap()
                .1
                .split_once("end page")
                .unwrap()
                .0
                .to_owned()
        };
        let remote = format!("{REMOTE}\n{HINT}\n{url}\n");
        let manual = format!("{PRINT}\n{url}\n");
        for key in ["SSH_TTY", "SSH_CONNECTION"] {
            assert_eq!(run(&[(key, "")], true), remote);
        }
        assert_eq!(run(&[("FUSOR_TASK", "")], true), manual);
        assert_eq!(run(&[("REDIRECT_STDIN", "1")], true), manual);
        assert_eq!(run(&[("TERM", "dumb")], true), manual);
        assert_eq!(run(&[("PRINT_ONLY", "1"), ("SSH_TTY", "")], true), manual);
        if cfg!(target_os = "linux") {
            assert_eq!(run(&[], false), remote);
        }
        assert!(!record.exists());
        let opened = format!("{OPEN}\n{url}\nstarting child\n");
        assert_eq!(run(&[("SSH_CLIENT", "127.0.0.1 1234 22")], true), opened);
        assert_eq!(fs::read_to_string(&record).unwrap(), format!("1\n{url}\n"));
        let vars = fs::read_to_string(program.with_extension("env")).unwrap();
        // The stand-in's /bin/sh adds its own bookkeeping before running env.
        let mut vars: Vec<_> = vars
            .lines()
            .filter(|v| !v.starts_with("PWD=") && !v.starts_with("SHLVL=") && !v.starts_with("_="))
            .collect();
        vars.sort();
        let home_var = format!("HOME={}", home.path().display());
        let mut expected = vec![home_var.as_str(), "PATH=/usr/bin:/bin"];
        if cfg!(target_os = "linux") {
            expected.extend([
                "DBUS_SESSION_BUS_ADDRESS=bus",
                "DISPLAY=:0",
                "WAYLAND_DISPLAY=wayland",
                "XAUTHORITY=auth",
                "XDG_RUNTIME_DIR=runtime",
                "XDG_CURRENT_DESKTOP=KDE",
                "XDG_SESSION_TYPE=x11",
                "DESKTOP_SESSION=plasma",
                "KDE_FULL_SESSION=true",
                "KDE_SESSION_VERSION=6",
                "LANG=C",
                "LC_ALL=C",
                "LC_CTYPE=C",
            ]);
        }
        expected.sort();
        assert_eq!(vars, expected);
        script(&program, r#"echo $$ > "$0.pid"; exec /bin/sleep 12"#);
        assert_eq!(
            run(&[("TIMEOUT", "1")], true),
            format!(
                "{opened}Fusor couldn't open the page. Copy the URL above into your browser.\n"
            )
        );
    }
}
