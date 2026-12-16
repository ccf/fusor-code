//! Browser sign-in for ChatGPT.

use std::{fmt, io, path::Path};

use fusor_protocol::Timestamp;
use fusor_secrets::Scanner;
use secrecy::{ExposeSecret, SecretString};
use time::SignedDuration;

use super::host::{self, HostIdError};
use super::idtoken::{self, IdTokenError};
use super::issuer::{DiscoveryError, Endpoints, IssuerClient};
use super::listener::{Callback, ClientId, Limits, ListenError, Listener, Port};
use super::random;
use super::store::{self, Account, Record, State, StoreError, Tokens};
use super::token::{self, Refusal, TokenError};
use SignInError::*;

// OpenAI's sign-in page, read 2026-12-15. Confirm on the first live run.
pub(crate) const NEW_CLIENT: &str = "dynamic_agent_client";
// OpenAI's sign-in page, read 2026-12-15. Confirm on the first live run.
pub(crate) const AGENT_NAME: &str = "Fusor";
// OpenAI's sign-in page, read 2026-12-15. Confirm on the first live run.
pub(crate) const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
// OpenAI's sign-in page, read 2026-12-15. Confirm on the first live run.
pub(crate) const SCOPES: [&str; 6] = [
    "openid",
    "profile",
    "email",
    "offline_access",
    "resource.invoke",
    PLAN_SCOPE,
];
// OpenAI's sign-in page, read 2026-12-15. Confirm on the first live run.
pub(crate) const HOST_ID_PARAM: &str = "ext_agent_host_id";

pub(crate) enum ClientChoice {
    New,
    Pending(String),
    Account { sub: String, client_id: String },
}

impl ClientChoice {
    fn id(&self) -> &str {
        match self {
            Self::New => NEW_CLIENT,
            Self::Pending(id) | Self::Account { client_id: id, .. } => id,
        }
    }
}

struct Attempt {
    state: String,
    nonce: String,
    verifier: SecretString,
}

fn authorise_url(
    endpoints: &Endpoints,
    choice: &ClientChoice,
    host_id: &str,
    redirect_uri: &str,
    attempt: &Attempt,
    reconsent: bool,
) -> String {
    let mut url = endpoints.authorization().clone();
    url.query_pairs_mut()
        .clear()
        .append_pair("response_type", "code")
        .append_pair("client_id", choice.id())
        .append_pair(HOST_ID_PARAM, host_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("scope", &SCOPES.join(" "))
        .append_pair("resource", token::RESOURCE)
        .append_pair("state", &attempt.state)
        .append_pair("nonce", &attempt.nonce)
        .append_pair("code_challenge_method", "S256")
        .append_pair("code_challenge", &random::challenge(&attempt.verifier));
    if matches!(choice, ClientChoice::New) {
        url.query_pairs_mut()
            .append_pair("agent_name_hint", AGENT_NAME);
    }
    if reconsent {
        url.query_pairs_mut().append_pair("prompt", "consent");
    }
    url.into()
}

pub(crate) fn has_plan_scope(scope: &str) -> bool {
    scope.split(' ').any(|word| word == PLAN_SCOPE)
}

pub(crate) struct Ctx<'a> {
    pub(crate) fusor_dir: &'a Path,
    pub(crate) client: &'a IssuerClient,
    pub(crate) scanner: &'a Scanner,
}

pub(crate) struct Options {
    pub(crate) switch: bool,
    pub(crate) reconsent: bool,
    pub(crate) port: Option<u16>,
}

pub(crate) struct SignedIn {
    pub(crate) email: Option<String>,
    pub(crate) plan_usage: bool,
    pub(crate) old_tokens_revoked: Option<bool>,
}

#[derive(Debug)]
pub(crate) enum SignInError {
    Store(StoreError),
    HostId(HostIdError),
    Random,
    Listen(ListenError),
    Discovery(DiscoveryError),
    Denied { error: String },
    NoClientId,
    OtherClient,
    OtherAccount,
    IdToken(IdTokenError),
    NoIdToken,
    Exchange(TokenError),
    ClientDropped,
}

impl fmt::Display for SignInError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Store(e) => e.fmt(f),
            HostId(e) => e.fmt(f),
            Random => random::RandomError.fmt(f),
            Listen(e) => e.fmt(f),
            Discovery(e) => e.fmt(f),
            Denied { error } => write!(f, "ChatGPT sign-in was denied ({error})"),
            NoClientId => f.write_str("the sign-in returned no usable client ID"),
            OtherClient => f.write_str("the sign-in did not confirm the expected client ID"),
            OtherAccount => f.write_str(
                "another account signed in. Use fusor login --switch to change accounts",
            ),
            IdToken(e) => e.fmt(f),
            NoIdToken => f.write_str("the sign-in server returned no ID token"),
            Exchange(e @ TokenError::Refused(Refusal::InvalidGrant)) => {
                write!(f, "{e}. Sign in again")
            }
            Exchange(e) => e.fmt(f),
            ClientDropped => {
                f.write_str("the sign-in server refused the client ID. Run `fusor login`")
            }
        }
    }
}

