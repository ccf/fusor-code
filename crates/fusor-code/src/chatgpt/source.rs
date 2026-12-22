//! The ChatGPT plan token source shared by a lead and its sidekick sessions.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use fusor_agent::ScanningProvider;
use fusor_provider::Provider;
use fusor_provider::openai::{OpenAiProvider, PlanStop, PlanTokenSource};
use fusor_provider::retry::{Clock, SystemClock};
use fusor_secrets::Scanner;
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::flow::Ctx;
use super::issuer::{Issuer, IssuerClient};
use super::refresh::{Access, Ended, RefreshError, Why, refresh_with_tail, stored};
use crate::launch::KeyProvider;

pub(crate) const COOL_DOWN: Duration = Duration::from_secs(45);
// One issuer request (30 seconds) plus five seconds for the write.
pub(crate) const DRAIN_WAIT: Duration = Duration::from_secs(35);
const DRAIN_NOTICE: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Cause {
    NotSignedIn,
    OtherAccount,
    Refused,
    ClientDropped,
    PlanUsageWithdrawn,
    Unreadable,
}

#[derive(Clone)]
pub(crate) struct PlanSource(Arc<Shared>);

struct Shared {
    fusor_dir: PathBuf,
    client: Arc<IssuerClient>,
    scanner: Scanner,
    launch_sub: String,
    gate: tokio::sync::Mutex<()>,
    tasks: Mutex<Tasks>,
    // The handles a drain took. They stay here while it waits for them, so a
    // drain that is dropped or gives up leaves them to the next, and a drain
    // that starts meanwhile waits behind the first.
    draining: tokio::sync::Mutex<Vec<JoinHandle<()>>>,
    // How long a drain waits, and how long before it says that it is waiting.
    drain: (Duration, Duration),
    cool_down: Duration,
    clock: Arc<dyn Clock>,
    status: Mutex<Status>,
}

#[derive(Default)]
struct Tasks {
    handles: Vec<JoinHandle<()>>,
    closed: bool,
}

#[derive(Default)]
struct Status {
    cool_down_until: Option<Instant>,
    // The sole exception to keeping no token between calls. A retry or another
    // session can ask for current immediately after a failed replacement.
    // Kept only until a token is handed out or the record says the sign-in ended.
    rejected: Vec<SecretString>,
    // Counts the refreshes of a rejected token that failed for now.
    failed: u64,
    cause: Option<Cause>,
}

impl PlanSource {
    pub(crate) fn new(
        fusor_dir: &Path,
        client: Arc<IssuerClient>,
        scanner: &Scanner,
        launch_sub: &str,
    ) -> Self {
        Self::with_cool_down(fusor_dir, client, scanner, launch_sub, COOL_DOWN)
    }

    fn with_cool_down(
        fusor_dir: &Path,
        client: Arc<IssuerClient>,
        scanner: &Scanner,
        launch_sub: &str,
        cool_down: Duration,
    ) -> Self {
        Self(Arc::new(Shared {
            fusor_dir: fusor_dir.to_owned(),
            client,
            scanner: scanner.clone(),
            launch_sub: launch_sub.to_owned(),
            gate: tokio::sync::Mutex::new(()),
            tasks: Mutex::default(),
            draining: tokio::sync::Mutex::default(),
            drain: (DRAIN_WAIT, DRAIN_NOTICE),
            cool_down,
            clock: Arc::new(SystemClock),
            status: Mutex::default(),
        }))
    }

    pub(crate) fn cause(&self) -> Option<Cause> {
        self.0.status().cause
    }

    pub(crate) fn sign_in_fix(&self) -> crate::output::SignInFix {
        use crate::output::SignInFix;

        match self.cause() {
            Some(Cause::PlanUsageWithdrawn) => SignInFix::Reconsent,
            Some(Cause::OtherAccount) => SignInFix::OtherAccount,
            _ => SignInFix::Login,
        }
    }

    async fn get(&self, rejected: Option<SecretString>) -> Result<SecretString, PlanStop> {
        let (answer, answered) = oneshot::channel();
        // Read before the wait for the gate, to see a failure during the wait.
        let seen = self.0.status().failed;
        {
            let mut tasks = self.0.tasks();
            if tasks.closed {
                return Err(PlanStop::Unavailable);
            }
            tasks.handles.retain(|task| !task.is_finished());
            // The source owns the work even if the caller cancels mid-refresh.
            let shared = Arc::clone(&self.0);
            tasks.handles.push(tokio::spawn(async move {
                let gate = shared.gate.lock().await;
                // A drain may have closed the source while we waited at the gate.
                if shared.tasks().closed {
                    drop(gate);
                    let _ = answer.send(Err(PlanStop::Unavailable));
                    return;
                }
                let (result, tail) = shared.access(rejected, seen).await;
                let result = shared.answer(result);
                drop(gate);
                let _ = answer.send(result);
                // A best-effort revocation can outlive the answer.
                if let Some(task) = tail {
                    let _ = task.await;
                }
            }));
        }
        answered.await.unwrap_or(Err(PlanStop::Unavailable))
    }

    /// Close the source and wait for all its work, including revocations.
    async fn drain(&self, limit: Duration) -> bool {
        let join = async {
            let mut pending = self.0.draining.lock().await;
            {
                // No handle is added once the source is closed.
                let mut tasks = self.0.tasks();
                tasks.closed = true;
                pending.append(&mut tasks.handles);
            }
            // Leave each handle in the list until its wait completes.
            while let Some(task) = pending.last_mut() {
                let _ = task.await;
                pending.pop();
            }
        };
        timeout(limit, join).await.is_ok()
    }
}

pub(crate) async fn drain_plan(plan: Option<PlanSource>, on_wait: impl FnOnce()) -> bool {
    match plan {
        None => true,
        Some(plan) => {
            let (limit, notice) = plan.0.drain;
            drain_noting(plan, limit, notice, on_wait).await
        }
    }
}

async fn drain_noting(
    plan: PlanSource,
    limit: Duration,
    notice: Duration,
    on_wait: impl FnOnce(),
) -> bool {
    let mut drain = std::pin::pin!(plan.drain(limit));
    match timeout(notice, &mut drain).await {
        Ok(done) => done,
        Err(_) => {
            on_wait();
            drain.await
        }
    }
}

impl Shared {
    fn tasks(&self) -> MutexGuard<'_, Tasks> {
        self.tasks.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn status(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap_or_else(|e| e.into_inner())
    }

    // All reads of the record and changes to the status happen inside the gate.
    async fn access(
        &self,
        rejected: Option<SecretString>,
        seen: u64,
    ) -> (Result<Access, RefreshError>, Option<JoinHandle<()>>) {
        let ctx = Ctx {
            fusor_dir: &self.fusor_dir,
            client: &self.client,
            scanner: &self.scanner,
        };
        let replacing = rejected.is_some();
        // A rejected token joins the remembered ones. It never displaces one.
        let mut known = std::mem::take(&mut self.status().rejected);
        let same =
            |old: &SecretString, new: &SecretString| old.expose_secret() == new.expose_secret();
        known.extend(rejected.filter(|new| !known.iter().any(|old| same(old, new))));
        // The refresh of a rejected token that this caller waited behind
        // failed for now. Its answer is shared, with no second request.
        // Accepted cost: the record can hold a usable token by then, when
        // another process rotated it while the refresh timed out on the lock.
        // The waiter is answered unavailable once, which costs one retry and
        // heals at the next call.
        if !known.is_empty() && self.status().failed != seen {
            self.status().rejected = known;
            return (Err(RefreshError::Transient), None);
        }

        // Refresh compares under the record lock. Success without a refresh
        // task means that the record holds a different token. A rejected token
        // is refreshed whatever the cool-down and its earliest refresh time say.
        // The loop stops at the first error or refresh request, so a call makes
        // one request at most. With an issuer that repeats the rejected
        // token, N concurrent rejections make N refreshes, one for each, and
        // each request then pauses on its second rejection: bounded, accepted.
        let mut answer = None;
        for token in &known {
            let why = Why::Rejected(token.expose_secret());
            let (result, tail) = refresh_with_tail(&ctx, &self.launch_sub, why).await;
            let differs = result.is_ok() && tail.is_none();
            answer = Some((result, tail));
            if !differs {
                break;
            }
        }
        // Not settled when no remembered token is the stored one. A replacement
        // then takes the stored token, and current applies its usual due check.
        let settled = answer
            .as_ref()
            .is_some_and(|(result, tail)| result.is_err() || tail.is_some());
        let (result, tail) = match answer {
            Some(answer) if replacing || settled => answer,
            _ => self.due(&ctx).await,
        };

        let mut status = self.status();
        match &result {
            // A token handed out is the stored one and no remembered one, or it
            // was granted in this call. A grant is handed out even when it
            // repeats a rejected token: the request's second 401 then pauses.
            // Either way, and when the sign-in ended, nothing is remembered.
            Ok(_) | Err(RefreshError::Ended(_)) => {}
            Err(RefreshError::Transient) => {
                if settled {
                    status.failed = status.failed.wrapping_add(1);
                }
                status.rejected = known;
            }
            Err(RefreshError::Store(_)) => status.rejected = known,
        }
        drop(status);
        (result, tail)
    }

    async fn due(&self, ctx: &Ctx<'_>) -> (Result<Access, RefreshError>, Option<JoinHandle<()>>) {
        let sub = &self.launch_sub;
        if self
            .status()
            .cool_down_until
            .is_some_and(|end| self.clock.now() < end)
        {
            match stored(ctx, sub) {
                Err(error) => return (Err(error), None),
                Ok(record) => {
                    if let Some(access) = record.unexpired {
                        return (Ok(access), None);
                    }
                }
            }
        }

        let (result, tail) = refresh_with_tail(ctx, sub, Why::Due).await;
        // An early refresh that failed can return the still-valid stored token.
        // If the second read fails, keep the answer and check again next time.
        let failed_for_now = match &result {
            Ok(_) => stored(ctx, sub).is_ok_and(|record| record.due),
            Err(RefreshError::Transient) => true,
            Err(_) => false,
        };
        if failed_for_now {
            self.status().cool_down_until = self.clock.now().checked_add(self.cool_down);
        }
        (result, tail)
    }

    fn answer(&self, result: Result<Access, RefreshError>) -> Result<SecretString, PlanStop> {
        let cause = match result {
            // Expiry is checked against the record on every request.
            Ok(Access {
                token,
                expires_at: _expires_at,
            }) => {
                self.scanner
                    .learn("chatgpt access token", token.expose_secret());
                self.status().cause = None;
                return Ok(token);
            }
            Err(RefreshError::Transient) => return Err(PlanStop::Unavailable),
            Err(RefreshError::Store(_)) => Cause::Unreadable,
            Err(RefreshError::Ended(reason)) => match reason {
                Ended::NotSignedIn => Cause::NotSignedIn,
                Ended::OtherAccount => Cause::OtherAccount,
                Ended::Refused => Cause::Refused,
                Ended::ClientDropped => Cause::ClientDropped,
                Ended::PlanUsageWithdrawn => Cause::PlanUsageWithdrawn,
            },
        };
        self.status().cause = Some(cause);
        Err(PlanStop::SignInEnded)
    }
}

#[async_trait]
impl PlanTokenSource for PlanSource {
    async fn current(&self) -> Result<SecretString, PlanStop> {
        self.get(None).await
    }

    async fn replace(&self, rejected: &SecretString) -> Result<SecretString, PlanStop> {
        self.get(Some(rejected.clone())).await
    }
}

pub(crate) fn plan_hooks(source: &PlanSource, key: Option<KeyProvider>) -> fusor_tui::PlanHooks {
    use fusor_tui::SignInCause;

    let source = source.clone();
    fusor_tui::PlanHooks::new(
        Arc::new(move || {
            source.cause().map(|cause| match cause {
                Cause::NotSignedIn => SignInCause::NotSignedIn,
                Cause::OtherAccount => SignInCause::OtherAccount,
                Cause::Refused => SignInCause::Refused,
                Cause::ClientDropped => SignInCause::ClientDropped,
                Cause::PlanUsageWithdrawn => SignInCause::PlanUsageWithdrawn,
                Cause::Unreadable => SignInCause::Unreadable,
            })
        }),
        key,
    )
}

#[derive(Debug)]
pub(crate) enum PlanBuildError {
    BaseUrlSet,
    Client,
}

impl fmt::Display for PlanBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BaseUrlSet => {
                "providers.openai.baseUrl is set, and a ChatGPT plan request goes only to \
                 https://api.openai.com. Remove the setting."
            }
            Self::Client => "could not build the ChatGPT sign-in client",
        })
    }
}

/// Build plan access with the launch scanner and the fixed OpenAI origin.
pub(crate) fn plan_openai(
    fusor_dir: &Path,
    scanner: &Arc<Scanner>,
    launch_sub: &str,
    base_url_set: bool,
) -> Result<(Arc<dyn Provider>, PlanSource), PlanBuildError> {
    if base_url_set {
        return Err(PlanBuildError::BaseUrlSet);
    }
    let client = IssuerClient::new(Issuer::openai()).map_err(|_| PlanBuildError::Client)?;
    let source = PlanSource::new(fusor_dir, Arc::new(client), scanner, launch_sub);
    Ok(wrap(source, scanner, OpenAiProvider::plan))
}

