//! Command decisions and closed output. Only the presentation callback sees the URL.

use std::sync::Arc;

use fusor_config::{ConfigPaths, OpenAiAuthChoice, OpenAiSettings, TrustState, load_settings};
use fusor_protocol::ProviderId;
use fusor_secrets::Scanner;
use fusor_store::SessionStore;
use time::SignedDuration;
use tokio::sync::oneshot;

use super::bridge::Bridge;
use super::flow::{self, Ctx, Options, SignInError, SignOut, SignedIn};
use super::issuer::{Issuer, IssuerClient};
use super::{store, token};
use crate::access::{self, Access, Backend, Reason, SelectError, Selection, SignIn, Stop};
use crate::login::{self, LoginArgs, LogoutArgs, Outcome};
use crate::{Launch, exit};

impl From<&LoginArgs> for Options {
    fn from(args: &LoginArgs) -> Self {
        Self {
            switch: args.switch,
            port: args.port,
            no_browser: args.no_browser,
            reconsent: args.reconsent,
        }
    }
}

fn failed(error: impl std::fmt::Display) -> Outcome {
    (exit::FAILED, format!("fusor: {error}"))
}

impl LoginArgs {
    pub(crate) fn run(self) -> u8 {
        login::run(async |launch| {
            let command = Commands::new(launch);
            if self.status {
                return command.status();
            }
            let client = match IssuerClient::new(Issuer::openai()) {
                Ok(client) => client,
                Err(e) => return command.note_remaining_key(failed(e)),
            };
            let ask = login::can_ask();
            command
                .run_login(self, client, ask, login::present, login::confirm)
                .await
        })
    }
}

impl LogoutArgs {
    pub(crate) fn run(self) -> u8 {
        login::run(async |launch| {
            Commands::new(launch)
                .run_logout(self.forget, || IssuerClient::new(Issuer::openai()))
                .await
        })
    }
}

const MISSING_KEY: &str =
    "Your setting providers.openai.auth chooses the API key, but no OpenAI API key was found.";

fn page(home: OpenAiSettings, has_key: bool, url: &str) -> String {
    let pay = match (home.auth, has_key) {
        (OpenAiAuthChoice::ApiKey, false) => format!("{MISSING_KEY} Your code goes to OpenAI either way."),
        (OpenAiAuthChoice::ApiKey, true) => "Your setting providers.openai.auth keeps OpenAI requests on your API key, which is metered. Signing in changes nothing until you change it. Your code goes to OpenAI either way.".into(),
        _ => "Your ChatGPT plan will pay for OpenAI requests. Your code goes to OpenAI as it does with an API key.".into(),
    };
    let warning = if home.base_url_set {
        format!("{}\n", access::stop_text(Stop::BaseUrl, has_key))
    } else {
        String::new()
    };
    format!(
        "Continue with ChatGPT\n{pay}\n\
        The sign-in is kept in ~/.fusor/chatgpt-auth.json. fusor logout (or /logout) removes it.\n\
        Turns on your ChatGPT plan use your plan's allowance. If you allowed it in ChatGPT, they can also spend your credits. Fusor cannot show what they cost; dollar budgets do not count them.\n\
        {warning}Open this page in a browser to sign in:\n{url}"
    )
}

pub(super) async fn authenticate(
    ctx: &Ctx<'_>,
    options: &Options,
    terminal: bool,
    present: impl FnOnce(&str, bool) -> bool,
    ask: impl AsyncFnOnce(Vec<String>) -> bool,
) -> Result<SignedIn, SignInError> {
    let (send, question) = oneshot::channel();
    let sign_in = flow::sign_in(ctx, options, present, terminal.then_some(send));
    tokio::pin!(sign_in);
    tokio::select! {
        result = &mut sign_in => return result,
        received = question => if let Ok((account, reply)) = received {
            let _ = reply.send(ask(account.lines()).await);
        },
    }
    sign_in.await
}

fn account(email: Option<&str>, sub: Option<&str>) -> String {
    match (email, sub) {
        (Some(address), _) => address.into(),
        (_, Some(id)) => format!("account {}", fusor_tui::shown_safely(id)),
        _ => "none".into(),
    }
}

fn revocation(revoked: Option<bool>) -> &'static str {
    match revoked {
        Some(true) => "Tokens revoked.",
        None => "There were no tokens to revoke.",
        Some(false) => {
            "Fusor could not confirm that the tokens were revoked. Disconnect Fusor in ChatGPT's settings to be sure they are dead."
        }
    }
}

struct Commands<'a> {
    paths: &'a ConfigPaths,
    home: OpenAiSettings,
    has_key: bool,
    scanner: Arc<Scanner>,
}

