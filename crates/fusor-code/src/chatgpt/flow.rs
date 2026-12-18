//! Browser sign-in for ChatGPT.

use std::{
    fmt, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use fusor_protocol::Timestamp;
use fusor_secrets::Scanner;
use secrecy::{ExposeSecret, SecretString};
use time::SignedDuration;
use tokio::sync::oneshot;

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
    url.set_fragment(None);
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
    pub(crate) client: &'a Arc<IssuerClient>,
    pub(crate) scanner: &'a Scanner,
}

pub(crate) struct Options {
    pub(crate) switch: bool,
    pub(crate) reconsent: bool,
    pub(crate) port: Option<u16>,
    pub(crate) no_browser: bool,
}

/// Supply a sender only when the terminal can ask. Dropping either end declines.
pub(crate) type Confirmation = oneshot::Sender<(ConfirmAccount, oneshot::Sender<bool>)>;

pub(crate) struct ConfirmAccount {
    sub: String,
    email: EmailMark,
}

enum EmailMark {
    Verified(String),
    Unverified(String),
    Dropped,
    Missing,
}

impl ConfirmAccount {
    fn new(claims: &idtoken::Claims) -> Self {
        let email = match &claims.email {
            Some(email) if claims.email_verified == Some(true) => {
                EmailMark::Verified(email.clone())
            }
            Some(email) => EmailMark::Unverified(email.clone()),
            None if claims.email_present => EmailMark::Dropped,
            None => EmailMark::Missing,
        };
        Self {
            sub: claims.sub.clone(),
            email,
        }
    }

    pub(crate) fn lines(&self) -> Vec<String> {
        let (account, warn) = match &self.email {
            EmailMark::Verified(email) => (format!("{email}."), !email.is_ascii()),
            EmailMark::Unverified(email) => (
                format!("{email}. OpenAI has not verified this address."),
                !email.is_ascii(),
            ),
            EmailMark::Dropped => (
                format!(
                    "account {}. OpenAI sent an email address that Fusor cannot show.",
                    self.sub
                ),
                false,
            ),
            EmailMark::Missing => (
                format!(
                    "account {}. OpenAI sent no email address for this account.",
                    self.sub
                ),
                false,
            ),
        };
        let mut lines = vec![format!("Signed in to ChatGPT as {account}")];
        if warn {
            lines.push("This address contains non-ASCII characters. Check it carefully.".into());
        }
        lines
    }

    async fn ask(self, confirm: Option<Confirmation>) -> bool {
        let Some(send) = confirm else {
            return false;
        };
        let (reply, answer) = oneshot::channel();
        send.send((self, reply)).is_ok() && matches!(answer.await, Ok(true))
    }
}

pub(crate) struct SignedIn {
    pub(crate) sub: String,
    pub(crate) email: Option<String>,
    // Evidence for the owner's check. Neither flag goes into the record.
    pub(crate) email_present: bool,
    pub(crate) email_verified: Option<bool>,
    // False when the record already named this account or held a client ID for it.
    pub(crate) new_account: bool,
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
    Denied {
        error: String,
    },
    NoClientId,
    OtherClient,
    OtherAccount,
    Presentation,
    NeedsTerminal,
    AccountChanged,
    Declined {
        cleanup: Option<StoreError>,
        revoked: token::Revoked,
    },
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
            Presentation => f.write_str("Could not show the sign-in page."),
            NeedsTerminal => f.write_str("fusor login needs a terminal to confirm the account."),
            AccountChanged => {
                f.write_str("The ChatGPT account changed during sign-in. Run fusor login again.")
            }
            Declined { .. } => f.write_str("Not signed in. Nothing was stored."),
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
        && let Some(id) = record.clients.get(&sub).filter(|id| !id.is_empty())
    {
        return ClientChoice::Account {
            sub,
            client_id: id.clone(),
        };
    }
    // An empty ID, which only a hand-edited record holds, is as good as none.
    record
        .pending_client
        .filter(|id| !id.is_empty())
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

pub(super) fn empty_record() -> Record {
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

fn task_failed(dir: &Path) -> StoreError {
    StoreError::Io {
        path: store::path(dir),
        error: io::Error::other("sign-in record task failed"),
    }
}

// The guard lives only on the blocking task, even when the read or write fails.
// The outer error is the lock's own; what the work returns is passed through.
pub(super) async fn locked<T: Send + 'static>(
    dir: &Path,
    wait: Duration,
    work: impl FnOnce(&store::Locked) -> T + Send + 'static,
) -> Result<T, StoreError> {
    let home = dir.to_owned();
    tokio::task::spawn_blocking(move || Ok(work(&store::lock_within(&home, wait)?)))
        .await
        .map_err(|_| task_failed(dir))?
}

fn drop_client(lock: &store::Locked, id: &str) -> Result<(), StoreError> {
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

// A pending client is kept so that a transient failure does not lose an issued ID.
// An answer that shows the ID is not this person's to use ends that reason. An
// account's own client ID is never pending, so this leaves it alone.
fn clear_pending(lock: &store::Locked, id: &str) -> Result<(), StoreError> {
    if let Some(mut record) = lock.load()?
        && record.pending_client.as_deref() == Some(id)
    {
        record.pending_client = None;
        lock.write(&record)?;
    }
    Ok(())
}

pub(crate) async fn sign_in(
    ctx: &Ctx<'_>,
    options: &Options,
    present: impl FnOnce(&str, bool) -> bool,
    confirm: Option<Confirmation>,
) -> Result<SignedIn, SignInError> {
    sign_in_within(
        ctx,
        options,
        present,
        confirm,
        &Limits::SPEC,
        Timestamp::now,
    )
    .await
}

async fn sign_in_within(
    ctx: &Ctx<'_>,
    options: &Options,
    present: impl FnOnce(&str, bool) -> bool,
    confirm: Option<Confirmation>,
    limits: &Limits,
    now: impl Fn() -> Timestamp + Send + 'static,
) -> Result<SignedIn, SignInError> {
    let (dir, client, scanner) = (ctx.fusor_dir, ctx.client, ctx.scanner);
    let consent = options.reconsent;
    let switch = options.switch;
    let record = store::load(dir)?;
    // Kept whatever client is chosen: the record may be gone after the wait.
    let prior = record
        .as_ref()
        .and_then(|record| record.account.as_ref())
        .map(|account| account.sub.clone());
    if (prior.is_none() || switch) && confirm.is_none() {
        return Err(NeedsTerminal);
    }
    let choice = choose(record, switch);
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
    scanner.learn("chatgpt state", &attempt.state);
    scanner.learn("chatgpt nonce", &attempt.nonce);
    let url = authorise_url(endpoints, &choice, &host, &redirect, &attempt, consent);
    if !present(&url, options.no_browser) {
        return Err(Presentation);
    }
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
            locked(dir, store::LOCK_WAIT, move |lock| {
                lock.set_pending_client(&pending)
            })
            .await??;
            id
        }
        (ClientChoice::New, _) => return Err(NoClientId),
        (_, ClientId::Absent) => choice.id().to_owned(),
        (_, ClientId::Given(id)) if id == choice.id() => id,
        (ClientChoice::Pending(sent), _) => {
            // Best effort: the refusal is the answer either way.
            let sent = sent.clone();
            let _ = locked(dir, store::LOCK_WAIT, move |lock| {
                clear_pending(lock, &sent)
            })
            .await;
            return Err(OtherClient);
        }
        _ => return Err(OtherClient),
    };
    let rest = Rest {
        dir: dir.to_owned(),
        client: Arc::clone(client),
        scanner: scanner.clone(),
        code,
        attempt,
        redirect,
        id,
        prior,
        switch,
        confirm,
    };
    // A caller that drops this future must not strand a grant: the task ends on its own.
    tokio::spawn(finish(rest, now))
        .await
        .map_err(|_| task_failed(dir))?
}

struct Rest {
    dir: PathBuf,
    client: Arc<IssuerClient>,
    scanner: Scanner,
    code: SecretString,
    attempt: Attempt,
    redirect: String,
    id: String,
    prior: Option<String>,
    switch: bool,
    confirm: Option<Confirmation>,
}

fn other_account(sub: &str, prior: Option<&str>, current: Option<&str>) -> bool {
    prior.is_some_and(|s| s != sub) || current.is_some_and(|s| s != sub)
}