fn wrap(
    source: PlanSource,
    scanner: &Arc<Scanner>,
    make: impl FnOnce(Arc<dyn PlanTokenSource>) -> OpenAiProvider,
) -> (Arc<dyn Provider>, PlanSource) {
    let provider = ScanningProvider {
        inner: Arc::new(make(Arc::new(source.clone()))),
        scanner: Arc::clone(scanner),
    };
    (Arc::new(provider), source)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::future::poll_fn;
    use std::ops::ControlFlow;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use fusor_agent::ScanningProvider;
    use fusor_protocol::{
        CacheIntent, ContentBlock, Effort, ErrorClass, Message, ProviderId, Role, Timestamp,
    };
    use fusor_provider::errors::{RetryAction, retry_action};
    use fusor_provider::openai::{OpenAiProvider, PlanStop, PlanTokenSource};
    use fusor_provider::retry::{Clock, FakeClock, RetryPolicy, with_retries};
    use fusor_provider::{
        ModelRequest, Provider, ProviderError, Providers, StreamEvent, SystemBlock,
    };
    use fusor_secrets::Scanner;
    use secrecy::{ExposeSecret, SecretString};
    use serde_json::json;
    use time::SignedDuration;
    use tokio::time::timeout;
    use wiremock::ResponseTemplate;

    use super::{
        COOL_DOWN, Cause, DRAIN_NOTICE, DRAIN_WAIT, PlanBuildError, PlanSource, drain_noting,
        drain_plan, plan_openai, wrap,
    };
    use crate::chatgpt::fake::{FakeIssuer, FakeResponses};
    use crate::chatgpt::flow::{PLAN_SCOPE, empty_record};
    use crate::chatgpt::issuer::{Issuer, IssuerClient};
    use crate::chatgpt::store::{self, Account, Record, State, Tokens};

    const SUB: &str = "fake-subject";
    const OLD_ACCESS: &str = "fake-old-access";
    const OLD_REFRESH: &str = "fake-old-refresh";
    const ACCESS: &str = "fake-access-1";
    const REFRESH: &str = "fake-refresh-1";
    const DISCOVERY: &str = "/.well-known/openid-configuration";
    const IN_DATE: i64 = 3600;
    const DUE: i64 = 240;
    const EXPIRED: i64 = -60;

    fn signed_in(seconds_left: i64) -> Record {
        let now = Timestamp::now();
        Record {
            state: State::SignedIn,
            account: Some(Account {
                sub: SUB.into(),
                email: None,
            }),
            clients: [(SUB.into(), "fake-client".into())].into(),
            plan_usage: true,
            tokens: Some(Tokens {
                access_token: OLD_ACCESS.into(),
                refresh_token: OLD_REFRESH.into(),
                scope: PLAN_SCOPE.into(),
                expires_at: now + SignedDuration::seconds(seconds_left),
                earliest_refresh_at: now - SignedDuration::minutes(10),
                refresh_issued_at: now - SignedDuration::hours(1),
            }),
            ..empty_record()
        }
    }

    fn signed_out() -> Record {
        Record {
            state: State::SignedOut,
            tokens: None,
            ..signed_in(IN_DATE)
        }
    }

    fn other_account() -> Record {
        let mut other = signed_in(IN_DATE);
        let sub = "fake-other-subject";
        other.account.as_mut().unwrap().sub = sub.into();
        other.clients.insert(sub.into(), "fake-other-client".into());
        let tokens = other.tokens.as_mut().unwrap();
        tokens.access_token = "fake-other-access".into();
        tokens.refresh_token = "fake-other-refresh".into();
        other
    }

    fn without_plan() -> Record {
        let mut record = signed_in(IN_DATE);
        record.plan_usage = false;
        record.tokens.as_mut().unwrap().scope = "openid".into();
        record
    }

    struct Rig {
        dir: tempfile::TempDir,
        fake: FakeIssuer,
        scanner: Arc<Scanner>,
        source: PlanSource,
    }

    impl Rig {
        async fn start(seconds_left: i64) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let fake = FakeIssuer::start().await;
            let scanner = Arc::new(Scanner::empty());
            let source = PlanSource::new(dir.path(), Arc::new(fake.client()), &scanner, SUB);
            let rig = Self {
                dir,
                fake,
                scanner,
                source,
            };
            rig.write(&signed_in(seconds_left));
            rig
        }

        fn with_cool_down(&self, duration: Duration) -> PlanSource {
            PlanSource::with_cool_down(
                self.dir.path(),
                Arc::new(self.fake.client()),
                &self.scanner,
                SUB,
                duration,
            )
        }

        fn write(&self, record: &Record) {
            store::lock(self.dir.path()).unwrap().write(record).unwrap();
        }

        fn record(&self) -> Record {
            store::load(self.dir.path()).unwrap().unwrap()
        }

        fn bytes(&self) -> Vec<u8> {
            fs::read(store::path(self.dir.path())).unwrap()
        }

        fn rotated(&self) {
            let record = self.record();
            assert!(record.state == State::SignedIn);
            let tokens = record.tokens.unwrap();
            assert!(tokens.access_token == ACCESS);
            assert!(tokens.refresh_token == REFRESH);
        }

        fn learned(&self, value: &str) {
            assert!(!self.scanner.known_hits(value).is_empty());
            assert!(!self.scanner.redact(value).text.contains(value));
        }

        fn grant(&self) -> ResponseTemplate {
            self.fake.grant(json!({}), PLAN_SCOPE)
        }

        async fn refreshes(&self) -> usize {
            self.fake.token_bodies().await.len()
        }

        async fn no_requests(&self) {
            assert_eq!(self.fake.requests_to(DISCOVERY).await, 0);
            assert_eq!(self.refreshes().await, 0);
            assert!(self.fake.revocation_bodies().await.is_empty());
        }

        fn provider(&self, responses: &FakeResponses) -> Arc<dyn Provider> {
            wrap(self.source.clone(), &self.scanner, |source| {
                OpenAiProvider::plan_at_loopback(responses.uri().parse().unwrap(), source)
            })
            .0
        }
    }

    impl PlanSource {
        /// For the tests of the exit lines in `headless.rs`: a source with work
        /// that never finishes, whose drain says it waits and then gives up.
        pub(crate) fn stuck(fusor_dir: &std::path::Path) -> Self {
            let client = IssuerClient::new(Issuer::openai()).unwrap();
            let mut source = Self::new(fusor_dir, Arc::new(client), &Scanner::empty(), SUB);
            let shared = Arc::get_mut(&mut source.0).unwrap();
            shared.drain = (Duration::from_millis(200), Duration::from_millis(20));
            let never = tokio::spawn(std::future::pending());
            source.0.tasks.lock().unwrap().handles.push(never);
            source
        }
    }

    use crate::access::{self, Backend};
    use crate::chatgpt::bridge::Bridge;
    use crate::launch::{self, LaunchMode, OpenedPlan, tests::Fixture};
    use std::path::Path;
    use std::sync::Mutex;

    struct Local {
        f: Fixture,
        r: Rig,
        responses: FakeResponses,
        snapshots: Mutex<Vec<access::SignIn>>,
        opened: Mutex<Option<OpenedPlan>>,
        scanner: Mutex<Option<Arc<Scanner>>>,
    }

    impl OpenedPlan {
        pub(crate) async fn for_key_test() -> Self {
            let r = Rig::start(IN_DATE).await;
            let provider = r.provider(&FakeResponses::start().await);
            Self {
                provider,
                source: r.source,
            }
        }
    }

    impl Backend for Local {
        fn snapshot(&self, dir: &Path, scanner: &Scanner) -> Result<access::Snapshot, String> {
            let snapshot = Bridge.snapshot(dir, scanner)?;
            self.snapshots.lock().unwrap().push(snapshot.state);
            Ok(snapshot)
        }

        fn open_plan(
            &self,
            dir: &Path,
            scanner: &Arc<Scanner>,
            sub: &str,
            base: bool,
        ) -> Result<OpenedPlan, String> {
            assert!(dir.join("store.json").is_file() && !base && sub == SUB);
            assert!(
                self.scanner
                    .lock()
                    .unwrap()
                    .replace(scanner.clone())
                    .is_none()
            );
            let source = PlanSource::new(dir, Arc::new(self.r.fake.client()), scanner, sub);
            let (provider, source) = wrap(source, scanner, |s| {
                OpenAiProvider::plan_at_loopback(self.responses.uri().parse().unwrap(), s)
            });
            *self.opened.lock().unwrap() = Some(OpenedPlan {
                provider: provider.clone(),
                source: source.clone(),
            });
            Ok(OpenedPlan { provider, source })
        }
    }

    const MODEL: &str = "openai:gpt-6-luna";
    const SPARE: &str = "fake-environment-key";
    const USAGE: &str = "Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. Set a limit at https://chatgpt.com/settings/usage.";
    const BUDGET: &str = "Your dollar budget does not count ChatGPT plan turns.";
    const SIGNED_IN: &str = "Signed in with ChatGPT.";

    fn expected_notice(capped: bool) -> String {
        if capped {
            format!("{USAGE}\n{BUDGET}")
        } else {
            USAGE.to_owned()
        }
    }

    fn no_notice(text: &str) {
        for line in [SIGNED_IN, USAGE, BUDGET] {
            assert!(!text.contains(line), "unexpected {line}");
        }
    }

    impl Local {
        async fn new() -> Self {
            let responses = FakeResponses::start().await;
            responses
                .models(json!({"data":[{"id":"gpt-6-luna"}]}))
                .await;
            Self {
                f: Fixture::new(),
                r: Rig::start(IN_DATE).await,
                responses,
                snapshots: Mutex::default(),
                opened: Mutex::default(),
                scanner: Mutex::default(),
            }
        }

        fn process(&self) -> crate::Launch {
            let mut p = self.f.process();
            p.paths.fusor_dir = self.r.dir.path().into();
            p.env.insert("OPENAI_API_KEY".into(), SPARE.into());
            p
        }

        async fn no_requests(&self) {
            assert!(self.responses.bodies().await.is_empty());
            self.r.no_requests().await;
        }

        async fn run(
            &self,
            flags: &[&str],
            resume: Option<fusor_store::SessionId>,
        ) -> Result<(launch::Launch, Option<PlanSource>), u8> {
            self.prepare(self.process(), flags, resume, None).await
        }

        async fn prepare(
            &self,
            p: crate::Launch,
            flags: &[&str],
            resume: Option<fusor_store::SessionId>,
            mut asker: Option<crate::prechat::Asker<'_>>,
        ) -> Result<(launch::Launch, Option<PlanSource>), u8> {
            use clap::Parser;
            let args = crate::Cli::parse_from(
                ["fusor", "--trust"]
                    .into_iter()
                    .chain(flags.iter().copied()),
            )
            .run;
            let kind = if args.print.is_some() {
                LaunchMode::Print
            } else {
                LaunchMode::Interactive
            };
            self.scanner.lock().unwrap().take();
            self.opened.lock().unwrap().take();
            if let Some(a) = &mut asker {
                a.pre.folder = Some(crate::first_run::unattended(&p, &args)?);
            }
            let run = launch::prepare_access(
                p,
                &args,
                kind,
                resume,
                asker,
                |p, s, k, scanner| {
                    access::with_backend(
                        &p.paths,
                        k,
                        scanner,
                        args.openai_auth,
                        s.openai_settings(),
                        Some(self),
                    )
                },
                Some(self),
            )
            .await?;
            let source = run.plan.clone();
            Ok((run, source))
        }

        async fn first(
            &self,
            before: Option<Record>,
            after: Option<Record>,
            scope: Option<&str>,
        ) -> Result<launch::Launch, u8> {
            use crate::chatgpt::fake::{Browser, browse};

            let mut p = self.process();
            p.env.remove("ANTHROPIC_API_KEY");
            p.env.remove("OPENAI_API_KEY");
            let first = before.is_none();
            let reconsent = before.as_ref().is_some_and(|r| !r.plan_usage);
            if let Some(record) = before {
                self.r.write(&record);
            } else {
                fs::remove_file(store::path(self.r.dir.path())).unwrap();
            }
            let fake = &self.r.fake;
            launch::tests::first_launch(p, self, async |mut args, ctx| {
                assert_eq!(self.snapshots.lock().unwrap().len(), 1);
                assert!(!ctx.has_key && !args.switch && !args.no_browser && args.port.is_none());
                assert_eq!(args.reconsent, reconsent);
                // Keep the default port free for parallel tests.
                args.port = Some(0);
                let (send, page) = tokio::sync::oneshot::channel();
                let callback = async {
                    let page: String = page.await.unwrap();
                    assert!(page.starts_with(&fake.uri()));
                    let Some(scope) = scope else {
                        return browse(&page, Browser::Deny("access_denied")).await;
                    };
                    let query = url::Url::parse(&page).unwrap();
                    let params = query
                        .query_pairs()
                        .into_owned()
                        .collect::<std::collections::BTreeMap<_, _>>();
                    assert_eq!(
                        params.get("prompt").map(String::as_str),
                        reconsent.then_some("consent")
                    );
                    let claims = json!({"iss": fake.uri(), "sub": SUB, "aud": "fake-client",
                        "exp": 4102444800u64, "nonce": params["nonce"],
                        "email": "a@example.test", "email_verified": true});
                    fake.token_answers(vec![fake.grant(claims, scope)]).await;
                    browse(
                        &page,
                        Browser::Approve {
                            client_id: first.then_some("fake-client"),
                        },
                    )
                    .await;
                };
                let mut asked = false;
                let issuer = crate::login::tests::TestIssuer {
                    client: fake.client(),
                    page: send,
                    asked: &mut asked,
                };
                let mut input = fusor_tui::Input::default();
                let login = crate::login::at_start(args, ctx, &mut input, Some(issuer));
                let result = tokio::join!(login, callback).0;
                assert_eq!(asked, first && scope.is_some());
                let grant = result?;
                self.r.rotated();
                if let Some(change) = &after {
                    self.r.write(change);
                }
                Ok(grant)
            })
            .await
        }
    }

    // The terminal rig combines the two streams. Capture them separately in
    // the local issuer tests, using the test binary with only this test active.
    fn first_output() -> Option<(String, String)> {
        const CHILD: &str = "FUSOR_TEST_FIRST_SIGNIN";
        if std::env::var_os(CHILD).is_some() {
            return None;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let err = String::from_utf8(out.stderr).unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(out.status.success(), "{text}{err}");
        Some((text, err))
    }

    #[tokio::test]
    async fn a_first_sign_in_reselects_before_opening_the_plan() {
        use access::SignIn::{Ended, Missing, SignedIn};
        if let Some((text, err)) = first_output() {
            assert_eq!(text.matches(&format!("{SIGNED_IN}\n{USAGE}\n")).count(), 3);
            assert!(!text.contains(BUDGET) && !text.contains("Run fusor to start."));
            assert_eq!(
                err.lines()
                    .filter(|l| [USAGE, BUDGET, SIGNED_IN].contains(l))
                    .collect::<Vec<_>>(),
                [BUDGET]
            );
            return;
        }
        let ended = Record {
            state: State::Ended,
            ..signed_out()
        };
        for (before, state) in [
            (None, Missing),
            (Some(ended), Ended),
            (Some(without_plan()), SignedIn),
        ] {
            let b = Local::new().await;
            let capped = state == Ended;
            if capped {
                fs::write(
                    b.r.dir.path().join("settings.json"),
                    r#"{"maxBudgetUsd":1}"#,
                )
                .unwrap();
            }
            let run = b.first(before, None, Some(PLAN_SCOPE)).await.unwrap();
            assert_eq!(*b.snapshots.lock().unwrap(), [state, SignedIn]);
            let opened = b.opened.lock().unwrap().take().unwrap();
            assert!(Arc::ptr_eq(&run.deps.provider, &opened.provider));
            assert_eq!(run.deps.provider.access(), fusor_provider::Access::Plan);
            assert!(run.openai_key.is_none());
            let scanner = run.deps.scanner.as_ref().unwrap();
            assert!(Arc::ptr_eq(
                scanner,
                b.scanner.lock().unwrap().as_ref().unwrap()
            ));
            // Only the exchange learns the code. A new scanner at reselection
            // would know the saved tokens but would lose this earlier secret.
            for token in ["fake-code-1", ACCESS, REFRESH] {
                assert!(!scanner.known_hits(token).is_empty());
            }
            let sessions = run.store.sessions().unwrap().sessions;
            assert_eq!(sessions.len(), 1);
            let (id, meta) = &sessions[0];
            assert_eq!(id, run.deps.session.as_ref().unwrap().id());
            assert_eq!(meta.model.to_string(), MODEL);
            run.providers.check_model.as_ref().unwrap()(&meta.model).unwrap();
            assert!(run.first_run.notes.contains(&expected_notice(capped)));
            sent(&b.responses, &[ACCESS]).await;
            assert!(opened.source.drain(WAIT).await);
        }
    }

    #[tokio::test]
    async fn a_first_grant_without_plan_usage_stops_before_model_selection() {
        const END: &str = "end of launch";
        if let Some((text, err)) = first_output() {
            let output = text.split_once(END).unwrap().0;
            assert_eq!(
                output.lines().last(),
                Some("Your plan does not grant usage to this app. Run fusor login --reconsent.")
            );
            assert!(output.contains(SIGNED_IN) && !output.contains(USAGE));
            for stream in [output, &err] {
                assert!(
                    !stream.contains("OpenAI access changed during sign-in"),
                    "{stream}"
                );
            }
            return;
        }
        let b = Local::new().await;
        assert_eq!(b.first(None, None, Some("openid")).await.err(), Some(2));
        println!("{END}");
        let saved = b.r.record();
        assert!(saved.state == State::SignedIn && !saved.plan_usage && saved.tokens.is_some());
        assert!(b.opened.lock().unwrap().is_none());
        assert!(b.responses.bodies().await.is_empty());
        assert!(!b.r.dir.path().join("settings.json").exists());
    }

    #[tokio::test]
    async fn a_denied_first_sign_in_reports_the_failure_and_stops() {
        if let Some((text, err)) = first_output() {
            assert_eq!(
                err.lines().last(),
                Some("fusor: ChatGPT sign-in was denied (access_denied)")
            );
            no_notice(&text);
            no_notice(&err);
            return;
        }
        let b = Local::new().await;
        assert_eq!(b.first(None, None, None).await.err(), Some(1));
        assert!(!store::path(b.r.dir.path()).exists());
        assert!(b.opened.lock().unwrap().is_none());
        assert!(b.responses.bodies().await.is_empty());
        assert_eq!(
            fs::read_dir(b.r.dir.path().join("sessions"))
                .unwrap()
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn a_grant_cannot_change_accounts_on_the_way_to_chat() {
        for change in [signed_out(), other_account(), without_plan()] {
            let b = Local::new().await;
            assert_eq!(
                b.first(None, Some(change), Some(PLAN_SCOPE)).await.err(),
                Some(2)
            );
            assert_eq!(b.snapshots.lock().unwrap().len(), 2);
            assert!(b.opened.lock().unwrap().is_none());
            assert!(b.responses.bodies().await.is_empty());
            let dir = b.r.dir.path();
            assert!(!dir.join("settings.json").exists());
            assert!(!dir.join("credentials.json").exists());
            assert_eq!(fs::read_dir(dir.join("sessions")).unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn a_first_sign_in_keeps_the_grant_and_drains_on_a_bad_plan_list() {
        for (malformed, named) in [(false, false), (true, false), (false, true)] {
            let mut b = Local::new().await;
            let dir = b.r.dir.path();
            let home = dir.join("settings.json");
            // A missing key for another lead must not mask a failed plan check.
            let before = named.then_some(r#"{"lead":{"model":"anthropic:claude-opus-5-5"}}"#);
            if let Some(text) = before {
                fs::write(&home, text).unwrap();
            }
            b.responses = FakeResponses::start().await;
            if malformed {
                let unsafe_id = json!({"data":[{"id":"bad\nslug"}]});
                b.responses.models(unsafe_id).await;
            }
            assert_eq!(b.first(None, None, Some(PLAN_SCOPE)).await.err(), Some(2));
            sent(&b.responses, &[ACCESS]).await;
            let opened = b.opened.lock().unwrap().take().unwrap();
            assert!(opened.source.0.tasks().closed);
            b.r.rotated();
            assert_eq!(fs::read_to_string(home).ok().as_deref(), before);
            assert_eq!(fs::read_dir(dir.join("sessions")).unwrap().count(), 0);
        }
    }

    fn clean(text: &str) {
        for token in [OLD_ACCESS, OLD_REFRESH, ACCESS, REFRESH, SPARE] {
            assert!(!text.contains(token));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_preparation_drains_the_checked_source() {
        let b = Local::new().await;
        b.r.write(&signed_in(DUE));
        // The old token still serves the list after a failed early rotation.
        // Hold the revocation until the unlisted model has closed the source.
        let tmp = store::tmp_path(b.r.dir.path());
        b.r.fake
            .token_answer_after(move || fs::create_dir(&tmp).unwrap(), b.r.grant())
            .await;
        let (release, wait) = std::sync::mpsc::channel();
        let wait = Mutex::new(wait);
        let (tx, mut arrived) = tokio::sync::mpsc::channel(1);
        b.r.fake
            .revocation_answer_after(
                move || {
                    tx.try_send(()).unwrap();
                    wait.lock().unwrap().recv_timeout(WAIT).unwrap();
                },
                200,
            )
            .await;
        let launch = b.run(&["--no-delegate", "--model", "openai:not-listed"], None);
        let tail = async {
            arrived.recv().await.unwrap();
            let source = b.opened.lock().unwrap().as_ref().unwrap().source.clone();
            while !source.0.tasks().closed {
                tokio::task::yield_now().await;
            }
            sent(&b.responses, &[OLD_ACCESS]).await;
            release.send(()).unwrap();
        };
        timeout(WAIT, async {
            let mut launch = std::pin::pin!(launch);
            tokio::select! {
                _ = &mut launch => panic!("returned before the refresh finished"),
                () = tail => assert_eq!(launch.await.err(), Some(2)),
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn only_chat_prepares_a_later_plan_lead_and_a_failure_cannot_recover_a_key() {
        use ProviderId::OpenAi;
        let mut b = Local::new().await;
        let (print, source) = b
            .run(&["-p", "hello", "--no-delegate"], None)
            .await
            .unwrap();
        assert!(source.is_none() && print.openai_key.is_none());
        assert!((print.providers.build)(OpenAi).is_err());
        assert!(b.responses.bodies().await.is_empty());
        assert_eq!(
            b.run(
                &[
                    "-p",
                    "hi",
                    "--land",
                    "hold",
                    "--model",
                    MODEL,
                    "--sidekick-model",
                    "bogus:no-such-provider"
                ],
                None
            )
            .await
            .err(),
            Some(2)
        );
        sent(&b.responses, &[OLD_ACCESS]).await;
        let (chat, source) = b.run(&["--no-delegate"], None).await.unwrap();
        assert_eq!(chat.providers.openai_label, fusor_tui::OpenAiLabel::Plan);
        let check = chat
            .providers
            .check_model
            .as_ref()
            .expect("plan model check");
        let mut model = fusor_protocol::ModelRef {
            provider: OpenAi,
            model: "gpt-6-luna".into(),
        };
        check(&model).unwrap();
        model.model = "gpt-6-sol".into();
        assert_eq!(
            check(&model).unwrap_err(),
            "Your ChatGPT plan does not list lead gpt-6-sol. Available models: gpt-6-luna."
        );
        let client = (chat.providers.build)(OpenAi).unwrap();
        assert_eq!(client.access(), fusor_provider::Access::Plan);
        assert!(Arc::ptr_eq(
            &client,
            &(chat.providers.build)(OpenAi).unwrap()
        ));
        assert_eq!(chat.first_run.notes, [USAGE]);
        assert!(source.unwrap().drain(WAIT).await);
        b.r.write(&without_plan());
        let (blocked, source) = b.run(&["--no-delegate"], None).await.unwrap();
        assert!(source.is_none() && blocked.openai_key.is_none());
        assert!(!blocked.providers.keyed.contains(&OpenAi));
        assert_eq!(
            (blocked.providers.build)(OpenAi).err().unwrap(),
            access::stop_text(access::Stop::NoUsage, true)
        );
        sent(&b.responses, &[OLD_ACCESS, OLD_ACCESS]).await;
        b.r.write(&signed_in(IN_DATE));
        b.responses = FakeResponses::start().await;
        let (failed, source) = b.run(&["--no-delegate"], None).await.unwrap();
        assert!(source.is_none() && failed.openai_key.is_none());
        let why = (failed.providers.build)(OpenAi).err().unwrap();
        assert!(why.contains("Could not check the ChatGPT plan model list"));
        assert!(
            b.opened
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .source
                .0
                .tasks()
                .closed
        );
        sent(&b.responses, &[OLD_ACCESS]).await;
    }

    #[tokio::test]
    async fn only_a_capped_run_with_plan_access_gets_the_budget_line() {
        let mut b = Local::new().await;
        let settings = b.r.dir.path().join("settings.json");
        for (home, flag, limit) in [
            ("{}", None, None),
            ("{}", Some("0"), Some(0)),
            (r#"{"maxBudgetUsd":0}"#, None, Some(0)),
            (r#"{"maxBudgetUsd":2}"#, None, Some(2)),
            (r#"{"maxBudgetUsd":2}"#, Some("3"), Some(3)),
        ] {
            fs::write(&settings, home).unwrap();
            let mut flags = vec!["--no-delegate"];
            if let Some(value) = flag {
                flags.extend(["--max-budget-usd", value]);
            }
            // The lead uses a key, but the plan is available for a later change.
            let (run, source) = b.run(&flags, None).await.unwrap();
            assert_eq!(run.meter.limit(), limit.map(Into::into));
            assert_eq!(run.first_run.notes, [expected_notice(limit.is_some())]);
            assert!(source.unwrap().drain(WAIT).await);
        }
        // The home cap still applies, but the key override and a failed list
        // each leave the chat without a checked plan.
        b.responses = FakeResponses::start().await;
        for flags in [
            &["--no-delegate", "--openai-auth", "api-key"][..],
            &["--no-delegate"],
        ] {
            let (run, source) = b.run(flags, None).await.unwrap();
            assert!(run.meter.limit().is_some() && source.is_none());
            assert!(run.first_run.notes.is_empty());
        }
        sent(&b.responses, &[OLD_ACCESS]).await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unlisted_repository_lead_keeps_the_sidekick_on_the_plan_even_with_a_key() {
        for flags in [&["-p", "hi", "--land", "hold"][..], &[]] {
            let b = Local::new().await;
            let p = b.process();
            let folder = p.paths.project_root.join(".fusor");
            fs::create_dir_all(&folder).unwrap();
            let shared = folder.join("settings.json");
            let personal = p.paths.fusor_dir.join("settings.json");
            let own = r#"{"lead":{"model":"opus"},"sidekick":{"model":"luna"}}"#;
            let repo = r#"{"lead":{"model":"astra"}}"#;
            fs::write(&shared, repo).unwrap();
            fs::write(&personal, own).unwrap();
            let (run, source) = b.run(flags, None).await.unwrap();
            assert_eq!(run.cfg.model.model, "claude-opus-5-5");
            assert_eq!(run.sidekick.as_ref().unwrap().model, "gpt-6-luna");
            assert_eq!(
                (run.providers.build)(ProviderId::OpenAi).unwrap().access(),
                fusor_provider::Access::Plan
            );
            assert!(run.role_lines.contains("GPT-6.3 Astra from .fusor/settings.json is absent from your plan. Using Opus 5.5 from "));
            assert!(
                run.role_lines.contains("OpenAI ChatGPT plan")
                    && run.role_lines.contains("GPT-6 Luna")
            );
            assert_eq!(fs::read_to_string(shared).unwrap(), repo);
            assert_eq!(fs::read_to_string(personal).unwrap(), own);
            run.cancel.cancel();
            assert!(source.unwrap().drain(WAIT).await);
        }
    }

    #[tokio::test]
    async fn print_checks_the_plan_for_a_folder_critic_alone() {
        let mut b = Local::new().await;
        b.responses = FakeResponses::start().await;
        b.responses
            .models(json!({"data":[{"id":"gpt-6.2-sol"}]}))
            .await;
        let p = b.process();
        let folder = p.paths.project_root.join(".fusor");
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("settings.json"),
            r#"{"critic":{"model":"sol"}}"#,
        )
        .unwrap();
        let flags = [
            "-p",
            "hello",
            "--model",
            "opus",
            "--no-delegate",
            "--critic-depth",
            "diff",
        ];
        let (run, source) = b.prepare(p, &flags, None, None).await.unwrap();
        assert!(
            run.role_lines
                .contains("critic gpt-6.2-sol from .fusor/settings.json, ChatGPT plan")
        );
        assert_eq!(
            run.critic.active().unwrap().access,
            fusor_provider::Access::Plan
        );
        run.cancel.cancel();
        assert!(source.unwrap().drain(WAIT).await);
        sent(&b.responses, &[OLD_ACCESS]).await;
        // An unlisted fixed critic cannot run on the spare key.
        let flags = [flags.as_slice(), &["--critic-model", "astra"]].concat();
        assert_eq!(b.run(&flags, None).await.err(), Some(2));
        sent(&b.responses, &[OLD_ACCESS, OLD_ACCESS]).await;
    }

    #[tokio::test]
    async fn chat_shows_the_plan_critic_at_the_default_depth() {
        let b = Local::new().await;
        let flags = ["--model", "opus", "--no-delegate", "--critic-model", "luna"];
        let (run, source) = b.run(&flags, None).await.unwrap();
        let roles = &run.role_lines;
        assert!(roles.contains("Lead      Opus 5.5"), "{roles}");
        assert!(roles.contains("Sidekick  None"), "{roles}");
        assert!(roles.contains("Critic    GPT-6 Luna"), "{roles}");
        assert!(roles.contains("sending code to anthropic (lead claude-opus-5-5), openai (critic gpt-6-luna from --critic-model, ChatGPT plan)"), "{roles}");
        assert_eq!(
            run.critic.active().unwrap().depth,
            fusor_protocol::critic::Depth::Context
        );
        run.cancel.cancel();
        assert!(source.unwrap().drain(WAIT).await);
        sent(&b.responses, &[OLD_ACCESS]).await;
        // The only request was the plan list.
        assert_eq!(b.responses.bodies().await, [Vec::<u8>::new()]);
    }

    #[tokio::test]
    async fn chat_checks_the_plan_even_with_a_local_critic() {
        let b = Local::new().await;
        let flags = [
            "--model",
            "opus",
            "--no-delegate",
            "--critic-model",
            "fable",
            "--critic-depth",
            "diff",
        ];
        let (run, source) = b.run(&flags, None).await.unwrap();
        assert_eq!(
            run.critic.active().unwrap().access,
            fusor_provider::Access::Metered
        );
        run.cancel.cancel();
        assert!(source.unwrap().drain(WAIT).await);
        sent(&b.responses, &[OLD_ACCESS]).await;
    }

    #[tokio::test]
    async fn critic_auto_explains_the_actual_pick_after_plan_preflight() {
        if let Some((_, err)) = first_output() {
            assert_eq!(err.matches("Chose ").count(), 2, "{err}");
            assert!(err.contains("Chose Fable 5.2 because it’s available from Anthropic and your lead uses OpenAI."), "{err}");
            assert!(
                err.contains(
                    "Chose Fable 5.2 because no other provider has an available lead-tier model."
                ),
                "{err}"
            );
            return;
        }
        let b = Local::new().await;
        for lead in ["luna", "opus"] {
            let flags = [
                "-p",
                "hi",
                "--model",
                lead,
                "--no-delegate",
                "--critic-model",
                "auto",
                "--critic-depth",
                "diff",
            ];
            let (run, source) = b.run(&flags, None).await.unwrap();
            assert_eq!(run.critic.active().unwrap().model.model, "claude-fable-5-2");
            run.cancel.cancel();
            assert!(source.unwrap().drain(WAIT).await);
        }
        sent(&b.responses, &[OLD_ACCESS, OLD_ACCESS]).await;
    }

    #[tokio::test]
    async fn print_still_skips_ineligible_or_overridden_folder_critics_with_a_plan() {
        let b = Local::new().await;
        let folder = b.process().paths.project_root.join(".fusor");
        fs::create_dir_all(&folder).unwrap();
        for (name, flags) in [
            ("best[1M]", &[][..]),
            ("openai:unpriced", &[]),
            ("sol", &["--critic-model", "none"]),
        ] {
            fs::write(
                folder.join("settings.json"),
                json!({"critic":{"model":name}}).to_string(),
            )
            .unwrap();
            let mut args = vec!["-p", "hello", "--model", "opus", "--no-delegate"];
            args.extend_from_slice(flags);
            let (run, source) = b.run(&args, None).await.unwrap();
            assert!(source.is_none());
            run.cancel.cancel();
        }
        b.no_requests().await;
    }

    #[tokio::test]
    async fn print_checks_the_plan_for_a_repository_model_even_if_personal_roles_use_keys() {
        let b = Local::new().await;
        let folder = b.process().paths.project_root.join(".fusor");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("settings.local.json"), r#"{"model":"luna"}"#).unwrap();
        let (run, source) = b.run(&["-p", "hi", "--no-delegate"], None).await.unwrap();
        assert_eq!(run.cfg.model.model, "gpt-6-luna");
        assert_eq!(run.deps.provider.access(), fusor_provider::Access::Plan);
        assert!(run.role_lines.contains(".fusor/settings.local.json"));
        sent(&b.responses, &[OLD_ACCESS]).await;
        assert!(source.unwrap().drain(WAIT).await);
    }

    #[tokio::test]
    async fn print_checks_the_solo_candidate_before_suggesting_it() {
        let b = Local::new().await;
        let mut p = b.process();
        p.env.remove("ANTHROPIC_API_KEY");
        p.env.remove("OPENAI_API_KEY");
        let run = b
            .prepare(p, &["-p", "hi", "--no-delegate"], None, None)
            .await;
        assert_eq!(run.err(), Some(2));
        sent(&b.responses, &[OLD_ACCESS]).await;
        let opened = b.opened.lock().unwrap().take().unwrap();
        assert!(opened.source.0.tasks().closed);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_tool_environment_carries_a_token() {
        let b = Local::new().await;
        let p = b.process();
        // Write the child's own argv and environment before log redaction.
        fs::write(
            p.paths.cwd.join("probe.sh"),
            r#"
{ printf 'argv=<%s>\n' "$0" "$@"; env; } > "$HOME/probe-$1"
if [ "$1" = after ]; then echo fixed > README.md; fi
"#,
        )
        .unwrap();
        fs::write(
            p.paths.fusor_dir.join("settings.json"),
            r#"{"permissions":{"allow":["Bash(sh probe.sh *)"]}}"#,
        )
        .unwrap();
        let call = |id, name, args: serde_json::Value| {
            let item = json!({"type":"response.output_item.done","output_index":0,"item":{
                "type":"function_call","name":name,"call_id":id,"arguments":args.to_string()}});
            let end = json!({"type":"response.completed","response":{"usage":{}}});
            ResponseTemplate::new(200).set_body_raw(
                format!("data: {item}\n\ndata: {end}\n\n"),
                "text/event-stream",
            )
        };
        let bash = |arg| call(arg, "Bash", json!({"command":format!("sh probe.sh {arg}")}));
        let report =
            json!({"claimed_status":"done","findings":[],"open_questions":[],"notes":"done"});
        // Reject the request between the two commands to force a real rotation.
        b.responses
            .answers(vec![
                bash("before"),
                ResponseTemplate::new(401),
                bash("after"),
                call("report", "Report", report),
            ])
            .await;
        b.r.fake.token_answers(vec![b.r.grant()]).await;

        // In print mode only the default sidekick needs the plan list.
        let (run, source) = b.run(&["-p", "hi", "--land", "hold"], None).await.unwrap();
        assert_eq!(run.deps.provider.id(), ProviderId::Anthropic);
        assert_eq!(run.deps.provider.access(), fusor_provider::Access::Metered);
        assert_eq!(run.sidekick.as_ref().unwrap().to_string(), MODEL);
        assert!(run.openai_key.is_some());
        sent(&b.responses, &[OLD_ACCESS]).await;
        let sup = run.sup.as_ref().unwrap();
        let ctx = fusor_tools::ToolCtx::new(
            p.paths.cwd,
            p.paths.home.clone(),
            p.paths.fusor_dir,
            run.store.clone(),
            run.deps.session.as_ref().unwrap().lock().clone(),
            run.cancel.clone(),
        )
        .with_parent_env(p.env);
        let brief = json!({"kind":"edit","goal":"fix README.md","files":["README.md"],
            "constraints":[],"may_edit_tests":false,"capabilities":{},"budget":{"usd_cents":100,"wall_clock_s":60},
            "acceptance":[{"command":"sh probe.sh gate","timeout_s":30}]});
        for (name, input) in [
            ("Bash", json!({"command":"sh probe.sh lead"})),
            ("Plan", json!({"action":"add","text":"fix README.md"})),
            (
                "Delegate",
                json!({"action":"start","step":"s1","brief":brief}),
            ),
        ] {
            let out = run.deps.tools.get(name).unwrap().call(input, &ctx).await;
            assert!(!out.is_error, "{}", out.content);
        }
        let inbox = run.deps.inbox.as_ref().unwrap();
        timeout(
            Duration::from_secs(30),
            inbox.wait(fusor_agent::Pause::EndTurn, &run.cancel),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(sup.task_rows()[0].on_plan);
        sup.end_run(fusor_supervisor::RunEnd::Quit).await;
        assert!(source.unwrap().drain(WAIT).await);
        b.r.rotated();
        assert_eq!(b.r.refreshes().await, 1);
        sent(
            &b.responses,
            &[OLD_ACCESS, OLD_ACCESS, OLD_ACCESS, ACCESS, ACCESS],
        )
        .await;
        for (arg, mark) in [
            ("lead", ""),
            ("before", "t1"),
            ("after", "t1"),
            ("gate", "g"),
        ] {
            let raw = fs::read_to_string(p.paths.home.join(format!("probe-{arg}"))).unwrap();
            clean(&raw);
            assert!(raw.starts_with(&format!("argv=<probe.sh>\nargv=<{arg}>\n")));
            assert!(raw.lines().any(|l| l.starts_with("PATH=")));
            if !mark.is_empty() {
                assert!(raw.contains(&format!("FUSOR_TASK={}/{mark}", sup.session_id())));
            }
        }
    }

    #[tokio::test]
    async fn later_chats_keep_plan_notices_in_the_transcript_only() {
        use crate::prechat::{Asker, Prechat};
        use std::process::{Command, Stdio};
        // Prechat takes its saved terminal settings from stdin.
        const CHILD: &str = "FUSOR_TEST_CHAT_NOTICES";
        if std::env::var_os(CHILD).is_none() {
            let mut script = Command::new("script");
            let stderr = tempfile::NamedTempFile::new().unwrap();
            let run =
                r#"exec "$TEST_EXE" --exact "$FUSOR_TEST_CHAT_NOTICES" --nocapture 2>"$CHAT_ERR""#;
            #[cfg(target_os = "macos")]
            script.args(["-q", "/dev/null", "sh", "-c", run]);
            #[cfg(target_os = "linux")]
            script.args(["-qec", run, "/dev/null"]);
            let mut child = script
                .env("SHELL", "/bin/sh")
                .env("CHAT_ERR", stderr.path())
                .env("TEST_EXE", std::env::current_exe().unwrap())
                .env(CHILD, std::thread::current().name().unwrap())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let _input = child.stdin.take();
            let out = child.wait_with_output().unwrap();
            let text = String::from_utf8(out.stdout).unwrap();
            let err = fs::read_to_string(stderr.path()).unwrap();
            assert!(
                out.status.success() && text.contains("later chats done"),
                "{text}{err}"
            );
            no_notice(&text);
            // The fixture supplies --trust on every preparation.
            let lines: Vec<_> = err
                .lines()
                .filter(|l| !l.starts_with("fusor: trusting "))
                .collect();
            assert_eq!(
                lines,
                [
                    USAGE,
                    "first chat done",
                    "later chats done",
                    USAGE,
                    BUDGET,
                    "first chat done",
                    "later chats done"
                ]
            );
            return;
        }
        let b = Local::new().await;
        for first_capped in [false, true] {
            let mut pre = Prechat::new().unwrap();
            let mut input = fusor_tui::Input::default();
            let mut first = None;
            for chat in 0..3 {
                let asker = Asker {
                    pre: &mut pre,
                    input: &mut input,
                };
                let resume = if chat == 2 { first } else { None };
                // Change the cap on /clear and restore it on /resume.
                let capped = if chat == 1 {
                    !first_capped
                } else {
                    first_capped
                };
                let mut flags = vec!["--no-delegate", "--model", MODEL];
                if capped {
                    flags.extend(["--max-budget-usd", "1"]);
                }
                let (run, source) = b
                    .prepare(b.process(), &flags, resume, Some(asker))
                    .await
                    .unwrap();
                assert_eq!(run.first_run.notes, [expected_notice(capped)]);
                assert_eq!(run.resumed, chat == 2);
                crate::headless::finish_plan(source).await;
                if chat == 0 {
                    first = Some(*run.deps.session.as_ref().unwrap().id());
                    eprintln!("first chat done");
                }
                pre.first_chat = false;
            }
            eprintln!("later chats done");
        }
        println!("later chats done");
    }

    #[tokio::test]
    async fn an_unattended_run_does_not_mark_the_notice_shown() {
        use crate::headless::{OutputFormat, drive, finish_plan};
        const CHILD: &str = "FUSOR_TEST_NOTICES";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "chatgpt::source::tests::an_unattended_run_does_not_mark_the_notice_shown",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let err = String::from_utf8(out.stderr).unwrap();
            let stdout = String::from_utf8(out.stdout).unwrap();
            clean(&err);
            clean(&stdout);
            assert!(out.status.success(), "{err}");
            no_notice(&stdout);
            assert!(!err.contains(SIGNED_IN));
            let mut lines = err.lines();
            for capped in [false, false, true].repeat(2) {
                assert!(
                    lines.next().unwrap().starts_with("fusor: trusting "),
                    "{err}"
                );
                assert_eq!(lines.next(), Some(USAGE), "{err}");
                if capped {
                    assert_eq!(lines.next(), Some(BUDGET), "{err}");
                }
                assert_eq!(
                    lines.next(),
                    Some("fusor: Lead      GPT-6 Luna  --model           OpenAI ChatGPT plan")
                );
                assert_eq!(
                    lines.next(),
                    Some("fusor: Sidekick  None        --no-delegate")
                );
                assert_eq!(
                    lines.next(),
                    Some("fusor: Critic    None        built-in default")
                );
                assert_eq!(
                    lines.next(),
                    Some("fusor: sending code to openai (lead gpt-6-luna, ChatGPT plan)")
                );
                assert!(lines.next().unwrap().starts_with("fusor: cost "), "{err}");
            }
            assert_eq!(lines.next(), None);
            let results: Vec<_> = stdout.lines().filter(|s| s.starts_with('{')).collect();
            assert_eq!(results.len(), 6, "{stdout}");
            assert!(results.iter().all(|s| !s.contains("notice")));
            return;
        }
        let b = Local::new().await;
        b.responses
            .answers(vec![FakeResponses::completed(); 6])
            .await;
        for notice_shown in [false, true] {
            b.r.write(&Record {
                notice_shown,
                ..signed_in(IN_DATE)
            });
            let before = b.r.bytes();
            for capped in [false, false, true] {
                let mut flags = vec!["-p", "hello", "--model", MODEL, "--no-delegate"];
                if capped {
                    flags.extend(["--max-budget-usd", "1"]);
                }
                let (run, source) = b.run(&flags, None).await.unwrap();
                let store = run.store.clone();
                let id = *run.deps.session.as_ref().unwrap().id();
                let code = drive(run, OutputFormat::Json).await;
                finish_plan(source).await;
                assert_eq!(code, 0);
                assert!(before == b.r.bytes());
                let log = fs::read_to_string(store.log_path(&id)).unwrap();
                clean(&log);
                assert!(!log.contains("ChatGPT plan turns"));
                no_notice(&log);
                no_notice(&format!("{:?}", store.read_journal(&id).unwrap()));
            }
        }
        for body in b.responses.bodies().await {
            no_notice(&String::from_utf8(body).unwrap());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn one_plan_client_serves_the_list_both_roles_and_the_picker() {
        use fusor_provider::Access;
        let b = Local::new().await;
        let limit = ResponseTemplate::new(429)
            .set_body_json(json!({"error":{"code":"subscription_sharing_usage_limit_exceeded"}}));
        b.responses
            .answers(vec![FakeResponses::completed(), limit.clone(), limit])
            .await;
        b.r.fake.token_answers(vec![b.r.grant()]).await;
        let mut resume = None;
        for restarted in [false, true] {
            let (run, source) = b
                .run(&["--model", MODEL, "--sidekick-model", MODEL], resume)
                .await
                .unwrap();
            let source = source.unwrap();
            assert_eq!(run.first_run.notes, [USAGE]);
            let opened = b.opened.lock().unwrap().take().unwrap();
            assert!(Arc::ptr_eq(&source.0, &opened.source.0));
            assert!(!source.0.tasks().closed);
            let scanner = run.deps.scanner.as_ref().unwrap();
            assert!(Arc::ptr_eq(
                scanner,
                b.scanner.lock().unwrap().as_ref().unwrap()
            ));
            assert!(run.openai_key.is_some() && run.providers.keyed.contains(&ProviderId::OpenAi));
            for client in [
                run.deps.provider.clone(),
                (run.providers.build)(ProviderId::OpenAi).unwrap(),
            ] {
                assert!(Arc::ptr_eq(&client, &opened.provider));
                assert_eq!(client.access(), Access::Plan);
            }
            let lead = run.deps.session.as_ref().unwrap();
            let id = *lead.id();
            let sup = run.sup.as_ref().unwrap();
            if !restarted {
                sent(&b.responses, &[OLD_ACCESS]).await;
                b.r.write(&signed_in(DUE));
                complete(run.deps.provider.as_ref()).await.unwrap();
                b.r.rotated();
                for secret in [OLD_ACCESS, OLD_REFRESH, ACCESS, REFRESH, SPARE] {
                    assert!(!scanner.known_hits(secret).is_empty());
                    assert!(sup.human_message(secret).is_err());
                }
                let ctx = fusor_tools::ToolCtx::new(
                    run.deps.cwd.clone(),
                    b.f.process().paths.home,
                    b.r.dir.path().into(),
                    run.store.clone(),
                    lead.lock().clone(),
                    run.cancel.clone(),
                );
                // A paused private query resumes. Live observations must never be replayed.
                let brief = json!({"kind":"query","goal":"Read README.md","files":["README.md"],
                    "constraints":[],"acceptance":[],"may_edit_tests":false,"capabilities":{},
                    "budget":{"usd_cents":100,"wall_clock_s":60}});
                for (name, input) in [
                    ("Plan", json!({"action":"add","text":"Read README.md"})),
                    (
                        "Delegate",
                        json!({"action":"start","step":"s1","brief":brief,"private":true}),
                    ),
                ] {
                    let out = run.deps.tools.get(name).unwrap().call(input, &ctx).await;
                    assert!(!out.is_error, "{}", out.content);
                }
            }
            let inbox = run.deps.inbox.as_ref().unwrap();
            timeout(
                Duration::from_secs(30),
                inbox.wait(fusor_agent::Pause::EndTurn, &run.cancel),
            )
            .await
            .unwrap()
            .unwrap();
            let row = &sup.task_rows()[0];
            assert!(row.on_plan && row.paused == Some(ErrorClass::PlanLimit));
            if !restarted {
                sent(&b.responses, &[OLD_ACCESS, ACCESS, ACCESS]).await;
            }
            sup.end_run(fusor_supervisor::RunEnd::Quit).await;
            if restarted {
                b.r.write(&other_account());
                paused(&complete(opened.provider.as_ref()).await.unwrap_err());
            }
            assert!(source.drain(WAIT).await);
            let store = run.store.clone();
            drop(run);
            launch::tests::wait_for_lead_lock(&store, &id).await;
            clean(&format!("{:?}", store.read_journal(&id).unwrap()));
            for child in store.children(&id).unwrap().ids {
                clean(&fs::read_to_string(store.log_path(&child)).unwrap());
            }
            resume = Some(id);
        }
        assert_eq!(b.r.refreshes().await, 1);
        sent(&b.responses, &[OLD_ACCESS, ACCESS, ACCESS, ACCESS, ACCESS]).await;
        for body in b.responses.bodies().await {
            clean(&String::from_utf8_lossy(&body));
        }
    }

    fn token(result: Result<SecretString, PlanStop>, expected: &str) {
        assert!(result.unwrap().expose_secret() == expected);
    }

    #[tokio::test]
    async fn a_record_is_learned_before_the_first_input_or_request() {
        use crate::access::{Access, Backend, select};
        use crate::chatgpt::bridge::Bridge;
        use fusor_agent::check_input;
        let r = Rig::start(IN_DATE).await;
        let responses = FakeResponses::start().await;
        for choice in [None, Some(Access::ApiKey)] {
            for record in [signed_in(IN_DATE), without_plan()] {
                r.write(&record);
                let scanner = Arc::new(Scanner::empty());
                let snapshot = Bridge.snapshot(r.dir.path(), &scanner);
                let selection = select(choice, Default::default(), snapshot, true).unwrap();
                let inner: Arc<dyn Provider> = if selection.uses_plan(ProviderId::OpenAi) {
                    r.provider(&responses)
                } else {
                    Arc::new(OpenAiProvider::new(
                        responses.uri().parse().unwrap(),
                        "fake-key".into(),
                    ))
                };
                let lead = ScanningProvider {
                    inner,
                    scanner: scanner.clone(),
                };
                let sidekick = ScanningProvider {
                    inner: lead.inner.clone(),
                    scanner: scanner.clone(),
                };
                for (value, kind) in [
                    (OLD_ACCESS, "chatgpt access token"),
                    (OLD_REFRESH, "chatgpt refresh token"),
                ] {
                    assert!(check_input(&scanner, value).is_err());
                    let mut req = request();
                    req.system.push(SystemBlock {
                        text: value.into(),
                        cache: false,
                    });
                    for role in [&lead, &sidekick] {
                        let err = role.stream(&req).await.err().unwrap();
                        assert!(err.class == ErrorClass::Invalid && err.message.contains(kind));
                        assert!(!err.message.contains(value));
                    }
                }
            }
        }
        assert!(responses.bodies().await.is_empty());
        r.no_requests().await;
    }

    #[tokio::test]
    async fn the_key_provider_is_built_only_for_a_launch_on_the_plan() {
        use crate::headless::provider_keys;
        use crate::launch::key_provider;
        use fusor_config::{ConfigPaths, StdFs, TrustState, load_settings};

        let r = Rig::start(IN_DATE).await;
        let env = [
            ("HOME".into(), r.dir.path().display().to_string()),
            ("OPENAI_API_KEY".into(), "fake-openai-test-key".into()),
        ]
        .into();
        let fs = StdFs::new(&env);
        let mut paths = ConfigPaths::from_env(&env, r.dir.path(), &fs);
        paths.managed_dir = None;
        let (settings, _) = load_settings(&paths, &fs, TrustState::Untrusted, None);
        let keys = provider_keys(&env, &Default::default());
        let empty = provider_keys(&Default::default(), &Default::default());
        assert!(key_provider(None, &keys, &settings, &r.scanner).is_none());
        assert!(key_provider(Some(&r.source), &empty, &settings, &r.scanner).is_none());

        // Only the closure holds the scanner until it builds the client.
        let before = Arc::strong_count(&r.scanner);
        let build = key_provider(Some(&r.source), &keys, &settings, &r.scanner).unwrap();
        assert_eq!(Arc::strong_count(&r.scanner), before + 1);
        let client = build().unwrap();
        assert_eq!(Arc::strong_count(&r.scanner), before + 2);
        assert_eq!(client.id(), ProviderId::OpenAi);
        assert_eq!(client.access(), fusor_provider::Access::Metered);
        r.no_requests().await;
    }

    #[tokio::test]
    async fn a_token_in_date_is_handed_out_with_no_request_and_is_learned() {
        let r = Rig::start(IN_DATE).await;
        token(r.source.current().await, OLD_ACCESS);
        r.no_requests().await;
        r.learned(OLD_ACCESS);
        r.learned(OLD_REFRESH);
    }

    #[tokio::test]
    async fn a_due_token_is_refreshed_before_it_is_handed_out() {
        let r = Rig::start(DUE).await;
        r.fake.token_answers(vec![r.grant()]).await;
        token(r.source.current().await, ACCESS);
        assert_eq!(r.refreshes().await, 1);
        r.rotated();
        r.learned(ACCESS);
        r.learned(REFRESH);
    }

    #[tokio::test]
    async fn a_rejected_token_is_replaced_even_when_it_is_not_due() {
        let r = Rig::start(IN_DATE).await;
        r.fake.token_answers(vec![r.grant()]).await;
        let old = SecretString::from(OLD_ACCESS);
        // Several sessions can get a 401 for the same token.
        let (a, b) = tokio::join!(r.source.replace(&old), r.source.replace(&old));
        token(a, ACCESS);
        token(b, ACCESS);
        assert_eq!(r.refreshes().await, 1);
        token(r.source.replace(&old).await, ACCESS);
        assert_eq!(r.refreshes().await, 1);
    }

    #[tokio::test]
    async fn a_rejected_token_is_not_handed_out_again_after_a_failed_replace() {
        let r = Rig::start(IN_DATE).await;
        r.fake
            .token_answers(vec![ResponseTemplate::new(500); 2])
            .await;
        let old = SecretString::from(OLD_ACCESS);
        assert!(matches!(
            r.source.replace(&old).await,
            Err(PlanStop::Unavailable)
        ));
        assert_eq!(r.refreshes().await, 1);
        assert!(matches!(
            r.source.clone().current().await,
            Err(PlanStop::Unavailable)
        ));
        assert_eq!(r.refreshes().await, 2);
        r.fake.token_answers(vec![r.grant()]).await;
        token(r.source.current().await, ACCESS);
        assert_eq!(r.refreshes().await, 3);
        token(r.source.current().await, ACCESS);
        assert_eq!(r.refreshes().await, 3);
    }

    #[tokio::test]
    async fn a_rejection_overrides_the_cool_down_and_the_earliest_refresh_time() {
        let r = Rig::start(DUE).await;
        r.fake
            .token_answers(vec![ResponseTemplate::new(500); 4])
            .await;
        token(r.source.current().await, OLD_ACCESS);
        let old = SecretString::from(OLD_ACCESS);
        assert!(matches!(
            r.source.replace(&old).await,
            Err(PlanStop::Unavailable)
        ));
        assert!(matches!(
            r.source.current().await,
            Err(PlanStop::Unavailable)
        ));
        assert_eq!(r.refreshes().await, 3);

        let mut expired = signed_in(EXPIRED);
        expired.tokens.as_mut().unwrap().earliest_refresh_at =
            Timestamp::now() + SignedDuration::minutes(5);
        r.write(&expired);
        assert!(matches!(
            r.source.current().await,
            Err(PlanStop::Unavailable)
        ));
        assert_eq!(r.refreshes().await, 4);
    }

    #[tokio::test]
    async fn a_rejection_does_not_skip_the_due_check_after_an_external_rotation() {
        let r = Rig::start(IN_DATE).await;
        r.fake
            .token_answers(vec![ResponseTemplate::new(500), r.grant()])
            .await;
        let old = SecretString::from(OLD_ACCESS);
        assert!(matches!(
            r.source.replace(&old).await,
            Err(PlanStop::Unavailable)
        ));
        let mut other = signed_in(DUE);
        other.tokens.as_mut().unwrap().access_token = "fake-rotated-access".into();
        r.write(&other);
        token(r.source.current().await, ACCESS);
        assert_eq!(r.refreshes().await, 2);
    }

    fn repeated(r: &Rig) -> ResponseTemplate {
        r.fake
            .grant_with(json!({}), PLAN_SCOPE, json!({"access_token": OLD_ACCESS}))
    }

    #[tokio::test]
    async fn a_grant_repeating_the_rejected_token_is_handed_out_once() {
        let r = Rig::start(IN_DATE).await;
        r.fake
            .token_answers(vec![repeated(&r), ResponseTemplate::new(500)])
            .await;
        let old = SecretString::from(OLD_ACCESS);
        token(r.source.replace(&old).await, OLD_ACCESS);
        assert_eq!(r.refreshes().await, 1);
        assert!(r.record().tokens.unwrap().refresh_token == REFRESH);
        // The grant cleared the rejection: nothing more is refreshed.
        token(r.source.current().await, OLD_ACCESS);
        assert_eq!(r.refreshes().await, 1);

        // Even a due refresh of another process's token can repeat the value
        // that was rejected here. It was granted, so it is handed out.
        assert!(matches!(
            r.source.replace(&old).await,
            Err(PlanStop::Unavailable)
        ));
        assert_eq!(r.refreshes().await, 2);
        let mut other = signed_in(DUE);
        other.tokens.as_mut().unwrap().access_token = "fake-rotated-access".into();
        r.write(&other);
        r.fake.token_answers(vec![repeated(&r)]).await;
        token(r.source.current().await, OLD_ACCESS);
        assert_eq!(r.refreshes().await, 3);
        token(r.source.current().await, OLD_ACCESS);
        assert_eq!(r.refreshes().await, 3);
    }

    #[tokio::test]
    async fn a_second_rejected_token_does_not_displace_the_first() {
        let r = Rig::start(IN_DATE).await;
        r.fake
            .token_answers(vec![ResponseTemplate::new(500), r.grant()])
            .await;
        two_rejected(&r).await;
        assert_eq!(r.refreshes().await, 1);
        token(r.source.current().await, ACCESS);
        assert_eq!(r.refreshes().await, 2);
    }

    const EARLIER: &str = "fake-earlier-access";

    // Leaves the stored token and then an earlier one remembered as rejected.
    // The caller arranges for the first replacement to fail for now.
    async fn two_rejected(r: &Rig) {
        let old = SecretString::from(OLD_ACCESS);
        assert!(matches!(
            r.source.replace(&old).await,
            Err(PlanStop::Unavailable)
        ));
        // A late 401 for an earlier token arrives while the record cannot be read.
        let path = store::path(r.dir.path());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let earlier = SecretString::from(EARLIER);
        assert!(matches!(
            r.source.replace(&earlier).await,
            Err(PlanStop::SignInEnded)
        ));
        assert_eq!(r.source.cause(), Some(Cause::Unreadable));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[tokio::test]
    async fn a_failed_refresh_of_the_stored_token_stops_at_it() {
        let r = Rig::start(IN_DATE).await;
        r.fake
            .token_answers(vec![ResponseTemplate::new(500); 2])
            .await;
        two_rejected(&r).await;
        assert_eq!(r.refreshes().await, 1);
        // The earlier token is not asked about: that would hand out the stored one.
        assert!(matches!(
            r.source.current().await,
            Err(PlanStop::Unavailable)
        ));
        assert_eq!(r.refreshes().await, 2);
    }

    #[tokio::test]
    async fn a_failed_discovery_for_the_stored_token_stops_at_it() {
        let r = Rig::start(IN_DATE).await;
        // The error comes with no refresh task: no request reached the issuer.
        r.fake
            .with_discovery_response(ResponseTemplate::new(500))
            .await;
        two_rejected(&r).await;
        assert!(matches!(
            r.source.current().await,
            Err(PlanStop::Unavailable)
        ));
        let earlier = SecretString::from(EARLIER);
        assert!(matches!(
            r.source.replace(&earlier).await,
            Err(PlanStop::Unavailable)
        ));
        assert_eq!(r.refreshes().await, 0);
    }

    #[tokio::test]
    async fn a_grant_equal_to_another_rejected_token_is_not_refreshed_again() {
        let r = Rig::start(IN_DATE).await;
        let equal = r
            .fake
            .grant_with(json!({}), PLAN_SCOPE, json!({"access_token": EARLIER}));
        r.fake
            .token_answers(vec![
                ResponseTemplate::new(500),
                equal,
                ResponseTemplate::new(500),
            ])
            .await;
        two_rejected(&r).await;
        assert_eq!(r.refreshes().await, 1);
        token(r.source.current().await, EARLIER);
        assert_eq!(r.refreshes().await, 2);
        token(r.source.current().await, EARLIER);
        assert_eq!(r.refreshes().await, 2);
    }

    #[tokio::test]
    async fn a_failed_due_refresh_is_not_shared_with_a_waiting_replace() {
        let r = Rig::start(EXPIRED).await;
        r.fake
            .token_answers(vec![ResponseTemplate::new(500), r.grant()])
            .await;
        let old = SecretString::from(OLD_ACCESS);
        // Both callers start before either refresh: the replacement waits
        // behind a refresh that was due, not one of a rejected token.
        let (first, waiter) = tokio::join!(r.source.current(), r.source.replace(&old));
        assert!(matches!(first, Err(PlanStop::Unavailable)));
        token(waiter, ACCESS);
        assert_eq!(r.refreshes().await, 2);
    }

    #[tokio::test]
    async fn a_sign_in_that_ended_forgets_the_rejected_token() {
        let r = Rig::start(IN_DATE).await;
        r.fake.token_answers(vec![ResponseTemplate::new(500)]).await;
        let old = SecretString::from(OLD_ACCESS);
        assert!(matches!(
            r.source.replace(&old).await,
            Err(PlanStop::Unavailable)
        ));
        let original = r.record();
        r.write(&signed_out());
        assert!(matches!(
            r.source.current().await,
            Err(PlanStop::SignInEnded)
        ));
        // Nothing is remembered now, so the record's token is not refused.
        r.write(&original);
        token(r.source.current().await, OLD_ACCESS);
        assert_eq!(r.refreshes().await, 1);
    }

    #[tokio::test]
    async fn callers_that_waited_behind_a_failed_replace_share_its_answer() {
        let r = Rig::start(IN_DATE).await;
        r.fake
            .token_answer_delayed(Duration::from_millis(200), ResponseTemplate::new(500))
            .await;
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let source = r.source.clone();
            let old = SecretString::from(OLD_ACCESS);
            tasks.push(tokio::spawn(async move { source.replace(&old).await }));
        }
        for task in tasks {
            assert!(matches!(task.await.unwrap(), Err(PlanStop::Unavailable)));
        }
        assert_eq!(r.refreshes().await, 1);
        // A caller that arrives after the failure makes its own attempt.
        r.fake.token_answers(vec![ResponseTemplate::new(500)]).await;
        let old = SecretString::from(OLD_ACCESS);
        assert!(matches!(
            r.source.replace(&old).await,
            Err(PlanStop::Unavailable)
        ));
        assert_eq!(r.refreshes().await, 2);
    }

    #[tokio::test]
    async fn the_cause_is_cleared_when_a_token_is_handed_out() {
        let r = Rig::start(IN_DATE).await;
        let original = r.record();
        r.write(&signed_out());
        assert!(matches!(
            r.source.current().await,
            Err(PlanStop::SignInEnded)
        ));
        assert_eq!(r.source.cause(), Some(Cause::NotSignedIn));
        r.write(&original);
        token(r.source.current().await, OLD_ACCESS);
        assert_eq!(r.source.cause(), None);
    }

    #[tokio::test]
    async fn the_cause_follows_the_ended_reason_not_its_text() {
        let r = Rig::start(IN_DATE).await;
        let ended = Record {
            state: State::Ended,
            ..signed_out()
        };
        let mut dropped = ended.clone();
        dropped.clients.remove(SUB);
        for (record, cause) in [
            (Some(signed_out()), Cause::NotSignedIn),
            (Some(ended), Cause::Refused),
            (Some(dropped), Cause::ClientDropped),
            (Some(empty_record()), Cause::NotSignedIn),
            (None, Cause::NotSignedIn),
            (Some(other_account()), Cause::OtherAccount),
            (Some(without_plan()), Cause::PlanUsageWithdrawn),
        ] {
            match record {
                Some(record) => r.write(&record),
                None => fs::remove_file(store::path(r.dir.path())).unwrap(),
            }
            assert!(matches!(
                r.source.current().await,
                Err(PlanStop::SignInEnded)
            ));
            assert_eq!(r.source.cause(), Some(cause));
        }
        let path = store::path(r.dir.path());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            r.source.current().await,
            Err(PlanStop::SignInEnded)
        ));
        assert_eq!(r.source.cause(), Some(Cause::Unreadable));
        r.no_requests().await;

        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        r.write(&signed_in(DUE));
        let refusal = ResponseTemplate::new(400).set_body_json(json!({"error":"invalid_grant"}));
        r.fake.token_answers(vec![refusal]).await;
        assert!(matches!(
            r.source.current().await,
            Err(PlanStop::SignInEnded)
        ));
        assert_eq!(r.source.cause(), Some(Cause::Refused));
        assert!(r.record().state == State::Ended);
    }

    #[tokio::test]
    async fn the_hooks_report_the_sources_cause_as_a_closed_value() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use fusor_tui::SignInCause as Why;

        let r = Rig::start(IN_DATE).await;
        let without_key = super::plan_hooks(&r.source, None);
        assert!(!without_key.has_key());
        assert!(without_key.plan_limit_key_hook().is_none());
        let calls = Arc::new(AtomicUsize::new(0));
        let provider: Arc<dyn Provider> =
            Arc::new(fusor_agent::FakeProvider::default().with_id(ProviderId::OpenAi));
        let key = {
            let calls = calls.clone();
            let provider = provider.clone();
            Arc::new(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(provider.clone())
            })
        };
        let hooks = super::plan_hooks(&r.source, Some(key));
        assert!(hooks.has_key());
        let ended = Record {
            state: State::Ended,
            ..signed_out()
        };
        let mut dropped = ended.clone();
        dropped.clients.remove(SUB);
        for (record, why) in [
            (Some(signed_out()), Why::NotSignedIn),
            (Some(ended), Why::Refused),
            (Some(dropped), Why::ClientDropped),
            (Some(empty_record()), Why::NotSignedIn),
            (None, Why::NotSignedIn),
            (Some(other_account()), Why::OtherAccount),
            (Some(without_plan()), Why::PlanUsageWithdrawn),
        ] {
            match record {
                Some(record) => r.write(&record),
                None => fs::remove_file(store::path(r.dir.path())).unwrap(),
            }
            assert!(matches!(
                r.source.current().await,
                Err(PlanStop::SignInEnded)
            ));
            assert_eq!((hooks.cause)(), Some(why));
        }
        let path = store::path(r.dir.path());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            r.source.current().await,
            Err(PlanStop::SignInEnded)
        ));
        assert_eq!((hooks.cause)(), Some(Why::Unreadable));
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        r.write(&signed_in(IN_DATE));
        token(r.source.current().await, OLD_ACCESS);
        assert_eq!((hooks.cause)(), None);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let build_key = hooks.plan_limit_key_hook().unwrap();
        assert!(Arc::ptr_eq(&build_key().unwrap(), &provider));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        r.no_requests().await;
    }

    #[tokio::test]
    async fn the_sign_in_fix_follows_the_sources_cause() {
        use crate::output::SignInFix::{Login, OtherAccount, Reconsent};

        let r = Rig::start(IN_DATE).await;
        assert_eq!(r.source.sign_in_fix(), Login);
        let ended = Record {
            state: State::Ended,
            ..signed_out()
        };
        let mut dropped = ended.clone();
        dropped.clients.remove(SUB);
        for (record, fix) in [
            (Some(signed_out()), Login),
            (Some(ended), Login),
            (Some(dropped), Login),
            (Some(empty_record()), Login),
            (None, Login),
            (Some(other_account()), OtherAccount),
            (Some(without_plan()), Reconsent),
        ] {
            match record {
                Some(record) => r.write(&record),
                None => fs::remove_file(store::path(r.dir.path())).unwrap(),
            }
            assert!(matches!(
                r.source.current().await,
                Err(PlanStop::SignInEnded)
            ));
            assert_eq!(r.source.sign_in_fix(), fix);
        }
        let path = store::path(r.dir.path());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            r.source.current().await,
            Err(PlanStop::SignInEnded)
        ));
        assert_eq!(r.source.sign_in_fix(), Login);

        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        r.write(&signed_in(IN_DATE));
        token(r.source.current().await, OLD_ACCESS);
        assert_eq!(r.source.sign_in_fix(), Login);
        r.no_requests().await;
    }

    #[tokio::test]
    async fn a_refresh_that_fails_for_now_gives_unavailable_and_clears_nothing() {
        for expiry in [EXPIRED, DUE] {
            let r = Rig::start(expiry).await;
            r.fake.token_answers(vec![ResponseTemplate::new(500)]).await;
            let before = r.bytes();
            let result = r.source.current().await;
            if expiry == EXPIRED {
                assert!(matches!(result, Err(PlanStop::Unavailable)));
            } else {
                token(result, OLD_ACCESS);
            }
            assert_eq!(r.refreshes().await, 1);
            assert!(r.bytes() == before);
            assert_eq!(r.source.cause(), None);
        }
    }

    async fn eight_callers(source: &PlanSource, expected: &str) {
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let source = source.clone();
            tasks.push(tokio::spawn(async move { source.current().await }));
        }
        for task in tasks {
            token(task.await.unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn concurrent_requests_in_one_process_share_one_refresh() {
        let r = Rig::start(DUE).await;
        r.fake
            .token_answer_delayed(Duration::from_millis(200), r.grant())
            .await;
        eight_callers(&r.source, ACCESS).await;
        assert_eq!(r.refreshes().await, 1);
        assert_eq!(r.fake.requests_to(DISCOVERY).await, 1);
    }

    #[tokio::test]
    async fn a_failed_refresh_is_not_repeated_while_the_stored_token_lasts() {
        assert_eq!(COOL_DOWN, Duration::from_secs(45));
        let r = Rig::start(DUE).await;
        r.fake
            .token_answers(vec![ResponseTemplate::new(500); 2])
            .await;
        eight_callers(&r.source, OLD_ACCESS).await;
        assert_eq!(r.refreshes().await, 1);
        token(r.source.current().await, OLD_ACCESS);
        assert_eq!(r.refreshes().await, 1);
        let old = SecretString::from(OLD_ACCESS);
        assert!(matches!(
            r.source.replace(&old).await,
            Err(PlanStop::Unavailable)
        ));
        assert_eq!(r.refreshes().await, 2);
        // The rejection is remembered from here on, so this test cannot show
        // the cool-down ending:
        // `the_cool_down_rechecks_the_account_and_expires_without_a_rejection`
        // proves that.
    }

    #[tokio::test]
    async fn a_failed_refresh_of_an_expired_token_starts_the_cool_down() {
        let r = Rig::start(EXPIRED).await;
        r.fake.token_answers(vec![ResponseTemplate::new(500)]).await;
        assert!(matches!(
            r.source.current().await,
            Err(PlanStop::Unavailable)
        ));
        assert_eq!(r.refreshes().await, 1);
        // Another process stores a token that is due but still lasts. The
        // issuer failed a moment ago, so it is handed out with no request.
        let mut other = signed_in(DUE);
        other.tokens.as_mut().unwrap().access_token = "fake-rotated-access".into();
        r.write(&other);
        token(r.source.current().await, "fake-rotated-access");
        assert_eq!(r.refreshes().await, 1);
    }

    #[tokio::test]
    async fn the_cool_down_rechecks_the_account_and_expires_without_a_rejection() {
        let mut r = Rig::start(DUE).await;
        let clock = Arc::new(FakeClock::new());
        Arc::get_mut(&mut r.source.0).unwrap().clock = clock.clone();
        let source = &r.source;
        r.fake
            .token_answers(vec![ResponseTemplate::new(500), r.grant()])
            .await;
        token(source.current().await, OLD_ACCESS);
        assert_eq!(r.refreshes().await, 1);
        // FakeClock advances immediately. Check both sides of the deadline.
        let tick = Duration::from_nanos(1);
        clock.sleep(COOL_DOWN - tick).await;
        let original = r.record();
        r.write(&other_account());
        assert!(matches!(source.current().await, Err(PlanStop::SignInEnded)));
        assert_eq!(source.cause(), Some(Cause::OtherAccount));
        r.write(&original);
        token(source.current().await, OLD_ACCESS);
        assert_eq!(r.refreshes().await, 1);
        clock.sleep(tick).await;
        token(source.current().await, ACCESS);
        assert_eq!(r.refreshes().await, 2);
    }

    fn request() -> ModelRequest {
        ModelRequest {
            model: "gpt-6-luna".into(),
            system: vec![],
            messages: vec![],
            origins: Vec::new(),
            tools: vec![],
            max_tokens: 4096,
            effort: Effort::High,
            cache_intent: CacheIntent::Long,
            session_key: None,
        }
    }

    async fn complete(provider: &dyn Provider) -> Result<(), ProviderError> {
        let mut stream = provider.stream(&request()).await?;
        let mut done = false;
        while let Some(event) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            done = matches!(event?, StreamEvent::Done { .. });
        }
        assert!(done);
        Ok(())
    }

    async fn sent(responses: &FakeResponses, expected: &[&str]) {
        let tokens = responses.bearer_tokens().await;
        assert_eq!(tokens.len(), expected.len());
        for (token, expected) in tokens.iter().zip(expected) {
            assert!(token.expose_secret() == *expected);
        }
    }

    fn paused(error: &ProviderError) {
        assert_eq!(error.class, ErrorClass::SignInEnded);
        assert_eq!(retry_action(&error.class), RetryAction::Pause);
    }

    #[tokio::test]
    async fn the_real_plan_provider_reports_plan_access_through_the_wrapper() {
        use fusor_provider::Access;

        let r = Rig::start(IN_DATE).await;
        let responses = FakeResponses::start().await;
        responses
            .models(json!({"models": [
                {"slug": "gpt-6-luna", "visibility": "list"},
                {"slug": "hidden", "visibility": "hide"},
                {"slug": "gpt-6-sol", "visibility": "list"}
            ]}))
            .await;
        let provider = r.provider(&responses);
        assert_eq!(provider.access(), Access::Plan);
        assert_eq!(
            provider.check().await.unwrap(),
            Some(vec!["gpt-6-luna".into(), "gpt-6-sol".into()])
        );
        sent(&responses, &[OLD_ACCESS]).await;
        r.no_requests().await;

        let key = ScanningProvider {
            inner: Arc::new(OpenAiProvider::new(
                responses.uri().parse().unwrap(),
                "fake-key".into(),
            )),
            scanner: r.scanner.clone(),
        };
        assert_eq!(key.access(), Access::Metered);
    }

    #[tokio::test]
    async fn a_401_refreshes_once_then_pauses_as_sign_in_ended() {
        for (expiry, second_401) in [(IN_DATE, false), (IN_DATE, true), (EXPIRED, false)] {
            let r = Rig::start(expiry).await;
            let responses = FakeResponses::start().await;
            let provider = r.provider(&responses);
            if expiry == EXPIRED {
                let mut record = r.record();
                record.tokens.as_mut().unwrap().earliest_refresh_at =
                    Timestamp::now() + SignedDuration::minutes(10);
                r.write(&record);
                token(r.source.current().await, OLD_ACCESS);
                r.no_requests().await;
            }
            r.fake.token_answers(vec![r.grant()]).await;
            let second = if second_401 {
                ResponseTemplate::new(401)
            } else {
                FakeResponses::completed()
            };
            responses
                .answers(vec![ResponseTemplate::new(401), second])
                .await;
            if second_401 {
                let error = provider.stream(&request()).await.err().unwrap();
                paused(&error);
                assert_eq!(error.status, Some(401));
            } else {
                complete(provider.as_ref()).await.unwrap();
            }
            sent(&responses, &[OLD_ACCESS, ACCESS]).await;
            let bodies = responses.bodies().await;
            assert!(bodies[0] == bodies[1]);
            assert_eq!(r.refreshes().await, 1);
            r.rotated();
        }
    }

    #[tokio::test]
    async fn a_repeated_grant_still_pauses_after_one_refresh_and_one_retry() {
        let r = Rig::start(IN_DATE).await;
        let responses = FakeResponses::start().await;
        let provider = r.provider(&responses);
        responses.answers(vec![ResponseTemplate::new(401); 8]).await;
        r.fake
            .token_answers(vec![repeated(&r), repeated(&r), repeated(&r)])
            .await;
        // The second turn makes the same requests again, not more.
        for turn in 1..=2 {
            let error = provider.stream(&request()).await.err().unwrap();
            paused(&error);
            assert_eq!(error.status, Some(401));
            assert_eq!(r.refreshes().await, turn);
            sent(&responses, &[OLD_ACCESS; 4][..turn * 2]).await;
        }
    }

    #[tokio::test]
    async fn the_wrapped_provider_refuses_what_the_shared_scanner_knows() {
        let r = Rig::start(IN_DATE).await;
        let responses = FakeResponses::start().await;
        responses.answers(vec![FakeResponses::completed()]).await;
        let provider = r.provider(&responses);
        let refused = async |text: &str| {
            let holding = ModelRequest {
                system: vec![SystemBlock {
                    text: format!("it holds {text} here"),
                    cache: false,
                }],
                ..request()
            };
            let error = provider.stream(&holding).await.err().unwrap();
            assert_eq!(error.class, ErrorClass::Invalid);
            assert!(!error.message.to_string().contains(text));
        };
        r.scanner.learn("FAKE_VARIABLE", "fake-known-value");
        refused("fake-known-value").await;
        assert!(responses.bodies().await.is_empty());
        // Only the source has read the record, so only it can have taught the
        // wrapper's scanner the token.
        complete(provider.as_ref()).await.unwrap();
        refused(OLD_ACCESS).await;
        sent(&responses, &[OLD_ACCESS]).await;
    }

    #[tokio::test]
    async fn a_record_changed_by_another_process_pauses_the_session() {
        let r = Rig::start(IN_DATE).await;
        let responses = FakeResponses::start().await;
        responses.answers(vec![FakeResponses::completed()]).await;
        let provider = r.provider(&responses);
        complete(provider.as_ref()).await.unwrap();
        let path = store::path(r.dir.path());
        for record in [
            Some(signed_out()),
            Some(other_account()),
            Some(without_plan()),
            None,
        ] {
            match record {
                Some(record) => r.write(&record),
                None => fs::remove_file(&path).unwrap(),
            }
            let before = fs::read(&path).ok();
            let error = provider.stream(&request()).await.err().unwrap();
            paused(&error);
            sent(&responses, &[OLD_ACCESS]).await;
            assert!(fs::read(&path).ok() == before);
            assert_eq!(path.try_exists().unwrap(), before.is_some());
        }
        r.no_requests().await;
    }

    async fn retry_dropped(provider: &dyn Provider, retries: u32) {
        let clock = FakeClock::new();
        let policy = RetryPolicy {
            max_backoff_attempts: retries,
            ..RetryPolicy::default()
        };
        let mut attempts = 0;
        let error = with_retries(
            &policy,
            &clock,
            |error, attempt| {
                attempts += 1;
                assert_eq!(attempt, attempts);
                assert_eq!(error.class, ErrorClass::Dropped);
                assert_eq!(retry_action(&error.class), RetryAction::Backoff);
                ControlFlow::Continue(())
            },
            || complete(provider),
        )
        .await
        .unwrap_err();
        assert_eq!(error.class, ErrorClass::Dropped);
        assert_eq!(attempts, retries + 1);
        assert_eq!(clock.sleeps().len(), retries as usize);
    }

    #[tokio::test]
    async fn a_refresh_that_keeps_failing_is_retried_as_dropped() {
        let r = Rig::start(EXPIRED).await;
        let responses = FakeResponses::start().await;
        let provider = r.provider(&responses);
        r.fake
            .token_answers(vec![ResponseTemplate::new(500); 4])
            .await;
        let error = provider.stream(&request()).await.err().unwrap();
        assert_eq!(error.class, ErrorClass::Dropped);
        assert_eq!(r.refreshes().await, 1);
        retry_dropped(provider.as_ref(), 2).await;
        assert_eq!(r.refreshes().await, 4);
        assert!(responses.bodies().await.is_empty());
    }

    #[tokio::test]
    async fn retries_after_a_failed_replace_send_only_one_responses_request() {
        let r = Rig::start(IN_DATE).await;
        let responses = FakeResponses::start().await;
        let provider = r.provider(&responses);
        responses.answers(vec![ResponseTemplate::new(401); 4]).await;
        r.fake
            .token_answers(vec![ResponseTemplate::new(500); 4])
            .await;
        let before = r.bytes();
        retry_dropped(provider.as_ref(), 3).await;
        assert_eq!(r.refreshes().await, 4);
        sent(&responses, &[OLD_ACCESS]).await;
        assert!(r.bytes() == before);
    }

    #[tokio::test]
    async fn the_lead_and_a_sidekick_share_one_source() {
        let r = Rig::start(DUE).await;
        let responses = FakeResponses::start().await;
        responses.answers(vec![FakeResponses::completed(); 2]).await;
        r.fake
            .token_answer_delayed(Duration::from_millis(200), r.grant())
            .await;
        let providers = Providers::new().with(r.provider(&responses)).map(|inner| {
            Arc::new(ScanningProvider {
                inner,
                scanner: r.scanner.clone(),
            })
        });
        let lead = providers.get(ProviderId::OpenAi).unwrap();
        let sidekick = providers.get(ProviderId::OpenAi).unwrap();
        let (a, b) = tokio::join!(complete(lead.as_ref()), complete(sidekick.as_ref()));
        a.unwrap();
        b.unwrap();
        assert_eq!(r.refreshes().await, 1);
        sent(&responses, &[ACCESS, ACCESS]).await;
    }

    #[tokio::test]
    async fn plan_access_is_not_built_while_a_base_url_is_set() {
        let dir = tempfile::tempdir().unwrap();
        let scanner = Arc::new(Scanner::empty());
        let build = |set| plan_openai(dir.path(), &scanner, SUB, set);
        let error = build(true).err().unwrap();
        assert!(matches!(error, PlanBuildError::BaseUrlSet));
        assert_eq!(
            error.to_string(),
            "providers.openai.baseUrl is set, and a ChatGPT plan request goes only to \
             https://api.openai.com. Remove the setting."
        );
        let (provider, _) = build(false).unwrap();
        assert_eq!(provider.id(), ProviderId::OpenAi);
        assert!(fs::read_dir(dir.path()).unwrap().next().is_none());
    }

    #[tokio::test]
    async fn plan_access_is_built_on_the_launch_scanner() {
        let dir = tempfile::tempdir().unwrap();
        let scanner = Arc::new(Scanner::empty());
        let (_, source) = plan_openai(dir.path(), &scanner, SUB, false).unwrap();
        store::lock(dir.path())
            .unwrap()
            .write(&signed_in(IN_DATE))
            .unwrap();
        // In date, so nothing is sent to the real issuer.
        token(source.current().await, OLD_ACCESS);
        for stored in [OLD_ACCESS, OLD_REFRESH] {
            assert!(!scanner.known_hits(stored).is_empty());
        }
    }

    #[tokio::test]
    async fn no_plan_error_or_stop_can_print_a_token() {
        let r = Rig::start(DUE).await;
        let responses = FakeResponses::start().await;
        responses.answers(vec![FakeResponses::completed()]).await;
        r.fake.token_answers(vec![r.grant()]).await;
        complete(r.provider(&responses).as_ref()).await.unwrap();
        sent(&responses, &[ACCESS]).await;
        r.write(&signed_out());
        let stop = r.source.current().await.unwrap_err();
        let cause = r.source.cause().unwrap();
        for error in [PlanBuildError::BaseUrlSet, PlanBuildError::Client] {
            let text = format!(
                "{stop:?} {:?} {cause:?} {error:?} {error}",
                PlanStop::Unavailable
            );
            for secret in [ACCESS, REFRESH, OLD_ACCESS, OLD_REFRESH] {
                assert!(!text.contains(secret));
            }
        }

        let file = include_str!("source.rs");
        let (code, _) = file.split_once("#[cfg(test)]").unwrap();
        assert!(!code.contains("Debug for PlanSource"));
        let (before, _) = code.split_once("pub(crate) struct PlanSource").unwrap();
        assert!(!before.lines().last().unwrap().contains("Debug"));
    }

    #[tokio::test]
    async fn a_refreshed_token_is_redacted_by_the_wrappers_scanner_and_never_sent_in_a_body() {
        let r = Rig::start(DUE).await;
        let responses = FakeResponses::start().await;
        responses.answers(vec![FakeResponses::completed()]).await;
        r.fake.token_answers(vec![r.grant()]).await;
        let provider = r.provider(&responses);
        let mut stream = r.scanner.stream();
        complete(provider.as_ref()).await.unwrap();
        assert_eq!(r.refreshes().await, 1);
        sent(&responses, &[ACCESS]).await;

        let line = format!("before {ACCESS} and {REFRESH} after");
        let expected =
            "before [redacted: chatgpt access token] and [redacted: chatgpt refresh token] after";
        assert_eq!(r.scanner.redact(&line).text, expected);
        let mut bytes = stream.push(line.as_bytes());
        bytes.extend(stream.finish().0);
        assert_eq!(bytes, expected.as_bytes());

        let mut holding = request();
        holding.messages.push(Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: format!("it holds {ACCESS} here"),
                extra: Default::default(),
            }],
        });
        let error = provider.stream(&holding).await.err().unwrap();
        assert_eq!(error.class, ErrorClass::Invalid);
        let message = error.message.to_string();
        assert!(message.contains("chatgpt access token"));
        assert!(!message.contains(ACCESS));
        assert_eq!(responses.bodies().await.len(), 1);
    }

    const WAIT: Duration = Duration::from_secs(5);
    const SHORT: Duration = Duration::from_millis(100);

    async fn refresh_in_flight(
        r: &Rig,
        source: &PlanSource,
        answer: ResponseTemplate,
    ) -> tokio::task::JoinHandle<Result<SecretString, PlanStop>> {
        let arrived = Arc::new(tokio::sync::Notify::new());
        let seen = arrived.clone();
        r.fake
            .token_answer_after(
                move || seen.notify_one(),
                answer.set_delay(Duration::from_millis(300)),
            )
            .await;
        let source = source.clone();
        let caller = tokio::spawn(async move { source.current().await });
        timeout(WAIT, arrived.notified()).await.unwrap();
        caller
    }

    #[tokio::test]
    async fn a_refresh_whose_caller_gave_up_is_finished_before_drain_returns() {
        let r = Rig::start(DUE).await;
        let caller = refresh_in_flight(&r, &r.source, r.grant()).await;
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        assert!(r.source.drain(WAIT).await);
        r.rotated();
    }

    #[tokio::test]
    async fn a_drain_lets_the_refresh_in_flight_finish_and_starts_no_other() {
        let r = Rig::start(DUE).await;
        let before = r.bytes();
        let source = r.with_cool_down(Duration::ZERO);
        let first = refresh_in_flight(&r, &source, ResponseTemplate::new(500)).await;
        let waiter = source.clone();
        let second = tokio::spawn(async move { waiter.current().await });
        // The second call must have passed the outer check before we close.
        timeout(WAIT, async {
            while source.0.tasks.lock().unwrap().handles.len() != 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(source.drain(WAIT).await);
        assert_eq!(r.refreshes().await, 1);
        token(first.await.unwrap(), OLD_ACCESS);
        assert!(matches!(second.await.unwrap(), Err(PlanStop::Unavailable)));
        assert!(r.bytes() == before);
    }

    #[tokio::test]
    async fn a_second_drain_waits_behind_the_first_for_the_same_refresh() {
        let r = Rig::start(DUE).await;
        let caller = refresh_in_flight(&r, &r.source, r.grant()).await;
        let source = r.source.clone();
        let first = tokio::spawn(async move { source.drain(WAIT).await });
        // The first drain has taken the handle and is waiting for it.
        timeout(WAIT, async {
            while !r.source.0.tasks.lock().unwrap().handles.is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(r.source.drain(WAIT).await);
        r.rotated();
        assert!(first.await.unwrap());
        token(caller.await.unwrap(), ACCESS);
    }

    #[tokio::test]
    async fn a_drain_after_a_dropped_one_still_waits_for_the_refresh() {
        let r = Rig::start(DUE).await;
        let caller = refresh_in_flight(&r, &r.source, r.grant()).await;
        let mut first = Box::pin(r.source.drain(WAIT));
        assert!(
            timeout(Duration::from_millis(20), &mut first)
                .await
                .is_err()
        );
        drop(first);
        assert!(r.source.drain(WAIT).await);
        r.rotated();
        token(caller.await.unwrap(), ACCESS);
    }

    async fn fail_rotation_write(r: &Rig) {
        // Obstruct the temporary file after the locked read has cleaned it up.
        let tmp = store::tmp_path(r.dir.path());
        r.fake
            .token_answer_after(move || fs::create_dir(&tmp).unwrap(), r.grant())
            .await;
        assert!(matches!(
            timeout(WAIT, r.source.current()).await.unwrap(),
            Err(PlanStop::Unavailable)
        ));
    }

    #[tokio::test]
    async fn drain_stops_new_refreshes_and_gives_up_at_its_limit() {
        let r = Rig::start(DUE).await;
        assert!(r.source.drain(WAIT).await);
        assert!(matches!(
            r.source.current().await,
            Err(PlanStop::Unavailable)
        ));
        // Refused before any task is started, not by a task that finds it closed.
        assert!(r.source.0.tasks.lock().unwrap().handles.is_empty());
        r.no_requests().await;

        let r = Rig::start(EXPIRED).await;
        // Unlike a fixed response delay, this hold ends only when we release it.
        let (arrived, mut seen) = tokio::sync::mpsc::channel(1);
        let (release, wait) = std::sync::mpsc::channel();
        let wait = std::sync::Mutex::new(wait);
        r.fake
            .revocation_answer_after(
                move || {
                    arrived.try_send(()).unwrap();
                    let _ = wait.lock().unwrap().recv_timeout(WAIT);
                },
                200,
            )
            .await;
        fail_rotation_write(&r).await;
        timeout(WAIT, seen.recv()).await.unwrap().unwrap();
        let start = tokio::time::Instant::now();
        assert!(
            !timeout(Duration::from_secs(1), r.source.drain(SHORT))
                .await
                .unwrap()
        );
        assert!(start.elapsed() >= SHORT);

        // Keep polling the same second drain. Losing the first drain's handles
        // would let it finish immediately, with the revocation still outstanding.
        let mut second = std::pin::pin!(r.source.drain(WAIT));
        assert!(
            timeout(Duration::from_millis(300), &mut second)
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout_at(start + Duration::from_secs(2), &mut second)
                .await
                .is_err()
        );
        release.send(()).unwrap();
        assert!(second.await);
        let forms = r.fake.revocation_bodies().await;
        assert_eq!(forms.len(), 1);
        assert!(forms[0].iter().any(|(k, v)| k == "token" && v == REFRESH));
    }

    #[tokio::test]
    async fn a_source_with_nothing_in_flight_drains_at_once() {
        use std::task::{Context, Poll, Waker};

        assert_eq!(DRAIN_WAIT, Duration::from_secs(35));
        assert_eq!(DRAIN_NOTICE, Duration::from_secs(1));
        let r = Rig::start(IN_DATE).await;
        assert_eq!(r.source.0.drain, (DRAIN_WAIT, DRAIN_NOTICE));
        for _ in 0..20 {
            token(r.source.current().await, OLD_ACCESS);
        }
        // Neither an idle source nor a launch without plan access may wait:
        // each drain must finish on its very first poll.
        for plan in [Some(r.source.clone()), None] {
            let mut drain = std::pin::pin!(drain_plan(plan, || panic!("an idle drain waited")));
            assert_eq!(
                drain.as_mut().poll(&mut Context::from_waker(Waker::noop())),
                Poll::Ready(true)
            );
        }
        assert!(r.source.0.tasks.lock().unwrap().handles.is_empty());
        r.no_requests().await;
    }

    #[tokio::test]
    async fn a_drain_that_has_to_wait_says_so_once() {
        let cases = [
            (WAIT, Duration::from_millis(50), true),
            (Duration::from_millis(500), Duration::from_millis(20), false),
        ];
        for (limit, notice, expected) in cases {
            let r = Rig::start(EXPIRED).await;
            let mut arrived = r
                .fake
                .revocation_held(REFRESH, Duration::from_secs(2))
                .await;
            fail_rotation_write(&r).await;
            timeout(WAIT, arrived.recv()).await.unwrap().unwrap();
            let mut notices = 0;
            let start = Instant::now();
            let done = drain_noting(r.source.clone(), limit, notice, || {
                assert!(start.elapsed() >= notice);
                notices += 1;
            })
            .await;
            assert_eq!(done, expected);
            assert_eq!(notices, 1);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_the_selected_launch_builds_plan_access() {
        let local = Local::new().await;
        let (run, _) = local
            .run(&["--no-delegate", "--model", MODEL], None)
            .await
            .unwrap();
        let source = run.plan.unwrap();
        let hooks = super::plan_hooks(&source, run.openai_key);
        assert!(hooks.has_key());
        let opened = local.opened.lock().unwrap().take().unwrap();
        assert!(Arc::ptr_eq(&source.0, &opened.source.0));
        local.r.write(&signed_out());
        assert!(matches!(
            opened.source.current().await,
            Err(PlanStop::SignInEnded)
        ));
        assert_eq!((hooks.cause)(), Some(fusor_tui::SignInCause::NotSignedIn));
        assert!(source.drain(WAIT).await);

        // Every line outside this module that names it or reads the launch
        // field. A new one must be added here deliberately.
        const MENTIONS: [(&str, &str); 7] = [
            (
                "access.rs",
                "let backend: Arc<dyn Backend> = Arc::new(crate::chatgpt::bridge::Bridge);",
            ),
            ("headless.rs", "let plan = launch.plan.clone();"),
            (
                "headless.rs",
                "use crate::chatgpt::source::{DRAIN_WAIT, PlanSource, drain_plan};",
            ),
            ("launch.rs", "use crate::chatgpt::source::PlanSource;"),
            (
                "login.rs",
                "pub client: crate::chatgpt::issuer::IssuerClient,",
            ),
            (
                "tui_cmd.rs",
                ".map(|s| crate::chatgpt::source::plan_hooks(s, launch.openai_key.clone()));",
            ),
            ("tui_cmd.rs", "let plan = launch.plan.clone();"),
        ];
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut dirs = vec![src.clone()];
        let mut files = std::collections::BTreeMap::new();
        let mut mentions = Vec::new();
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if entry.file_type().unwrap().is_dir() {
                    if path != src.join("chatgpt") {
                        dirs.push(path);
                    }
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    // A comment is not code: it can neither build nor satisfy.
                    let code: Vec<String> = fs::read_to_string(&path)
                        .unwrap()
                        .lines()
                        .map(str::trim)
                        .filter(|line| !line.starts_with("//"))
                        .map(str::to_owned)
                        .collect();
                    let file = path
                        .strip_prefix(&src)
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .to_owned();
                    for line in &code {
                        for name in ["plan_openai", "OpenAiProvider::plan", "PlanSource::new"] {
                            assert!(!line.contains(name), "{file} contains {name}");
                        }
                        // The field itself, not a longer name such as `.plan_ref`.
                        let field = line.split(".plan").skip(1).any(|rest| {
                            !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_')
                        });
                        if line.contains("chatgpt::") || field {
                            mentions.push((file.clone(), line.clone()));
                        }
                    }
                    files.insert(file, code);
                }
            }
        }
        for file in [
            "launch.rs",
            "headless.rs",
            "tui_cmd.rs",
            "setup.rs",
            "main.rs",
        ] {
            assert!(files.contains_key(file), "missed {file}");
        }
        mentions.sort();
        let mentions: Vec<(&str, &str)> = mentions
            .iter()
            .map(|(file, line)| (file.as_str(), line.as_str()))
            .collect();
        assert_eq!(mentions, MENTIONS);
        // One path from a personal selection to the checked client and its source.
        let code = |file: &str| files[file].join("").split_whitespace().collect::<String>();
        let launch = code("launch.rs");
        let (launch, _) = launch.split_once("pub(crate)modtests{").unwrap();
        let access = code("access.rs");
        let (access, _) = access
            .split_once("#[cfg(test)]pub(crate)modtests{")
            .unwrap();
        for forbidden in ["env::", "var(", "var_os(", ".env."] {
            assert!(
                !access.contains(forbidden),
                "access.rs contains {forbidden}"
            );
        }
        let (_, selection) = access.split_once("fnwith_backend(").unwrap();
        let (_, body) = selection.split_once('{').unwrap();
        assert!(body.starts_with(concat!(
            r#"letbackend=backend.ok_or("NoOpenAIaccessbackendinstalled.")?;"#,
            "select(flag,home,backend.snapshot(&paths.fusor_dir,scanner),",
            "keys.get(ProviderId::OpenAi).is_some(),).map_err(|e|e.message(paths))}"
        )));
        let all = files.keys().map(|file| code(file)).collect::<String>();
        // One definition and one caller of the in-process entry point.
        // Count unqualified calls as well as calls through the login module.
        assert_eq!(all.matches("at_start(").count(), 2);
        assert!(launch.contains("login::at_start(args,ctx,self.input"));
        let login = code("login.rs");
        let (production, tests) = login.split_once("#[cfg(test)]pub(crate)modtests{").unwrap();
        assert!(production.contains("fnat_start("));
        assert!(tests.contains("pubclient:crate::chatgpt::issuer::IssuerClient,"));
        // LoginArgs can start a sign-in without naming the chatgpt module.
        assert_eq!(all.matches(".sign_in(").count(), 1);
        assert!(code("login.rs").contains(concat!(
            "args.sign_in(command,can_ask(),present_",
            "login_page,async|lines|{confirm_with(lines,input).await})"
        )));
        assert_eq!(all.matches("::sign_in(").count(), 0);
        assert!(code("login.rs").contains(concat!(
            "pub(crate)structLoginContext<'a>{",
            "pubpaths:&'aConfigPaths,pubhome:OpenAiSettings,",
            "pubhas_key:bool,pubscanner:Arc<Scanner>,}"
        )));
        // Setup also verifies the proposed models against the selected
        // plan before offering to save them. Both use the same access gate.
        assert_eq!(all.matches(".open_checked(").count(), 2);
        let setup = code("setup.rs");
        assert!(
            setup.contains("selection.open_checked(backend.as_ref(),&paths.fusor_dir,&scanner)")
        );
        assert!(launch.contains("selection.open_checked(backend,&paths.fusor_dir,&access.1)"));
        assert!(launch.contains("selection.launch_sub().is_some()"));
        assert!(launch.contains("args.openai_auth,settings.openai_settings(),"));
        assert!(access.contains("letsub=self.launch_sub()?;"));
        assert!(access.contains("backend.open_plan(dir,scanner,sub,self.base_url_set)"));
        assert_eq!(all.matches(".open_plan(").count(), 2);
        assert!(
            code("signin_rig.rs").contains("self.inner.open_plan(dir,scanner,sub,base_url_set)?")
        );
        assert_eq!(launch.matches("plan:source,").count(), 1);
        assert!(!launch.contains("plan:None") && !launch.contains("plan:Some"));
        assert!(!files["launch.rs"].iter().any(|line| line == "plan,"));
        assert!(launch.contains("letsource=opened.map(|o|o.source.clone());"));
        assert!(launch.contains("keys.without_openai()"));
        let insert = "providers.with(opened.provider.clone())";
        assert_eq!(launch.matches(insert).count(), 1);
        let gate = r#"#[cfg(all(feature="test-rig",debug_assertions))]modsignin_rig;"#;
        assert!(code("main.rs").contains(gate));
        assert!(
            !all.replace(&code("signin_rig.rs"), "")
                .contains("FUSOR_RIG_SIGNIN")
        );
        // Include tests in this walk, but skip longer names ending in _key_provider.
        let calls = all
            .match_indices("key_provider(")
            .filter(|(i, _)| !all[..*i].ends_with('_'));
        assert_eq!(calls.count(), 2);
        let mut auth = String::new();
        for entry in fs::read_dir(src.join("chatgpt")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("fake.rs") {
                let file = fs::read_to_string(path).unwrap();
                auth.push_str(file.split("#[cfg(test)]").next().unwrap());
            }
        }
        assert_eq!(auth.matches("plan_openai(").count(), 2);
        assert_eq!(auth.matches("PlanSource::new(").count(), 1);
        assert_eq!(auth.matches("OpenAiProvider::plan").count(), 1);
        let auth: String = auth
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .flat_map(str::split_whitespace)
            .collect();
        assert_eq!(auth.matches(".sign_in(").count(), 1);
        assert_eq!(auth.matches("at_start(").count(), 0);
        assert!(auth.contains(concat!(
            "self.sign_in(&command,login::can_ask(),login::present_",
            "login_page,login::confirm,)"
        )));
        // The caller gets the verified subject and open store, never tokens or the email.
        assert!(auth.contains(concat!(
            "pub(crate)structLoginSuccess{",
            "pub_sub:String,pub_store:SessionStore,pubplan_usage:bool,",
            "old_tokens_revoked:Option<bool>,home:OpenAiSettings,has_key:bool,}"
        )));
        for cmd in ["Login", "Logout"] {
            assert!(code("main.rs").contains(&format!("Some(Command::{cmd}(args))=>args.run(),")));
        }
    }
}