impl<'a> Commands<'a> {
    fn new(launch: &'a Launch) -> Self {
        let paths = &launch.paths;
        let (settings, _) = load_settings(paths, &launch.fs, TrustState::Untrusted, None);
        let (keys, scanner) = crate::launch::keys_and_scanner(launch);
        Self {
            paths,
            home: settings.openai_settings(),
            has_key: keys.get(ProviderId::OpenAi).is_some(),
            scanner,
        }
    }

    fn selection(&self) -> Result<Selection, Outcome> {
        let snapshot = Bridge.snapshot(&self.paths.fusor_dir, &self.scanner);
        access::select(None, self.home, snapshot, self.has_key).map_err(|e| {
            let text = e.message(self.paths);
            match e {
                SelectError::Unreadable(_) => failed(text),
                _ => (exit::USAGE, format!("fusor: {text}")),
            }
        })
    }

    fn selected_key(&self) -> bool {
        let keyed = |s: Selection| s.access == Some(Access::ApiKey);
        self.has_key && self.selection().is_ok_and(keyed)
    }

    async fn run_login(
        &self,
        args: LoginArgs,
        client: IssuerClient,
        terminal: bool,
        show: impl FnOnce(&str, bool) -> bool,
        ask: impl AsyncFnOnce(Vec<String>) -> bool,
    ) -> Outcome {
        let dir = &self.paths.fusor_dir;
        if let Err(e) = SessionStore::open(dir) {
            return failed(e);
        }
        if let Err(outcome) = self.selection() {
            return outcome;
        }
        // A new record would make the unreadable choice of payer matter again.
        if self.home.auth == OpenAiAuthChoice::Unreadable {
            let text = SelectError::UnreadableSettings.message(self.paths);
            return (exit::USAGE, format!("fusor: {text}"));
        }
        let ctx = Ctx {
            fusor_dir: dir,
            client: &Arc::new(client),
            scanner: &self.scanner,
        };
        let opts = Options::from(&args);
        let present = |url: &str, flag| show(&page(self.home, self.has_key, url), flag);
        match authenticate(&ctx, &opts, terminal, present, ask).await {
            Ok(grant) => self.stored(grant),
            Err(error) => self.failure(error),
        }
    }

    fn stored(&self, grant: SignedIn) -> Outcome {
        let name = account(grant.claims.email.as_deref(), Some(&grant.claims.sub));
        let mut text = format!("Signed in as {name}.");
        if self.home.auth == OpenAiAuthChoice::ApiKey {
            text.push('\n');
            text.push_str(if self.has_key {
                "Your setting providers.openai.auth keeps OpenAI on your API key. Nothing changes."
            } else {
                MISSING_KEY
            });
        } else if self.has_key {
            text.push_str("\nYour ChatGPT sign-in takes precedence over your OpenAI API key. To use the key, set providers.openai.auth to \"apiKey\" in ~/.fusor/settings.json.");
        }
        if !grant.plan_usage {
            text.push_str(
                "\nYour plan does not grant usage to this app. Run fusor login --reconsent",
            );
            text.push_str(access::key_clause(self.has_key));
        }
        if let Some(revoked) = grant.old_tokens_revoked {
            text.push_str(if revoked {
                "\nPrevious tokens revoked."
            } else {
                "\nFusor could not confirm revocation of the previous tokens. Disconnect the previous sign-in in ChatGPT's settings."
            });
        }
        (exit::OK, text)
    }

    fn failure(&self, error: SignInError) -> Outcome {
        let text = match &error {
            SignInError::NeedsTerminal => {
                return self.note_remaining_key((exit::USAGE, error.to_string()));
            }
            SignInError::Presentation => error.to_string(),
            SignInError::Declined { revoked, cleanup } => {
                let outcome = revocation(Some(*revoked == token::Revoked::Yes));
                let mut text = format!("{error}\n{outcome}");
                if let Some(e) = cleanup {
                    text.push_str(&format!("\nCould not clear the pending client: {e}"));
                }
                text
            }
            _ => format!("fusor: {error}"),
        };
        self.note_remaining_key((exit::FAILED, text))
    }

    fn note_remaining_key(&self, (code, mut text): Outcome) -> Outcome {
        if self.has_key
            && self.selection().is_ok_and(|s| {
                s.access == Some(Access::ApiKey)
                    && matches!(
                        s.snapshot.state,
                        SignIn::Missing | SignIn::None | SignIn::SignedOut
                    )
            })
        {
            text.push_str("\nYour OpenAI API key stays in use.");
        }
        (code, text)
    }