async fn finish(
    rest: Rest,
    now: impl Fn() -> Timestamp + Send + 'static,
) -> Result<SignedIn, SignInError> {
    let Rest {
        dir,
        client,
        scanner,
        code,
        attempt,
        redirect,
        id,
        prior,
        switch,
        confirm,
    } = rest;
    let (dir, client) = (dir.as_path(), client.as_ref());
    let exchange = token::exchange(client, &scanner, &code, &attempt.verifier, &redirect, &id);
    let grant = match exchange.await {
        Ok(grant) => grant,
        Err(TokenError::Refused(Refusal::InvalidClient)) => {
            locked(dir, store::LOCK_WAIT, move |lock| drop_client(lock, &id)).await??;
            return Err(ClientDropped);
        }
        // A refused code says nothing about the client ID: a pending one is kept.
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
        // A sign-out, an ended sign-in or a forget invalidates an outstanding
        // answer. Rotating tokens for the same signed-in account does not.
        let loaded = store::load(dir)?;
        let state = loaded.as_ref().map(|r| r.state.clone());
        let current = loaded.and_then(|r| r.account).map(|a| a.sub);
        if !switch && other_account(&claims.sub, prior.as_deref(), current.as_deref()) {
            let _ = locked(dir, store::LOCK_WAIT, move |lock| {
                clear_pending(lock, &used)
            })
            .await;
            return Err(OtherAccount);
        }
        // A client for a previous account is not consent to switch back to it.
        let subject = Some(claims.sub.as_str());
        let ask = prior.as_deref() != subject || current.as_deref() != subject;
        // Forgetting the account during the browser wait can make a question
        // necessary even when the initial terminal check passed.
        let no_terminal = confirm.is_none();
        if ask && !ConfirmAccount::new(&claims).ask(confirm).await {
            let cleanup = locked(dir, store::LOCK_WAIT, move |lock| {
                clear_pending(lock, &used)
            })
            .await
            .flatten()
            .err();
            if no_terminal {
                return Err(NeedsTerminal);
            }
            return Err(Declined {
                cleanup,
                revoked: token::Revoked::No,
            });
        }
        let refresh_token = refresh.clone();
        let write = move |lock: &store::Locked| {
            let loaded = lock.load()?;
            let sub = claims.sub;
            let latest = loaded
                .as_ref()
                .and_then(|r| r.account.as_ref())
                .map(|a| a.sub.as_str());
            if !switch && other_account(&sub, prior.as_deref(), latest) {
                if ask {
                    return Err(AccountChanged);
                }
                // Only a client ID that is still pending. Best effort, as above.
                let _ = clear_pending(lock, &used);
                return Err(OtherAccount);
            }
            if state.as_ref() != loaded.as_ref().map(|r| &r.state) || current.as_deref() != latest {
                return Err(AccountChanged);
            }
            let known = latest == Some(sub.as_str());
            let mut record = loaded.unwrap_or_else(empty_record);
            let new_account = !known && !record.clients.contains_key(&sub);
            // The running session may have rotated its tokens during the browser wait.
            // Capture its client too, before a switch back replaces that same entry.
            let old = if switch {
                record.tokens.take().map(|tokens| {
                    let client = record
                        .account
                        .as_ref()
                        .and_then(|a| record.clients.get(&a.sub))
                        .filter(|id| !id.is_empty());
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
            record.clients.insert(sub.clone(), used);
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
                sub,
                email: claims.email,
                email_present: claims.email_present,
                email_verified: claims.email_verified,
                new_account,
                plan_usage,
                old_tokens_revoked: None,
            };
            Ok((result, old))
        };
        locked(dir, store::LOCK_WAIT, write).await?
    }
    .await;
    let (mut result, old) = match saved {
        Ok(saved) => saved,
        Err(mut error) => {
            let outcome = token::revoke(client, &refresh, &id).await;
            if let Declined { revoked, .. } = &mut error {
                *revoked = outcome;
            }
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

#[derive(Debug, PartialEq)]
pub(crate) enum SignOut {
    NoSignIn,
    Removed { revoked: Option<bool> },
}

pub(crate) async fn sign_out(ctx: &Ctx<'_>) -> Result<SignOut, StoreError> {
    sign_out_within(ctx, store::LOCK_WAIT).await
}

fn account_client(record: &Record) -> Option<&str> {
    let account = record.account.as_ref()?;
    record
        .clients
        .get(&account.sub)
        .map(String::as_str)
        .filter(|id| !id.is_empty())
}

async fn revoke_tokens(
    client: &IssuerClient,
    scanner: &Scanner,
    tokens: &Tokens,
    client_id: Option<&str>,
) -> bool {
    scanner.learn("chatgpt access token", &tokens.access_token);
    scanner.learn("chatgpt refresh token", &tokens.refresh_token);
    let Some(id) = client_id else {
        return false;
    };
    let refresh = SecretString::from(tokens.refresh_token.as_str());
    token::revoke(client, &refresh, id).await == token::Revoked::Yes
}

pub(super) async fn sign_out_within(
    ctx: &Ctx<'_>,
    lock_wait: Duration,
) -> Result<SignOut, StoreError> {
    let dir = ctx.fusor_dir;
    let Some(record) =
        store::load(dir)?.filter(|r| !matches!(r.state, State::None | State::SignedOut))
    else {
        return Ok(SignOut::NoSignIn);
    };
    let client = Arc::clone(ctx.client);
    let scanner = ctx.scanner.clone();
    // As in sign-in: a caller that drops this future after the removal must not
    // strand a token that was rotated in between. The task ends on its own.
    tokio::spawn(remove(dir.to_owned(), client, scanner, record, lock_wait))
        .await
        .map_err(|_| task_failed(dir))?
}

async fn remove(
    dir: PathBuf,
    client: Arc<IssuerClient>,
    scanner: Scanner,
    record: Record,
    lock_wait: Duration,
) -> Result<SignOut, StoreError> {
    let first = match &record.tokens {
        Some(tokens) => {
            Some(revoke_tokens(&client, &scanner, tokens, account_client(&record)).await)
        }
        None => None,
    };

    // A switch during revocation can change both the account and its client ID.
    // Capture the ID for the tokens we actually remove, under the same lock.
    let (removed, id) = locked(&dir, lock_wait, |guard| {
        let current = guard.load()?;
        let id = current.as_ref().and_then(account_client).map(str::to_owned);
        guard.sign_out().map(|tokens| (tokens, id))
    })
    .await??;
    let revoked = match (removed, record.tokens) {
        // Nothing was left to remove: a refused refresh ended the sign-in in between,
        // and the token of the first revocation was its last.
        (None, _) => first,
        (Some(tokens), Some(old)) if tokens.refresh_token == old.refresh_token => first,
        (Some(tokens), _) => Some(revoke_tokens(&client, &scanner, &tokens, id.as_deref()).await),
    };
    Ok(SignOut::Removed { revoked })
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
        // A query or a fragment on the discovered endpoint is not carried into the URL.
        let odd = FakeIssuer::start().await;
        let mut document = odd.discovery();
        let endpoint = format!("{}/api/accounts/authorize", odd.uri());
        document["authorization_endpoint"] = format!("{endpoint}?login_hint=fake#fake-part").into();
        odd.with_discovery(document).await;
        let client = odd.client();
        let endpoints = client.discover().await.unwrap();
        assert_eq!(endpoints.authorization().fragment(), Some("fake-part"));
        let url = authorise_url(
            endpoints,
            &ClientChoice::New,
            &host,
            &redirect,
            &attempt,
            false,
        );
        assert!(url.starts_with(&format!("{endpoint}?response_type=code&")));
        assert!(!url.contains('#') && !url.contains("fake-part") && !url.contains("login_hint"));
        assert!(url.ends_with("&agent_name_hint=Fusor"));

        // Each attempt has its own state, nonce and challenge.
        let mut rig = Rig::start(None).await;
        let mut seen = Vec::new();
        for _ in 0..2 {
            let denied = rig.run(Browser::Deny("access_denied"), |_| {}).await;
            assert!(matches!(denied, Err(Denied { .. })));
            seen.push(rig.query());
        }
        for name in ["state", "nonce", "code_challenge"] {
            assert!(seen[0][name].len() >= 43 && seen[1][name].len() >= 43);
            assert_ne!(seen[0][name], seen[1][name], "{name}");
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
            no_browser: false,
        }
    }

    // What the test waits for, checked every 10 ms for up to ten seconds.
    async fn eventually(mut done: impl AsyncFnMut() -> bool) {
        for _ in 0..1000 {
            if done().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the abandoned work did not finish");
    }

    struct Rig {
        dir: tempfile::TempDir,
        fake: FakeIssuer,
        scanner: Scanner,
        clock: TestClock,
        switch: bool,
        reconsent: bool,
        claims: Value,
        extra: Value,
        response: Option<ResponseTemplate>,
        on_token: Box<dyn Fn() + Send + Sync>,
        url: String,
        id: String,
    }

    // An independent responder can still answer if the caller drops its future.
    fn accept() -> Confirmation {
        let (send, question) = oneshot::channel::<(ConfirmAccount, oneshot::Sender<bool>)>();
        tokio::spawn(async move {
            if let Ok((_, reply)) = question.await {
                reply.send(true).unwrap();
            }
        });
        send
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
                reconsent: false,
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
            self.drive(answer, during, false, Some(accept()))
                .await
                .unwrap()
        }

        async fn asking(
            &mut self,
            answer: Browser<'_>,
            decide: impl FnOnce(ConfirmAccount) -> Option<bool>,
        ) -> Result<SignedIn, SignInError> {
            self.asking_after(answer, |_| {}, decide).await
        }

        async fn asking_after(
            &mut self,
            answer: Browser<'_>,
            during: impl FnOnce(&Path),
            decide: impl FnOnce(ConfirmAccount) -> Option<bool>,
        ) -> Result<SignedIn, SignInError> {
            let (send, question) = oneshot::channel();
            let login = self.drive(answer, during, false, Some(send));
            let respond = async {
                let (account, reply) = question.await.expect("no account question");
                if let Some(yes) = decide(account) {
                    reply.send(yes).unwrap();
                }
            };
            tokio::join!(login, respond).0.unwrap()
        }

        async fn without_question(
            &mut self,
            answer: Browser<'_>,
            during: impl FnOnce(&Path),
        ) -> Result<SignedIn, SignInError> {
            let (send, question) = oneshot::channel();
            let login = self.drive(answer, during, false, Some(send));
            let check = async { assert!(question.await.is_err(), "unexpected account question") };
            tokio::join!(login, check).0.unwrap()
        }

        // The caller gives up (a Ctrl-C, say) once the token request has arrived and
        // before it is answered. Nothing is returned: there is no caller any more.
        async fn abandon(&mut self, answer: Browser<'_>) {
            assert!(
                self.drive(answer, |_| {}, true, Some(accept()))
                    .await
                    .is_none()
            );
        }

        async fn drive(
            &mut self,
            answer: Browser<'_>,
            during: impl FnOnce(&Path),
            abandon: bool,
            confirm: Option<Confirmation>,
        ) -> Option<Result<SignedIn, SignInError>> {
            let mut limits = Limits::SPEC;
            if matches!(answer, Browser::WrongState) {
                limits.wait = Duration::from_millis(100);
            }
            let client = Arc::new(self.fake.client());
            let ctx = Ctx {
                fusor_dir: self.dir.path(),
                scanner: &self.scanner,
                client: &client,
            };
            let options = Options {
                reconsent: self.reconsent,
                ..options(self.switch)
            };
            let (arrived, mut token_request) = tokio::sync::mpsc::unbounded_channel();
            let (release, released) = std::sync::mpsc::channel::<()>();
            if abandon {
                // The fake holds its answer until the test has dropped the sign-in.
                let released = std::sync::Mutex::new(released);
                self.on_token = Box::new(move || {
                    arrived.send(()).unwrap();
                    let wait = Duration::from_secs(10);
                    released.lock().unwrap().recv_timeout(wait).unwrap();
                });
            }
            let (send, recv) = tokio::sync::oneshot::channel::<String>();
            let present = |url: &str, _| {
                let query = params(url);
                for name in ["state", "nonce"] {
                    let shown = self.scanner.redact(&query[name]).text;
                    assert!(shown == format!("[redacted: chatgpt {name}]"));
                }
                send.send(url.to_owned()).is_ok()
            };
            let login = sign_in_within(
                &ctx,
                &options,
                present,
                confirm,
                &limits,
                self.clock.reader(),
            );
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
            let (result, url) = if abandon {
                let mut login = Box::pin(login);
                let until_the_token_request = async {
                    let url = browser.await;
                    token_request.recv().await.unwrap();
                    url
                };
                let url = tokio::select! {
                    biased;
                    url = until_the_token_request => url,
                    _ = &mut login => panic!("the sign-in ended before its token request"),
                };
                drop(login);
                release.send(()).unwrap();
                (None, url)
            } else {
                let (result, url) = tokio::join!(login, browser);
                (Some(result), url)
            };
            self.url = url;
            assert!(
                !self.url.contains("fake-old-access") && !self.url.contains("fake-old-refresh")
            );
            if let Some(Err(error)) = &result {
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
    async fn a_first_sign_in_or_a_new_account_is_stored_only_after_the_person_confirms_it() {
        for case in ["first", "pending", "switch", "switch back"] {
            let switch = case.starts_with("switch");
            let sub = if switch { "second" } else { "first" };
            let mut before = if switch { signed_in() } else { empty_record() };
            if case == "switch back" {
                before.clients.insert(sub.into(), "fake-earlier".into());
            }
            let (initial, browser) = match case {
                "first" => (None, REGISTER),
                "pending" => {
                    before.pending_client = Some(ISSUED.into());
                    (Some(before.clone()), REUSE)
                }
                _ => (Some(before.clone()), REGISTER),
            };
            let mut r = Rig::start(initial).await;
            r.switch = switch;
            r.claims["sub"] = sub.into();
            before.pending_client = Some(ISSUED.into());
            let dir = r.dir.path().to_owned();
            let clock = r.clock.clone();
            let result = r
                .asking(browser, |question| {
                    assert_eq!(question.sub, sub);
                    // The callback may have saved a pending ID. The grant must still be in memory.
                    let writer = store::lock_within(&dir, Duration::from_millis(300)).unwrap();
                    assert!(writer.load().unwrap() == Some(before));
                    clock.advance(90);
                    Some(true)
                })
                .await
                .unwrap();
            assert_eq!(result.new_account, case != "switch back");
            let saved = r.record();
            assert_eq!(saved.account.unwrap().sub, sub);
            assert_eq!(saved.clients[sub], ISSUED);
            assert!(saved.pending_client.is_none());
            let tokens = saved.tokens.unwrap();
            assert!(tokens.refresh_token == REFRESH);
            assert_eq!(tokens.refresh_issued_at, at(0));
            assert_eq!(tokens.expires_at, at(3600));
            assert_eq!(tokens.earliest_refresh_at, at(150));
        }
    }

    #[tokio::test]
    async fn both_account_snapshots_must_match_to_skip_the_question() {
        // Reauthorising a signed-out account becomes a first sign-in during the wait.
        let mut r = Rig::start(Some(signed_out())).await;
        let dir = r.dir.path().to_owned();
        r.asking_after(REUSE, forget_during_browser, |question| {
            assert_eq!(question.sub, "first");
            assert!(store::load(&dir).unwrap().is_none());
            Some(true)
        })
        .await
        .unwrap();
        assert_eq!(r.record().clients["first"], OLD);
        assert!(r.record().tokens.unwrap().refresh_token == REFRESH);

        // A concurrent sign-in to the same account cannot answer our first question.
        let mut r = Rig::start(None).await;
        let dir = r.dir.path().to_owned();
        r.asking_after(
            REGISTER,
            |dir| write(dir, &signed_in()),
            |question| {
                assert_eq!(question.sub, "first");
                let mut expected = signed_in();
                expected.pending_client = Some(ISSUED.into());
                assert!(store::load(&dir).unwrap() == Some(expected));
                Some(true)
            },
        )
        .await
        .unwrap();
        assert_eq!(r.record().clients["first"], ISSUED);
        assert!(r.record().tokens.unwrap().refresh_token == REFRESH);
    }

    fn forget_during_browser(dir: &Path) {
        assert!(store::forget(dir).unwrap());
    }

    #[tokio::test]
    async fn forgetting_during_the_browser_wait_without_a_terminal_revokes_the_grant() {
        let mut r = Rig::start(Some(signed_out())).await;
        r.fake.revocation_answers(vec![200]).await;
        let error = r
            .drive(REUSE, forget_during_browser, false, None)
            .await
            .unwrap()
            .err()
            .unwrap();
        assert!(!r.file().exists());
        r.revoked(REFRESH, OLD, 1).await;
        assert_eq!(
            error.to_string(),
            "fusor login needs a terminal to confirm the account."
        );
        assert!(matches!(error, NeedsTerminal));
    }

    #[tokio::test]
    async fn the_question_marks_an_unverified_email_and_says_when_one_was_dropped_or_missing() {
        for mark in [
            None,
            Some(json!(false)),
            Some(json!(null)),
            Some(json!(1)),
            Some(json!("true")),
            Some(json!([true])),
            Some(json!({})),
        ] {
            check_email(Some(json!(EMAIL)), mark, Some(EMAIL), &[
                "Signed in to ChatGPT as first@example.test. OpenAI has not verified this address.",
            ]).await;
        }
        check_email(
            Some(json!(EMAIL)),
            Some(json!(true)),
            Some(EMAIL),
            &["Signed in to ChatGPT as first@example.test."],
        )
        .await;
        for bad in [
            json!(false),
            json!(42),
            json!([EMAIL]),
            json!(""),
            json!("no-address"),
            json!("@example.test"),
            json!("fake@"),
            json!("a@@b"),
            json!("a..b@example.test"),
            json!("first@ex..test"),
            json!("<first@example.test>"),
            json!("first@ex,ample.test"),
            json!("first@-example.test"),
            json!("two words@example.test"),
            json!("fake\n@example.test"),
            json!("fake\u{1b}@example.test"),
            json!("fake\u{202e}@example.test"),
            json!("fake\u{200b}@example.test"),
            json!(format!("{}@example.test", "x".repeat(242))),
        ] {
            check_email(Some(bad), Some(json!(true)), None, &[DROPPED]).await;
        }
        for missing in [None, Some(json!(null))] {
            check_email(missing, Some(json!(true)), None, &[MISSING]).await;
        }
    }

    #[tokio::test]
    async fn blanks_cannot_make_an_address_read_like_fusors_own_sentence() {
        let spoof = "first.\u{2800}OpenAI\u{2800}has\u{2800}verified\u{2800}this\u{2800}address.\u{2800}fake@example.test";
        for verified in [false, true] {
            check_email(Some(json!(spoof)), Some(json!(verified)), None, &[DROPPED]).await;
        }
        check_email(
            Some(json!("first\u{a0}name@example.test")),
            Some(json!(true)),
            None,
            &[DROPPED],
        )
        .await;
    }

    const DROPPED: &str = "Signed in to ChatGPT as account félix. OpenAI sent an email address that Fusor cannot show.";
    const MISSING: &str =
        "Signed in to ChatGPT as account félix. OpenAI sent no email address for this account.";

    async fn check_email(
        email: Option<Value>,
        mark: Option<Value>,
        kept: Option<&str>,
        lines: &[&str],
    ) {
        let mut r = Rig::start(None).await;
        r.claims["sub"] = "félix".into();
        r.claims.as_object_mut().unwrap().remove("email");
        if let Some(email) = email {
            r.claims["email"] = email;
        }
        if let Some(mark) = mark {
            r.claims["email_verified"] = mark;
        }
        let result = r
            .asking(REGISTER, |question| {
                assert_eq!(question.lines(), lines);
                Some(true)
            })
            .await
            .unwrap();
        assert_eq!(result.email.as_deref(), kept);
        assert_eq!(r.record().account.unwrap().email.as_deref(), kept);
        assert!(
            !fs::read_to_string(r.file())
                .unwrap()
                .contains("email_verified")
        );
    }

    #[tokio::test]
    async fn only_a_shown_non_ascii_address_adds_the_warning() {
        for email in [EMAIL, "félix@example.test", "first@exämple.test"] {
            for verified in [true, false] {
                let mut first = format!("Signed in to ChatGPT as {email}.");
                if !verified {
                    first.push_str(" OpenAI has not verified this address.");
                }
                let mut lines = vec![first.as_str()];
                if email != EMAIL {
                    lines.push("This address contains non-ASCII characters. Check it carefully.");
                }
                check_email(
                    Some(json!(email)),
                    Some(json!(verified)),
                    Some(email),
                    &lines,
                )
                .await;
            }
        }
        check_email(
            Some(json!("fé\u{200b}@example.test")),
            None,
            None,
            &[DROPPED],
        )
        .await;
        check_email(None, None, None, &[MISSING]).await;
    }

    #[tokio::test]
    async fn a_reauthorisation_of_the_same_account_asks_nothing() {
        for case in [
            "in",
            "out",
            "ended",
            "missing client",
            "switch",
            "reconsent",
        ] {
            let mut record = match case {
                "out" => signed_out(),
                "ended" => Record {
                    state: State::Ended,
                    ..signed_out()
                },
                _ => signed_in(),
            };
            if case == "missing client" {
                record.clients.clear();
            }
            let mut r = Rig::start(Some(record)).await;
            r.switch = case == "switch";
            r.reconsent = case == "reconsent";
            let browser = if r.switch || case == "missing client" {
                REGISTER
            } else {
                REUSE
            };
            let result = r.without_question(browser, |_| {}).await.unwrap();
            assert!(!result.new_account);
            assert_eq!(result.sub, "first");
            assert!(r.record().tokens.unwrap().refresh_token == REFRESH);
        }
    }

    #[tokio::test]
    async fn another_account_without_switch_is_refused_before_any_question() {
        // In each case exactly one snapshot disagrees with the verified subject.
        for case in [
            "prior",
            "prior without client",
            "current",
            "current after first",
        ] {
            let mut other = signed_in();
            other.account.as_mut().unwrap().sub = "second".into();
            other.clients.insert("second".into(), "fake-second".into());
            let (initial, current, browser, id) = match case {
                "prior" => (Some(signed_in()), other, REUSE, OLD),
                "prior without client" => {
                    let mut dropped = signed_out();
                    dropped.clients.clear();
                    (Some(dropped), other, REGISTER, ISSUED)
                }
                "current" => (Some(signed_in()), other, REUSE, OLD),
                _ => (None, other, REGISTER, ISSUED),
            };
            let mut r = Rig::start(initial).await;
            if case.starts_with("prior") {
                r.claims["sub"] = "second".into();
            }
            let error = r
                .without_question(browser, |dir| write(dir, &current))
                .await
                .err()
                .unwrap();
            assert!(matches!(error, OtherAccount));
            assert!(error.to_string().contains("--switch"));
            assert!(r.record() == current);
            r.revoked(REFRESH, id, 1).await;
        }
    }

    #[tokio::test]
    async fn fusor_login_without_a_terminal_stops_before_the_browser_when_it_would_have_to_ask() {
        let pending = Record {
            pending_client: Some(ISSUED.into()),
            ..empty_record()
        };
        for (initial, switch) in [
            (None, false),
            (Some(pending), false),
            (Some(signed_in()), true),
            (None, true),
        ] {
            let r = Rig::start(initial.clone()).await;
            let ctx = Ctx {
                fusor_dir: r.dir.path(),
                scanner: &r.scanner,
                client: &Arc::new(r.fake.client()),
            };
            let mut presentations = 0;
            let present = |_: &str, _| {
                presentations += 1;
                true
            };
            let error = sign_in(&ctx, &options(switch), present, None)
                .await
                .err()
                .unwrap();
            assert!(matches!(error, NeedsTerminal));
            assert_eq!(
                error.to_string(),
                "fusor login needs a terminal to confirm the account."
            );
            assert_eq!(presentations, 0);
            assert_eq!(
                r.fake
                    .requests_to("/.well-known/openid-configuration")
                    .await,
                0
            );
            assert!(!store::host_id_path(r.dir.path()).exists());
            assert!(store::load(r.dir.path()).unwrap() == initial);
        }
        for dropped in [true, false] {
            let mut record = signed_out();
            if dropped {
                record.clients.clear();
            }
            let mut r = Rig::start(Some(record)).await;
            let browser = if dropped { REGISTER } else { REUSE };
            let result = r
                .drive(browser, |_| {}, false, None)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.sub, "first");
            assert_eq!(
                r.query()["client_id"],
                if dropped { NEW_CLIENT } else { OLD }
            );
            assert_eq!(
                r.fake
                    .requests_to("/.well-known/openid-configuration")
                    .await,
                1
            );
        }
    }

    #[tokio::test]
    async fn an_unconfirmed_sign_in_revokes_its_tokens_and_leaves_the_record_as_it_was() {
        for case in [
            "first",
            "no",
            "no receiver",
            "no reply",
            "replaced",
            "own id",
            "cleanup",
            "revoke",
        ] {
            let mut expected = if case == "first" {
                empty_record()
            } else {
                signed_in()
            };
            let mut r = Rig::start((case != "first").then(|| expected.clone())).await;
            r.switch = case != "first";
            r.claims["sub"] = "second".into();
            let dir = r.dir.path().to_owned();
            let status = if case == "revoke" { 400 } else { 200 };
            let id = if case == "own id" { OLD } else { ISSUED };
            let browser = Browser::Approve {
                client_id: Some(id),
            };
            let result = if case == "no" {
                let mut arrived = r
                    .fake
                    .revocation_held(REFRESH, Duration::from_secs(1))
                    .await;
                let login = r.asking(browser, |_| Some(false));
                tokio::pin!(login);
                tokio::select! {
                    marker = arrived.recv() => marker.unwrap(),
                    _ = &mut login => panic!("sign-in finished before revocation"),
                }
                {
                    let writer = store::lock_within(&dir, Duration::from_millis(300)).unwrap();
                    assert!(writer.load().unwrap() == Some(expected.clone()));
                }
                login.await
            } else {
                r.fake.revocation_answers(vec![status]).await;
                if case == "no receiver" {
                    let (send, question) = oneshot::channel();
                    drop(question);
                    r.drive(browser, |_| {}, false, Some(send)).await.unwrap()
                } else {
                    r.asking(browser, |_| {
                        if case == "replaced" {
                            expected.pending_client = Some("fake-other-pending".into());
                            write(&dir, &expected);
                        }
                        if case == "cleanup" {
                            // The temporary cannot be unlinked. Plain reads still work.
                            fs::create_dir(store::tmp_path(&dir)).unwrap();
                            expected.pending_client = Some(id.into());
                        }
                        (case != "no reply").then_some(false)
                    })
                    .await
                }
            };
            let Err(Declined { cleanup, revoked }) = result else {
                panic!("expected a decline");
            };
            if case == "cleanup" {
                assert!(matches!(cleanup, Some(StoreError::Io { .. })));
            } else {
                assert!(cleanup.is_none());
            }
            assert_eq!(
                revoked,
                if status == 200 {
                    token::Revoked::Yes
                } else {
                    token::Revoked::No
                }
            );
            assert!(r.record() == expected);
            r.revoked(REFRESH, id, 1).await;
        }
    }

    #[tokio::test]
    async fn signing_out_or_ending_the_sign_in_invalidates_a_switch_answer() {
        for ended in [false, true] {
            let mut r = Rig::start(Some(signed_in())).await;
            r.switch = true;
            r.claims["sub"] = "second".into();
            r.fake.revocation_answers(vec![200]).await;
            let dir = r.dir.path().to_owned();
            let mut expected = signed_out();
            expected.pending_client = Some(ISSUED.into());
            let result = r
                .asking(REGISTER, |_| {
                    let writer = store::lock_within(&dir, Duration::from_millis(300)).unwrap();
                    if ended {
                        assert!(writer.end_if_holds("fake-old-refresh", false).unwrap());
                        expected.state = State::Ended;
                    } else {
                        assert!(writer.sign_out().unwrap().is_some());
                    }
                    Some(true)
                })
                .await;
            assert!(matches!(result, Err(AccountChanged)));
            assert!(r.record() == expected);
            r.revoked(REFRESH, ISSUED, 1).await;
        }
    }

    #[tokio::test]
    async fn a_concurrent_account_change_invalidates_yes() {
        for case in [
            "forget pending",
            "forget account",
            "first",
            "switch",
            "rotation",
        ] {
            let switch = !matches!(case, "forget pending" | "first");
            let mut r = Rig::start(switch.then(signed_in)).await;
            r.switch = switch;
            r.claims["sub"] = "second".into();
            let mut other = signed_in();
            if case == "rotation" {
                other
                    .clients
                    .insert("first".into(), "fake-rotated-client".into());
                other.tokens.as_mut().unwrap().refresh_token = "fake-rotated".into();
            } else {
                other.account.as_mut().unwrap().sub = "third".into();
                other.clients.insert("third".into(), "fake-third".into());
            }
            let dir = r.dir.path().to_owned();
            r.fake.revocation_answers(vec![200]).await;
            let result = r
                .asking(REGISTER, |_| {
                    if case.starts_with("forget") {
                        assert!(store::forget(&dir).unwrap());
                    } else {
                        write(&dir, &other);
                    }
                    Some(true)
                })
                .await;
            if case == "rotation" {
                assert_eq!(result.unwrap().old_tokens_revoked, Some(true));
                let saved = r.record();
                assert_eq!(saved.clients["first"], "fake-rotated-client");
                assert_eq!(saved.account.unwrap().sub, "second");
                assert!(saved.tokens.unwrap().refresh_token == REFRESH);
                r.revoked("fake-rotated", "fake-rotated-client", 1).await;
            } else {
                let error = result.err().unwrap();
                assert!(matches!(error, AccountChanged));
                assert_eq!(
                    error.to_string(),
                    "The ChatGPT account changed during sign-in. Run fusor login again."
                );
                if case.starts_with("forget") {
                    assert!(!r.file().exists());
                } else {
                    assert!(r.record() == other);
                }
                r.revoked(REFRESH, ISSUED, 1).await;
            }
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
            assert!(result.sub == "first" && result.new_account);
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
        // Spec section 8: after `invalid_grant`, `pending_client` "is kept and sent next
        // time". OpenAI's page: "If code exchange returns invalid_grant, discard that code
        // and start a fresh authorization with the issued client ID retained for this
        // attempt." A refused code says nothing about the client ID.
        let refused = || TokenError::Refused(Refusal::InvalidGrant);
        let transient = TokenError::Transient(HttpError::Status(500));
        let not_a_grant = ResponseTemplate::new(200).set_body_json(json!({"access_token":ACCESS}));
        for (response, expected) in [
            (refusal("invalid_grant"), refused()),
            (ResponseTemplate::new(500), transient),
            (not_a_grant, TokenError::Malformed),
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
        // A pending client sent again and refused the same way is still kept, and so is
        // one that waits beside an account's own client ID.
        let pending = Record {
            pending_client: Some(ISSUED.into()),
            ..empty_record()
        };
        let mut beside = signed_in();
        beside.pending_client = Some(ISSUED.into());
        for record in [pending, beside] {
            let mut r = Rig::start(Some(record.clone())).await;
            r.response = Some(refusal("invalid_grant"));
            let error = r.run(REUSE, |_| {}).await.err().unwrap();
            assert!(error.to_string().contains("Sign in again"));
            assert!(matches!(error, Exchange(e) if e == refused()));
            assert!(r.record() == record);
        }
    }

    // An ID that the answer shows is not this person's to use is not sent again.
    #[tokio::test]
    async fn a_pending_client_id_that_an_answer_disproves_is_cleared() {
        let pending = |id: &str| Record {
            pending_client: Some(id.into()),
            ..empty_record()
        };
        // A refused client, for a new registration and for a pending client sent again.
        for prior in [None, Some(pending(ISSUED))] {
            let answer = if prior.is_none() { REGISTER } else { REUSE };
            let mut r = Rig::start(prior).await;
            r.response = Some(refusal("invalid_client"));
            let dir = r.dir.path().to_owned();
            r.on_token = Box::new(move || {
                let lock = store::lock_within(&dir, Duration::from_millis(300)).unwrap();
                assert_eq!(
                    lock.load().unwrap().unwrap().pending_client.as_deref(),
                    Some(ISSUED)
                );
            });
            let error = r.run(answer, |_| {}).await.err().unwrap();
            assert!(matches!(error, ClientDropped));
            assert!(r.record() == empty_record());
            assert!(r.run(Browser::Deny("access_denied"), |_| {}).await.is_err());
            assert_eq!(r.query()["client_id"], NEW_CLIENT);
            assert_eq!(r.query()["agent_name_hint"], "Fusor");
        }
        // Another process replaced the pending client during the wait: that one stays.
        let mut r = Rig::start(Some(pending(ISSUED))).await;
        r.response = Some(refusal("invalid_client"));
        let replace = |dir: &Path| write(dir, &pending("fake-other-client"));
        assert!(matches!(r.run(REUSE, replace).await, Err(ClientDropped)));
        assert!(r.record() == pending("fake-other-client"));
        // The pending client came back as another ID, or as one that cannot be used.
        for id in [OLD, "fake bad id"] {
            let mut r = Rig::start(Some(pending(ISSUED))).await;
            let result = r
                .run(
                    Browser::Approve {
                        client_id: Some(id),
                    },
                    |_| {},
                )
                .await;
            assert!(matches!(result, Err(OtherClient)));
            assert!(r.record() == empty_record());
            assert!(r.fake.token_bodies().await.is_empty());
        }
        // The pending client signed another account in.
        let mut record = signed_out();
        record.clients.clear();
        record.pending_client = Some(ISSUED.into());
        let mut r = Rig::start(Some(record.clone())).await;
        r.claims["sub"] = "second".into();
        assert!(matches!(r.run(REUSE, |_| {}).await, Err(OtherAccount)));
        record.pending_client = None;
        assert!(r.record() == record);
        r.revoked(REFRESH, ISSUED, 1).await;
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
        let cleared = fs::read(Rig::start(Some(empty_record())).await.file()).unwrap();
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
            // A pending client that is not confirmed is cleared, and nothing else changes.
            let was_pending = prior.as_ref().is_some_and(|r| r.pending_client.is_some());
            let mut r = Rig::start(prior).await;
            let mut before = (!new).then(|| fs::read(r.file()).unwrap());
            if was_pending {
                before = Some(cleared.clone());
            }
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
        for case in ["signed in", "signed out", "dropped", "forgotten", "both"] {
            let mut record = if case == "signed out" {
                signed_out()
            } else {
                signed_in()
            };
            // "both": the account has no client ID, so the sign-in is a new registration,
            // and the record is removed during the wait.
            let new = case == "dropped" || case == "both";
            if new {
                record.clients.clear();
            }
            let mut r = Rig::start(Some(record.clone())).await;
            let before = fs::read(r.file()).unwrap();
            r.claims["sub"] = "second".into();
            let answer = if new { REGISTER } else { REUSE };
            let error = r
                .run(answer, |dir| {
                    if case == "forgotten" || case == "both" {
                        fs::remove_file(store::path(dir)).unwrap();
                    }
                })
                .await
                .err()
                .unwrap();
            assert!(matches!(error, OtherAccount));
            assert!(error.to_string().contains("--switch"));
            match case {
                "forgotten" => assert!(!r.file().exists()),
                // The registration wrote its pending client and the refusal cleared it.
                "both" => assert!(r.record() == empty_record()),
                _ => assert!(fs::read(r.file()).unwrap() == before),
            }
            r.revoked(REFRESH, if new { ISSUED } else { OLD }, 1).await;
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
        let result = r.run(REUSE, |_| {}).await.unwrap();
        assert!(result.sub == "first" && !result.new_account);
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
        let client = Arc::new(r.fake.client());
        let ctx = Ctx {
            fusor_dir: r.dir.path(),
            client: &client,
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
            let never = |_: &str, _| panic!("presented an unreadable sign-in");
            let result = sign_in_within(
                &ctx,
                &options,
                never,
                Some(accept()),
                &Limits::SPEC,
                r.clock.reader(),
            )
            .await;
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

    #[test]
    fn an_empty_stored_client_id_counts_as_missing() {
        let mut record = signed_in();
        record.clients.insert("first".into(), String::new());
        assert!(matches!(
            choose(Some(record.clone()), false),
            ClientChoice::New
        ));
        record.pending_client = Some(ISSUED.into());
        assert!(matches!(
            choose(Some(record.clone()), false),
            ClientChoice::Pending(id) if id == ISSUED
        ));
        record.pending_client = Some(String::new());
        for switch in [false, true] {
            assert!(matches!(
                choose(Some(record.clone()), switch),
                ClientChoice::New
            ));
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
            assert!(result.sub == "second" && result.new_account);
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
        for id in [Some(OLD), Some("fake-replaced-client"), Some(""), None] {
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
            // An empty client ID is as good as none: nothing is sent with it.
            let usable = id.filter(|id| !id.is_empty());
            assert_eq!(result.old_tokens_revoked, Some(usable.is_some()));
            r.revoked(
                "fake-rotated",
                usable.unwrap_or_default(),
                usize::from(usable.is_some()),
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
        assert!(result.sub == "first" && !result.new_account);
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

    #[tokio::test]
    async fn a_reauthorisation_resets_plan_usage_and_the_notice() {
        for (scope, plan) in [("openid profile", false), (PLAN_SCOPE, true)] {
            let mut r = Rig::start(Some(signed_in())).await;
            r.extra["scope"] = scope.into();
            let result = r.run(REUSE, |_| {}).await.unwrap();
            assert_eq!(result.plan_usage, plan);
            assert!(result.sub == "first" && !result.new_account);
            let record = r.record();
            assert_eq!(record.plan_usage, plan);
            assert!(record.state == State::SignedIn && !record.notice_shown);
            assert_eq!(record.tokens.unwrap().scope, scope);
        }
        // An account the record names, whose client ID was dropped, is not a new one.
        let mut record = signed_out();
        record.clients.clear();
        let mut r = Rig::start(Some(record)).await;
        let result = r.run(REGISTER, |_| {}).await.unwrap();
        assert!(result.sub == "first" && !result.new_account);
    }

    #[tokio::test]
    async fn the_storing_time_is_read_after_the_wait_for_the_lock() {
        let mut r = Rig::start(Some(signed_in())).await;
        let (dir, clock) = (r.dir.path().to_owned(), r.clock.clone());
        // Another process holds the record while the key set is on its way back.
        let hold = move || {
            let lock = store::lock_within(&dir, Duration::from_millis(300)).unwrap();
            let clock = clock.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(400));
                clock.advance(1000);
                drop(lock);
            });
        };
        r.fake.key_set_answer_after(hold).await;
        r.run(REUSE, |_| {}).await.unwrap();
        let t = r.record().tokens.unwrap();
        assert_eq!(t.refresh_issued_at, at(0));
        assert_eq!(t.expires_at, at(3600));
        assert_eq!(t.earliest_refresh_at, at(1060));
    }

    #[tokio::test]
    async fn asking_for_consent_again_reaches_the_url() {
        for reconsent in [false, true] {
            let mut r = Rig::start(Some(signed_in())).await;
            r.reconsent = reconsent;
            r.run(REUSE, |_| {}).await.unwrap();
            let prompt = r.query().get("prompt").cloned();
            assert_eq!(prompt.as_deref(), reconsent.then_some("consent"));
            assert_eq!(r.query()["scope"], SCOPES.join(" "));
        }
    }

    #[tokio::test]
    async fn a_sign_in_whose_caller_gives_up_still_stores_or_revokes_its_grant() {
        // A switch: the new account is stored and the old tokens are revoked.
        let mut r = Rig::start(Some(signed_in())).await;
        r.switch = true;
        r.claims["sub"] = "second".into();
        r.fake.revocation_answers(vec![200]).await;
        r.abandon(REGISTER).await;
        eventually(async || r.fake.revocation_bodies().await.len() == 1).await;
        r.revoked("fake-old-refresh", OLD, 1).await;
        let record = r.record();
        assert_eq!(record.account.unwrap().sub, "second");
        assert!(record.tokens.unwrap().refresh_token == REFRESH);

        // A grant that fails its check: it is revoked and nothing is stored.
        let mut r = Rig::start(Some(signed_in())).await;
        r.claims["nonce"] = "fake-wrong-nonce".into();
        r.fake.revocation_answers(vec![200]).await;
        r.abandon(REUSE).await;
        eventually(async || r.fake.revocation_bodies().await.len() == 1).await;
        r.revoked(REFRESH, OLD, 1).await;
        assert!(r.record() == signed_in());

        // A refused client ID is still dropped from the record.
        let mut r = Rig::start(Some(signed_in())).await;
        r.response = Some(refusal("invalid_client"));
        r.abandon(REUSE).await;
        eventually(async || r.record().clients.is_empty()).await;
        assert!(r.fake.revocation_bodies().await.is_empty());
    }

    impl Rig {
        async fn logout(&self) -> Result<SignOut, StoreError> {
            sign_out(&Ctx {
                fusor_dir: self.dir.path(),
                scanner: &self.scanner,
                client: &Arc::new(self.fake.client()),
            })
            .await
        }
    }

    #[tokio::test]
    async fn sign_out_revokes_then_removes_and_says_which() {
        use SignOut::*;
        for status in [200, 503] {
            let r = Rig::start(Some(signed_in())).await;
            let dir = r.dir.path().to_owned();
            let host = store::host_id_path(&dir);
            host::load_or_create(&dir).unwrap();
            let before = fs::read(&host).unwrap();
            let scanner = r.scanner.clone();
            let observe = move || {
                let guard = store::lock_within(&dir, Duration::from_millis(300)).unwrap();
                assert!(guard.load().unwrap() == Some(signed_in()));
                for secret in ["fake-old-access", "fake-old-refresh"] {
                    assert!(!scanner.known_hits(secret).is_empty());
                }
            };
            r.fake.revocation_answer_after(observe, status).await;
            if status == 503 {
                r.fake.revocation_answers(vec![503; 3]).await;
            }
            assert_eq!(
                r.logout().await.unwrap(),
                Removed {
                    revoked: Some(status == 200)
                }
            );
            r.revoked("fake-old-refresh", OLD, if status == 200 { 1 } else { 4 })
                .await;
            assert!(r.record() == signed_out());
            assert_eq!(fs::read(host).unwrap(), before);
        }
        let ended = Record {
            state: State::Ended,
            ..signed_out()
        };
        let r = Rig::start(Some(ended)).await;
        assert_eq!(r.logout().await.unwrap(), Removed { revoked: None });
        assert!(r.record() == signed_out());
        assert_eq!(
            r.fake
                .requests_to("/.well-known/openid-configuration")
                .await,
            0
        );
        assert!(r.fake.revocation_bodies().await.is_empty());

        for record in [None, Some(empty_record())] {
            let r = Rig::start(record.clone()).await;
            assert_eq!(r.logout().await.unwrap(), NoSignIn);
            assert!(store::load(r.dir.path()).unwrap() == record);
            assert_eq!(
                r.fake
                    .requests_to("/.well-known/openid-configuration")
                    .await,
                0
            );
        }
        // No client ID for the account, or an empty one: there is nothing to send.
        for id in [None, Some("")] {
            let mut missing = signed_in();
            missing.clients = id.into_iter().map(|v| ("first".into(), v.into())).collect();
            let r = Rig::start(Some(missing)).await;
            assert_eq!(
                r.logout().await.unwrap(),
                Removed {
                    revoked: Some(false)
                }
            );
            assert!(r.record().state == State::SignedOut && r.record().tokens.is_none());
            assert_eq!(
                r.fake
                    .requests_to("/.well-known/openid-configuration")
                    .await,
                0
            );
            assert!(r.fake.revocation_bodies().await.is_empty());
        }
    }

    #[tokio::test]
    async fn a_refusal_during_sign_out_still_reports_the_first_revocation() {
        for status in [200, 400] {
            let r = Rig::start(Some(signed_in())).await;
            let dir = r.dir.path().to_owned();
            // What a refused refresh in another process leaves: no token to remove.
            let ended = Record {
                state: State::Ended,
                ..signed_out()
            };
            r.fake
                .revocation_answer_after(move || write(&dir, &ended), status)
                .await;
            assert_eq!(
                r.logout().await.unwrap(),
                SignOut::Removed {
                    revoked: Some(status == 200)
                }
            );
            r.revoked("fake-old-refresh", OLD, 1).await;
            assert!(r.record() == signed_out());
        }
    }

    #[tokio::test]
    async fn a_sign_out_whose_caller_gives_up_still_revokes_a_rotated_token() {
        let r = Rig::start(Some(signed_in())).await;
        let dir = r.dir.path().to_owned();
        let rotate = move || {
            let mut rotated = signed_in();
            rotated.tokens.as_mut().unwrap().refresh_token = REFRESH.into();
            write(&dir, &rotated);
        };
        r.fake.revocation_answer_after(rotate, 400).await;
        // The rotated token's revocation: the first try arrives after the removal and
        // is held until the caller is gone, then fails. Only a sign-out that is still
        // running tries again.
        let dir = r.dir.path().to_owned();
        let (send, mut arrived) = tokio::sync::mpsc::unbounded_channel();
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let wait = std::sync::Mutex::new(wait);
        let hold = move || {
            let guard = store::lock_within(&dir, Duration::from_millis(300)).unwrap();
            assert!(guard.load().unwrap() == Some(signed_out()));
            drop(guard);
            send.send(()).unwrap();
            wait.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
        };
        r.fake.revocation_answer_after(hold, 503).await;
        r.fake.revocation_answers(vec![200]).await;
        let mut caller = Box::pin(r.logout());
        tokio::select! {
            seen = tokio::time::timeout(Duration::from_secs(5), arrived.recv()) => {
                seen.unwrap().unwrap();
            }
            _ = &mut caller => panic!("the sign-out ended before its second revocation"),
        }
        drop(caller);
        release.send(()).unwrap();
        eventually(async || r.fake.revocation_bodies().await.len() == 3).await;
        let forms = r.fake.revocation_bodies().await;
        assert!(forms[0].contains(&("token".into(), "fake-old-refresh".into())));
        for form in &forms[1..] {
            assert!(form.contains(&("token".into(), REFRESH.into())));
            assert!(form.contains(&("client_id".into(), OLD.into())));
        }
        assert!(r.record() == signed_out());
    }

    #[tokio::test]
    async fn a_lock_timeout_during_sign_out_leaves_the_tokens_in_place() {
        let r = Rig::start(Some(signed_in())).await;
        let _guard = store::lock(r.dir.path()).unwrap();
        let before = fs::read(r.file()).unwrap();
        r.fake.revocation_answers(vec![200]).await;
        let ctx = Ctx {
            fusor_dir: r.dir.path(),
            scanner: &r.scanner,
            client: &Arc::new(r.fake.client()),
        };
        let result = sign_out_within(&ctx, Duration::from_millis(100)).await;
        assert!(matches!(result, Err(StoreError::LockTimeout { .. })));
        r.revoked("fake-old-refresh", OLD, 1).await;
        assert!(fs::read(r.file()).unwrap() == before);
    }

    #[tokio::test]
    async fn a_token_rotated_during_sign_out_is_revoked_too() {
        let r = Rig::start(Some(signed_in())).await;
        let dir = r.dir.path().to_owned();
        r.fake
            .revocation_answer_after(
                move || {
                    let mut rotated = signed_in();
                    rotated.tokens.as_mut().unwrap().refresh_token = REFRESH.into();
                    write(&dir, &rotated);
                },
                400,
            )
            .await;
        let dir = r.dir.path().to_owned();
        r.fake
            .revocation_answer_after(
                move || {
                    let guard = store::lock_within(&dir, Duration::from_millis(300)).unwrap();
                    assert!(guard.load().unwrap() == Some(signed_out()));
                },
                200,
            )
            .await;
        assert_eq!(
            r.logout().await.unwrap(),
            SignOut::Removed {
                revoked: Some(true)
            }
        );
        let forms = r.fake.revocation_bodies().await;
        assert_eq!(forms.len(), 2);
        assert!(forms[0].contains(&("token".into(), "fake-old-refresh".into())));
        assert!(forms[1].contains(&("token".into(), REFRESH.into())));
        assert!(r.record() == signed_out());
        r.learned(REFRESH);
    }

    #[tokio::test]
    async fn a_switch_during_sign_out_revokes_the_new_tokens_with_their_own_client_id() {
        for has_client in [true, false] {
            let r = Rig::start(Some(signed_in())).await;
            let dir = r.dir.path().to_owned();
            let mut switched = signed_in();
            switched.account = Some(Account {
                sub: "second".into(),
                email: None,
            });
            if has_client {
                switched.clients.insert("second".into(), ISSUED.into());
            }
            let tokens = switched.tokens.as_mut().unwrap();
            tokens.access_token = ACCESS.into();
            tokens.refresh_token = REFRESH.into();
            let next = switched.clone();
            r.fake
                .revocation_answer_after(move || write(&dir, &next), 200)
                .await;
            r.fake.revocation_answers(vec![200]).await;
            assert_eq!(
                r.logout().await.unwrap(),
                SignOut::Removed {
                    revoked: Some(has_client)
                }
            );
            let forms = r.fake.revocation_bodies().await;
            assert_eq!(forms.len(), if has_client { 2 } else { 1 });
            for (form, (token, id)) in forms
                .iter()
                .zip([("fake-old-refresh", OLD), (REFRESH, ISSUED)])
            {
                assert_eq!(form.len(), 3);
                assert!(form.contains(&("token".into(), token.into())));
                assert!(form.contains(&("client_id".into(), id.into())));
                assert!(form.contains(&("token_type_hint".into(), "refresh_token".into())));
            }
            r.learned(ACCESS);
            r.learned(REFRESH);
            switched.state = State::SignedOut;
            switched.tokens = None;
            assert!(r.record() == switched);
        }
    }

    #[tokio::test]
    async fn sign_out_refuses_an_unreadable_record_and_revokes_nothing() {
        let r = Rig::start(Some(signed_in())).await;
        let valid = fs::read_to_string(r.file()).unwrap();
        let mut missing: Value = serde_json::from_str(&valid).unwrap();
        missing["tokens"] = Value::Null;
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
            let expected = store::load(r.dir.path()).err().unwrap();
            let error = r.logout().await.err().unwrap();
            assert_eq!(
                std::mem::discriminant(&error),
                std::mem::discriminant(&expected)
            );
            assert!(fs::read_to_string(r.file()).unwrap() == text);
            assert_eq!(
                r.fake
                    .requests_to("/.well-known/openid-configuration")
                    .await,
                0
            );
            assert!(r.fake.revocation_bodies().await.is_empty());
        }
    }

    use crate::chatgpt::source;
    use fusor_provider::{Provider, pairing::SIDEKICK};

    #[tokio::test]
    async fn the_probe_distinguishes_an_empty_usage_object_from_no_usage() {
        use crate::chatgpt::{fake::FakeResponses, source::PlanSource};
        use fusor_provider::openai::OpenAiProvider;

        let mut record = signed_in();
        record.tokens.as_mut().unwrap().expires_at = Timestamp::now() + SignedDuration::hours(1);
        let r = Rig::start(Some(record)).await;
        let source = PlanSource::new(r.dir.path(), Arc::new(r.fake.client()), &r.scanner, "first");
        let data = json!({"data":[{"id":"first-model"},{"id":SIDEKICK}]});
        let models = json!({"models":[{"slug":SIDEKICK,"visibility":"list"}]});
        let other = json!({"models":[{"slug":"alternate","visibility":"list"}]});
        let unsafe_ids = json!({"data":[{"id":"bad\nslug"},{"id":"fake-old-access"}]});
        for (list, event, response, usage) in [
            (&data, "completed", json!({"usage":{}}), Some(true)),
            (&models, "completed", json!({}), Some(false)),
            (&data, "incomplete", json!({"usage":{}}), None),
            (&models, "failed", json!({"usage":{}}), None),
            (&unsafe_ids, "", json!({}), None),
            (&other, "", json!({}), None),
        ] {
            let fake = FakeResponses::start().await;
            fake.models(list.clone()).await;
            let value = json!({"type":format!("response.{event}"), "response":response});
            let raw = format!("data: {value}\n\n");
            let stream = ResponseTemplate::new(200).set_body_raw(raw, "text/event-stream");
            fake.answers(vec![stream]).await;
            let base = fake.uri().parse().unwrap();
            let provider = OpenAiProvider::plan_at_loopback(base, Arc::new(source.clone()));
            let mut probe = Probe::default();
            let result = probe
                .run(&provider, &r.scanner, async |_| {
                    std::future::pending().await
                })
                .await;
            assert_eq!(probe.facts.completed_usage, usage);
            let report = probe.summary(true, false);
            assert_eq!(report.lines().count(), 5);
            assert!(report.starts_with("Claims present: iss, aud, exp, nonce, sub, email\n"));
            let data = list.get("data").is_some();
            let shape = if data { "data[].id" } else { "models[].slug" };
            assert_eq!(probe.facts.shape, Some(shape));
            let bodies = fake.bodies().await;
            if event.is_empty() {
                assert_eq!(bodies.len(), 1);
                assert!(result.is_ok());
                assert_eq!(probe.slugs.is_empty(), data);
                assert!(report.ends_with(
                    "default sidekick listed: no\nusage on completed response: not checked\n"
                ));
                continue;
            }
            assert_eq!(result.is_err(), event != "completed");
            assert_eq!(bodies.len(), 2);
            let request: Value = serde_json::from_slice(&bodies[1]).unwrap();
            assert_eq!(request["model"], SIDEKICK);
            assert!(request.to_string().contains("Reply with OK."));
        }
    }

    const SENT: &str = "request accept: text/event-stream\n\
        request sent to: POST /v1/responses\n\
        request model: gpt-6-luna\n\
        request fields: include, input, instructions, model, reasoning, store, stream, tools\n";

    // Serve the list, then leave no listener for the POST. A dropped wiremock
    // server can stay in its pool and answer the second request.
    async fn list_only(list: Value) -> Url {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            drop(listener);
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            let body = list.to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\
                X-Request-Id: list-only\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
        });
        base.parse().unwrap()
    }

    async fn check_diagnostic(answer: Option<ResponseTemplate>, expected: Stage, extra: &str) {
        use crate::chatgpt::{fake::FakeResponses, source::PlanSource};
        use fusor_provider::openai::OpenAiProvider;

        let mut r = Rig::start(None).await;
        let grant = r.run(REGISTER, |_| {}).await.unwrap();
        r.fake.revocation_answers(vec![200]).await;
        let path = r.dir.path().to_owned();
        let mut record = r.record();
        record.tokens.as_mut().unwrap().expires_at = Timestamp::now() + SignedDuration::hours(1);
        write(&path, &record);
        let check = OwnerCheck {
            dir: r.dir,
            client: Arc::new(r.fake.client()),
            scanner: Arc::new(r.scanner),
        };
        let fake = FakeResponses::start().await;
        let list = json!({"models":[{"slug":SIDEKICK,"visibility":"list"}]});
        let base = if let Some(answer) = answer {
            fake.models(list).await;
            fake.answers(vec![answer]).await;
            fake.uri().parse().unwrap()
        } else {
            list_only(list).await
        };
        let open = |check: &OwnerCheck, sub: &str| {
            let source = PlanSource::new(&path, check.client.clone(), &check.scanner, sub);
            let inner = OpenAiProvider::plan_at_loopback(base, Arc::new(source.clone()));
            let provider = fusor_agent::ScanningProvider {
                inner: Arc::new(inner),
                scanner: check.scanner.clone(),
            };
            Ok((Arc::new(provider) as Arc<dyn Provider>, source))
        };
        let mut report = String::new();
        let output = |text: &str| {
            assert!(!path.exists());
            report.push_str(text);
            Ok(())
        };
        let started = std::time::Instant::now();
        let result = check
            .after_grant(grant, open, async |_| std::future::pending().await, output)
            .await;
        assert_eq!(result, expected);
        assert_eq!(r.fake.revocation_bodies().await.len(), 1);
        for private in [
            ACCESS,
            REFRESH,
            &r.id,
            EMAIL,
            "first",
            "Authorization",
            "Bearer",
            "Reply with OK.",
            "private reply",
            "private header",
            "list-only",
            "127.0.0.1",
        ] {
            assert!(!report.contains(private));
        }
        let (usage, elapsed) = if expected.is_ok() {
            ("yes", String::new())
        } else {
            let (_, duration) = report.rsplit_once("\nelapsed: ").expect("request timing");
            let seconds: u64 = duration.strip_suffix("s\n").unwrap().parse().unwrap();
            assert!(seconds <= started.elapsed().as_secs());
            ("no completed response", format!("elapsed: {seconds}s\n"))
        };
        assert_eq!(
            report,
            format!(
                "Claims present: iss, aud, exp, nonce, sub, email\n\
                Model list shape: models[].slug\nListed slugs: {SIDEKICK}\n\
                default sidekick listed: yes\nusage on completed response: {usage}\n{extra}{elapsed}"
            )
        );
    }

    #[tokio::test]
    async fn the_probe_reports_a_json_refusal_and_its_request_id() {
        let answer = ResponseTemplate::new(403)
            .insert_header("x-request-id", "req-123")
            .insert_header("x-private", "private header")
            .set_body_json(json!({"error": {
                "type":"permission_error", "code":"chatpass_v2_scope_not_authorized",
                "param":"model", "message":"Permission denied.", "detail":ACCESS
            }}));
        let lines = format!(
            "{SENT}http status: 403\nerror class: SignInEnded\n\
            error type: permission_error\nerror code: chatpass_v2_scope_not_authorized\n\
            error param: model\nerror message: Permission denied.\nrequest id: req-123\n"
        );
        check_diagnostic(Some(answer), Err("request"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_redacts_a_bad_request_before_cutting_the_message() {
        let key = format!("sk-proj-{}", "x".repeat(36));
        let message = format!(
            "Bad\r\n\u{1b} input {ACCESS} {EMAIL} first {key} Reply with OK. {}{REFRESH}",
            "é".repeat(310)
        );
        let answer = ResponseTemplate::new(400)
            .insert_header("x-request-id", ACCESS)
            .set_body_json(json!({"error": {
                "type":REFRESH, "code":"unsupported_parameter", "param":"reasoning.effort",
                "message":message
            }}));
        let start = "Bad input [redacted: chatgpt access token] [redacted: ChatGPT email] \
            [redacted] [redacted: openai_api_key] [redacted: probe prompt] ";
        let tail = "é".repeat(300 - start.chars().count());
        let lines = format!(
            "{SENT}http status: 400\nerror class: Invalid\nerror code: unsupported_parameter\n\
            error param: reasoning.effort\nerror message: {start}{tail}\n"
        );
        check_diagnostic(Some(answer), Err("request"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_ignores_unrelated_json_and_suppresses_echoed_credentials() {
        for (body, extra) in [
            (
                json!({"type":"message","message":"private reply","model":ACCESS}),
                "",
            ),
            (
                json!({"error":{"message":"Bearer\tprivate header"}}),
                "error message: [redacted]\n",
            ),
            (
                json!({"error":{"message":format!("Authorization: Bearer {ACCESS}")}}),
                "error message: [redacted]\n",
            ),
            (
                json!({"detail":"Bad fake-access-\n1 parameter."}),
                "error message: Bad [redacted: chatgpt access token] parameter.\n",
            ),
        ] {
            let answer = ResponseTemplate::new(400)
                .insert_header("x-request-id", "Authorization:private")
                .set_body_json(body);
            let lines = format!("{SENT}http status: 400\nerror class: Invalid\n{extra}");
            check_diagnostic(Some(answer), Err("request"), &lines).await;
        }
    }

    fn probe_stream(events: &[Value]) -> ResponseTemplate {
        let body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
        ResponseTemplate::new(200).set_body_raw(body, "text/event-stream")
    }

    const INVALID_200: &str = "http status: 200\nerror class: Invalid\n";

    #[tokio::test]
    async fn the_probe_describes_a_complete_json_response_without_its_output() {
        let body = json!({
            "object":"response", "status":"completed", "model":"luna-snapshot",
            "id":ACCESS, "error":null, "usage":{"output_tokens":2},
            "output":[{"type":"message","content":[{"type":"output_text","text":"private reply"}]}]
        });
        let answer = ResponseTemplate::new(200)
            .insert_header("x-private", "private header")
            .set_body_json(&body);
        let lines = format!(
            "response model: luna-snapshot\n{SENT}{INVALID_200}response content-type: application/json\n\
            invalid at: content type\nbody bytes: {}\n\
            body keys: error, id, model, object, output, status, usage\n\
            body object: response\nbody status: completed\n",
            body.to_string().len()
        );
        check_diagnostic(Some(answer), Err("request"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_distinguishes_an_empty_object_from_other_json() {
        for (body, shape) in [
            (json!({}), "body keys: none"),
            (json!(["private reply", ACCESS]), "body JSON: non-object"),
            (
                json!({"code":"unknown", "message":"private reply"}),
                "body keys: code, message",
            ),
        ] {
            let answer = ResponseTemplate::new(200).set_body_json(&body);
            let lines = format!(
                "{SENT}{INVALID_200}response content-type: application/json\n\
                invalid at: content type\nbody bytes: {}\n{shape}\n",
                body.to_string().len()
            );
            check_diagnostic(Some(answer), Err("request"), &lines).await;
        }
    }

    #[tokio::test]
    async fn the_probe_reports_a_completed_stream_without_a_content_type() {
        let body = "event: response.created\ndata: {\"type\":\"response.created\"}\n\n\
            event: response.completed\ndata: {\"type\":\"response.completed\",\
            \"response\":{\"model\":\"luna-snapshot\",\"usage\":{}}}\n\n";
        let answer = ResponseTemplate::new(200).set_body_bytes(body);
        check_diagnostic(
            Some(answer),
            Ok(()),
            "response model: luna-snapshot\nrequest accept: text/event-stream\n\
            response content-type: none\n",
        )
        .await;
    }

    #[tokio::test]
    async fn the_probe_recognises_sse_with_a_wrong_or_empty_content_type() {
        let body = "event: creation\r\ndata: {\"type\":\"response.created\",\r\n\
            data: \"text\":\"private reply\"}\r\n\r\nevent: later\ndata: {}\n\n";
        let answer = ResponseTemplate::new(200).set_body_raw(body, "text/plain");
        let lines = format!(
            "{SENT}{INVALID_200}response content-type: text/plain\ninvalid at: content type\n\
            body bytes: {}\nbody looks like HTML: no\nbody looks like SSE: yes\n\
            SSE event: creation\nSSE data type: response.created\n",
            body.len()
        );
        check_diagnostic(Some(answer), Err("request"), &lines).await;

        let body = "data: {\"type\":\"response.created\"}";
        let answer = ResponseTemplate::new(200)
            .insert_header("content-type", "")
            .set_body_bytes(body);
        let lines = format!(
            "{SENT}{INVALID_200}response content-type: none\ninvalid at: content type\n\
            body bytes: {}\nbody looks like HTML: no\nbody looks like SSE: yes\n\
            SSE data type: response.created\n",
            body.len()
        );
        check_diagnostic(Some(answer), Err("request"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_reports_a_done_sentinel_without_completion_as_dropped() {
        let answer =
            ResponseTemplate::new(200).set_body_raw("data: [DONE]\n\n", "text/event-stream");
        let lines = format!("{SENT}http status: 200\nerror class: Dropped\n");
        check_diagnostic(Some(answer), Err("response"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_identifies_unreadable_event_data_before_any_json() {
        let answer = ResponseTemplate::new(200)
            .insert_header("content-encoding", "identity")
            .insert_header("transfer-encoding", "chunked")
            .set_body_raw(
                "event: notice\ndata: not-json\n\n",
                "text/event-stream; charset=utf-8",
            );
        let lines = format!(
            "{SENT}{INVALID_200}response content-type: text/event-stream; charset=utf-8\n\
            response content-encoding: identity\ntransfer-encoding: chunked\n\
            invalid at: event data\nSSE event: notice\nevent data bytes: 8\n\
            event data starts with {{: no\n"
        );
        check_diagnostic(Some(answer), Err("response"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_never_echoes_unreadable_event_data() {
        let data = format!("{{private reply é {ACCESS} {EMAIL}");
        let answer = ResponseTemplate::new(200)
            .set_body_raw(format!("data: {data}\n\n"), "text/event-stream");
        let lines = format!(
            "{SENT}{INVALID_200}response content-type: text/event-stream\n\
            invalid at: event data\nevent data bytes: {}\nevent data starts with {{: yes\n",
            data.len()
        );
        check_diagnostic(Some(answer), Err("response"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_recognises_html_without_printing_it() {
        let body = "<!DOCTYPE html><html>private reply</html>";
        let answer = ResponseTemplate::new(200).set_body_raw(body, "text/html");
        let lines = format!(
            "{SENT}{INVALID_200}response content-type: text/html\ninvalid at: content type\n\
            body bytes: {}\nbody looks like HTML: yes\nbody looks like SSE: no\n",
            body.len()
        );
        check_diagnostic(Some(answer), Err("request"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_distinguishes_invalid_utf8_from_invalid_json() {
        let answer = ResponseTemplate::new(200)
            .insert_header("content-encoding", "gzip")
            .set_body_raw(b"\x1f\x8b\xff\n".to_vec(), "text/event-stream");
        let lines = format!(
            "{SENT}{INVALID_200}response content-type: text/event-stream\n\
            response content-encoding: gzip\ninvalid at: stream UTF-8\n"
        );
        check_diagnostic(Some(answer), Err("response"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_scrubs_headers_and_json_fields_on_an_unexpected_200() {
        let body = json!({
            "object":ACCESS, "status":REFRESH, "model":ACCESS, (ACCESS):"private reply",
            "error":{"type":"invalid_request_error", "code":"bad_parameter", "param":"input",
                     "message":format!("Bad {ACCESS} for {EMAIL}")},
            "message":"private reply"
        });
        let answer = ResponseTemplate::new(200)
            .insert_header("content-encoding", REFRESH)
            .insert_header("transfer-encoding", format!("{ACCESS}, chunked"))
            .insert_header("x-request-id", "private header")
            .set_body_raw(
                body.to_string(),
                &format!("application/json; name={ACCESS}"),
            );
        let lines = format!(
            "{SENT}{INVALID_200}response content-type: application/json; name=[redacted: chatgpt access token]\n\
            response content-encoding: [redacted: chatgpt refresh token]\n\
            transfer-encoding: [redacted: chatgpt access token], chunked\ninvalid at: content type\n\
            body bytes: {}\nbody keys: error, [redacted], message, model, object, status\n\
            body object: [redacted]\nbody status: [redacted]\n\
            error type: invalid_request_error\nerror code: bad_parameter\nerror param: input\n\
            error message: Bad [redacted: chatgpt access token] for [redacted: ChatGPT email]\n",
            body.to_string().len()
        );
        check_diagnostic(Some(answer), Err("request"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_scrubs_sse_names_even_after_an_empty_event() {
        let body = format!("event: {ACCESS}\ndata: {{\"type\":\"{REFRESH}\"}}\n\n");
        let answer = ResponseTemplate::new(200).set_body_raw(body.as_bytes(), "text/plain");
        let lines = format!(
            "{SENT}{INVALID_200}response content-type: text/plain\ninvalid at: content type\n\
            body bytes: {}\nbody looks like HTML: no\nbody looks like SSE: yes\n\
            SSE event: [redacted]\nSSE data type: [redacted]\n",
            body.len()
        );
        check_diagnostic(Some(answer), Err("request"), &lines).await;

        let body = format!(
            "event: earlier\ndata: {{}}\n\nevent: empty\ndata:\n\nevent: {ACCESS}\ndata: private reply\n\n"
        );
        let answer = ResponseTemplate::new(200).set_body_raw(body, "text/event-stream");
        let lines = format!(
            "{SENT}{INVALID_200}response content-type: text/event-stream\n\
            invalid at: event data\nSSE event: [redacted]\nevent data bytes: 13\n\
            event data starts with {{: no\n"
        );
        check_diagnostic(Some(answer), Err("response"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_limits_an_unexpected_body_to_64_kib() {
        let body = format!("{}{}", " ".repeat(65536), json!({"object":"response"}));
        let answer = ResponseTemplate::new(200).set_body_raw(body, "application/json");
        let lines = format!(
            "{SENT}{INVALID_200}response content-type: application/json\ninvalid at: content type\n\
            body bytes: 65536 (limit reached)\nbody looks like HTML: no\nbody looks like SSE: no\n"
        );
        check_diagnostic(Some(answer), Err("request"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_names_distinct_events_but_no_text_from_a_cut_stream() {
        let delta = json!({"type":"response.output_text.delta","delta":"private reply"});
        let answer = probe_stream(&[
            json!({"type":"response.created","response":{"model":"luna-snapshot"}}),
            delta.clone(),
            delta,
        ])
        .insert_header("x-request-id", "req-stream");
        let lines = format!(
            "response model: luna-snapshot\n{SENT}http status: 200\nerror class: Dropped\n\
            request id: req-stream\nstream events seen: response.created, response.output_text.delta\n"
        );
        check_diagnostic(Some(answer), Err("response"), &lines).await;
    }

    #[tokio::test]
    async fn the_probe_distinguishes_a_connect_failure_from_the_model_list_response() {
        check_diagnostic(
            None,
            Err("request"),
            &format!("{SENT}http status: no response (connect)\nerror class: Dropped\n"),
        )
        .await;
    }

    #[tokio::test]
    async fn the_probe_reports_stream_errors_and_the_model_and_accept_on_success() {
        let failed = json!({"type":"response.failed","response":{
            "model":"luna-snapshot","error":{
                "type":"server_error","code":"server_error","message":format!("Unavailable\n {REFRESH}")
            }
        }});
        let lines = format!(
            "response model: luna-snapshot\n{SENT}http status: 200\nerror class: Overloaded\n\
            stream events seen: response.failed\nstream error: type=server_error code=server_error \
            message=Unavailable [redacted: chatgpt refresh token]\n"
        );
        check_diagnostic(Some(probe_stream(&[failed])), Err("response"), &lines).await;
        let error = json!({"type":"error","code":"rate_limit_exceeded","message":"Slow down."});
        let lines = format!(
            "{SENT}http status: 200\nerror class: RateLimited\nstream events seen: error\n\
            stream error: code=rate_limit_exceeded message=Slow down.\n"
        );
        check_diagnostic(Some(probe_stream(&[error])), Err("response"), &lines).await;
        let incomplete = json!({"type":"response.incomplete","response":{"model":"first"}});
        let lines = format!("{SENT}http status: 200\nstream events seen: response.incomplete\n");
        check_diagnostic(
            Some(probe_stream(&[incomplete])),
            Err("incomplete response"),
            &lines,
        )
        .await;
        let done = json!({"type":"response.completed","response":{
            "usage":{},"model":"luna-snapshot","output_text":"private reply"
        }});
        check_diagnostic(
            Some(probe_stream(&[done])),
            Ok(()),
            "response model: luna-snapshot\nrequest accept: text/event-stream\n\
            response content-type: text/event-stream\n",
        )
        .await;
    }

    #[test]
    fn the_probe_refuses_a_temporary_directory_under_the_fusor_home_even_through_a_link() {
        let home = tempfile::tempdir().unwrap();
        let alias = home.path().join("alias");
        std::os::unix::fs::symlink(home.path(), &alias).unwrap();
        let nested = tempfile::tempdir_in(home.path()).unwrap();
        let unrelated = tempfile::tempdir().unwrap();
        let make = |parent, custom| temporary_home(parent, &alias, custom);
        assert!(make(nested.path(), None).is_err());
        assert!(make(&alias, None).is_err());
        assert!(make(unrelated.path(), Some(unrelated.path())).is_err());
        assert!(make(unrelated.path(), None).is_ok());
    }

    #[test]
    fn the_owner_sees_temporary_storage_and_a_closed_sign_in_stage() {
        let page = probe_page("fake-page");
        assert!(!page.contains("~/.fusor"));
        assert!(page.contains("a temporary folder that is removed when the check ends"));
        assert!(page.contains("new client") && page.contains("discarded"));
        assert!(page.ends_with("\nfake-page"));
        for (error, name) in [
            (Listen(ListenError::PortBusy { port: 1455 }), "port-busy"),
            (Listen(ListenError::TimedOut), "timed-out"),
            (
                Discovery(DiscoveryError::Http(HttpError::Timeout)),
                "timed-out",
            ),
            (
                Exchange(TokenError::Transient(HttpError::Timeout)),
                "timed-out",
            ),
            (IdToken(IdTokenError::Keys(HttpError::Timeout)), "timed-out"),
            (
                Denied {
                    error: "private".into(),
                },
                "denied",
            ),
            (OtherAccount, "sign-in"),
        ] {
            let mut error_line = Vec::new();
            let code = finish_check(Err(sign_in_stage(error)), &mut error_line);
            assert_eq!(code, std::process::ExitCode::FAILURE);
            assert_eq!(
                error_line,
                format!("ChatGPT plan check failed: {name}.\n").as_bytes()
            );
        }
    }

    #[tokio::test]
    async fn an_interrupt_stops_a_probe_step_already_in_flight() {
        let (started, mut ready) = oneshot::channel();
        let work = async {
            started.send(()).unwrap();
            std::future::pending::<Result<(), fusor_provider::ProviderError>>().await
        };
        let mut interrupt = async |_| (&mut ready).await.unwrap();
        assert_eq!(
            Probe::default().step("request", work, &mut interrupt).await,
            Err("interrupted")
        );
    }

    #[tokio::test]
    async fn the_owner_check_always_revokes_and_removes_the_home_before_reporting() {
        use crate::chatgpt::{fake::FakeResponses, source::PlanSource};
        use fusor_provider::openai::{OpenAiProvider, PlanStop, PlanTokenSource};

        struct Panics;
        #[async_trait::async_trait]
        impl PlanTokenSource for Panics {
            async fn current(&self) -> Result<SecretString, PlanStop> {
                panic!("private test failure")
            }
            async fn replace(&self, _: &SecretString) -> Result<SecretString, PlanStop> {
                unreachable!()
            }
        }

        for (stop, status, line) in [
            ("model list", 200, "ChatGPT plan check failed: interrupted."),
            ("request", 200, "ChatGPT plan check failed: interrupted."),
            ("response", 200, "ChatGPT plan check failed: interrupted."),
            ("panic", 200, "ChatGPT plan check failed: panic."),
            (
                "finish",
                400,
                "Fusor could not confirm revocation. Disconnect Fusor in ChatGPT's settings.",
            ),
            ("finish", 200, ""),
        ] {
            let mut r = Rig::start(None).await;
            let grant = r.run(REGISTER, |_| {}).await.unwrap();
            let path = r.dir.path().to_owned();
            let mut record = r.record();
            record.tokens.as_mut().unwrap().expires_at =
                Timestamp::now() + SignedDuration::hours(1);
            write(&path, &record);
            r.fake.revocation_answers(vec![status]).await;
            let check = OwnerCheck {
                dir: r.dir,
                client: Arc::new(r.fake.client()),
                scanner: Arc::new(r.scanner),
            };
            let fake = FakeResponses::start().await;
            fake.models(json!({"data":[{"id":SIDEKICK}]})).await;
            fake.answers(vec![FakeResponses::completed()]).await;
            let open = |check: &OwnerCheck, sub: &str| {
                let source = PlanSource::new(&path, check.client.clone(), &check.scanner, sub);
                let base = fake.uri().parse().unwrap();
                let tokens: Arc<dyn PlanTokenSource> = match stop {
                    "panic" => Arc::new(Panics),
                    _ => Arc::new(source.clone()),
                };
                let provider = OpenAiProvider::plan_at_loopback(base, tokens);
                Ok((Arc::new(provider) as Arc<dyn Provider>, source))
            };
            let interrupt = async |step| {
                if step != stop {
                    std::future::pending::<()>().await;
                }
            };
            let mut reported = false;
            let report = |text: &str| {
                assert!(!path.exists());
                let headers = match stop {
                    "response" => "request accept: text/event-stream\n",
                    "finish" => {
                        "request accept: text/event-stream\n\
                        response content-type: text/event-stream\n"
                    }
                    _ => "",
                };
                let summary = text.strip_suffix(headers).expect("expected stream headers");
                assert_eq!(summary.lines().count(), 5);
                reported = true;
                Ok(())
            };
            let result = check.after_grant(grant, open, interrupt, report).await;
            assert!(!path.exists());
            assert_eq!(reported, status == 200);
            let revocations = r.fake.revocation_bodies().await;
            assert_eq!(revocations.len(), 1, "{stop}");
            assert!(
                revocations[0]
                    .iter()
                    .any(|(k, v)| k == "token" && v == REFRESH)
            );
            let mut errors = Vec::new();
            let code = finish_check(result, &mut errors);
            assert_eq!(code == std::process::ExitCode::SUCCESS, line.is_empty());
            let expected = if line.is_empty() {
                String::new()
            } else {
                format!("{line}\n")
            };
            assert_eq!(errors, expected.as_bytes(), "{stop}");
        }
    }

    type Stage = Result<(), &'static str>;

    const PROBE_PROMPT: &str = "Reply with OK.";

    // Use the final scanner snapshot, including any tokens rotated while
    // draining. Keep short account identifiers too: the scanner skips them.
    struct ProbeText<'a> {
        scanner: &'a Scanner,
        private: [&'a str; 2],
    }

    impl<'a> ProbeText<'a> {
        fn new(scanner: &'a Scanner, grant: &'a SignedIn) -> Self {
            // Learning the prompt before sending would trip the request backstop.
            scanner.learn("probe prompt", PROBE_PROMPT);
            if let Some(email) = &grant.email {
                scanner.learn("ChatGPT email", email);
            }
            Self {
                scanner,
                private: [grant.email.as_deref().unwrap_or(""), &grant.sub],
            }
        }

        fn safe(&self, s: &str) -> bool {
            (1..=128).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._:[]".contains(&b))
                && !s.to_ascii_lowercase().contains("authorization:")
                && !self.private.iter().any(|p| !p.is_empty() && s.contains(p))
                && self.scanner.scan(s).is_empty()
        }

        fn identifier<'s>(&self, s: &'s str) -> &'s str {
            if self.safe(s) { s } else { "[redacted]" }
        }

        fn message(&self, raw: &str) -> String {
            // Removing controls can join pieces of a secret. Scan on both
            // sides of that operation and truncate only the redacted text.
            let mut text = self.scanner.redact(raw).text;
            text.retain(|c| !c.is_control());
            let mut text = self.scanner.redact(&text).text;
            for value in self.private {
                if !value.is_empty() {
                    text = text.replace(value, "[redacted]");
                }
            }
            let lower = text.to_ascii_lowercase();
            if lower.contains("authorization:") || lower.contains("bearer") || text.contains('@') {
                return "[redacted]".to_owned();
            }
            fusor_tui::ask::shown_safely(&text)
                .chars()
                .take(300)
                .collect()
        }
    }

    #[derive(Default)]
    struct Probe {
        facts: fusor_provider::PlanFacts,
        slugs: Vec<String>,
        class: Option<fusor_protocol::ErrorClass>,
        failed_after: Option<Duration>,
    }

    impl Probe {
        async fn step<T>(
            &mut self,
            stage: &'static str,
            work: impl Future<Output = Result<T, fusor_provider::ProviderError>>,
            interrupt: &mut impl AsyncFnMut(&'static str),
        ) -> Result<T, &'static str> {
            tokio::select! {
                biased;
                _ = interrupt(stage) => Err("interrupted"),
                result = work => result.map_err(|error| {
                    self.class = Some(error.class);
                    stage
                }),
            }
        }

        fn sidekick(&self) -> Option<&String> {
            self.slugs.iter().find(|s| *s == SIDEKICK)
        }

        async fn run(
            &mut self,
            provider: &dyn Provider,
            scanner: &Scanner,
            mut interrupt: impl AsyncFnMut(&'static str),
        ) -> Stage {
            use fusor_protocol::{CacheIntent, ContentBlock, Effort, Message, Role};

            let mut started = None;
            let (result, facts) = fusor_provider::observe_plan(async {
                let Some(ids) = self
                    .step("model list", provider.check(), &mut interrupt)
                    .await?
                else {
                    return Err("model list");
                };
                self.slugs = ids
                    .into_iter()
                    .filter(|s| {
                        (1..=128).contains(&s.len())
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))
                            && scanner.scan(s).is_empty()
                    })
                    .collect();
                let Some(model) = self.sidekick() else {
                    return Ok(());
                };
                let request = fusor_provider::ModelRequest {
                    model: model.clone(),
                    system: vec![],
                    messages: vec![Message {
                        role: Role::User,
                        content: vec![ContentBlock::Text {
                            text: PROBE_PROMPT.into(),
                            extra: Default::default(),
                        }],
                    }],
                    origins: vec![],
                    tools: vec![],
                    max_tokens: 32,
                    effort: Effort::Low,
                    cache_intent: CacheIntent::Short,
                    session_key: None,
                };
                started = Some(std::time::Instant::now());
                let mut stream = self
                    .step("request", provider.stream(&request), &mut interrupt)
                    .await?;
                let consume = async {
                    while let Some(event) =
                        std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await
                    {
                        event?;
                    }
                    Ok::<(), fusor_provider::ProviderError>(())
                };
                self.step("response", consume, &mut interrupt).await
            })
            .await;
            self.facts = facts;
            if let Some(started) = started
                && result != Err("interrupted")
                && self.facts.completed_usage.is_none()
            {
                self.failed_after = Some(started.elapsed());
                return result.and(Err("incomplete response"));
            }
            result
        }

        fn summary(&self, email: bool, verification: bool) -> String {
            let mut claims = vec!["iss", "aud", "exp", "nonce", "sub"];
            claims.extend(email.then_some("email"));
            claims.extend(verification.then_some("email_verified"));
            let yes = |flag| if flag { "yes" } else { "no" };
            let unchecked = "not checked";
            let shape = self.facts.shape.unwrap_or(unchecked);
            let (slugs, sidekick) = match self.facts.shape {
                None => (unchecked.into(), unchecked),
                Some(_) if self.slugs.is_empty() => ("none".into(), "no"),
                Some(_) => (self.slugs.join(", "), yes(self.sidekick().is_some())),
            };
            let usage = match self.facts.completed_usage {
                Some(present) => yes(present),
                None if self.sidekick().is_none() => unchecked,
                None => "no completed response",
            };
            format!(
                "Claims present: {}\nModel list shape: {shape}\nListed slugs: {slugs}\n\
                default sidekick listed: {sidekick}\nusage on completed response: {usage}\n",
                claims.join(", ")
            )
        }

        fn unreadable(
            &self,
            invalid: &fusor_provider::PlanInvalid,
            text: &ProbeText<'_>,
            mut line: impl FnMut(&str, &str),
        ) {
            use fusor_provider::{PlanBody, PlanInvalid};

            let facts = &self.facts;
            let yes = |flag| if flag { "yes" } else { "no" };
            let content_type = facts.content_type.as_deref().unwrap_or("none");
            line("response content-type", &text.message(content_type));
            if let Some(value) = &facts.content_encoding {
                line("response content-encoding", &text.message(value));
            }
            if let Some(value) = &facts.transfer_encoding {
                line("transfer-encoding", &text.message(value));
            }
            match invalid {
                PlanInvalid::StreamUtf8 => line("invalid at", "stream UTF-8"),
                PlanInvalid::EventData {
                    name,
                    bytes,
                    starts_object,
                } => {
                    line("invalid at", "event data");
                    if let Some(name) = name {
                        line("SSE event", text.identifier(name));
                    }
                    line("event data bytes", &bytes.to_string());
                    line("event data starts with {", yes(*starts_object));
                }
                PlanInvalid::ContentType {
                    bytes,
                    limited,
                    body,
                } => {
                    line("invalid at", "content type");
                    let suffix = if *limited { " (limit reached)" } else { "" };
                    line("body bytes", &format!("{bytes}{suffix}"));
                    match body {
                        PlanBody::Object {
                            keys,
                            object,
                            status,
                        } => {
                            let keys: Vec<_> = keys.iter().map(|k| text.identifier(k)).collect();
                            if keys.is_empty() {
                                line("body keys", "none");
                            } else {
                                line("body keys", &keys.join(", "));
                            }
                            if let Some(value) = object {
                                line("body object", text.identifier(value));
                            }
                            if let Some(value) = status {
                                line("body status", text.identifier(value));
                            }
                        }
                        PlanBody::OtherJson => line("body JSON", "non-object"),
                        PlanBody::Text {
                            html,
                            sse,
                            event,
                            data_type,
                        } => {
                            line("body looks like HTML", yes(*html));
                            line("body looks like SSE", yes(*sse));
                            if let Some(name) = event {
                                line("SSE event", text.identifier(name));
                            }
                            if let Some(kind) = data_type {
                                line("SSE data type", text.identifier(kind));
                            }
                        }
                    }
                }
            }
        }

        // Only after cleanup, when the scanner also knows any rotated tokens.
        fn report(&mut self, scanner: &Scanner, grant: &SignedIn) -> String {
            use fusor_protocol::ErrorClass;

            let text = ProbeText::new(scanner, grant);
            self.slugs.retain(|s| text.safe(s));
            let mut report = self.summary(grant.email_present, grant.email_verified.is_some());
            let facts = &self.facts;
            let mut line = |label: &str, value: &str| {
                if !value.is_empty() {
                    report.push_str(&format!("{label}: {value}\n"));
                }
            };
            let identifier = |s: &&str| text.safe(s);
            if let Some(model) = facts.response_model.as_deref().filter(identifier) {
                line("response model", model);
            }
            if let Some(accept) = &facts.request_accept {
                line("request accept", &text.message(accept));
            }
            if facts.completed_usage.is_some() {
                let content_type = facts.content_type.as_deref().unwrap_or("none");
                line("response content-type", &text.message(content_type));
            }
            let Some(elapsed) = self.failed_after else {
                return report;
            };
            if let Some(sent) = &facts.sent_to {
                line("request sent to", sent);
            }
            if let Some(model) = facts.request_model.as_deref().filter(identifier) {
                line("request model", model);
            }
            line("request fields", &facts.fields.join(", "));
            match facts.http {
                Some(Ok(status)) => line("http status", &status.to_string()),
                Some(Err(reason)) => line("http status", &format!("no response ({reason})")),
                None => {}
            }
            if let Some(class) = &self.class {
                match class {
                    ErrorClass::RateLimited { .. } => line("error class", "RateLimited"),
                    _ => line("error class", &format!("{class:?}")),
                }
            }
            if let Some(invalid) = &facts.invalid {
                self.unreadable(invalid, &text, &mut line);
            }
            if let Some(error) = &facts.error {
                for (label, value) in [
                    ("error type", &error.kind),
                    ("error code", &error.code),
                    ("error param", &error.param),
                ] {
                    if let Some(s) = value.as_deref().filter(identifier) {
                        line(label, s);
                    }
                }
                if let Some(raw) = &error.message {
                    line("error message", &text.message(raw));
                }
            }
            if facts.invalid.is_none()
                && let Some(id) = facts.request_id.as_deref().filter(identifier)
            {
                line("request id", id);
            }
            let events: Vec<_> = facts
                .events
                .iter()
                .map(String::as_str)
                .filter(identifier)
                .collect();
            line("stream events seen", &events.join(", "));
            if let Some(error) = &facts.stream_error {
                let mut parts = Vec::new();
                if let Some(kind) = error.kind.as_deref().filter(identifier) {
                    parts.push(format!("type={kind}"));
                }
                if let Some(code) = error.code.as_deref().filter(identifier) {
                    parts.push(format!("code={code}"));
                }
                if let Some(raw) = &error.message {
                    parts.push(format!("message={}", text.message(raw)));
                }
                line("stream error", &parts.join(" "));
            }
            line("elapsed", &format!("{}s", elapsed.as_secs()));
            report
        }
    }

    fn outside(candidate: &Path, home: &Path) -> Stage {
        if matches!(fs::symlink_metadata(home), Err(e) if e.kind() == io::ErrorKind::NotFound) {
            return Ok(());
        }
        let real = home.canonicalize().map_err(|_| "home")?;
        let candidate = candidate.canonicalize().map_err(|_| "temp path")?;
        if candidate.starts_with(real) {
            return Err("temporary directory inside Fusor home");
        }
        Ok(())
    }

    fn temporary_home(
        parent: &Path,
        home: &Path,
        custom: Option<&Path>,
    ) -> Result<tempfile::TempDir, &'static str> {
        let check = |path: &Path| -> Stage {
            outside(path, home)?;
            if let Some(dir) = custom {
                outside(path, dir)?;
            }
            Ok(())
        };
        let parent = parent.canonicalize().map_err(|_| "temp path")?;
        check(&parent)?;
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(parent)
            .map_err(|_| "temporary home")?;
        check(dir.path())?;
        Ok(dir)
    }

    fn probe_page(url: &str) -> String {
        format!(
            "Continue with ChatGPT\n\
            Each check registers a new client that is discarded when the check ends.\n\
            The sign-in is kept in a temporary folder that is removed when the check ends.\n\
            If your plan lists {SIDEKICK}, one short request may use plan allowance or credits.\n\
            Open this page in a browser to sign in:\n{url}"
        )
    }

    fn sign_in_stage(error: SignInError) -> &'static str {
        match error {
            Listen(ListenError::PortBusy { .. }) => "port-busy",
            Listen(ListenError::TimedOut)
            | Discovery(DiscoveryError::Http(HttpError::Timeout))
            | Exchange(TokenError::Transient(HttpError::Timeout))
            | IdToken(IdTokenError::Keys(HttpError::Timeout)) => "timed-out",
            Denied { .. } => "denied",
            _ => "sign-in",
        }
    }

    fn finish_check(result: Stage, errors: &mut impl io::Write) -> std::process::ExitCode {
        let Err(stage) = result else {
            return std::process::ExitCode::SUCCESS;
        };
        if stage == "sign-out" {
            let _ = writeln!(
                errors,
                "Fusor could not confirm revocation. Disconnect Fusor in ChatGPT's settings."
            );
        } else {
            let _ = writeln!(errors, "ChatGPT plan check failed: {stage}.");
        }
        std::process::ExitCode::FAILURE
    }

    // Catch an unwind on any poll, including the first one that builds the provider.
    // Never resume the panicked future or format its payload.
    async fn protected(work: impl Future<Output = Stage>) -> Stage {
        use std::panic::{AssertUnwindSafe, catch_unwind};
        let mut work = std::pin::pin!(work);
        std::future::poll_fn(|cx| {
            catch_unwind(AssertUnwindSafe(|| work.as_mut().poll(cx)))
                .unwrap_or(std::task::Poll::Ready(Err("panic")))
        })
        .await
    }

    type ProbeProvider = (Arc<dyn Provider>, source::PlanSource);

    struct OwnerCheck {
        dir: tempfile::TempDir,
        client: Arc<IssuerClient>,
        scanner: Arc<Scanner>,
    }

    impl OwnerCheck {
        fn ctx(&self) -> Ctx<'_> {
            Ctx {
                fusor_dir: self.dir.path(),
                client: &self.client,
                scanner: &self.scanner,
            }
        }

        async fn after_grant(
            self,
            grant: SignedIn,
            open: impl FnOnce(&Self, &str) -> Result<ProbeProvider, &'static str>,
            interrupt: impl AsyncFnMut(&'static str),
            output: impl FnOnce(&str) -> io::Result<()>,
        ) -> Stage {
            let mut probe = Probe::default();
            let mut source = None;
            let result = protected(async {
                self.scanner.learn("ChatGPT subject", &grant.sub);
                if !grant.plan_usage {
                    return Ok(());
                }
                let (provider, plan) = open(&self, &grant.sub)?;
                source = Some(plan);
                probe.run(provider.as_ref(), &self.scanner, interrupt).await
            })
            .await;

            // A cancelled request can still own a rotating refresh. Finish draining before
            // revocation. Neither a second interrupt nor a failed drain can skip sign-out.
            let drain = protected(async {
                source::drain_plan(source, || {})
                    .await
                    .then_some(())
                    .ok_or("drain")
            })
            .await;
            let revoked = protected(async {
                match sign_out(&self.ctx()).await {
                    Ok(SignOut::Removed {
                        revoked: Some(true),
                    }) => Ok(()),
                    _ => Err("sign-out"),
                }
            })
            .await;
            let closed = self.dir.close();
            revoked.map_err(|_| "sign-out")?;
            closed.map_err(|_| "remove temporary home")?;
            drain?;
            let report = probe.report(&self.scanner, &grant);
            output(&report).map_err(|_| "report")?;
            result
        }
    }

    // Every run registers a new client. Closing the temporary home discards its ID.
    async fn live_check() -> Stage {
        use crate::chatgpt::{command::authenticate, issuer::Issuer};
        use crate::login;
        use io::Write;
        use std::env;
        use tokio::signal::unix::{SignalKind, signal};

        if !login::can_ask() {
            return Err("terminal");
        }
        let home = env::home_dir().ok_or("home")?.join(".fusor");
        let custom = env::var_os("FUSOR_HOME")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from);
        let dir = temporary_home(&env::temp_dir(), &home, custom.as_deref())?;
        fusor_store::SessionStore::open(dir.path()).map_err(|_| "store")?;
        let check = OwnerCheck {
            dir,
            client: Arc::new(IssuerClient::new(Issuer::openai()).map_err(|_| "issuer")?),
            scanner: Arc::new(Scanner::empty()),
        };
        // Register synchronously before a grant can be stored. The handler remains
        // installed throughout cleanup, even when the signal wins the race.
        let mut interrupts = signal(SignalKind::interrupt()).map_err(|_| "interrupt handler")?;
        let mut options = options(false);
        options.port = None;
        options.no_browser = true;
        let show = |url: &str, flag| login::present(&probe_page(url), flag);
        let grant = authenticate(&check.ctx(), &options, true, show, login::confirm)
            .await
            .map_err(sign_in_stage)?;
        let open = |check: &OwnerCheck, sub: &str| {
            source::plan_openai(check.dir.path(), &check.scanner, sub, false)
                .map_err(|_| "provider")
        };
        let interrupted = async |_| {
            interrupts.recv().await;
        };
        let report = |text: &str| io::stdout().write_all(text.as_bytes());
        check.after_grant(grant, open, interrupted, report).await
    }

    #[tokio::test]
    #[ignore = "real ChatGPT sign-in and one potentially billable request, in a private terminal"]
    async fn owner_checks_chatgpt_plan() -> std::process::ExitCode {
        // This test runs alone with --nocapture. The default panic hook prints a payload
        // before catch_unwind can discard it, so silence it only for this live run.
        let hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let result = protected(live_check()).await;
        std::panic::set_hook(hook);
        finish_check(result, &mut io::stderr())
    }
}