impl From<StoreError> for SignInError {
    fn from(error: StoreError) -> Self {
        Store(error)
    }
}

fn choose(record: Option<Record>, switch: bool) -> ClientChoice {
    let Some(record) = record else {
        return ClientChoice::New;
    };
    if !switch
        && let Some(Account { sub, .. }) = record.account
        && let Some(id) = record.clients.get(&sub)
    {
        return ClientChoice::Account {
            sub,
            client_id: id.clone(),
        };
    }
    record
        .pending_client
        .map_or(ClientChoice::New, ClientChoice::Pending)
}

pub(crate) fn port_for(options: &Options, choice: &ClientChoice) -> Port {
    options.port.map_or(
        Port::Default {
            may_fall_back: !matches!(choice, ClientChoice::New),
        },
        Port::Given,
    )
}

fn empty_record() -> Record {
    Record {
        state: State::None,
        account: None,
        clients: Default::default(),
        pending_client: None,
        plan_usage: false,
        notice_shown: false,
        tokens: None,
    }
}

// The guard lives only on the blocking task, even when the read or write fails.
async fn locked<T: Send + 'static>(
    dir: &Path,
    work: impl FnOnce(&store::Locked) -> Result<T, SignInError> + Send + 'static,
) -> Result<T, SignInError> {
    let home = dir.to_owned();
    tokio::task::spawn_blocking(move || work(&store::lock(&home)?))
        .await
        .map_err(|_| {
            Store(StoreError::Io {
                path: store::path(dir),
                error: io::Error::other("sign-in record task failed"),
            })
        })?
}

fn drop_client(lock: &store::Locked, id: &str) -> Result<(), SignInError> {
    if let Some(mut record) = lock.load()? {
        let count = record.clients.len();
        record.clients.retain(|_, saved| saved != id);
        if record.pending_client.as_deref() == Some(id) {
            record.pending_client = None;
        } else if record.clients.len() == count {
            return Ok(());
        }
        lock.write(&record)?;
    }
    Ok(())
}

pub(crate) async fn sign_in(
    ctx: &Ctx<'_>,
    options: &Options,
    present: impl FnOnce(&str),
) -> Result<SignedIn, SignInError> {
    sign_in_within(ctx, options, present, &Limits::SPEC, Timestamp::now).await
}