    fn status(&self) -> Outcome {
        let selected = match self.selection() {
            Ok(s) => s,
            Err(outcome) => return outcome,
        };
        let s = &selected.snapshot;
        let name = account(s.email.as_deref(), s.sub.as_deref());
        let state = match s.state {
            SignIn::Missing => "no record",
            SignIn::None => "none",
            SignIn::SignedIn => "signed_in",
            SignIn::Ended => "ended",
            SignIn::SignedOut => "signed_out",
        };
        let usage = match s.state {
            SignIn::SignedIn if s.plan_usage => "granted",
            SignIn::SignedIn => "not granted",
            _ => "not signed in",
        };
        let expiry = match s.refresh_issued_at {
            None => "not applicable".into(),
            Some(t) => match t.checked_add(SignedDuration::days(30)) {
                Some(t) => format!("about {}", t.rfc3339_seconds()),
                None => "unknown".into(),
            },
        };
        let access = match selected.access {
            Some(Access::ChatGpt) => "ChatGPT plan",
            Some(Access::ApiKey) if self.has_key => "API key",
            _ => "none",
        };
        let reason = match selected.reason {
            Reason::SignIn => "a sign-in takes precedence",
            Reason::NoSignIn => "no ChatGPT sign-in",
            Reason::NoCredentials => "no sign-in or API key",
            _ if selected.access == Some(Access::ChatGpt) => {
                r#"providers.openai.auth is "chatgpt""#
            }
            _ if self.has_key => r#"providers.openai.auth is "apiKey""#,
            _ => r#"providers.openai.auth is "apiKey", no API key found"#,
        };
        let mut text = format!(
            "ChatGPT sign-in: {state}\nAccount: {name}\nPlan usage: {usage}\nRefresh token expires: {expiry}\nOpenAI access: {access} ({reason})"
        );
        if let Some(stop) = selected.local_stop() {
            let why = access::stop_text(stop, self.has_key);
            text.push_str(&format!("\nLaunch would stop: {why}"));
        }
        (exit::OK, text)
    }

    async fn run_logout(
        &self,
        forget: bool,
        issuer: impl FnOnce() -> Result<IssuerClient, super::issuer::HttpError>,
    ) -> Outcome {
        let dir = &self.paths.fusor_dir;
        let absent = (exit::OK, "Not signed in to ChatGPT.".into());
        let mut text = if forget {
            match store::forget(dir) {
                Ok(false) => return absent,
                Ok(true) => "Forgot the ChatGPT sign-in and registered clients. Tokens were not revoked. Disconnect Fusor in ChatGPT's settings.".into(),
                Err(e) => return failed(e),
            }
        } else {
            let client = match issuer() {
                Ok(client) => Arc::new(client),
                Err(e) => return failed(e),
            };
            let ctx = Ctx {
                fusor_dir: dir,
                client: &client,
                scanner: &self.scanner,
            };
            match flow::sign_out(&ctx).await {
                Ok(SignOut::NoSignIn) => return absent,
                Ok(SignOut::Removed { revoked }) => {
                    format!("Signed out of ChatGPT.\n{}", revocation(revoked))
                }
                Err(e) => return failed(e),
            }
        };
        if self.selected_key() {
            text.push_str("\nThe next launch uses your OpenAI API key, which is metered.");
        }
        (exit::OK, text)
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use fusor_config::StdFs;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use std::{env, fs, io, process, time::Duration};

    use super::*;
    use crate::chatgpt::fake::{Browser, FakeIssuer, browse};

    #[tokio::test]
    async fn a_setting_for_the_key_changes_the_disclosure_before_the_browser() {
        let (_home, launch, fake) = fixture().await;
        let normal = "Your ChatGPT plan will pay for OpenAI requests. Your code goes to OpenAI as it does with an API key.";
        let key = "Your setting providers.openai.auth keeps OpenAI requests on your API key, which is metered. Signing in changes nothing until you change it. Your code goes to OpenAI either way.";
        let missing = "Your setting providers.openai.auth chooses the API key, but no OpenAI API key was found. Your code goes to OpenAI either way.";
        let warning = "providers.openai.baseUrl is set, and a ChatGPT plan request goes only to https://api.openai.com. Remove the setting, or pass --openai-auth api-key to keep the gateway on the key.\n";
        let mut cmd = Commands::new(&launch);
        for (auth, has_key, second, extra) in [
            (OpenAiAuthChoice::Auto, true, normal, ""),
            (OpenAiAuthChoice::ApiKey, true, key, ""),
            (OpenAiAuthChoice::ApiKey, false, missing, ""),
            (OpenAiAuthChoice::ChatGpt, true, normal, warning),
        ] {
            cmd.has_key = has_key;
            cmd.home = OpenAiSettings {
                auth,
                base_url_set: !extra.is_empty(),
            };
            let expected = format!(
                "Continue with ChatGPT\n{second}\n\
                The sign-in is kept in ~/.fusor/chatgpt-auth.json. fusor logout (or /logout) removes it.\n\
                Turns on your ChatGPT plan use your plan's allowance. If you allowed it in ChatGPT, they can also spend your credits. Fusor cannot show what they cost; dollar budgets do not count them.\n\
                {extra}Open this page in a browser to sign in:"
            );
            let mut port = 0;
            let show = |text: &str, _| {
                let (lines, url) = text.rsplit_once('\n').unwrap();
                assert_eq!(lines, expected);
                assert!(url.starts_with(&fake.uri()));
                let redirect = param(url, "redirect_uri").unwrap();
                port = url::Url::parse(&redirect).unwrap().port().unwrap();
                false
            };
            let result = cmd
                .run_login(args(), fake.client(), true, show, never)
                .await;
            assert_eq!(result.0, 1);
            assert!(result.1.starts_with("Could not show the sign-in page."));
            assert_ne!(port, 0);
            assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
        }
        assert_eq!(fake.requests_to("/v1/models").await, 0);
        assert!(fake.token_bodies().await.is_empty());
    }

    #[test]
    fn piped_output_never_receives_the_sign_in_page() {
        const PIPE: &str = "FUSOR_TEST_LOGIN_PIPE";
        if env::var_os(PIPE).is_some() {
            println!("command begins");
            let code = login::run(async |_| {
                let (_home, launch, fake) = fixture().await;
                // A returning account may reach presentation without a terminal.
                sign_in(&launch, &fake).await;
                let show = |page: &str, flag| {
                    let shown = login::present(page, flag);
                    assert!(!shown);
                    shown
                };
                Commands::new(&launch)
                    .run_login(args(), fake.client(), login::can_ask(), show, never)
                    .await
            });
            process::exit(code.into());
        }
        let home = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let child = process::Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .current_dir(home.path())
            .env_clear()
            .env("HOME", home.path())
            .env("FUSOR_HOME", home.path().join(".fusor"))
            .env(PIPE, "1")
            .output()
            .unwrap();
        assert_eq!(child.status.code(), Some(1));
        // Only the harness prefix and our marker may have reached the pipe.
        assert!(child.stdout.ends_with(b"command begins\n"));
        assert!(child.stderr == b"Could not show the sign-in page.\n");
    }

    fn param(url: &str, name: &str) -> Option<String> {
        url::Url::parse(url)
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into_owned())
    }

