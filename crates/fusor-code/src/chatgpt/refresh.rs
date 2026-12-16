//! Refresh a ChatGPT sign-in for the account chosen at launch.

use std::{fmt, sync::Arc, time::Duration};

use fusor_protocol::Timestamp;
use fusor_secrets::Scanner;
use secrecy::{ExposeSecret, SecretString};
use time::SignedDuration;
use tokio::sync::oneshot;
use tokio::task::{JoinHandle, spawn_blocking};

use super::flow::{Ctx, has_plan_scope};
use super::store::{self, Record, State, StoreError, Tokens};
use super::token::{self, Grant, Refusal, TokenError};
use RefreshError::Transient;

pub(crate) enum Why<'a> {
    Due,
    Rejected(&'a str),
}

pub(crate) struct Access {
    pub(crate) token: SecretString,
    pub(crate) expires_at: Timestamp,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Ended {
    NotSignedIn,
    OtherAccount,
    Refused,
    ClientDropped,
    PlanUsageWithdrawn,
}

#[derive(Debug)]
pub(crate) enum RefreshError {
    Ended(Ended),
    Transient,
    Store(StoreError),
}

impl fmt::Display for RefreshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            RefreshError::Ended(Ended::NotSignedIn) => "ChatGPT plan access is not enabled",
            RefreshError::Ended(Ended::OtherAccount) => "another ChatGPT account is signed in",
            RefreshError::Ended(Ended::Refused) => "ChatGPT sign-in ended. Run `fusor login`",
            RefreshError::Ended(Ended::ClientDropped) => {
                "ChatGPT client ID unavailable. Run `fusor login`"
            }
            RefreshError::Ended(Ended::PlanUsageWithdrawn) => "ChatGPT plan usage was withdrawn",
            Transient => "could not refresh the ChatGPT sign-in. Try again",
            Self::Store(error) => return error.fmt(f),
        })
    }
}

impl From<StoreError> for RefreshError {
    fn from(error: StoreError) -> Self {
        if error.is_transient() {
            Transient
        } else {
            Self::Store(error)
        }
    }
}

// The tokens are taken out of the record for the decision and put back on rotation.
struct Current {
    record: Record,
    tokens: Tokens,
    client_id: String,
}

impl Current {
    // The reason follows the record, so a process that waited for the lock reports
    // what the one that held it did.
    fn check(loaded: Option<Record>, sub: &str, scanner: &Scanner) -> Result<Self, RefreshError> {
        let mut record = loaded.ok_or(RefreshError::Ended(Ended::NotSignedIn))?;
        match record.state {
            State::SignedIn => {}
            State::None | State::SignedOut => {
                return Err(RefreshError::Ended(Ended::NotSignedIn));
            }
            // The one state left, which only `end_if_holds` in store.rs sets and names:
            // a refresh was refused, here or in another process. It removes the
            // account's client ID when the client was refused, so every later caller
            // gets the reason that the first one got.
            _ => {
                let kept = record.account.as_ref().is_none_or(|account| {
                    record
                        .clients
                        .get(&account.sub)
                        .is_some_and(|id| !id.is_empty())
                });
                return Err(RefreshError::Ended(if kept {
                    Ended::Refused
                } else {
                    Ended::ClientDropped
                }));
            }
        }
        if record.account.as_ref().is_none_or(|a| a.sub != sub) {
            return Err(RefreshError::Ended(Ended::OtherAccount));
        }
        if !record.plan_usage {
            return Err(RefreshError::Ended(Ended::PlanUsageWithdrawn));
        }
        let client_id = record
            .clients
            .get(sub)
            .filter(|id| !id.is_empty())
            .ok_or(RefreshError::Ended(Ended::ClientDropped))?
            .clone();
        let tokens = record
            .tokens
            .take()
            .ok_or(RefreshError::Ended(Ended::NotSignedIn))?;
        scanner.learn("chatgpt access token", &tokens.access_token);
        scanner.learn("chatgpt refresh token", &tokens.refresh_token);
        Ok(Self {
            record,
            tokens,
            client_id,
        })
    }

    fn usable(&self, why: &Why<'_>, now: Timestamp) -> Option<Access> {
        let t = &self.tokens;
        let refresh = match why {
            Why::Due => {
                t.earliest_refresh_at <= now
                    && now
                        .checked_add(SignedDuration::minutes(5))
                        .is_none_or(|limit| t.expires_at < limit)
            }
            Why::Rejected(rejected) => t.access_token == *rejected,
        };
        (!refresh).then(|| Access {
            token: SecretString::from(t.access_token.as_str()),
            expires_at: t.expires_at,
        })
    }
}

pub(crate) struct Stored {
    pub(crate) unexpired: Option<Access>,
    pub(crate) due: bool,
}

/// Read the record during a cool-down, applying the same account and timing
/// checks as refresh without starting one.
pub(crate) fn stored(ctx: &Ctx<'_>, launch_sub: &str) -> Result<Stored, RefreshError> {
    stored_at(ctx, launch_sub, Timestamp::now())
}

fn stored_at(ctx: &Ctx<'_>, launch_sub: &str, now: Timestamp) -> Result<Stored, RefreshError> {
    let current = Current::check(store::load(ctx.fusor_dir)?, launch_sub, ctx.scanner)?;
    let due = current.usable(&Why::Due, now).is_none();
    let tokens = current.tokens;
    let unexpired = (tokens.expires_at > now).then(|| Access {
        token: SecretString::from(tokens.access_token),
        expires_at: tokens.expires_at,
    });
    Ok(Stored { unexpired, due })
}

/// An `Ok` carries the record's access token, which may have expired when the
/// issuer's earliest-refresh time has not come: the caller's request then gets a
/// 401 and takes the rejected path.
pub(crate) async fn refresh(
    ctx: &Ctx<'_>,
    launch_sub: &str,
    why: Why<'_>,
) -> Result<Access, RefreshError> {
    refresh_with_tail(ctx, launch_sub, why).await.0
}

