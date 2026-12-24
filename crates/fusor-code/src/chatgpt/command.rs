//! Command decisions and closed output. Only the presentation callback sees the URL.

use std::sync::Arc;

use fusor_config::{OpenAiAuthChoice, OpenAiSettings, TrustState, load_settings};
use fusor_protocol::ProviderId;
use fusor_store::SessionStore;
use time::SignedDuration;
use tokio::sync::oneshot;

use super::bridge::Bridge;
use super::flow::{self, Ctx, Options, SignInError, SignOut, SignedIn};
use super::issuer::{Issuer, IssuerClient};
use super::{store, token};
use crate::access::{self, Access, Backend, Reason, SelectError, Selection, SignIn, Stop};
use crate::launch::PLAN_NOTICE;
use crate::login::{self, LoginArgs, LoginContext, LogoutArgs, Outcome, SIGNED_IN};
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
            let command = LoginContext::new(launch);
            if self.status {
                return command.status();
            }
            let result = self
                .sign_in(
                    &command,
                    login::can_ask(),
                    login::present_login_page,
                    login::confirm,
                )
                .await;
            login_outcome(result)
        })
    }

    pub(crate) async fn sign_in(
        &self,
        command: &LoginContext<'_>,
        terminal: bool,
        show: impl FnOnce(Option<&str>, &str, bool) -> bool,
        ask: impl AsyncFnOnce(Vec<String>) -> bool,
    ) -> Result<LoginSuccess, Outcome> {
        let client = IssuerClient::new(Issuer::openai())
            .map_err(|e| command.note_remaining_key(failed(e)))?;
        self.sign_in_with(command, client, terminal, show, ask)
            .await
    }

    async fn sign_in_with(
        &self,
        command: &LoginContext<'_>,
        client: IssuerClient,
        terminal: bool,
        show: impl FnOnce(Option<&str>, &str, bool) -> bool,
        ask: impl AsyncFnOnce(Vec<String>) -> bool,
    ) -> Result<LoginSuccess, Outcome> {
        let dir = &command.paths.fusor_dir;
        let store = SessionStore::open(dir).map_err(failed)?;
        command.selection()?;
        // A new record would make the unreadable choice of payer matter again.
        if command.home.auth == OpenAiAuthChoice::Unreadable {
            let text = SelectError::UnreadableSettings.message(command.paths);
            return Err((exit::USAGE, format!("fusor: {text}")));
        }
        let ctx = Ctx {
            fusor_dir: dir,
            client: &Arc::new(client),
            scanner: &command.scanner,
        };
        let warning = page_warning(command.home, command.has_key);
        let present = |url: &str, flag| show(warning.as_deref(), url, flag);
        let grant = authenticate(&ctx, &Options::from(self), terminal, present, ask)
            .await
            .map_err(|error| command.failure(error))?;
        Ok(LoginSuccess {
            _sub: grant.claims.sub,
            _store: store,
            plan_usage: grant.plan_usage,
            old_tokens_revoked: grant.old_tokens_revoked,
            home: command.home,
            has_key: command.has_key,
        })
    }
}

impl LogoutArgs {
    pub(crate) fn run(self) -> u8 {
        login::run(async |launch| {
            LoginContext::new(launch)
                .run_logout(self.forget, || IssuerClient::new(Issuer::openai()))
                .await
        })
    }
}

const MISSING_KEY: &str =
    "Your setting providers.openai.auth chooses the API key, but no OpenAI API key was found.";