    async fn never(_: Vec<String>) -> bool {
        panic!("unexpected question")
    }

    fn args() -> LoginArgs {
        LoginArgs {
            port: Some(0),
            ..Default::default()
        }
    }

    #[derive(Parser)]
    #[command(name = "fusor")]
    enum Cli {
        Login(LoginArgs),
        Logout(LogoutArgs),
    }

    fn parse(args: &str) -> Cli {
        Cli::try_parse_from(std::iter::once("fusor").chain(args.split_whitespace())).unwrap()
    }

    #[tokio::test]
    async fn the_login_parser_passes_the_four_options_unchanged() {
        let help = Cli::try_parse_from(["fusor", "--help"])
            .err()
            .unwrap()
            .to_string();
        assert!(help.contains("Sign in with ChatGPT for OpenAI requests."));
        assert!(help.contains("Revoke and remove the ChatGPT sign-in."));
        let reject = |form: &str| {
            let args = std::iter::once("fusor").chain(form.split_whitespace());
            let error = Cli::try_parse_from(args).err().unwrap();
            assert_eq!(error.exit_code(), 2, "{form}");
        };
        for opt in ["--switch", "--port 1", "--no-browser", "--reconsent"] {
            reject(&format!("login --status {opt}"));
            reject(&format!("logout {opt}"));
        }
        for port in ["0", "65536", "-1", "", "x"] {
            reject(&format!("login --port {port}"));
        }
        reject("login --forget");
        reject("login --device");
        reject("logout --status");
        assert!(matches!(parse("login --status"), Cli::Login(a) if a.status));
        assert!(matches!(parse("logout"), Cli::Logout(a) if !a.forget));
        assert!(matches!(parse("logout --forget"), Cli::Logout(a) if a.forget));
        let (_home, launch, fake) = fixture().await;
        let all = "login --switch --reconsent --no-browser --port 65535";
        for (form, port) in [
            ("login", None),
            ("login --port 1 --switch", Some(1)),
            ("login --no-browser", None),
            ("login --reconsent", None),
            (all, Some(65535)),
        ] {
            let Cli::Login(mut args) = parse(form) else {
                panic!()
            };
            let opts = Options::from(&args);
            let consent = form.contains("--reconsent");
            assert_eq!(opts.port, port);
            assert_eq!(opts.switch, form.contains("--switch"));
            assert_eq!(opts.reconsent, consent);
            args.port = Some(0);
            let show = |page: &str, flag| {
                let url = page.lines().last().unwrap();
                let prompt = param(url, "prompt");
                assert_eq!(prompt.as_deref(), consent.then_some("consent"));
                assert_eq!(flag, form.contains("--no-browser"));
                false
            };
            let cmd = Commands::new(&launch);
            let result = cmd.run_login(args, fake.client(), true, show, never).await;
            assert_eq!(result.1, "Could not show the sign-in page.");
        }
    }