/// [`refresh`], and the task that it started, if it started one. The task may still
/// be revoking a token that could not be stored, for up to about two minutes.
/// `refresh` leaves it to end on its own; a caller that must not exit before it has
/// ended waits for it here.
pub(crate) async fn refresh_with_tail(
    ctx: &Ctx<'_>,
    launch_sub: &str,
    why: Why<'_>,
) -> (Result<Access, RefreshError>, Option<JoinHandle<()>>) {
    refresh_within(ctx, launch_sub, why, Timestamp::now, store::LOCK_WAIT).await
}

async fn refresh_within(
    ctx: &Ctx<'_>,
    launch_sub: &str,
    why: Why<'_>,
    now: impl Fn() -> Timestamp + Send + Sync + 'static,
    lock_wait: Duration,
) -> (Result<Access, RefreshError>, Option<JoinHandle<()>>) {
    let now = Arc::new(now);
    let mut tail = None;
    let result = match attempt(ctx, launch_sub, &why, &now, lock_wait, &mut tail).await {
        // A refresh made ahead of expiry that fails for now has not spent the stored
        // token: while it lasts it is still the answer. A token that got a 401 is not.
        Err(Transient) if matches!(why, Why::Due) => store::load(ctx.fusor_dir)
            .ok()
            .and_then(|loaded| Current::check(loaded, launch_sub, ctx.scanner).ok())
            // Read after every wait: discovery, the lock and the request are behind.
            .filter(|current| current.tokens.expires_at > now())
            .map(|current| Access {
                token: SecretString::from(current.tokens.access_token),
                expires_at: current.tokens.expires_at,
            })
            .ok_or(Transient),
        result => result,
    };
    (result, tail)
}

async fn attempt<Now: Fn() -> Timestamp + Send + Sync + 'static>(
    ctx: &Ctx<'_>,
    launch_sub: &str,
    why: &Why<'_>,
    now: &Arc<Now>,
    lock_wait: Duration,
    tail: &mut Option<JoinHandle<()>>,
) -> Result<Access, RefreshError> {
    let dir = ctx.fusor_dir;
    let check = |loaded| Current::check(loaded, launch_sub, ctx.scanner);
    if let Some(access) = check(store::load(dir)?)?.usable(why, now()) {
        return Ok(access);
    }

    // Populate this client's endpoint cache before taking the lock.
    ctx.client.discover().await.map_err(|_| Transient)?;
    let home = dir.to_owned();
    let (guard, loaded) = spawn_blocking(move || {
        let guard = store::lock_within(&home, lock_wait)?;
        let loaded = guard.load()?;
        Ok::<_, StoreError>((guard, loaded))
    })
    .await
    .map_err(|_| Transient)??;
    let current = check(loaded)?;
    if let Some(access) = current.usable(why, now()) {
        return Ok(access);
    }

    // From the request on, dropping the caller cannot strand a rotated token. The
    // caller has its answer before a revocation starts: that can take two minutes.
    let client = Arc::clone(ctx.client);
    let scanner = ctx.scanner.clone();
    let now = Arc::clone(now);
    let (answer, answered) = oneshot::channel();
    *tail = Some(tokio::spawn(async move {
        let Current {
            record,
            tokens,
            client_id,
        } = current;
        let sent = SecretString::from(tokens.refresh_token.as_str());
        match token::refresh_grant(&client, &scanner, &sent, &client_id).await {
            Ok(grant) => {
                let issued = now();
                let rotated = grant.refresh_token.clone();
                let saved = spawn_blocking(move || save(&guard, record, tokens, grant, issued))
                    .await
                    .unwrap_or(Err(Transient));
                // The blocking task has released the lock, even on a failed write. A
                // new token that was not stored is revoked; the one sent is still held.
                let unstored = rotated
                    .filter(|new| saved.is_err() && new.expose_secret() != sent.expose_secret());
                let _ = answer.send(saved.and_then(|access| {
                    access.ok_or(RefreshError::Ended(Ended::PlanUsageWithdrawn))
                }));
                if let Some(new) = unstored {
                    token::revoke(&client, &new, &client_id).await;
                }
            }
            Err((error, leftover)) => {
                let result = match error {
                    TokenError::Refused(reason) if token::ends_sign_in(&reason) => {
                        let drop_client = reason == Refusal::InvalidClient;
                        let ended = spawn_blocking(move || {
                            guard.end_if_holds(sent.expose_secret(), drop_client)
                        })
                        .await;
                        match ended {
                            Ok(Ok(_)) if drop_client => RefreshError::Ended(Ended::ClientDropped),
                            Ok(Ok(_)) => RefreshError::Ended(Ended::Refused),
                            Ok(Err(error)) => error.into(),
                            Err(_) => Transient,
                        }
                    }
                    _ => {
                        drop(guard);
                        Transient
                    }
                };
                let _ = answer.send(Err(result));
                leftover.revoke(&client).await;
            }
        }
    }));
    answered.await.map_err(|_| Transient)?
}