async fn sign_in_within(
    ctx: &Ctx<'_>,
    options: &Options,
    present: impl FnOnce(&str),
    limits: &Limits,
    now: impl Fn() -> Timestamp + Send + 'static,
) -> Result<SignedIn, SignInError> {
    let (dir, client, scanner) = (ctx.fusor_dir, ctx.client, ctx.scanner);
    let consent = options.reconsent;
    let switch = options.switch;
    let choice = choose(store::load(dir)?, switch);
    let host = host::load_or_create(dir).map_err(HostId)?;
    let endpoints = client.discover().await.map_err(Discovery)?;
    let listener = Listener::bind(port_for(options, &choice))
        .await
        .map_err(Listen)?;
    let redirect = listener.redirect_uri();
    let attempt = Attempt {
        state: random::public32().map_err(|_| Random)?,
        nonce: random::public32().map_err(|_| Random)?,
        verifier: random::verifier(scanner).map_err(|_| Random)?,
    };
    present(&authorise_url(
        endpoints, &choice, &host, &redirect, &attempt, consent,
    ));
    let callback = listener
        .wait_within(&attempt.state, limits)
        .await
        .map_err(Listen)?;
    let (code, returned) = match callback {
        Callback::Denied { error } => return Err(Denied { error }),
        Callback::Code { code, client_id } => (code, client_id),
    };
    scanner.learn("chatgpt sign-in code", code.expose_secret());
    let id = match (&choice, returned) {
        (ClientChoice::New, ClientId::Given(id)) if id != NEW_CLIENT => {
            let pending = id.clone();
            locked(dir, move |lock| Ok(lock.set_pending_client(&pending)?)).await?;
            id
        }
        (ClientChoice::New, _) => return Err(NoClientId),
        (_, ClientId::Absent) => choice.id().to_owned(),
        (_, ClientId::Given(id)) if id == choice.id() => id,
        _ => return Err(OtherClient),
    };
    let exchange = token::exchange(client, scanner, &code, &attempt.verifier, &redirect, &id);
    let grant = match exchange.await {
        Ok(grant) => grant,
        Err(TokenError::Refused(Refusal::InvalidClient)) => {
            locked(dir, move |lock| drop_client(lock, &id)).await?;
            return Err(ClientDropped);
        }
        Err(error) => return Err(Exchange(error)),
    };
    let issued = now();
    let malformed = || Exchange(TokenError::Malformed);
    let refresh = grant.refresh_token.ok_or_else(malformed)?;

    // All failures from verification through the write share one revocation path.
    let saved = async {
        let jwt = grant.id_token.ok_or(NoIdToken)?;
        let keys = idtoken::fetch_keys(client).await.map_err(IdToken)?;
        let expected = idtoken::Expected {
            issuer: client.issuer(),
            client_id: &id,
            nonce: &attempt.nonce,
        };
        let claims = idtoken::verify(&jwt, &keys, &expected, now()).map_err(IdToken)?;
        drop(jwt);
        let used = id.clone();
        let refresh_token = refresh.clone();
        let write = move |lock: &store::Locked| {
            let mut record = lock.load()?.unwrap_or_else(empty_record);
            let sub = claims.sub;
            let other_now = record.account.as_ref().is_some_and(|a| a.sub != sub);
            let other_before =
                matches!(choice, ClientChoice::Account { sub: prior, .. } if prior != sub);
            if !switch && (other_now || other_before) {
                return Err(OtherAccount);
            }
            // The running session may have rotated its tokens during the browser wait.
            // Capture its client too, before a switch back replaces that same entry.
            let old = if switch {
                record.tokens.take().map(|tokens| {
                    let client = record
                        .account
                        .as_ref()
                        .and_then(|a| record.clients.get(&a.sub));
                    (tokens, client.cloned())
                })
            } else {
                None
            };
            let stored = now();
            let scope = grant.scope.unwrap_or_default();
            let plan_usage = has_plan_scope(&scope);
            record.state = State::SignedIn;
            record.account = Some(Account {
                sub: sub.clone(),
                email: claims.email.clone(),
            });
            if record.pending_client.as_ref() == Some(&used) {
                record.pending_client = None;
            }
            record.clients.insert(sub, used);
            let lifetime =
                SignedDuration::seconds(i64::try_from(grant.expires_in).map_err(|_| malformed())?);
            record.tokens = Some(Tokens {
                access_token: grant.access_token.expose_secret().to_owned(),
                refresh_token: refresh_token.expose_secret().to_owned(),
                scope,
                refresh_issued_at: issued,
                expires_at: issued.checked_add(lifetime).ok_or_else(malformed)?,
                earliest_refresh_at: grant
                    .earliest_refresh_at
                    .or_else(|| stored.checked_add(SignedDuration::seconds(60)))
                    .ok_or_else(malformed)?,
            });
            record.plan_usage = plan_usage;
            record.notice_shown = false;
            lock.write(&record)?;
            let result = SignedIn {
                email: claims.email,
                plan_usage,
                old_tokens_revoked: None,
            };
            Ok((result, old))
        };
        locked(dir, write).await
    }
    .await;
    let (mut result, old) = match saved {
        Ok(saved) => saved,
        Err(error) => {
            token::revoke(client, &refresh, &id).await;
            return Err(error);
        }
    };
    if let Some((tokens, old_id)) = old {
        scanner.learn("chatgpt access token", &tokens.access_token);
        scanner.learn("chatgpt refresh token", &tokens.refresh_token);
        result.old_tokens_revoked = Some(match old_id {
            Some(old_id) => {
                let old_refresh = SecretString::from(tokens.refresh_token);
                token::revoke(client, &old_refresh, &old_id).await == token::Revoked::Yes
            }
            None => false,
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, fs, os::unix::fs::PermissionsExt, time::Duration};

    use serde_json::{Value, json};
    use url::Url;
    use wiremock::ResponseTemplate;

    use super::*;
    use crate::chatgpt::fake::{Browser, FakeIssuer, TestClock, browse};
    use crate::chatgpt::issuer::HttpError;

    #[tokio::test]
    async fn the_authorisation_url_carries_no_token_and_never_reaches_a_log() {
        let fake = FakeIssuer::start().await;
        let client = fake.client();
        let endpoints = client.discover().await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let host = host::load_or_create(dir.path()).unwrap();
        let redirect = Listener::bind(Port::Given(0)).await.unwrap().redirect_uri();
        assert!(redirect.starts_with("http://127.0.0.1:") && redirect.ends_with("/auth/callback"));
        let attempt = Attempt {
            state: random::public32().unwrap(),
            nonce: random::public32().unwrap(),
            verifier: random::verifier(&Scanner::empty()).unwrap(),
        };
        let challenge = random::challenge(&attempt.verifier);
        let account = ClientChoice::Account {
            sub: "first".into(),
            client_id: "fake-account&client".into(),
        };
        for (choice, id) in [
            (ClientChoice::New, "dynamic_agent_client"),
            (ClientChoice::Pending("fake-pending".into()), "fake-pending"),
            (account, "fake-account&client"),
        ] {
            for consent in [false, true] {
                let url = authorise_url(endpoints, &choice, &host, &redirect, &attempt, consent);
                assert!(url.starts_with(&format!("{}/api/accounts/authorize?", fake.uri())));
                assert!(!url.contains(attempt.verifier.expose_secret()));
                let mut expected = BTreeMap::from([
                    ("response_type", "code"),
                    ("client_id", id),
                    ("ext_agent_host_id", &host),
                    ("redirect_uri", &redirect),
                    (
                        "scope",
                        "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
                    ),
                    ("resource", "https://api.openai.com/v1"),
                    ("state", &attempt.state),
                    ("nonce", &attempt.nonce),
                    ("code_challenge_method", "S256"),
                    ("code_challenge", &challenge),
                ]);
                if matches!(choice, ClientChoice::New) {
                    expected.insert("agent_name_hint", "Fusor");
                }
                if consent {
                    expected.insert("prompt", "consent");
                }
                for (key, value) in Url::parse(&url).unwrap().query_pairs() {
                    assert_eq!(expected.remove(key.as_ref()), Some(value.as_ref()));
                }
                assert!(expected.is_empty());
            }
        }
        for answer in [Browser::Deny("access_denied"), Browser::WrongState] {
            let mut rig = Rig::start(Some(signed_in())).await;
            let error = rig.run(answer, |_| {}).await.err().unwrap();
            assert!(matches!(
                error,
                Denied { .. } | Listen(ListenError::TimedOut)
            ));
            for text in [error.to_string(), format!("{error:?}")] {
                assert!(!text.contains(&rig.url));
                for name in ["state", "nonce", "code_challenge"] {
                    assert!(!text.contains(&rig.query()[name]));
                }
            }
        }
    }

    const START: &str = "2026-12-15T11:00:00Z";
    const EMAIL: &str = "first@example.test";
    const OLD: &str = "fake-old-client";
    const ISSUED: &str = "fake-new-client";
    const ACCESS: &str = "fake-access-1";
    const REFRESH: &str = "fake-refresh-1";
    const REGISTER: Browser<'static> = Browser::Approve {
        client_id: Some(ISSUED),
    };
    const REUSE: Browser<'static> = Browser::Approve { client_id: None };

    fn at(seconds: i64) -> Timestamp {
        START.parse::<Timestamp>().unwrap() + SignedDuration::seconds(seconds)
    }

    fn signed_in() -> Record {
        Record {
            state: State::SignedIn,
            account: Some(Account {
                sub: "first".into(),
                email: Some(EMAIL.into()),
            }),
            clients: BTreeMap::from([("first".into(), OLD.into())]),
            pending_client: None,
            plan_usage: true,
            notice_shown: true,
            tokens: Some(Tokens {
                access_token: "fake-old-access".into(),
                refresh_token: "fake-old-refresh".into(),
                scope: PLAN_SCOPE.into(),
                refresh_issued_at: at(-600),
                earliest_refresh_at: at(-540),
                expires_at: at(3000),
            }),
        }
    }

    fn signed_out() -> Record {
        Record {
            state: State::SignedOut,
            tokens: None,
            ..signed_in()
        }
    }

    fn write(dir: &Path, record: &Record) {
        store::lock_within(dir, Duration::from_millis(300))
            .unwrap()
            .write(record)
            .unwrap();
    }

    fn params(url: &str) -> BTreeMap<String, String> {
        Url::parse(url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    fn options(switch: bool) -> Options {
        Options {
            switch,
            reconsent: false,
            port: Some(0),
        }
    }

    struct Rig {
        dir: tempfile::TempDir,
        fake: FakeIssuer,
        scanner: Scanner,
        clock: TestClock,
        switch: bool,
        claims: Value,
        extra: Value,
        response: Option<ResponseTemplate>,
        on_token: Box<dyn Fn() + Send + Sync>,
        url: String,
        id: String,
    }

    impl Rig {
        async fn start(record: Option<Record>) -> Self {
            let dir = tempfile::tempdir().unwrap();
            if let Some(r) = record {
                write(dir.path(), &r);
            }
            Self {
                dir,
                fake: FakeIssuer::start().await,
                scanner: Scanner::empty(),
                clock: TestClock::at(START),
                switch: false,
                claims: json!({"sub":"first", "email":EMAIL, "exp":at(3600).timestamp_millis()/1000}),
                extra: json!({}),
                response: None,
                on_token: Box::new(|| {}),
                url: String::new(),
                id: String::new(),
            }
        }

        fn record(&self) -> Record {
            store::load(self.dir.path()).unwrap().unwrap()
        }

        fn file(&self) -> std::path::PathBuf {
            store::path(self.dir.path())
        }

        fn query(&self) -> BTreeMap<String, String> {
            params(&self.url)
        }

        fn learned(&self, value: &str) {
            assert!(!self.scanner.known_hits(value).is_empty());
            assert!(!self.scanner.redact(value).text.contains(value));
        }

        async fn revoked(&self, token: &str, id: &str, count: usize) {
            let forms = self.fake.revocation_bodies().await;
            assert_eq!(forms.len(), count);
            for form in forms {
                let fields: BTreeMap<_, _> = form.into_iter().collect();
                assert!(fields["token"] == token);
                assert_eq!(fields["token_type_hint"], "refresh_token");
                assert_eq!(fields["client_id"], id);
            }
        }

        async fn run(
            &mut self,
            answer: Browser<'_>,
            during: impl FnOnce(&Path),
        ) -> Result<SignedIn, SignInError> {
            let mut limits = Limits::SPEC;
            if matches!(answer, Browser::WrongState) {
                limits.wait = Duration::from_millis(100);
            }
            let ctx = Ctx {
                fusor_dir: self.dir.path(),
                scanner: &self.scanner,
                client: &self.fake.client(),
            };
            let options = options(self.switch);
            let (send, recv) = tokio::sync::oneshot::channel::<String>();
            let present = move |url: &str| send.send(url.to_owned()).unwrap();
            let login = sign_in_within(&ctx, &options, present, &limits, self.clock.reader());
            let browser = async {
                let url = recv.await.unwrap();
                during(self.dir.path());
                if let Browser::Approve { client_id } = &answer {
                    let args = params(&url);
                    let mut claims = self.claims.clone();
                    claims["iss"] = self.fake.uri().into();
                    claims["aud"] = client_id.unwrap_or(&args["client_id"]).into();
                    if claims["nonce"].is_null() {
                        claims["nonce"] = args["nonce"].clone().into();
                    }
                    self.id = self.fake.id_token(claims.clone());
                    let reply = self.response.take().unwrap_or_else(|| {
                        self.fake.grant_with(claims, PLAN_SCOPE, self.extra.clone())
                    });
                    let hook = std::mem::replace(&mut self.on_token, Box::new(|| {}));
                    self.fake.token_answer_after(hook, reply).await;
                }
                browse(&url, answer).await;
                url
            };
            let (result, url) = tokio::join!(login, browser);
            self.url = url;
            assert!(
                !self.url.contains("fake-old-access") && !self.url.contains("fake-old-refresh")
            );
            if let Err(error) = &result {
                for text in [error.to_string(), format!("{error:?}")] {
                    for value in ["fake-code-1", ACCESS, REFRESH, &self.id] {
                        assert!(value.is_empty() || !text.contains(value));
                    }
                }
            }
            result
        }
    }

    #[tokio::test]
    async fn a_first_sign_in_stores_the_tokens_and_learns_them_first() {
        for delay in [60, 600] {
            let mut r = Rig::start(None).await;
            if delay == 600 {
                r.extra["earliest_refresh_at"] = at(delay).rfc3339_seconds().into();
            }
            let result = r.run(REGISTER, |_| {}).await.unwrap();
            assert!(result.plan_usage && result.old_tokens_revoked.is_none());
            assert_eq!(result.email.as_deref(), Some(EMAIL));
            let record = r.record();
            assert!(record.state == State::SignedIn && record.plan_usage && !record.notice_shown);
            assert!(record.account == signed_in().account && record.pending_client.is_none());
            assert_eq!(record.clients["first"], ISSUED);
            let t = record.tokens.unwrap();
            assert!(t.access_token == ACCESS && t.refresh_token == REFRESH);
            assert_eq!(t.scope, PLAN_SCOPE);
            assert_eq!(t.refresh_issued_at, at(0));
            assert_eq!(t.expires_at, at(3600));
            assert_eq!(t.earliest_refresh_at, at(delay));
            let forms = r.fake.token_bodies().await;
            assert_eq!(forms.len(), 1);
            let form: BTreeMap<_, _> = forms[0].iter().cloned().collect();
            assert_eq!(form["client_id"], ISSUED);
            assert_eq!(form["redirect_uri"], r.query()["redirect_uri"]);
            assert_eq!(
                fs::metadata(r.file()).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert!(!fs::read_to_string(r.file()).unwrap().contains(&r.id));
            assert!(store::host_id_path(r.dir.path()).exists());
            let verifier = &form["code_verifier"];
            for secret in [ACCESS, REFRESH, &r.id, "fake-code-1", verifier] {
                r.learned(secret);
            }
        }
    }

    #[tokio::test]
    async fn the_token_times_are_read_after_the_waits_not_before_them() {
        for expiry in [3600, 120, 140] {
            let mut r = Rig::start(Some(signed_in())).await;
            r.claims["exp"] = (at(expiry).timestamp_millis() / 1000).into();
            let clock = r.clock.clone();
            r.on_token = Box::new(move || clock.advance(10));
            let clock = r.clock.clone();
            r.fake.key_set_answer_after(move || clock.advance(20)).await;
            let clock = r.clock.clone();
            let result = r.run(REUSE, |_| clock.advance(180)).await;
            if expiry == 3600 {
                result.unwrap();
                let t = r.record().tokens.unwrap();
                assert_eq!(t.refresh_issued_at, at(190));
                assert_eq!(t.expires_at, at(3790));
                assert_eq!(t.earliest_refresh_at, at(270));
            } else {
                assert!(matches!(result, Err(IdToken(IdTokenError::Expired))));
                assert!(r.record() == signed_in());
                r.revoked(REFRESH, OLD, 1).await;
            }
        }
    }

    fn refusal(code: &str) -> ResponseTemplate {
        ResponseTemplate::new(400).set_body_json(json!({"error":code}))
    }

    #[tokio::test]
    async fn a_new_client_id_is_kept_when_the_exchange_fails() {
        let refused = TokenError::Refused(Refusal::InvalidGrant);
        let transient = TokenError::Transient(HttpError::Status(500));
        for (response, expected) in [
            (refusal("invalid_grant"), refused),
            (ResponseTemplate::new(500), transient),
        ] {
            let mut r = Rig::start(None).await;
            r.response = Some(response);
            let dir = r.dir.path().to_owned();
            r.on_token = Box::new(move || {
                let lock = store::lock_within(&dir, Duration::from_millis(300)).unwrap();
                assert_eq!(
                    lock.load().unwrap().unwrap().pending_client.as_deref(),
                    Some(ISSUED)
                );
            });
            let error = r.run(REGISTER, |_| {}).await.err().unwrap();
            assert!(matches!(&error, Exchange(e) if *e == expected));
            if matches!(expected, TokenError::Refused(_)) {
                assert!(error.to_string().contains("Sign in again"));
            }
            let pending = r.record();
            assert!(pending.state == State::None && pending.tokens.is_none());
            assert_eq!(pending.pending_client.as_deref(), Some(ISSUED));
            r.response = Some(refusal("invalid_client"));
            let error = r.run(REUSE, |_| {}).await.err().unwrap();
            assert!(matches!(error, ClientDropped));
            assert!(error.to_string().contains("Run `fusor login`"));
            assert_eq!(r.query()["client_id"], ISSUED);
            assert!(!r.query().contains_key("agent_name_hint"));
            assert!(r.record().pending_client.is_none());
        }
    }

    #[tokio::test]
    async fn callback_client_ids_are_checked_before_any_exchange_or_write() {
        let account = || Some(signed_in());
        let pending = || {
            Some(Record {
                pending_client: Some(OLD.into()),
                ..empty_record()
            })
        };
        for (prior, id, ok) in [
            (None, Some(ISSUED), true),
            (None, Some(NEW_CLIENT), false),
            (None, None, false),
            (None, Some("fake bad id"), false),
            (account(), None, true),
            (account(), Some(OLD), true),
            (account(), Some(ISSUED), false),
            (account(), Some("fake bad id"), false),
            (account(), Some(NEW_CLIENT), false),
            (pending(), None, true),
            (pending(), Some(OLD), true),
            (pending(), Some(ISSUED), false),
            (pending(), Some("fake bad id"), false),
        ] {
            let new = prior.is_none();
            let mut r = Rig::start(prior).await;
            let before = (!new).then(|| fs::read(r.file()).unwrap());
            let result = r.run(Browser::Approve { client_id: id }, |_| {}).await;
            r.learned("fake-code-1");
            let forms = r.fake.token_bodies().await;
            assert_eq!(forms.len(), usize::from(ok));
            if ok {
                result.unwrap();
                let used = if new { ISSUED } else { OLD };
                assert!(forms[0].contains(&("client_id".into(), used.into())));
                let record = r.record();
                assert_eq!(record.clients["first"], used);
                assert!(record.state == State::SignedIn && record.pending_client.is_none());
                let tokens = record.tokens.unwrap();
                assert!(tokens.access_token == ACCESS && tokens.refresh_token == REFRESH);
            } else {
                assert!(matches!(
                    (new, result),
                    (true, Err(NoClientId)) | (false, Err(OtherClient))
                ));
                match before {
                    Some(bytes) => assert!(fs::read(r.file()).unwrap() == bytes),
                    None => assert!(!r.file().exists()),
                }
            }
        }
    }

    #[tokio::test]
    async fn an_invalid_client_drops_only_the_id_that_was_sent() {
        for replaced in [false, true] {
            let mut record = signed_in();
            record.pending_client = Some(ISSUED.into());
            let mut r = Rig::start(Some(record.clone())).await;
            r.response = Some(refusal("invalid_client"));
            let result = r
                .run(REUSE, |dir| {
                    if replaced {
                        record
                            .clients
                            .insert("first".into(), "fake-replacement".into());
                        write(dir, &record);
                    } else {
                        record.clients.clear();
                    }
                })
                .await;
            assert!(matches!(result, Err(ClientDropped)));
            assert!(r.record() == record);
        }
    }

    #[tokio::test]
    async fn a_failed_switch_or_first_sign_in_changes_nothing() {
        for switch in [false, true] {
            let denied = Browser::Deny("access_denied");
            let answers = [denied, Browser::WrongState, REGISTER, REGISTER];
            for (index, answer) in answers.into_iter().enumerate() {
                let mut r = Rig::start(switch.then(signed_in)).await;
                r.switch = switch;
                r.claims["nonce"] = "fake-wrong-nonce".into();
                if index == 3 {
                    r.response = Some(ResponseTemplate::new(500));
                }
                let error = r.run(answer, |_| {}).await.err().unwrap();
                match (index, error) {
                    (0, Denied { error }) => assert_eq!(error, "access_denied"),
                    (1, Listen(ListenError::TimedOut))
                    | (2, IdToken(IdTokenError::Nonce))
                    | (3, Exchange(TokenError::Transient(HttpError::Status(500)))) => {}
                    _ => panic!("wrong error"),
                }
                let stored = store::load(r.dir.path()).unwrap();
                if switch || index >= 2 {
                    let mut expected = if switch { signed_in() } else { empty_record() };
                    expected.pending_client = (index >= 2).then(|| ISSUED.into());
                    assert!(stored == Some(expected));
                } else {
                    assert!(stored.is_none());
                }
                r.revoked(REFRESH, ISSUED, usize::from(index == 2)).await;
            }
        }
    }

    #[tokio::test]
    async fn a_reauthorisation_with_another_client_id_or_account_is_rejected() {
        let mut r = Rig::start(Some(signed_in())).await;
        assert!(matches!(r.run(REGISTER, |_| {}).await, Err(OtherClient)));
        assert!(r.fake.token_bodies().await.is_empty());
        assert!(r.record() == signed_in());
        for case in ["signed in", "signed out", "dropped", "forgotten"] {
            let mut record = if case == "signed out" {
                signed_out()
            } else {
                signed_in()
            };
            if case == "dropped" {
                record.clients.clear();
            }
            let mut r = Rig::start(Some(record.clone())).await;
            let before = fs::read(r.file()).unwrap();
            r.claims["sub"] = "second".into();
            let answer = if case == "dropped" { REGISTER } else { REUSE };
            let error = r
                .run(answer, |dir| {
                    if case == "forgotten" {
                        fs::remove_file(store::path(dir)).unwrap();
                    }
                })
                .await
                .err()
                .unwrap();
            assert!(matches!(error, OtherAccount));
            assert!(error.to_string().contains("--switch"));
            match case {
                "dropped" => {
                    record.pending_client = Some(ISSUED.into());
                    assert!(r.record() == record);
                }
                "forgotten" => assert!(!r.file().exists()),
                _ => assert!(fs::read(r.file()).unwrap() == before),
            }
            r.revoked(REFRESH, if case == "dropped" { ISSUED } else { OLD }, 1)
                .await;
            for secret in [ACCESS, REFRESH, &r.id] {
                r.learned(secret);
            }
        }
    }

    #[tokio::test]
    async fn an_id_token_that_fails_its_check_stores_nothing() {
        for missing in [false, true] {
            let mut r = Rig::start(Some(signed_in())).await;
            let mut bad = r.fake.id_token(json!({}));
            let start = bad.rfind('.').unwrap() + 1;
            let first = bad.as_bytes()[start];
            bad.replace_range(start..=start, if first == b'A' { "B" } else { "A" });
            r.extra["id_token"] = if missing { Value::Null } else { bad.into() };
            let error = r.run(REUSE, |_| {}).await.err().unwrap();
            assert!(matches!(
                (missing, error),
                (true, NoIdToken) | (false, IdToken(IdTokenError::Signature))
            ));
            assert!(r.record() == signed_in());
            r.revoked(REFRESH, OLD, 1).await;
        }
    }

    #[tokio::test]
    async fn a_grant_that_cannot_be_stored_is_revoked() {
        let mut r = Rig::start(Some(signed_in())).await;
        let dir = r.dir.path().to_owned();
        let (send, seen) = std::sync::mpsc::channel();
        let check = move || {
            let free = store::lock_within(&dir, Duration::from_millis(300)).is_ok();
            send.send(free).unwrap();
        };
        r.fake.revocation_answer_after(check, 200).await;
        let result = r
            .run(REUSE, |dir| fs::write(store::path(dir), "damaged").unwrap())
            .await;
        assert!(matches!(result, Err(Store(StoreError::Damaged { .. }))));
        assert!(seen.try_recv().unwrap());
        assert_eq!(fs::read_to_string(r.file()).unwrap(), "damaged");
        r.revoked(REFRESH, OLD, 1).await;
    }

    #[tokio::test]
    async fn a_pending_client_from_a_failed_switch_survives_a_reauthorisation() {
        let mut record = signed_in();
        record.pending_client = Some(ISSUED.into());
        let mut r = Rig::start(Some(record)).await;
        r.run(REUSE, |_| {}).await.unwrap();
        assert_eq!(r.query()["client_id"], OLD);
        assert_eq!(r.record().pending_client.as_deref(), Some(ISSUED));
        assert!(r.fake.revocation_bodies().await.is_empty());
    }

    #[tokio::test]
    async fn a_sign_in_without_the_plan_scope_is_kept_but_disabled() {
        for scope in [
            Some("openid profile"),
            Some("chatgpt.tokens.use.directory"),
            None,
        ] {
            let mut r = Rig::start(None).await;
            r.extra["scope"] = json!(scope);
            assert!(!r.run(REGISTER, |_| {}).await.unwrap().plan_usage);
            let record = r.record();
            assert!(record.state == State::SignedIn && !record.plan_usage);
            let tokens = record.tokens.unwrap();
            assert_eq!(tokens.scope, scope.unwrap_or_default());
            assert!(tokens.access_token == ACCESS && tokens.refresh_token == REFRESH);
        }
    }

    #[tokio::test]
    async fn an_unreadable_record_stops_sign_in_before_anything_is_shown() {
        let r = Rig::start(Some(signed_in())).await;
        let valid = fs::read_to_string(r.file()).unwrap();
        let mut missing: Value = serde_json::from_str(&valid).unwrap();
        missing["tokens"] = Value::Null;
        let ctx = Ctx {
            fusor_dir: r.dir.path(),
            client: &r.fake.client(),
            scanner: &r.scanner,
        };
        let options = options(false);
        for (text, mode) in [
            (valid, 0o644),
            ("not JSON".into(), 0o600),
            (missing.to_string(), 0o600),
            (json!({"version":2}).to_string(), 0o600),
            (
                json!({"version":1,"issuer":"https://example.test"}).to_string(),
                0o600,
            ),
        ] {
            fs::write(r.file(), &text).unwrap();
            fs::set_permissions(r.file(), fs::Permissions::from_mode(mode)).unwrap();
            let never = |_: &str| panic!("presented an unreadable sign-in");
            let result =
                sign_in_within(&ctx, &options, never, &Limits::SPEC, r.clock.reader()).await;
            assert!(matches!(result, Err(Store(_))));
            assert!(fs::read_to_string(r.file()).unwrap() == text);
            assert!(!store::host_id_path(r.dir.path()).exists());
            let path = "/.well-known/openid-configuration";
            assert_eq!(r.fake.requests_to(path).await, 0);
        }
    }

    #[test]
    fn a_new_registration_does_not_fall_back_from_a_busy_port() {
        let mut opts = options(false);
        for choice in [
            ClientChoice::New,
            ClientChoice::Pending(ISSUED.into()),
            choose(Some(signed_in()), false),
        ] {
            opts.port = None;
            let Port::Default { may_fall_back } = port_for(&opts, &choice) else {
                panic!()
            };
            assert_eq!(may_fall_back, !matches!(choice, ClientChoice::New));
            opts.port = Some(12345);
            assert!(matches!(port_for(&opts, &choice), Port::Given(12345)));
        }
        for (r, switch) in [
            (None, false),
            (Some(empty_record()), false),
            (Some(signed_in()), true),
        ] {
            assert!(matches!(choose(r, switch), ClientChoice::New));
        }
    }

    #[tokio::test]
    async fn a_switch_stores_the_new_account_then_revokes_the_old_tokens() {
        for status in [200, 503] {
            let mut r = Rig::start(Some(signed_in())).await;
            r.switch = true;
            r.claims["sub"] = "second".into();
            let dir = r.dir.path().to_owned();
            let (send, seen) = std::sync::mpsc::channel();
            let observe = move || {
                let lock = store::lock_within(&dir, Duration::from_millis(300)).unwrap();
                let record = lock.load().unwrap().unwrap();
                send.send(record.account.unwrap().sub).unwrap();
            };
            r.fake.revocation_answer_after(observe, status).await;
            if status == 503 {
                r.fake.revocation_answers(vec![503; 3]).await;
            }
            let result = r.run(REGISTER, |_| {}).await.unwrap();
            assert_eq!(r.query()["client_id"], "dynamic_agent_client");
            assert_eq!(seen.try_recv().unwrap(), "second");
            let record = r.record();
            assert!(record.state == State::SignedIn && record.pending_client.is_none());
            assert_eq!(record.account.unwrap().sub, "second");
            assert_eq!(record.clients["first"], OLD);
            assert_eq!(record.clients["second"], ISSUED);
            assert!(record.tokens.unwrap().refresh_token == REFRESH);
            assert_eq!(result.old_tokens_revoked, Some(status == 200));
            r.revoked("fake-old-refresh", OLD, if status == 200 { 1 } else { 4 })
                .await;
            r.learned("fake-old-access");
            r.learned("fake-old-refresh");
        }
    }

    #[tokio::test]
    async fn a_switch_revokes_the_token_the_record_holds_after_the_wait() {
        for id in [Some(OLD), Some("fake-replaced-client"), None] {
            let mut record = signed_in();
            record.pending_client = Some(ISSUED.into());
            let mut r = Rig::start(Some(record.clone())).await;
            r.switch = true;
            r.fake.revocation_answers(vec![200]).await;
            r.claims["sub"] = "second".into();
            let rotate = |dir: &Path| {
                record.tokens.as_mut().unwrap().refresh_token = "fake-rotated".into();
                record.clients = id.into_iter().map(|v| ("first".into(), v.into())).collect();
                write(dir, &record);
            };
            let result = r.run(REUSE, rotate).await.unwrap();
            assert_eq!(r.query()["client_id"], ISSUED);
            assert!(r.record().pending_client.is_none());
            assert_eq!(result.old_tokens_revoked, Some(id.is_some()));
            r.revoked(
                "fake-rotated",
                id.unwrap_or_default(),
                usize::from(id.is_some()),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn a_switch_back_to_a_known_account_replaces_its_client_id() {
        let mut r = Rig::start(Some(signed_in())).await;
        r.switch = true;
        r.fake.revocation_answers(vec![200]).await;
        let result = r.run(REGISTER, |_| {}).await.unwrap();
        assert_eq!(r.record().clients["first"], ISSUED);
        assert_eq!(result.old_tokens_revoked, Some(true));
        r.revoked("fake-old-refresh", OLD, 1).await;
    }

    #[tokio::test]
    async fn a_switch_from_a_signed_out_record_revokes_nothing() {
        let mut r = Rig::start(Some(signed_out())).await;
        r.switch = true;
        r.claims["sub"] = "second".into();
        let result = r.run(REGISTER, |_| {}).await.unwrap();
        assert_eq!(r.record().account.unwrap().sub, "second");
        assert_eq!(result.old_tokens_revoked, None);
        assert!(r.fake.revocation_bodies().await.is_empty());
    }
}