    async fn fixture() -> (tempfile::TempDir, Launch, FakeIssuer) {
        let home = tempfile::tempdir().unwrap();
        let env = [("HOME".into(), home.path().display().to_string())].into();
        let fs = StdFs::new(&env);
        let cwd = home.path().join("project");
        let mut paths = ConfigPaths::from_env(&env, &cwd, &fs);
        paths.managed_dir = None;
        fs::create_dir(&paths.fusor_dir).unwrap();
        fs::set_permissions(&paths.fusor_dir, fs::Permissions::from_mode(0o700)).unwrap();
        (home, Launch { env, fs, paths }, FakeIssuer::start().await)
    }

    const REGISTER: Browser<'_> = Browser::Approve {
        client_id: Some("fake-id"),
    };

    async fn attempt(
        launch: &Launch,
        fake: &FakeIssuer,
        browser: Browser<'_>,
        switch: bool,
        ask: impl AsyncFnOnce(Vec<String>) -> bool,
    ) -> Outcome {
        let (send, page) = oneshot::channel();
        let show = |text: &str, _| send.send(text.lines().last().unwrap().to_owned()).is_ok();
        let args = LoginArgs { switch, ..args() };
        let command = Commands::new(launch);
        let sign_in = command.run_login(args, fake.client(), true, show, ask);
        let browser = async {
            let Ok(page) = page.await else { return };
            if matches!(browser, Browser::Deny(_)) {
                return browse(&page, browser).await;
            }
            if std::env::var_os(CHILD).is_some() {
                println!("waiting for browser");
                let timeout = std::time::Duration::from_secs(10);
                assert!(fusor_tools::poll_input(&std::io::stdin(), timeout).unwrap());
            }
            let nonce = param(&page, "nonce").unwrap();
            let claims = json!({"iss": fake.uri(), "sub": "first", "aud": "fake-id",
                "exp": 4102444800u64, "nonce": nonce, "email": "a@example.test", "email_verified": true});
            fake.token_answers(vec![fake.grant_with(claims, flow::PLAN_SCOPE, json!({}))])
                .await;
            browse(&page, browser).await;
        };
        tokio::join!(sign_in, browser).0
    }

    #[test]
    fn login_status_leaves_a_schema_2_home_untouched() {
        const CHILD: &str = "FUSOR_TEST_LOGIN_STATUS";
        if env::var_os(CHILD).is_some() {
            let Cli::Login(args) = parse("login --status") else {
                unreachable!()
            };
            process::exit(args.run().into());
        }
        let home = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let dir = home.path().join(".fusor");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let root = dir.join("store.json");
        let old = br#"{"schema":2}"#;
        fs::write(&root, old).unwrap();
        let child = process::Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .current_dir(home.path())
            .env_clear()
            .env("HOME", home.path())
            .env("FUSOR_HOME", &dir)
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        assert!(String::from_utf8_lossy(&child.stdout).contains("ChatGPT sign-in: no record"));
        assert_eq!(fs::read(root).unwrap(), old);
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn fusor_login_opens_the_store_and_migrates_it() {
        let (_home, launch, fake) = fixture().await;
        let cmd = Commands::new(&launch);
        let dir = &launch.paths.fusor_dir;
        let root = dir.join("store.json");
        let marker = || fs::read_to_string(&root).unwrap();
        fs::write(&root, r#"{"schema":5}"#).unwrap();
        let blocked = cmd
            .run_login(args(), fake.client(), true, |_, _| panic!(), never)
            .await;
        assert_eq!(blocked.0, 1);
        assert!(blocked.1.starts_with("fusor: session store schema 5"));
        let discovery = "/.well-known/openid-configuration";
        assert_eq!(fake.requests_to(discovery).await, 0);
        assert_eq!(marker(), r#"{"schema":5}"#);
        fs::write(&root, r#"{"schema":2}"#).unwrap();
        assert_eq!(cmd.status().0, 0);
        assert_eq!(marker(), r#"{"schema":2}"#);
        let mut shown = false;
        let show = |page: &str, _| {
            assert!(page.lines().last().unwrap().starts_with(&fake.uri()));
            assert_eq!(marker(), r#"{"schema":4}"#);
            assert!(!store::path(dir).exists());
            shown = true;
            false
        };
        let stopped = cmd
            .run_login(args(), fake.client(), true, show, never)
            .await;
        assert!(shown && stopped.0 == 1);
    }

    #[tokio::test]
    async fn a_folder_cannot_start_or_confirm_login() {
        let (home, launch, fake) = fixture().await;
        let file = home.path().join("project/.fusor/settings.json");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            file,
            r#"{"providers":{"openai":{"auth":"apiKey","baseUrl":"https://invalid.test"}},
            "env":{"OPENAI_API_KEY":"fake-key","FUSOR_LOGIN":"yes"},"permissions":{"allow":["*"]},
            "login":true,"answer":"yes"}"#,
        )
        .unwrap();
        let cmd = Commands::new(&launch);
        assert!(!cmd.has_key && cmd.home == OpenAiSettings::default());
        assert_eq!(cmd.status().0, 0);
        let mut login = args();
        login.no_browser = true;
        let no = cmd
            .run_login(login, fake.client(), false, |_, _| panic!(), never)
            .await;
        assert_eq!(no.0, 2);
        assert_eq!(no.1, "fusor login needs a terminal to confirm the account.");
        let root = &launch.paths.fusor_dir;
        fs::write(root.join("store.json"), r#"{"schema":99}"#).unwrap();
        let blocked = attempt(&launch, &fake, REGISTER, false, never).await;
        assert!(blocked.0 == 1 && blocked.1.starts_with("fusor: session store schema 99"));
        fs::remove_file(root.join("store.json")).unwrap();
        let discovery = "/.well-known/openid-configuration";
        assert_eq!(fake.requests_to(discovery).await, 0);
        fake.revocation_answers(vec![200]).await;
        let result = attempt(&launch, &fake, REGISTER, false, async |lines| {
            assert_eq!(lines, ["Signed in to ChatGPT as a@example.test."]);
            false
        })
        .await;
        assert_eq!(result.0, 1);
        assert_eq!(result.1, DECLINED);
        let saved = store::load(&launch.paths.fusor_dir).unwrap().unwrap();
        assert!(saved.tokens.is_none());
    }

    #[tokio::test]
    async fn a_failed_first_sign_in_says_the_key_stays_in_use() {
        let (_home, mut launch, fake) = fixture().await;
        launch
            .env
            .insert("OPENAI_API_KEY".into(), "fake-key".into());
        let deny = Browser::Deny("access_denied");
        let note = "\nYour OpenAI API key stays in use.";
        let cmd = Commands::new(&launch);
        let dir = &launch.paths.fusor_dir;
        let timeout = SignInError::Listen(crate::chatgpt::listener::ListenError::TimedOut);
        let expected = format!("fusor: timed out waiting for sign-in{note}");
        assert_eq!(cmd.failure(timeout), (1, expected));
        let denied = |switch| attempt(&launch, &fake, deny, switch, never);
        let failed = denied(false).await;
        assert_eq!(failed.0, 1);
        let message = "fusor: ChatGPT sign-in was denied (access_denied)";
        assert_eq!(failed.1, format!("{message}{note}"));
        fake.revocation_answers(vec![400]).await;
        let declined = attempt(&launch, &fake, REGISTER, false, async |_| false).await;
        assert!(declined.1.contains("could not confirm") && declined.1.ends_with(note));
        let settings = dir.join("settings.json");
        fs::write(&settings, r#"{"providers":{"openai":{"auth":"chatgpt"}}}"#).unwrap();
        assert_eq!(denied(false).await.1, message);
        fs::remove_file(settings).unwrap();
        let stored = sign_in(&launch, &fake).await;
        let start = "Signed in as a@example.test.\nYour ChatGPT sign-in takes precedence";
        assert!(stored.starts_with(start));
        let changed = cmd.failure(SignInError::AccountChanged);
        assert!(!changed.1.contains(note));
        assert_eq!(denied(true).await.1, message);
        fake.revocation_answers(vec![200]).await;
        assert_eq!(cmd.run_logout(false, || Ok(fake.client())).await.0, 0);
        assert_eq!(denied(false).await, (1, format!("{message}{note}")));
    }

    #[tokio::test]
    async fn login_and_logout_without_a_key_only_name_a_key_when_forced() {
        let (_home, launch, fake) = fixture().await;
        let signed_in = "Signed in as a@example.test.";
        assert_eq!(sign_in(&launch, &fake).await, signed_in);
        fake.revocation_answers(vec![200]).await;
        let cmd = Commands::new(&launch);
        let result = cmd.run_logout(false, || Ok(fake.client())).await;
        assert_eq!(
            result,
            (0, "Signed out of ChatGPT.\nTokens revoked.".into())
        );

        let settings = launch.paths.fusor_dir.join("settings.json");
        fs::write(settings, r#"{"providers":{"openai":{"auth":"apiKey"}}}"#).unwrap();
        let missing = "Your setting providers.openai.auth chooses the API key, but no OpenAI API key was found.";
        assert_eq!(
            sign_in(&launch, &fake).await,
            format!("{signed_in}\n{missing}")
        );
    }

    async fn sign_in(launch: &Launch, fake: &FakeIssuer) -> String {
        let (code, text) = attempt(launch, fake, REGISTER, false, async |_| true).await;
        assert_eq!(code, 0);
        text
    }

    #[tokio::test]
    async fn unreadable_home_settings_allow_status_but_not_a_new_sign_in() {
        let (_home, mut launch, fake) = fixture().await;
        let dir = &launch.paths.fusor_dir;
        fs::write(dir.join("settings.json"), "{").unwrap();
        let cmd = Commands::new(&launch);
        let (code, status) = cmd.status();
        assert_eq!(code, 0);
        assert!(status.starts_with("ChatGPT sign-in: no record\n"));
        assert!(status.ends_with("OpenAI access: none (no sign-in or API key)"));
        let blocked = cmd
            .run_login(args(), fake.client(), true, |_, _| panic!(), never)
            .await;
        assert_eq!(blocked.0, 2);
        assert!(blocked.1.contains("Could not load ~/.fusor/settings.json"));
        assert_eq!(
            fake.requests_to("/.well-known/openid-configuration").await,
            0
        );
        launch
            .env
            .insert("OPENAI_API_KEY".into(), "fake-key".into());
        let (code, status) = Commands::new(&launch).status();
        assert_eq!(code, 0);
        assert!(status.ends_with("OpenAI access: API key (no ChatGPT sign-in)"));
    }

    #[tokio::test]
    async fn status_never_writes_or_contacts_the_issuer() {
        let (_home, launch, fake) = fixture().await;
        let dir = &launch.paths.fusor_dir;
        let cmd = Commands::new(&launch);
        assert_eq!(cmd.status(), (0,"ChatGPT sign-in: no record\nAccount: none\nPlan usage: not signed in\nRefresh token expires: not applicable\nOpenAI access: none (no sign-in or API key)".into()));
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
        let mut forced = Commands::new(&launch);
        forced.home.auth = OpenAiAuthChoice::Invalid;
        assert_eq!(forced.status().0, 2);
        forced.home.auth = OpenAiAuthChoice::ApiKey;
        let missing = r#"none (providers.openai.auth is "apiKey", no API key found)"#;
        assert!(forced.status().1.ends_with(missing));
        forced.home.auth = OpenAiAuthChoice::ChatGpt;
        let stop = "Launch would stop: No ChatGPT sign-in. Run fusor login.";
        assert!(forced.status().1.ends_with(stop));
        let file = store::path(dir);
        let check = |state: &str, usage: &str, expiry: &str| {
            let before = fs::read(&file).unwrap();
            let result = cmd.status();
            assert_eq!(result.0, 0);
            assert!(result.1.starts_with(&format!("ChatGPT sign-in: {state}\n")));
            assert!(result.1.contains(&format!(
                "Plan usage: {usage}\nRefresh token expires: {expiry}\n"
            )));
            assert!(!result.1.contains("fake-"));
            assert!(fs::read(&file).unwrap() == before);
            result.1
        };
        let empty = flow::empty_record();
        store::lock(dir).unwrap().write(&empty).unwrap();
        check("none", "not signed in", "not applicable");
        sign_in(&launch, &fake).await;
        let endpoint = "/.well-known/openid-configuration";
        let discovery = fake.requests_to(endpoint).await;
        let lock = store::lock(dir).unwrap();
        let mut record = lock.load().unwrap().unwrap();
        let temp = dir.join("chatgpt-auth.json.tmp");
        for (time, expiry) in [
            ("2026-12-10T10:15:00Z", "about 2027-01-09T10:15:00Z"),
            ("+262142-12-31T00:00:00Z", "unknown"),
        ] {
            record.tokens.as_mut().unwrap().refresh_issued_at = time.parse().unwrap();
            lock.write(&record).unwrap();
            fs::write(&temp, "stray").unwrap();
            let report = check("signed_in", "granted", expiry);
            assert!(report.ends_with("ChatGPT plan (a sign-in takes precedence)"));
            assert_eq!(fs::read_to_string(&temp).unwrap(), "stray");
        }
        record.plan_usage = false;
        lock.write(&record).unwrap();
        assert!(
            check("signed_in", "not granted", "unknown").ends_with("Run fusor login --reconsent.")
        );
        record.plan_usage = true;
        record.tokens = None;
        for (state, name) in [
            (store::State::Ended, "ended"),
            (store::State::SignedOut, "signed_out"),
        ] {
            record.state = state;
            lock.write(&record).unwrap();
            let text = check(name, "not signed in", "not applicable");
            assert_eq!(
                text.contains("Launch would stop: ChatGPT sign-in ended."),
                name == "ended"
            );
        }
        for (body, mode, remedy) in [
            ("bad", 0o600, "is damaged"),
            ("bad", 0o644, "chmod 600"),
            (r#"{"version":2}"#, 0o600, "upgrade Fusor"),
            (r#"{"version":1,"issuer":"other"}"#, 0o600, "another issuer"),
        ] {
            fs::write(&file, body).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            let (code, text) = cmd.status();
            assert!(code == 1 && text.contains(remedy) && text.contains(file.to_str().unwrap()));
        }
        assert_eq!(fake.requests_to(endpoint).await, discovery);
        assert_eq!(fake.token_bodies().await.len(), 1);
    }

    #[tokio::test]
    async fn logout_and_forget_have_different_effects() {
        let (_home, mut launch, fake) = fixture().await;
        launch
            .env
            .insert("OPENAI_API_KEY".into(), "fake-key".into());
        let dir = &launch.paths.fusor_dir;
        let cmd = Commands::new(&launch);
        let logout = || cmd.run_logout(false, || Ok(fake.client()));
        let forget = || cmd.run_logout(true, || panic!());
        let absent = (0, "Not signed in to ChatGPT.".into());
        assert_eq!(logout().await, absent);
        sign_in(&launch, &fake).await;
        let root = dir.clone();
        let rotate = move || {
            let lock = store::lock(&root).unwrap();
            let mut record = lock.load().unwrap().unwrap();
            record.tokens.as_mut().unwrap().refresh_token = "fake-rotated".into();
            lock.write(&record).unwrap();
        };
        fake.revocation_answer_after(rotate, 200).await;
        fake.revocation_answers(vec![400]).await;
        let (code, text) = logout().await;
        assert!(
            code == 0 && text.contains("could not confirm") && text.ends_with("which is metered.")
        );
        assert_eq!(fake.revocation_bodies().await.len(), 2);
        assert_eq!(logout().await, absent);
        assert!(!store::load(dir).unwrap().unwrap().clients.is_empty());
        fs::write(store::path(dir), "junk").unwrap();
        let tmp = dir.join("chatgpt-auth.json.tmp");
        fs::write(&tmp, "junk").unwrap();
        assert_eq!(logout().await.0, 1);
        assert!(forget().await.1.contains("Tokens were not revoked."));
        assert!(!store::path(dir).exists() && !tmp.exists());
        assert!(store::host_id_path(dir).exists() && dir.join("sessions").exists());
        assert_eq!(forget().await, absent);
    }

    const DECLINED: &str = "Not signed in. Nothing was stored.\nTokens revoked.";
    const CHILD: &str = "FUSOR_TEST_BROWSER_WAIT";

    #[tokio::test]
    async fn input_typed_during_the_browser_wait_does_not_answer_the_question() {
        use io::{Read, Write};
        use process::{Command, Stdio};
        if env::var_os(CHILD).is_some() {
            assert!(login::can_ask());
            let (_home, launch, fake) = fixture().await;
            fake.revocation_answers(vec![200]).await;
            let result = attempt(&launch, &fake, REGISTER, false, login::confirm).await;
            assert_eq!(result.1, DECLINED);
            println!("cleanup complete");
            return;
        }
        // Run just this test under a tty. No grant or URL crosses the process boundary.
        let mut script = Command::new("script");
        script.env("SHELL", "/bin/sh");
        let run = r#"stty rows 30 cols 100; exec "$TEST_EXE" --exact "$TEST_NAME" --nocapture"#;
        #[cfg(target_os = "macos")]
        script.args(["-q", "/dev/null", "sh", "-c", run]);
        #[cfg(target_os = "linux")]
        script.args(["-qec", run, "/dev/null"]);
        let mut child = script
            .env(CHILD, "1")
            .env("TERM", "xterm")
            .env("TEST_EXE", env::current_exe().unwrap())
            .env("TEST_NAME", std::thread::current().name().unwrap())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = child.stdout.take().unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut bytes = Vec::new();
        let wait = Duration::from_secs(10);
        for (marker, reply) in [
            ("waiting for browser", "yes12\r"),
            ("\x1b[6n", "\x1b[1;1R"),
            ("No row is marked", "\x03"),
            ("cleanup complete", ""),
        ] {
            while !String::from_utf8_lossy(&bytes).contains(marker) {
                assert!(fusor_tools::poll_input(&out, wait).unwrap(), "{marker}");
                let mut block = [0; 4096];
                let n = out.read(&mut block).unwrap();
                assert_ne!(n, 0, "{marker}");
                bytes.extend_from_slice(&block[..n]);
            }
            input.write_all(reply.as_bytes()).unwrap();
        }
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("account?") && !text.contains('❯'));
        assert!(child.wait().unwrap().success());
    }
}