// Ok(None) means the rotation was saved but the new scope excludes plan usage.
fn save(
    guard: &store::Locked,
    mut record: Record,
    mut tokens: Tokens,
    grant: Grant,
    issued: Timestamp,
) -> Result<Option<Access>, RefreshError> {
    let lifetime = SignedDuration::seconds(i64::try_from(grant.expires_in).map_err(|_| Transient)?);
    let expires_at = issued.checked_add(lifetime).ok_or(Transient)?;
    tokens.access_token = grant.access_token.expose_secret().to_owned();
    if let Some(refresh) = grant.refresh_token {
        tokens.refresh_token = refresh.expose_secret().to_owned();
    }
    if let Some(scope) = grant.scope {
        tokens.scope = scope;
    }
    tokens.expires_at = expires_at;
    tokens.refresh_issued_at = issued;
    tokens.earliest_refresh_at = grant
        .earliest_refresh_at
        .or_else(|| issued.checked_add(SignedDuration::seconds(60)))
        .ok_or(Transient)?;
    record.plan_usage = has_plan_scope(&tokens.scope);
    record.tokens = Some(tokens);
    guard.write(&record).map_err(|_| Transient)?;
    Ok(record.plan_usage.then_some(Access {
        token: grant.access_token,
        expires_at,
    }))
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc, time::Duration};

    use fusor_protocol::Timestamp;
    use fusor_secrets::Scanner;
    use secrecy::ExposeSecret;
    use serde_json::{Value, json};
    use time::SignedDuration;
    use tokio::time::timeout;
    use wiremock::{MockServer, ResponseTemplate};

    use super::{Access, Ended, RefreshError, Why, refresh, refresh_within};
    use crate::chatgpt::fake::{FakeIssuer, TestClock};
    use crate::chatgpt::flow::{Ctx, PLAN_SCOPE, SignOut, empty_record, sign_out, sign_out_within};
    use crate::chatgpt::issuer::IssuerClient;
    use crate::chatgpt::store::{self, Account, Record, State, StoreError, Tokens};

    const START: &str = "2026-12-15T12:00:00Z";
    const SUB: &str = "fake-subject";
    const CLIENT: &str = "fake-account-client";
    const OLD_ACCESS: &str = "fake-old-access";
    const OLD_REFRESH: &str = "fake-old-refresh+&";
    const ACCESS: &str = "fake-access-1";
    const REFRESH: &str = "fake-refresh-1";
    const DISCOVERY: &str = "/.well-known/openid-configuration";
    const WAIT: Duration = Duration::from_secs(5);
    const SHORT: Duration = Duration::from_millis(300);

    fn at(seconds: i64) -> Timestamp {
        START.parse::<Timestamp>().unwrap() + SignedDuration::seconds(seconds)
    }

    fn signed_in() -> Record {
        Record {
            state: State::SignedIn,
            account: Some(Account {
                sub: SUB.into(),
                email: None,
            }),
            clients: [
                (SUB.into(), CLIENT.into()),
                ("other".into(), "fake-other-id".into()),
            ]
            .into(),
            pending_client: Some("fake-pending".into()),
            plan_usage: true,
            notice_shown: true,
            tokens: Some(Tokens {
                access_token: OLD_ACCESS.into(),
                refresh_token: OLD_REFRESH.into(),
                scope: PLAN_SCOPE.into(),
                expires_at: at(240),
                earliest_refresh_at: at(0),
                refresh_issued_at: at(-3360),
            }),
        }
    }

    struct Rig {
        dir: tempfile::TempDir,
        client: Arc<IssuerClient>,
        fake: FakeIssuer,
        scanner: Scanner,
        clock: TestClock,
    }

    impl Rig {
        async fn start() -> Self {
            let dir = tempfile::tempdir().unwrap();
            store::lock(dir.path())
                .unwrap()
                .write(&signed_in())
                .unwrap();
            let fake = FakeIssuer::start().await;
            Self {
                dir,
                client: Arc::new(fake.client()),
                fake,
                scanner: Scanner::empty(),
                clock: TestClock::at(START),
            }
        }

        fn ctx(&self) -> Ctx<'_> {
            Ctx {
                fusor_dir: self.dir.path(),
                client: &self.client,
                scanner: &self.scanner,
            }
        }

        fn record(&self) -> Record {
            store::load(self.dir.path()).unwrap().unwrap()
        }

        fn bytes(&self) -> Vec<u8> {
            fs::read(store::path(self.dir.path())).unwrap()
        }

        fn learned(&self, secret: &str) {
            assert!(!self.scanner.known_hits(secret).is_empty());
            assert!(!self.scanner.redact(secret).text.contains(secret));
        }

        // The answer, once whatever the refresh left running has ended.
        async fn run(&self, why: Why<'_>) -> Result<Access, RefreshError> {
            let (result, tail) = self.run_tail(why).await;
            if let Some(tail) = tail {
                tail.await.unwrap();
            }
            result
        }

        async fn run_tail(
            &self,
            why: Why<'_>,
        ) -> (
            Result<Access, RefreshError>,
            Option<tokio::task::JoinHandle<()>>,
        ) {
            refresh_within(&self.ctx(), SUB, why, self.clock.reader(), WAIT).await
        }

        // What another process wrote while this refresh waited for the lock.
        async fn changed_during_the_lock_wait(
            &self,
            record: &Record,
        ) -> Result<Access, RefreshError> {
            let guard = store::lock(self.dir.path()).unwrap();
            let task = self.spawn_refresh();
            self.wait_for_discovery().await;
            guard.write(record).unwrap();
            drop(guard);
            task.await.unwrap()
        }

        fn spawn_refresh(&self) -> tokio::task::JoinHandle<Result<Access, RefreshError>> {
            let dir = self.dir.path().to_owned();
            let scanner = self.scanner.clone();
            let client = self.client.clone();
            let now = self.clock.reader();
            tokio::spawn(async move {
                let ctx = Ctx {
                    fusor_dir: &dir,
                    client: &client,
                    scanner: &scanner,
                };
                refresh_within(&ctx, SUB, Why::Due, now, WAIT).await.0
            })
        }

        async fn no_requests(&self) {
            assert_eq!(self.fake.requests_to(DISCOVERY).await, 0);
            assert!(self.fake.token_bodies().await.is_empty());
            assert!(self.fake.revocation_bodies().await.is_empty());
        }

        async fn wait_for_discovery(&self) {
            timeout(WAIT, async {
                while self.fake.requests_to(DISCOVERY).await == 0 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
    }

    fn check_form(form: &[(String, String)], expected: &[(&str, &str)]) {
        assert_eq!(form.len(), expected.len());
        for &(key, value) in expected {
            assert!(form.iter().any(|(k, v)| k == key && v == value), "{key}");
        }
    }

    fn check_revocation(form: &[(String, String)], token: &str) {
        check_form(
            form,
            &[
                ("token", token),
                ("token_type_hint", "refresh_token"),
                ("client_id", CLIENT),
            ],
        );
    }

    #[tokio::test]
    async fn the_stored_token_is_read_without_a_lock_a_request_or_a_write() {
        let r = Rig::start().await;
        let dir = r.dir.path();
        let read = |record: Record, now, sub| {
            store::lock(dir).unwrap().write(&record).unwrap();
            fs::remove_file(store::lock_path(dir)).unwrap();
            let before = r.bytes();
            let result = super::stored_at(&r.ctx(), sub, now);
            assert!(r.bytes() == before);
            assert!(!store::lock_path(dir).try_exists().unwrap());
            r.learned(OLD_ACCESS);
            r.learned(OLD_REFRESH);
            result
        };

        // Expiry is at 240. Check the five-minute boundary and the issuer's
        // earliest refresh time independently.
        for (expiry, now, due) in [(300, 0, false), (240, -1, false), (240, 1, true)] {
            let mut record = signed_in();
            record.tokens.as_mut().unwrap().expires_at = at(expiry);
            let stored = read(record, at(now), SUB).unwrap();
            assert_eq!(stored.due, due);
            let access = stored.unexpired.unwrap();
            assert!(access.token.expose_secret() == OLD_ACCESS);
            assert_eq!(access.expires_at, at(expiry));
        }
        let expired = read(signed_in(), at(240), SUB).unwrap();
        assert!(expired.unexpired.is_none() && expired.due);
        let mut out = signed_in();
        out.state = State::SignedOut;
        out.tokens = None;
        assert!(matches!(
            read(out, at(0), SUB),
            Err(RefreshError::Ended(Ended::NotSignedIn))
        ));
        assert!(matches!(
            read(signed_in(), at(0), "fake-other-sub"),
            Err(RefreshError::Ended(Ended::OtherAccount))
        ));
        r.no_requests().await;
    }

    #[tokio::test]
    async fn a_token_not_yet_due_is_returned_with_no_request() {
        let r = Rig::start().await;
        for (expiry, earliest) in [(360, 0), (300, 0), (240, 1)] {
            let mut record = signed_in();
            let t = record.tokens.as_mut().unwrap();
            t.expires_at = at(expiry);
            t.earliest_refresh_at = at(earliest);
            store::lock(r.dir.path()).unwrap().write(&record).unwrap();
            let access = r.run(Why::Due).await.unwrap();
            assert!(access.token.expose_secret() == OLD_ACCESS);
            assert_eq!(access.expires_at, at(expiry));
            assert!(r.record() == record);
            r.no_requests().await;
            r.learned(OLD_ACCESS);
            r.learned(OLD_REFRESH);
        }
        r.fake
            .token_answers(vec![r.fake.grant(json!({}), PLAN_SCOPE)])
            .await;
        let access = r.run(Why::Rejected(OLD_ACCESS)).await.unwrap();
        assert!(access.token.expose_secret() == ACCESS);
        assert_eq!(r.fake.token_bodies().await.len(), 1);
    }

    #[tokio::test]
    async fn a_refresh_rotates_the_token_and_learns_it_before_writing() {
        for (extra, refresh, scope, earliest) in [
            (json!({}), REFRESH, "openid chatgpt.tokens.use.direct", 60),
            (
                json!({"earliest_refresh_at":at(20).rfc3339_seconds()}),
                REFRESH,
                "openid chatgpt.tokens.use.direct",
                20,
            ),
            (
                json!({"refresh_token":null, "scope":null}),
                OLD_REFRESH,
                PLAN_SCOPE,
                60,
            ),
        ] {
            let r = Rig::start().await;
            let answer = r
                .fake
                .grant_with(json!({}), "openid chatgpt.tokens.use.direct", extra);
            let scanner = r.scanner.clone();
            let dir = r.dir.path().to_owned();
            r.fake
                .token_answer_after(
                    move || {
                        assert!(!scanner.known_hits(OLD_ACCESS).is_empty());
                        assert!(!scanner.known_hits(OLD_REFRESH).is_empty());
                        assert!(matches!(
                            store::lock_within(&dir, Duration::ZERO),
                            Err(StoreError::LockTimeout { .. })
                        ));
                    },
                    answer,
                )
                .await;
            let access = r.run(Why::Due).await.unwrap();
            let forms = r.fake.token_bodies().await;
            assert_eq!(forms.len(), 1);
            check_form(
                &forms[0],
                &[
                    ("grant_type", "refresh_token"),
                    ("refresh_token", OLD_REFRESH),
                    ("client_id", CLIENT),
                    ("resource", "https://api.openai.com/v1"),
                ],
            );
            assert!(access.token.expose_secret() == ACCESS);
            assert_eq!(access.expires_at, at(3600));
            let mut expected = signed_in();
            expected.tokens = Some(Tokens {
                access_token: ACCESS.into(),
                refresh_token: refresh.into(),
                scope: scope.into(),
                refresh_issued_at: at(0),
                expires_at: at(3600),
                earliest_refresh_at: at(earliest),
            });
            assert!(r.record() == expected);
            r.learned(ACCESS);
            r.learned(refresh);
            assert!(r.fake.revocation_bodies().await.is_empty());
        }
    }

    #[tokio::test]
    async fn the_refresh_times_are_read_when_the_grant_arrives() {
        let r = Rig::start().await;
        let guard = store::lock(r.dir.path()).unwrap();
        let clock = r.clock.clone();
        r.fake
            .token_answer_after(
                move || clock.advance(10),
                r.fake.grant(json!({}), PLAN_SCOPE),
            )
            .await;
        let task = r.spawn_refresh();
        r.wait_for_discovery().await;
        r.clock.advance(20);
        drop(guard);
        let access = task.await.unwrap().unwrap();
        let tokens = r.record().tokens.unwrap();
        assert_eq!(tokens.refresh_issued_at, at(30));
        assert_eq!(tokens.expires_at, at(3630));
        assert_eq!(access.expires_at, at(3630));
        assert_eq!(tokens.earliest_refresh_at, at(90));
    }

    #[tokio::test]
    async fn the_second_look_under_the_lock_uses_a_fresh_time() {
        let r = Rig::start().await;
        let guard = store::lock(r.dir.path()).unwrap();
        r.fake
            .token_answers(vec![r.fake.grant(json!({}), PLAN_SCOPE)])
            .await;
        let task = r.spawn_refresh();
        r.wait_for_discovery().await;
        let mut second = signed_in();
        let t = second.tokens.as_mut().unwrap();
        t.access_token = "fake-second-access".into();
        t.refresh_token = "fake-second-refresh".into();
        t.earliest_refresh_at = at(15);
        guard.write(&second).unwrap();
        r.clock.advance(20);
        drop(guard);
        task.await.unwrap().unwrap();
        let forms = r.fake.token_bodies().await;
        assert_eq!(forms.len(), 1);
        assert!(forms[0].contains(&("refresh_token".into(), "fake-second-refresh".into())));
        r.learned("fake-second-access");
        r.learned("fake-second-refresh");
    }

    #[tokio::test]
    async fn a_refused_refresh_ends_the_sign_in_but_never_overwrites_a_sign_out() {
        let answer = |body: Value| ResponseTemplate::new(400).set_body_json(body);
        let refusal = |code: &str| answer(json!({"error":code}));
        // The last two carry the code inside an object, a form the issuer may use.
        for (code, nested) in [
            ("invalid_grant", false),
            ("invalid_refresh_token", false),
            ("token_expired", false),
            ("refresh_token_expired", false),
            ("refresh_token_invalidated", false),
            ("refresh_token_reused", false),
            ("invalid_client", false),
            ("refresh_token_reused", true),
            ("invalid_client", true),
        ] {
            let r = Rig::start().await;
            let body = if nested {
                json!({"error":{"code":code, "message":"fake message"}})
            } else {
                json!({"error":code})
            };
            r.fake.token_answers(vec![answer(body)]).await;
            let mut expected = signed_in();
            expected.state = State::Ended;
            expected.tokens = None;
            let reason = if code == "invalid_client" {
                expected.clients.remove(SUB);
                Ended::ClientDropped
            } else {
                Ended::Refused
            };
            assert!(
                matches!(r.run(Why::Due).await, Err(RefreshError::Ended(e)) if e == reason),
                "{code}"
            );
            assert!(r.record() == expected);
            assert!(r.fake.revocation_bodies().await.is_empty());
        }
        for signed_out in [true, false] {
            let r = Rig::start().await;
            let mut changed: Value = serde_json::from_slice(&r.bytes()).unwrap();
            if signed_out {
                changed["state"] = "signed_out".into();
                changed["tokens"] = Value::Null;
            } else {
                changed["tokens"]["refresh_token"] = "fake-replacement-refresh".into();
            }
            let bytes = changed.to_string().into_bytes();
            let file = store::path(r.dir.path());
            let replacement = bytes.clone();
            r.fake
                .token_answer_after(
                    move || fs::write(&file, &replacement).unwrap(),
                    refusal("invalid_grant"),
                )
                .await;
            assert!(matches!(
                r.run(Why::Due).await,
                Err(RefreshError::Ended(Ended::Refused))
            ));
            assert!(r.bytes() == bytes);
        }
    }

    #[tokio::test]
    async fn an_unknown_refresh_error_clears_nothing() {
        for response in [
            ResponseTemplate::new(500),
            ResponseTemplate::new(500).set_body_json(json!({"error":"invalid_grant"})),
            ResponseTemplate::new(400).set_body_json(json!({"error":"something_new"})),
            ResponseTemplate::new(400).set_body_json(json!({"error":{"code":"something_new"}})),
            ResponseTemplate::new(503)
                .set_body_json(json!({"error":"subscription_sharing_usage_unavailable"})),
            ResponseTemplate::new(200).set_body_string("not JSON"),
            ResponseTemplate::new(302),
        ] {
            let r = Rig::start().await;
            let before = r.bytes();
            r.fake.token_answers(vec![response]).await;
            assert!(matches!(
                r.run(Why::Rejected(OLD_ACCESS)).await,
                Err(RefreshError::Transient)
            ));
            assert!(r.bytes() == before);
            assert_eq!(r.fake.token_bodies().await.len(), 1);
            assert!(r.fake.revocation_bodies().await.is_empty());
        }
        let mut r = Rig::start().await;
        let before = r.bytes();
        r.client = Arc::new(IssuerClient::with_timeout(
            r.fake.issuer(),
            Duration::from_millis(200),
        ));
        r.fake
            .token_answer_delayed(Duration::from_secs(1), r.fake.grant(json!({}), PLAN_SCOPE))
            .await;
        assert!(matches!(
            r.run(Why::Rejected(OLD_ACCESS)).await,
            Err(RefreshError::Transient)
        ));
        assert!(r.bytes() == before);
        assert_eq!(r.fake.token_bodies().await.len(), 1);

        let r = Rig::start().await;
        let before = r.bytes();
        let _guard = store::lock(r.dir.path()).unwrap();
        let (result, tail) = refresh_within(
            &r.ctx(),
            SUB,
            Why::Rejected(OLD_ACCESS),
            r.clock.reader(),
            Duration::from_millis(100),
        )
        .await;
        assert!(matches!(result, Err(RefreshError::Transient)) && tail.is_none());
        assert!(r.bytes() == before);
        assert_eq!(r.fake.requests_to(DISCOVERY).await, 1);
        assert!(r.fake.token_bodies().await.is_empty());
    }

    #[tokio::test]
    async fn a_refreshed_grant_that_cannot_be_written_is_revoked_after_the_lock_is_released() {
        let r = Rig::start().await;
        let before = r.bytes();
        // Locked::load clears a stray temporary. Obstruct the write only after that read.
        let tmp = store::tmp_path(r.dir.path());
        r.fake
            .token_answer_after(
                move || fs::create_dir(&tmp).unwrap(),
                r.fake.grant(json!({}), PLAN_SCOPE),
            )
            .await;
        // The fake holds the revocation until the test has the refresh's answer.
        let (send, mut arrived) = tokio::sync::mpsc::unbounded_channel();
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let wait = std::sync::Mutex::new(wait);
        let hold = move || {
            send.send(()).unwrap();
            wait.lock().unwrap().recv_timeout(WAIT).unwrap();
        };
        r.fake.revocation_answer_after(hold, 200).await;
        let (result, tail) = timeout(
            Duration::from_secs(2),
            r.run_tail(Why::Rejected(OLD_ACCESS)),
        )
        .await
        .expect("the refresh waited for the revocation");
        assert!(matches!(result, Err(RefreshError::Transient)));
        let tail = tail.unwrap();
        timeout(WAIT, arrived.recv()).await.unwrap().unwrap();
        assert!(!tail.is_finished());
        assert!(store::lock_within(r.dir.path(), SHORT).is_ok());
        release.send(()).unwrap();
        timeout(WAIT, tail).await.unwrap().unwrap();
        assert!(r.bytes() == before);
        let forms = r.fake.revocation_bodies().await;
        assert_eq!(forms.len(), 1);
        check_revocation(&forms[0], REFRESH);

        // An answer that repeats the token that was sent: the record still holds it,
        // so a failed write must not revoke it.
        let r = Rig::start().await;
        let before = r.bytes();
        let tmp = store::tmp_path(r.dir.path());
        let same = json!({"refresh_token": OLD_REFRESH});
        r.fake
            .token_answer_after(
                move || fs::create_dir(&tmp).unwrap(),
                r.fake.grant_with(json!({}), PLAN_SCOPE, same),
            )
            .await;
        let (result, tail) = r.run_tail(Why::Rejected(OLD_ACCESS)).await;
        assert!(matches!(result, Err(RefreshError::Transient)));
        tail.unwrap().await.unwrap();
        assert!(r.bytes() == before);
        assert_eq!(r.fake.token_bodies().await.len(), 1);
        assert!(r.fake.revocation_bodies().await.is_empty());
    }

    #[tokio::test]
    async fn a_due_refresh_that_fails_for_now_returns_the_token_while_it_lasts() {
        let stored = |result: Result<Access, RefreshError>| {
            let access = result.expect("the stored token was not returned");
            assert!(access.token.expose_secret() == OLD_ACCESS);
            assert_eq!(access.expires_at, at(240));
        };
        // The stored token expires 240 seconds after the start.
        for (moved, valid) in [(0, true), (239, true), (240, false), (241, false)] {
            let r = Rig::start().await;
            let before = r.bytes();
            r.clock.advance(moved);
            r.fake.token_answers(vec![ResponseTemplate::new(503)]).await;
            let result = r.run(Why::Due).await;
            if valid {
                stored(result);
            } else {
                assert!(matches!(result, Err(RefreshError::Transient)), "{moved}");
            }
            assert!(r.bytes() == before);
            assert_eq!(r.fake.token_bodies().await.len(), 1);
            assert!(r.fake.revocation_bodies().await.is_empty());
        }

        // The time is read once the refresh has failed, not before the request.
        let r = Rig::start().await;
        let clock = r.clock.clone();
        r.fake
            .token_answer_after(move || clock.advance(240), ResponseTemplate::new(503))
            .await;
        assert!(matches!(
            r.run(Why::Due).await,
            Err(RefreshError::Transient)
        ));

        // A request that got a 401 is never handed the same token back.
        let r = Rig::start().await;
        r.fake.token_answers(vec![ResponseTemplate::new(503)]).await;
        assert!(matches!(
            r.run(Why::Rejected(OLD_ACCESS)).await,
            Err(RefreshError::Transient)
        ));

        // A timeout.
        let mut r = Rig::start().await;
        r.client = Arc::new(IssuerClient::with_timeout(
            r.fake.issuer(),
            Duration::from_millis(200),
        ));
        r.fake
            .token_answer_delayed(Duration::from_secs(1), r.fake.grant(json!({}), PLAN_SCOPE))
            .await;
        stored(r.run(Why::Due).await);
        assert!(r.record() == signed_in());

        // Discovery that fails, and a lock wait that ran out.
        let r = Rig::start().await;
        r.fake
            .with_discovery_response(ResponseTemplate::new(500))
            .await;
        stored(r.run(Why::Due).await);
        let r = Rig::start().await;
        let _guard = store::lock(r.dir.path()).unwrap();
        let wait = Duration::from_millis(100);
        stored(
            refresh_within(&r.ctx(), SUB, Why::Due, r.clock.reader(), wait)
                .await
                .0,
        );
        assert!(r.fake.token_bodies().await.is_empty());

        // A refusal that ends the sign-in is not transient: no token comes back.
        let r = Rig::start().await;
        let refused = ResponseTemplate::new(400).set_body_json(json!({"error":"invalid_grant"}));
        r.fake.token_answers(vec![refused]).await;
        assert!(matches!(
            r.run(Why::Due).await,
            Err(RefreshError::Ended(Ended::Refused))
        ));
    }

    #[tokio::test]
    async fn a_refresh_that_waited_for_the_lock_reports_what_the_record_now_says() {
        let mut signed_out = signed_in();
        signed_out.state = State::SignedOut;
        signed_out.tokens = None;
        // What `end_if_holds` leaves when another process's refresh is refused.
        let mut ended = signed_out.clone();
        ended.state = State::Ended;
        let mut switched = signed_in();
        switched.account.as_mut().unwrap().sub = "other".into();
        let mut withdrawn = signed_in();
        withdrawn.plan_usage = false;
        withdrawn.tokens.as_mut().unwrap().scope = "openid profile".into();
        for (record, reason) in [
            (signed_out, Ended::NotSignedIn),
            (switched, Ended::OtherAccount),
            (ended, Ended::Refused),
            (withdrawn, Ended::PlanUsageWithdrawn),
        ] {
            let r = Rig::start().await;
            let result = r.changed_during_the_lock_wait(&record).await;
            assert!(
                matches!(&result, Err(RefreshError::Ended(e)) if *e == reason),
                "{reason:?}"
            );
            assert!(r.record() == record);
            assert_eq!(r.fake.requests_to(DISCOVERY).await, 1);
            assert!(r.fake.token_bodies().await.is_empty());
            assert!(r.fake.revocation_bodies().await.is_empty());
        }
    }

    #[tokio::test]
    async fn two_processes_refreshing_make_one_refresh_request() {
        let r = Rig::start().await;
        r.fake
            .token_answer_delayed(
                Duration::from_millis(200),
                r.fake.grant(json!({}), PLAN_SCOPE),
            )
            .await;
        let other_client = Arc::new(r.fake.client());
        let other = Ctx {
            client: &other_client,
            ..r.ctx()
        };
        let first = r.spawn_refresh();
        let (second, _) = refresh_within(&other, SUB, Why::Due, r.clock.reader(), WAIT).await;
        for result in [first.await.unwrap(), second] {
            assert!(result.unwrap().token.expose_secret() == ACCESS);
        }
        assert_eq!(r.fake.token_bodies().await.len(), 1);
        let access = r.run(Why::Rejected(OLD_ACCESS)).await.unwrap();
        assert!(access.token.expose_secret() == ACCESS);
        assert_eq!(r.fake.token_bodies().await.len(), 1);
        r.fake
            .token_answers(vec![r.fake.grant(json!({}), PLAN_SCOPE)])
            .await;
        let access = r.run(Why::Rejected(ACCESS)).await.unwrap();
        assert!(access.token.expose_secret() == "fake-access-2");
        let forms = r.fake.token_bodies().await;
        assert_eq!(forms.len(), 2);
        assert!(forms[1].contains(&("refresh_token".into(), REFRESH.into())));
    }

    #[tokio::test]
    async fn a_refresh_that_loses_the_plan_scope_disables_plan_usage() {
        let r = Rig::start().await;
        r.fake
            .token_answers(vec![r.fake.grant(json!({}), "openid profile")])
            .await;
        assert!(matches!(
            r.run(Why::Due).await,
            Err(RefreshError::Ended(Ended::PlanUsageWithdrawn))
        ));
        let record = r.record();
        assert!(record.state == State::SignedIn && !record.plan_usage);
        let t = record.tokens.unwrap();
        assert!(
            t.access_token == ACCESS && t.refresh_token == REFRESH && t.scope == "openid profile"
        );
        assert!(matches!(
            refresh(&r.ctx(), SUB, Why::Rejected(ACCESS)).await,
            Err(RefreshError::Ended(Ended::PlanUsageWithdrawn))
        ));
        assert_eq!(r.fake.token_bodies().await.len(), 1);
        assert!(r.fake.revocation_bodies().await.is_empty());
    }

    #[tokio::test]
    async fn a_record_not_signed_in_for_the_launch_account_makes_no_request() {
        let r = Rig::start().await;
        let file = store::path(r.dir.path());
        fs::remove_file(&file).unwrap();
        assert!(matches!(
            r.run(Why::Due).await,
            Err(RefreshError::Ended(Ended::NotSignedIn))
        ));
        assert!(!file.exists());
        let without_tokens = |state| Record {
            state,
            tokens: None,
            ..signed_in()
        };
        let mut missing = signed_in();
        missing.clients.remove(SUB);
        let mut empty = signed_in();
        empty.clients.insert(SUB.into(), String::new());
        let mut other = signed_in();
        other.account.as_mut().unwrap().sub = "other".into();
        let mut withdrawn = signed_in();
        withdrawn.plan_usage = false;
        // The withdrawal is the launch account's only: another account comes first.
        let mut other_withdrawn = other.clone();
        other_withdrawn.plan_usage = false;
        let mut withdrawn_no_client = withdrawn.clone();
        withdrawn_no_client.clients.remove(SUB);
        for (record, reason) in [
            (empty_record(), Ended::NotSignedIn),
            (without_tokens(State::SignedOut), Ended::NotSignedIn),
            (without_tokens(State::Ended), Ended::Refused),
            // An ended record says why by whether its account kept its client ID.
            (
                Record {
                    clients: missing.clients.clone(),
                    ..without_tokens(State::Ended)
                },
                Ended::ClientDropped,
            ),
            (
                Record {
                    clients: empty.clients.clone(),
                    ..without_tokens(State::Ended)
                },
                Ended::ClientDropped,
            ),
            (withdrawn, Ended::PlanUsageWithdrawn),
            (withdrawn_no_client, Ended::PlanUsageWithdrawn),
            (other_withdrawn, Ended::OtherAccount),
            (other, Ended::OtherAccount),
            (missing, Ended::ClientDropped),
            (empty, Ended::ClientDropped),
        ] {
            store::lock(r.dir.path()).unwrap().write(&record).unwrap();
            let before = r.bytes();
            assert!(matches!(r.run(Why::Due).await, Err(RefreshError::Ended(e)) if e == reason));
            assert!(r.bytes() == before);
        }
        r.no_requests().await;
    }

    #[tokio::test]
    async fn tokens_go_only_to_the_stored_issuer_and_no_redirect_is_followed() {
        let other = MockServer::start().await;
        let r = Rig::start().await;
        let mut foreign: Value = serde_json::from_slice(&r.bytes()).unwrap();
        foreign["issuer"] = other.uri().into();
        fs::write(store::path(r.dir.path()), foreign.to_string()).unwrap();
        let before = r.bytes();
        assert!(matches!(
            refresh(&r.ctx(), SUB, Why::Rejected(OLD_ACCESS)).await,
            Err(RefreshError::Store(StoreError::ForeignIssuer { .. }))
        ));
        assert!(matches!(
            sign_out(&r.ctx()).await,
            Err(StoreError::ForeignIssuer { .. })
        ));
        assert!(r.bytes() == before);
        r.no_requests().await;
        for redirect in [true, false] {
            let r = Rig::start().await;
            let before = r.bytes();
            if redirect {
                r.fake
                    .token_answers(vec![
                        ResponseTemplate::new(302).insert_header("location", other.uri()),
                    ])
                    .await;
            } else {
                let mut doc = r.fake.discovery();
                doc["token_endpoint"] = other.uri().into();
                r.fake.with_discovery(doc).await;
            }
            assert!(matches!(
                r.run(Why::Rejected(OLD_ACCESS)).await,
                Err(RefreshError::Transient)
            ));
            assert!(r.bytes() == before);
            assert_eq!(r.fake.token_bodies().await.len(), usize::from(redirect));

            let r = Rig::start().await;
            if redirect {
                r.fake
                    .revocation_response(
                        ResponseTemplate::new(302).insert_header("location", other.uri()),
                    )
                    .await;
            } else {
                let mut doc = r.fake.discovery();
                doc["revocation_endpoint"] = other.uri().into();
                r.fake.with_discovery(doc).await;
            }
            assert_eq!(
                sign_out(&r.ctx()).await.unwrap(),
                SignOut::Removed {
                    revoked: Some(false)
                }
            );
            assert_eq!(
                r.fake.revocation_bodies().await.len(),
                usize::from(redirect)
            );
            let record = r.record();
            assert!(record.state == State::SignedOut && record.tokens.is_none());
        }
        assert!(other.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_slow_revocation_after_a_malformed_refresh_does_not_hold_the_lock() {
        const LEFT: &str = "fake-refresh-left";
        let r = Rig::start().await;
        let answer = ResponseTemplate::new(200).set_body_json(json!({
            "access_token": ACCESS, "refresh_token": LEFT,
        }));
        r.fake.token_answers(vec![answer]).await;
        let client = Arc::new(r.fake.client());
        let ctx = Ctx {
            client: &client,
            ..r.ctx()
        };
        let mut arrived = r.fake.revocation_held(LEFT, Duration::from_secs(2)).await;
        // The refresh has its answer while the leftover's revocation is still held.
        let (result, tail) = r.run_tail(Why::Rejected(OLD_ACCESS)).await;
        let error = result.err().unwrap();
        let tail = tail.unwrap();
        timeout(WAIT, arrived.recv()).await.unwrap().unwrap();
        assert_eq!(
            sign_out_within(&ctx, SHORT).await.unwrap(),
            SignOut::Removed {
                revoked: Some(true)
            }
        );
        assert!(!tail.is_finished());
        let record = r.record();
        assert!(record.state == State::SignedOut && record.tokens.is_none());
        let after = r.bytes();
        timeout(WAIT, tail).await.unwrap().unwrap();
        assert!(matches!(error, RefreshError::Transient));
        assert!(!format!("{error} {error:?}").contains(LEFT));
        assert!(r.bytes() == after);
        let forms = r.fake.revocation_bodies().await;
        assert_eq!(forms.len(), 2);
        check_revocation(&forms[0], LEFT);
        check_revocation(&forms[1], OLD_REFRESH);

        let r = Rig::start().await;
        let answer = ResponseTemplate::new(200).set_body_json(json!({"access_token": ACCESS}));
        r.fake.token_answers(vec![answer]).await;
        assert!(matches!(
            r.run(Why::Rejected(OLD_ACCESS)).await,
            Err(RefreshError::Transient)
        ));
        assert!(r.fake.revocation_bodies().await.is_empty());
        assert!(r.record() == signed_in());
    }

    #[tokio::test]
    async fn a_malformed_refresh_that_repeats_the_sent_token_does_not_revoke_it() {
        // The record still holds the token that was sent: revoking it would end a
        // sign-in that the next refresh could have kept.
        for body in [
            json!({"access_token": ACCESS, "refresh_token": OLD_REFRESH}),
            json!({"refresh_token": OLD_REFRESH, "expires_in": 3600}),
        ] {
            let r = Rig::start().await;
            let before = r.bytes();
            r.fake
                .token_answers(vec![ResponseTemplate::new(200).set_body_json(body)])
                .await;
            r.fake.revocation_answers(vec![200]).await;
            assert!(matches!(
                r.run(Why::Rejected(OLD_ACCESS)).await,
                Err(RefreshError::Transient)
            ));
            assert_eq!(r.fake.token_bodies().await.len(), 1);
            assert!(r.fake.revocation_bodies().await.is_empty());
            assert!(r.bytes() == before);
            assert!(r.record() == signed_in());
        }
    }

    #[tokio::test]
    async fn a_later_caller_gets_the_reason_that_the_first_one_got() {
        for (code, reason) in [
            ("invalid_client", Ended::ClientDropped),
            ("invalid_grant", Ended::Refused),
        ] {
            let r = Rig::start().await;
            let refused = ResponseTemplate::new(400).set_body_json(json!({"error": code}));
            r.fake.token_answers(vec![refused]).await;
            assert!(
                matches!(r.run(Why::Due).await, Err(RefreshError::Ended(e)) if e == reason),
                "{code}: first"
            );
            let ended = r.bytes();
            for why in [Why::Due, Why::Rejected(OLD_ACCESS)] {
                assert!(
                    matches!(r.run(why).await, Err(RefreshError::Ended(e)) if e == reason),
                    "{code}: later"
                );
            }
            assert!(r.bytes() == ended);
            assert_eq!(r.fake.requests_to(DISCOVERY).await, 1);
            assert_eq!(r.fake.token_bodies().await.len(), 1);
            assert!(r.fake.revocation_bodies().await.is_empty());
        }
    }

    #[tokio::test]
    async fn a_refresh_whose_caller_gives_up_still_stores_or_revokes_its_grant() {
        for fail_write in [false, true] {
            let r = Rig::start().await;
            let tmp = store::tmp_path(r.dir.path());
            let (send, mut arrived) = tokio::sync::mpsc::unbounded_channel();
            let (release, wait) = std::sync::mpsc::channel();
            let wait = std::sync::Mutex::new(wait);
            let hold = move || {
                if fail_write {
                    fs::create_dir(&tmp).unwrap();
                }
                send.send(()).unwrap();
                wait.lock().unwrap().recv_timeout(WAIT).unwrap();
            };
            r.fake
                .token_answer_after(hold, r.fake.grant(json!({}), PLAN_SCOPE))
                .await;
            r.fake.revocation_answers(vec![200]).await;
            let mut caller = Box::pin(r.run(Why::Due));
            tokio::select! {
                seen = timeout(WAIT, arrived.recv()) => seen.unwrap().unwrap(),
                _ = &mut caller => panic!("refresh ended before its request arrived"),
            }
            drop(caller);
            release.send(()).unwrap();
            let dir = r.dir.path().to_owned();
            tokio::task::spawn_blocking(move || drop(store::lock_within(&dir, WAIT).unwrap()))
                .await
                .unwrap();
            if fail_write {
                timeout(WAIT, async {
                    while r.fake.revocation_bodies().await.is_empty() {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
                let forms = r.fake.revocation_bodies().await;
                assert_eq!(forms.len(), 1);
                check_revocation(&forms[0], REFRESH);
                assert!(r.record() == signed_in());
            } else {
                let tokens = r.record().tokens.unwrap();
                assert!(tokens.access_token == ACCESS && tokens.refresh_token == REFRESH);
                assert!(r.fake.revocation_bodies().await.is_empty());
            }
        }
    }
}