fn page_warning(home: OpenAiSettings, has_key: bool) -> Option<String> {
    match (home.auth, has_key) {
        (OpenAiAuthChoice::ApiKey, false) => Some(format!("{MISSING_KEY} Your code goes to OpenAI either way.")),
        (OpenAiAuthChoice::ApiKey, true) => Some("Your setting providers.openai.auth keeps OpenAI requests on your API key, which is metered. Signing in changes nothing until you change it. Your code goes to OpenAI either way.".into()),
        _ if home.base_url_set => Some(access::stop_text(Stop::BaseUrl, has_key)),
        _ => None,
    }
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

pub(crate) struct LoginSuccess {
    // An in-process launch needs the verified subject and this already-open store.
    pub _sub: String,
    pub _store: SessionStore,
    pub plan_usage: bool,
    old_tokens_revoked: Option<bool>,
    home: OpenAiSettings,
    has_key: bool,
}

impl LoginSuccess {
    fn plan_ready(&self) -> bool {
        self.plan_usage && self.home.auth != OpenAiAuthChoice::ApiKey && !self.home.base_url_set
    }

    pub(crate) fn message(&self) -> String {
        let mut lines = Vec::new();
        let forced_key = self.home.auth == OpenAiAuthChoice::ApiKey;
        if !forced_key && self.has_key {
            lines.push(r#"Your ChatGPT sign-in takes precedence over your OpenAI API key. To use the key, set providers.openai.auth to "apiKey" in ~/.fusor/settings.json."#.into());
        }
        if let Some(revoked) = self.old_tokens_revoked {
            lines.push(if revoked {
                "Previous tokens revoked.".into()
            } else {
                "Fusor could not confirm revocation of the previous tokens. Disconnect the previous sign-in in ChatGPT's settings.".into()
            });
        }
        lines.push(SIGNED_IN.into());
        if self.plan_ready() {
            lines.push(PLAN_NOTICE.into());
        }
        if forced_key {
            lines.push(if self.has_key {
                "Your setting providers.openai.auth keeps OpenAI on your API key. Nothing changes."
                    .into()
            } else {
                MISSING_KEY.into()
            });
        } else if self.home.base_url_set {
            lines.push(access::stop_text(Stop::BaseUrl, self.has_key));
        }
        if !self.plan_usage {
            lines.push(format!(
                "Your plan does not grant usage to this app. Run fusor login --reconsent{}",
                access::key_clause(self.has_key)
            ));
        }
        lines.join("\n")
    }
}

fn login_outcome(result: Result<LoginSuccess, Outcome>) -> Outcome {
    let success = match result {
        Ok(success) => success,
        Err(outcome) => return outcome,
    };
    let mut text = success.message();
    if success.plan_ready() {
        text.push_str("\nRun fusor to start.");
    }
    (exit::OK, text)
}

impl<'a> LoginContext<'a> {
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
    use fusor_config::{ConfigPaths, StdFs};
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use std::{env, fs, io, process, time::Duration};

    use super::*;
    use crate::chatgpt::fake::{Browser, FakeIssuer, browse};
    use crate::chatgpt::listener::Listener;

    impl LoginArgs {
        // With a loopback issuer, the real issuer and opener future is never polled.
        pub(crate) async fn with_test_issuer(
            &self,
            command: &LoginContext<'_>,
            issuer: Option<login::tests::TestIssuer<'_>>,
            real: impl Future<Output = Result<LoginSuccess, Outcome>>,
        ) -> Result<LoginSuccess, Outcome> {
            let Some(issuer) = issuer else {
                return real.await;
            };
            self.sign_in_with(
                command,
                issuer.client,
                true,
                |warning, url, flag| {
                    assert!(warning.is_none() && !flag);
                    issuer.page.send(url.to_owned()).is_ok()
                },
                async |lines| {
                    login::tests::check_account(lines);
                    *issuer.asked = true;
                    true
                },
            )
            .await
        }
    }

    const SUCCESS: &str = "Signed in with ChatGPT.";
    const NOTICE: &str = "Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. Set a limit at https://chatgpt.com/settings/usage.";
    const INVITATION: &str = "Run fusor to start.";
    const PRECEDENCE: &str = r#"Your ChatGPT sign-in takes precedence over your OpenAI API key. To use the key, set providers.openai.auth to "apiKey" in ~/.fusor/settings.json."#;
    const GATEWAY: &str = "providers.openai.baseUrl is set, and a ChatGPT plan request goes only to https://api.openai.com. Remove the setting, or pass --openai-auth api-key to keep the gateway on the key.";
    const GATEWAY_NO_KEY: &str = "providers.openai.baseUrl is set, and a ChatGPT plan request goes only to https://api.openai.com. Remove the setting, or set an OpenAI API key and pass --openai-auth api-key to keep the gateway on the key.";

    #[tokio::test]
    async fn a_setting_for_the_key_changes_the_disclosure_before_the_browser() {
        let (_home, launch, fake) = fixture().await;
        let key = "Your setting providers.openai.auth keeps OpenAI requests on your API key, which is metered. Signing in changes nothing until you change it. Your code goes to OpenAI either way.";
        let missing = "Your setting providers.openai.auth chooses the API key, but no OpenAI API key was found. Your code goes to OpenAI either way.";
        let mut cmd = LoginContext::new(&launch);
        use OpenAiAuthChoice::*;
        for (auth, has_key, base_url_set, warning) in [
            (Auto, false, false, None),
            (Auto, true, false, None),
            (ApiKey, true, false, Some(key)),
            (ApiKey, false, false, Some(missing)),
            (ChatGpt, true, true, Some(GATEWAY)),
            (Auto, false, true, Some(GATEWAY_NO_KEY)),
            (ApiKey, true, true, Some(key)),
            (ApiKey, false, true, Some(missing)),
        ] {
            cmd.has_key = has_key;
            cmd.home = OpenAiSettings { auth, base_url_set };
            let mut port = 0;
            let show = |actual: Option<&str>, url: &str, flag| {
                assert_eq!(actual, warning);
                let text = login::tests::local_page(actual, url, flag, |_| panic!());
                let prefix = warning.map_or(String::new(), |line| format!("{line}\n"));
                assert_eq!(
                    text,
                    format!("{prefix}Open this page in a browser to sign in:\n{url}\n")
                );
                assert!(url.starts_with(&fake.uri()));
                let redirect = param(url, "redirect_uri").unwrap();
                port = url::Url::parse(&redirect).unwrap().port().unwrap();
                false
            };
            let login = LoginArgs {
                no_browser: true,
                ..args()
            };
            let sign_in = login.sign_in_with(&cmd, fake.client(), true, show, never);
            let (result, dropped) = Listener::observe_drop(sign_in).await;
            let result = result.err().unwrap();
            assert_eq!(result.0, 1);
            assert!(result.1.starts_with("Could not show the sign-in page."));
            assert_ne!(port, 0);
            assert_eq!(dropped, Some(([127, 0, 0, 1], port).into()));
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
                let show = |warning: Option<&str>, url: &str, flag| {
                    let shown = login::tests::without_opener(warning, url, flag);
                    assert!(!shown);
                    shown
                };
                let command = LoginContext::new(&launch);
                login_outcome(
                    args()
                        .sign_in_with(&command, fake.client(), login::can_ask(), show, never)
                        .await,
                )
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

    #[test]
    fn login_help_names_storage_and_logout() {
        let help = crate::Cli::try_parse_from(["fusor", "login", "--help"])
            .err()
            .unwrap()
            .to_string();
        let storage = "Fusor saves your sign-in to ~/.fusor/chatgpt-auth.json.";
        let logout = "Run fusor logout to remove it.";
        assert!(help.contains(&format!("{storage}\n{logout}\n")), "{help}");
        assert!(
            help.lines().any(|line| line
                .trim_end()
                .ends_with("Print the sign-in page without opening a browser.")),
            "{help}"
        );
        assert!(!help.contains("This is the default."));
        let ordinary = login::tests::local_page(None, "https://example.test/", false, |_| true);
        assert!(!ordinary.contains(storage) && !ordinary.contains(logout));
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
            let show = |_: Option<&str>, url: &str, flag| {
                let prompt = param(url, "prompt");
                assert_eq!(prompt.as_deref(), consent.then_some("consent"));
                assert_eq!(flag, form.contains("--no-browser"));
                false
            };
            let cmd = LoginContext::new(&launch);
            let result = args
                .sign_in_with(&cmd, fake.client(), true, show, never)
                .await
                .err()
                .unwrap();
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
        let args = LoginArgs { switch, ..args() };
        login_outcome(attempt_with(launch, fake, browser, args, flow::PLAN_SCOPE, ask).await)
    }

    async fn attempt_with(
        launch: &Launch,
        fake: &FakeIssuer,
        browser: Browser<'_>,
        args: LoginArgs,
        scope: &str,
        ask: impl AsyncFnOnce(Vec<String>) -> bool,
    ) -> Result<LoginSuccess, Outcome> {
        attempt_presenting(launch, fake, browser, args, scope, |_, _, _| {}, ask).await
    }

    async fn attempt_presenting(
        launch: &Launch,
        fake: &FakeIssuer,
        browser: Browser<'_>,
        args: LoginArgs,
        scope: &str,
        present: impl FnOnce(Option<&str>, &str, bool),
        ask: impl AsyncFnOnce(Vec<String>) -> bool,
    ) -> Result<LoginSuccess, Outcome> {
        let (send, page) = oneshot::channel();
        let show = |warning: Option<&str>, url: &str, flag| {
            present(warning, url, flag);
            send.send(url.to_owned()).is_ok()
        };
        let sub = if args.switch { "second" } else { "first" };
        let command = LoginContext::new(launch);
        let sign_in = args.sign_in_with(&command, fake.client(), true, show, ask);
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
            let claims = json!({"iss": fake.uri(), "sub": sub, "aud": "fake-id",
                "exp": 4102444800u64, "nonce": nonce, "email": "a@example.test", "email_verified": true});
            fake.token_answers(vec![fake.grant(claims, scope)]).await;
            browse(&page, browser).await;
        };
        tokio::join!(sign_in, browser).0
    }

    #[tokio::test]
    async fn the_opener_failure_still_accepts_a_callback() {
        use crate::opener::tests::{script, stand_in};
        for failure in [
            "missing",
            "permission",
            "exit",
            "signal",
            "timeout",
            "no-browser",
        ] {
            let (home, launch, fake) = fixture().await;
            let program = home.path().join("stand-in");
            let executable =
                |body: &str| script(&program, &format!(r#"echo started > "$0.started"; {body}"#));
            match failure {
                "permission" => fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap(),
                "exit" => executable("echo raw-error >&2; exit 17"),
                "signal" => executable("kill -TERM $$"),
                "timeout" => executable("exec /bin/sleep 12"),
                _ => {}
            }
            let no_browser = failure == "no-browser";
            let args = LoginArgs {
                no_browser,
                ..args()
            };
            let show = |warning: Option<&str>, url: &str, flag| {
                assert_eq!(flag, no_browser);
                let mut tried = false;
                let page = login::tests::local_page(warning, url, flag, |arg| {
                    assert_eq!(arg, url);
                    tried = true;
                    // The loopback issuer uses HTTP. Only the stand-in gets an HTTPS URL.
                    stand_in(&program, &arg.replacen("http://", "https://", 1))
                });
                assert_eq!(tried, !flag);
                assert_eq!(
                    program.with_extension("started").exists(),
                    matches!(failure, "exit" | "signal" | "timeout"),
                    "{failure}"
                );
                let expected = if flag {
                    format!("Open this page in a browser to sign in:\n{url}\n")
                } else {
                    format!(
                        "Opening your browser. If it does not open, use this page:\n{url}\nFusor couldn't open the page. Copy the URL above into your browser.\n"
                    )
                };
                assert_eq!(page, expected, "{failure}");
                assert!(!store::path(&launch.paths.fusor_dir).exists());
            };
            let mut asked = false;
            let ask = async |lines| {
                login::tests::check_account(lines);
                asked = true;
                true
            };
            let result =
                attempt_presenting(&launch, &fake, REGISTER, args, flow::PLAN_SCOPE, show, ask)
                    .await;
            assert!(asked);
            assert_eq!(
                login_outcome(result),
                (0, format!("{SUCCESS}\n{NOTICE}\n{INVITATION}"))
            );
            assert!(
                store::load(&launch.paths.fusor_dir)
                    .unwrap()
                    .unwrap()
                    .tokens
                    .is_some()
            );
        }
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
        let cmd = LoginContext::new(&launch);
        let dir = &launch.paths.fusor_dir;
        let root = dir.join("store.json");
        let marker = || fs::read_to_string(&root).unwrap();
        fs::write(&root, r#"{"schema":11}"#).unwrap();
        let blocked = args()
            .sign_in_with(&cmd, fake.client(), true, |_, _, _| panic!(), never)
            .await
            .err()
            .unwrap();
        assert_eq!(blocked.0, 1);
        assert!(blocked.1.starts_with("fusor: session store schema 11"));
        let discovery = "/.well-known/openid-configuration";
        assert_eq!(fake.requests_to(discovery).await, 0);
        assert_eq!(marker(), r#"{"schema":11}"#);
        fs::write(&root, r#"{"schema":2}"#).unwrap();
        assert_eq!(cmd.status().0, 0);
        assert_eq!(marker(), r#"{"schema":2}"#);
        let mut shown = false;
        let show = |_: Option<&str>, url: &str, _| {
            assert!(url.starts_with(&fake.uri()));
            assert_eq!(marker(), r#"{"schema":10}"#);
            assert!(!store::path(dir).exists());
            shown = true;
            false
        };
        let stopped = args()
            .sign_in_with(&cmd, fake.client(), true, show, never)
            .await
            .err()
            .unwrap();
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
        let cmd = LoginContext::new(&launch);
        assert!(!cmd.has_key && cmd.home == OpenAiSettings::default());
        assert_eq!(cmd.status().0, 0);
        let mut login = args();
        login.no_browser = true;
        let no = login
            .sign_in_with(&cmd, fake.client(), false, |_, _, _| panic!(), never)
            .await
            .err()
            .unwrap();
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
        let cmd = LoginContext::new(&launch);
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
        assert_eq!(
            stored,
            format!("{PRECEDENCE}\n{SUCCESS}\n{NOTICE}\n{INVITATION}")
        );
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
        assert_eq!(
            sign_in(&launch, &fake).await,
            format!("{SUCCESS}\n{NOTICE}\n{INVITATION}")
        );
        fake.revocation_answers(vec![200]).await;
        let cmd = LoginContext::new(&launch);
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
            format!("{SUCCESS}\n{missing}")
        );
    }

    #[tokio::test]
    async fn only_login_invites_a_new_launch() {
        let (_home, mut launch, fake) = fixture().await;
        let ending = format!("{SUCCESS}\n{NOTICE}\n{INVITATION}");
        fake.revocation_answers(vec![200]).await;
        let declined = attempt(&launch, &fake, REGISTER, false, async |_| false).await;
        assert_eq!(declined, (1, DECLINED.into()));
        assert_eq!(sign_in(&launch, &fake).await, ending);
        let again = LoginArgs {
            no_browser: true,
            reconsent: true,
            ..args()
        };
        let renewed = attempt_with(&launch, &fake, REGISTER, again, flow::PLAN_SCOPE, never)
            .await
            .unwrap();
        assert_eq!(renewed._sub, "first");
        assert!(renewed.plan_usage && renewed._store.latest_lead().unwrap().is_none());
        assert_eq!(renewed.message(), format!("{SUCCESS}\n{NOTICE}"));
        assert_eq!(login_outcome(Ok(renewed)), (0, ending.clone()));
        let status = LoginContext::new(&launch).status().1;
        assert!(status.contains("Account: a@example.test\n"));
        assert!(!status.contains(NOTICE) && !status.contains(INVITATION));

        let limited = attempt_with(&launch, &fake, REGISTER, args(), "openid", never)
            .await
            .unwrap();
        assert!(!limited.plan_usage);
        let remedy = "Your plan does not grant usage to this app. Run fusor login --reconsent.";
        assert_eq!(
            login_outcome(Ok(limited)),
            (0, format!("{SUCCESS}\n{remedy}"))
        );
        let settings = launch.paths.fusor_dir.join("settings.json");
        fs::write(
            &settings,
            r#"{"providers":{"openai":{"baseUrl":"https://example.test"}}}"#,
        )
        .unwrap();
        assert_eq!(
            sign_in(&launch, &fake).await,
            format!("{SUCCESS}\n{GATEWAY_NO_KEY}")
        );
        launch
            .env
            .insert("OPENAI_API_KEY".into(), "fake-key".into());
        assert_eq!(
            sign_in(&launch, &fake).await,
            format!("{PRECEDENCE}\n{SUCCESS}\n{GATEWAY}")
        );
        fs::write(&settings, r#"{"providers":{"openai":{"auth":"apiKey"}}}"#).unwrap();
        let key =
            "Your setting providers.openai.auth keeps OpenAI on your API key. Nothing changes.";
        assert_eq!(sign_in(&launch, &fake).await, format!("{SUCCESS}\n{key}"));
        fs::remove_file(settings).unwrap();
        fake.revocation_answers(vec![200]).await;
        let switched = attempt(&launch, &fake, REGISTER, true, async |_| true).await;
        assert_eq!(
            switched,
            (
                0,
                format!("{PRECEDENCE}\nPrevious tokens revoked.\n{ending}")
            )
        );

        let (_home, launch, fake) = fixture().await;
        sign_in(&launch, &fake).await;
        fake.revocation_answers(vec![400]).await;
        let switched = attempt(&launch, &fake, REGISTER, true, async |_| true).await;
        let warning = "Fusor could not confirm revocation of the previous tokens. Disconnect the previous sign-in in ChatGPT's settings.";
        assert_eq!(switched, (0, format!("{warning}\n{ending}")));
    }

    async fn sign_in(launch: &Launch, fake: &FakeIssuer) -> String {
        let (code, text) = attempt(launch, fake, REGISTER, false, async |_| true).await;
        assert_eq!(code, 0);
        text
    }

    #[tokio::test]
    async fn invalid_home_auth_stops_sign_in_before_discovery() {
        let (_home, launch, fake) = fixture().await;
        fs::write(
            launch.paths.fusor_dir.join("settings.json"),
            r#"{"providers":{"openai":{"auth":"bogus"}}}"#,
        )
        .unwrap();
        let cmd = LoginContext::new(&launch);
        let show = |_: Option<&str>, _: &str, _| panic!("unexpected sign-in page");
        let blocked = args()
            .sign_in_with(&cmd, fake.client(), true, show, never)
            .await
            .err()
            .unwrap();
        assert_eq!(blocked.0, 2);
        assert_eq!(
            blocked.1,
            r#"fusor: providers.openai.auth in ~/.fusor/settings.json must be "chatgpt" or "apiKey"."#
        );
        assert_eq!(
            fake.requests_to("/.well-known/openid-configuration").await,
            0
        );
    }

    #[tokio::test]
    async fn unreadable_home_settings_allow_status_but_not_a_new_sign_in() {
        let (_home, mut launch, fake) = fixture().await;
        let dir = &launch.paths.fusor_dir;
        fs::write(dir.join("settings.json"), "{").unwrap();
        let cmd = LoginContext::new(&launch);
        let (code, status) = cmd.status();
        assert_eq!(code, 0);
        assert!(status.starts_with("ChatGPT sign-in: no record\n"));
        assert!(status.ends_with("OpenAI access: none (no sign-in or API key)"));
        let blocked = args()
            .sign_in_with(&cmd, fake.client(), true, |_, _, _| panic!(), never)
            .await
            .err()
            .unwrap();
        assert_eq!(blocked.0, 2);
        assert!(blocked.1.contains("Could not load ~/.fusor/settings.json"));
        assert_eq!(
            fake.requests_to("/.well-known/openid-configuration").await,
            0
        );
        launch
            .env
            .insert("OPENAI_API_KEY".into(), "fake-key".into());
        let (code, status) = LoginContext::new(&launch).status();
        assert_eq!(code, 0);
        assert!(status.ends_with("OpenAI access: API key (no ChatGPT sign-in)"));
    }

    #[tokio::test]
    async fn status_never_writes_or_contacts_the_issuer() {
        let (_home, launch, fake) = fixture().await;
        let dir = &launch.paths.fusor_dir;
        let cmd = LoginContext::new(&launch);
        assert_eq!(cmd.status(), (0,"ChatGPT sign-in: no record\nAccount: none\nPlan usage: not signed in\nRefresh token expires: not applicable\nOpenAI access: none (no sign-in or API key)".into()));
        assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
        let mut forced = LoginContext::new(&launch);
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
        let cmd = LoginContext::new(&launch);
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
