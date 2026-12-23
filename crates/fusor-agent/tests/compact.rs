//! Compaction: the lead summarizes its history at a threshold and on a context overflow,
//! driven by a scripted provider.

use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use fusor_agent::{
    COMPACT_INSTRUCTION, Compactor, DenyAll, FakeProvider, HeldProvider, Inbox, LeadConfig,
    LeadEvent, LiveEvent, ModelSwitch, Pause, SafePoint, ScriptedTurn, Session, SessionDeps,
    SpendMeter, SwitchDrop, SwitchRequest, TurnInterrupt, TurnOutcome, compact_at,
    rebuild_requests, size,
};
use fusor_config::{ConfigPaths, OnDemand, StdFs};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
use fusor_protocol::{
    AgentRole, CacheIntent, CacheTier, CompactionDisposition, CompactionReason, ContentBlock,
    Effort, ErrorClass, LogEvent, Message, ModelRef, ProviderId, Role, StopReason, Usage,
};
use fusor_provider::prefix::prefix_bytes;
use fusor_provider::pricing::{ModelPrice, PriceTable, Rates, turn_cost};
use fusor_provider::retry::{Clock, FakeClock, RetryPolicy};
use fusor_provider::{Destination, ModelRequest, Provider, ProviderError, StreamEvent, openrouter};
use fusor_store::{SessionId, SessionStore};
use fusor_tools::{ProcessGroups, ToolRegistry};
use futures::stream::BoxStream;
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[path = "compact/matrix.rs"]
mod matrix;

const MODEL: &str = "claude-opus-5-5";
const OTHER: &str = "claude-sonnet-5-5";
const NO_WINDOW: &str = "claude-haiku-5-5";
const WINDOW: u64 = 200_000;

fn model(name: &str) -> ModelRef {
    ModelRef {
        provider: ProviderId::Anthropic,
        model: name.into(),
    }
}

fn change(to: &str, at: Option<u64>) -> SwitchRequest {
    SwitchRequest::new(model(to), CacheIntent::Short, at)
}

/// The threshold every threshold test sets: a turn whose prompt holds this many tokens
/// compacts at the next safe point.
const AT: u64 = 1_000;

struct Env {
    _tmp: TempDir,
    base: PathBuf,
    root: PathBuf,
    store: Arc<SessionStore>,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let root = base.join("project");
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(base.join("home")).unwrap();
    fs::write(root.join("f.txt"), "content\n").unwrap();
    let store = Arc::new(SessionStore::open(&base.join("fusor")).unwrap());
    Env {
        _tmp: tmp,
        base,
        root,
        store,
    }
}

fn prices() -> PriceTable {
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let mut models = BTreeMap::new();
    models.insert(
        MODEL.to_owned(),
        ModelPrice {
            base: Rates {
                input: d("5"),
                output: d("25"),
                cache_read: d("0.5"),
                cache_write: [(CacheTier::M5, d("6.25")), (CacheTier::H1, d("10"))].into(),
            },
            long_prompt: None,
            context_window: Some(1_000_000),
        },
    );
    for (name, window) in [(OTHER, Some(WINDOW)), (NO_WINDOW, None)] {
        let mut price = models[MODEL].clone();
        price.context_window = window;
        // A different rate, so a turn charged at the wrong model's price shows in the spend.
        if name == OTHER {
            price.base.input = d("3");
            price.base.output = d("15");
        }
        models.insert(name.into(), price);
    }
    models.insert(openai().to_string(), models[OTHER].clone());
    PriceTable {
        as_of: fusor_protocol::timestamp::parse_date("2026-11-01").unwrap(),
        source: "test".into(),
        models,
    }
}

fn cfg(compact_at: Option<u64>) -> LeadConfig {
    LeadConfig {
        model: ModelRef {
            provider: ProviderId::Anthropic,
            model: MODEL.into(),
        },
        effort: Effort::Medium,
        max_tokens: LeadConfig::DEFAULT_MAX_TOKENS,
        cache_intent: CacheIntent::Long,
        max_turns: None,
        budget_usd: None,
        retry: RetryPolicy::default(),
        cap_chars: 30_000,
        final_tool: None,
        role: AgentRole::Lead,
        delegation: false,
        compact_at,
        compact_background: true,
    }
}

/// Re-injects one fixed text block.
struct Fixed(&'static str);

impl Compactor for Fixed {
    fn reinject(&self) -> Result<Vec<ContentBlock>, String> {
        Ok(vec![text(self.0)])
    }
}

/// Cannot build its blocks, as when the journal cannot be read.
struct Unreadable;

impl Compactor for Unreadable {
    fn reinject(&self) -> Result<Vec<ContentBlock>, String> {
        Err("the journal cannot be read".into())
    }
}

struct Opts {
    background: bool,
    after_first: Option<SwitchRequest>,
    compact_at: Option<u64>,
    compactor: Option<Arc<dyn Compactor>>,
    on_demand: Option<OnDemand>,
    live: Option<mpsc::UnboundedSender<LiveEvent>>,
    inbox: Option<Arc<dyn Inbox>>,
    interrupt: Option<Arc<TurnInterrupt>>,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            background: true,
            after_first: None,
            compact_at: Some(AT),
            compactor: None,
            on_demand: None,
            live: None,
            inbox: None,
            interrupt: None,
        }
    }
}

/// Run an action once, after the first tool round and before its results are flushed.
#[derive(Default)]
struct AtSafePoint(Mutex<Option<Box<dyn FnOnce() + Send>>>);

#[async_trait]
impl Inbox for AtSafePoint {
    async fn at_safe_point(&self) -> SafePoint {
        if let Some(action) = self.0.lock().unwrap().take() {
            action();
        }
        SafePoint::default()
    }

    async fn wait(&self, why: Pause, _cancel: &CancellationToken) -> Option<Vec<LeadEvent>> {
        (why == Pause::Interrupted).then(|| vec![LeadEvent::human("go on")])
    }
}

/// An inbox whose waits return the scripted answers in order, then `None`.
struct Waits(Mutex<VecDeque<Option<Vec<LeadEvent>>>>);

#[async_trait]
impl Inbox for Waits {
    async fn at_safe_point(&self) -> SafePoint {
        SafePoint::default()
    }

    async fn wait(&self, _why: Pause, _cancel: &CancellationToken) -> Option<Vec<LeadEvent>> {
        self.0.lock().unwrap().pop_front().flatten()
    }
}

fn session(
    e: &Env,
    script: Vec<Result<ScriptedTurn, ProviderError>>,
    o: Opts,
) -> (Session, Arc<FakeProvider>) {
    let fake = Arc::new(FakeProvider::new(script));
    (session_on(e, fake.clone(), o), fake)
}

fn session_on(e: &Env, provider: Arc<dyn Provider>, mut o: Opts) -> Session {
    let point = Arc::new(AtSafePoint::default());
    if o.after_first.is_some() {
        assert!(o.inbox.is_none());
        o.inbox = Some(point.clone());
    }
    let after_first = o.after_first.take();
    let mut config = cfg(o.compact_at);
    config.compact_background = o.background;
    let s = Session::new(session_deps(e, provider, o), config).unwrap();
    if let Some(request) = after_first {
        let switch = s.model_switch();
        let store = e.store.clone();
        let id = *s.id();
        *point.0.lock().unwrap() = Some(Box::new(move || {
            switch.request(request).unwrap();
            assert!(switches(&events(&store, &id)).is_empty());
        }));
    }
    s
}

fn session_deps(e: &Env, provider: Arc<dyn Provider>, o: Opts) -> SessionDeps {
    SessionDeps {
        provider,
        tools: ToolRegistry::m0_default(),
        policy: Policy::new(
            PermissionMode::Default,
            true,
            &e.root,
            &e.base.join("home"),
            &e.base.join("fusor"),
        ),
        store: e.store.clone(),
        prices: prices(),
        instructions: vec![],
        on_demand: o.on_demand,
        groups: Arc::new(ProcessGroups::new()),
        clock: Arc::new(FakeClock::new()),
        cwd: e.root.clone(),
        project_root: e.root.clone(),
        session: None,
        approver: Arc::new(DenyAll),
        overlay: Arc::new(PolicyOverlay::new()),
        inbox: o.inbox,
        meter: Arc::new(SpendMeter::new(None, None)),
        task: None,
        parent_env: None,
        timeout_cap: None,
        system: None,
        stored: None,
        nonces: None,
        on_demand_fs: None,
        task_mark: None,
        scanner: None,
        live: o.live,
        compactor: o.compactor,
        interrupt: o.interrupt,
    }
}

fn paths(e: &Env) -> ConfigPaths {
    ConfigPaths {
        home: e.base.join("home"),
        claude_dir: e.base.join("home/.claude"),
        fusor_dir: e.base.join("fusor"),
        managed_dir: None,
        cwd: e.root.clone(),
        project_root: e.root.clone(),
        tasks_dir: e.base.join("tasks"),
    }
}

/// On-demand instructions for the project, which load a nested `CLAUDE.md` on a read below it.
fn on_demand(e: &Env) -> OnDemand {
    OnDemand::new(&paths(e), &[], &StdFs::new(&BTreeMap::new()))
}

fn text(s: &str) -> ContentBlock {
    ContentBlock::Text {
        text: s.into(),
        extra: Map::new(),
    }
}

fn tool_use(id: &str, name: &str, input: Value) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
        extra: Map::new(),
    }
}

fn usage(input: u64, output: u64) -> Usage {
    Usage {
        input,
        output,
        ..Usage::default()
    }
}

fn turn(
    blocks: Vec<ContentBlock>,
    stop: StopReason,
    u: Usage,
) -> Result<ScriptedTurn, ProviderError> {
    Ok(ScriptedTurn {
        message: Message {
            role: Role::Assistant,
            content: blocks,
        },
        usage: u,
        stop,
    })
}

/// A Read of `path` whose prompt held `prompt` tokens.
fn read(id: &str, path: &str, prompt: u64) -> Result<ScriptedTurn, ProviderError> {
    turn(
        vec![tool_use(id, "Read", json!({"file_path": path}))],
        StopReason::ToolUse,
        usage(prompt, 10),
    )
}

fn end(s: &str) -> Result<ScriptedTurn, ProviderError> {
    turn(vec![text(s)], StopReason::EndTurn, usage(100, 10))
}

/// A summary reply: `s` from a prompt of `prompt` tokens, with `output` output tokens.
fn summary(s: &str, prompt: u64, output: u64) -> Result<ScriptedTurn, ProviderError> {
    turn(vec![text(s)], StopReason::EndTurn, usage(prompt, output))
}

fn err(class: ErrorClass) -> Result<ScriptedTurn, ProviderError> {
    Err(ProviderError {
        class,
        status: None,
        message: "scripted failure".into(),
        usage: None,
    })
}

fn events(store: &SessionStore, id: &SessionId) -> Vec<LogEvent> {
    store
        .read_log(id)
        .unwrap()
        .into_iter()
        .map(|r| r.event)
        .collect()
}

fn instruction() -> Message {
    Message {
        role: Role::User,
        content: vec![text(COMPACT_INSTRUCTION)],
    }
}

fn texts(m: &Message) -> Vec<&str> {
    m.content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn started(ev: &[LogEvent]) -> Vec<(CompactionReason, u32)> {
    ev.iter()
        .filter_map(|e| match e {
            LogEvent::CompactionStarted {
                reason, messages, ..
            } => Some((*reason, *messages)),
            _ => None,
        })
        .collect()
}

fn closed(events: &[LogEvent]) -> Vec<CompactionDisposition> {
    events
        .iter()
        .filter_map(|event| match event {
            LogEvent::CompactionClosed { disposition, .. } => Some(*disposition),
            _ => None,
        })
        .collect()
}

fn replaced(ev: &[LogEvent]) -> Vec<(u32, Message)> {
    ev.iter()
        .filter_map(|e| match e {
            LogEvent::HistoryReplaced {
                messages, message, ..
            } => Some((*messages, message.clone())),
            _ => None,
        })
        .collect()
}

fn completed(s: &str) -> TurnOutcome {
    TurnOutcome::Completed { text: s.into() }
}

fn switches(log: &[LogEvent]) -> Vec<(&str, &str)> {
    log.iter()
        .filter_map(|event| match event {
            LogEvent::ModelSwitch { from, to, .. } => {
                Some((from.as_ref().unwrap().model.as_str(), to.model.as_str()))
            }
            _ => None,
        })
        .collect()
}

fn live_events(rx: &mut mpsc::UnboundedReceiver<LiveEvent>) -> Vec<LiveEvent> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

#[tokio::test]
async fn a_switch_writes_one_model_switch_record_when_it_takes_effect() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let estimate = Decimal::new(42, 2);
    let (mut s, fake) = session(
        &e,
        vec![read("r1", "f.txt", 100), end("done")],
        Opts {
            after_first: Some(SwitchRequest {
                profile: Some("work".into()),
                confirmed: true,
                estimate_usd: Some(estimate),
                ..change(OTHER, None)
            }),
            live: Some(tx),
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].model, MODEL);
    assert_eq!(reqs[1].model, OTHER);
    assert_eq!(reqs[1].cache_intent, CacheIntent::Short);
    let added = &reqs[1].messages[reqs[0].messages.len()..];
    let log = events(&e.store, s.id());
    let turns: Vec<_> = log
        .iter()
        .filter(|event| {
            matches!(
                event,
                LogEvent::ModelTurn { .. } | LogEvent::ModelSwitch { .. }
            )
        })
        .collect();
    assert!(matches!(
        turns.as_slice(),
        [
            LogEvent::ModelTurn { .. },
            LogEvent::ModelSwitch { .. },
            LogEvent::ModelTurn { .. }
        ]
    ));
    assert_eq!(
        turns[1],
        &LogEvent::ModelSwitch {
            role: AgentRole::Lead,
            from: Some(model(MODEL)),
            to: model(OTHER),
            fusion: None,
            profile: Some("work".into()),
            prompt_tokens: 100 + size::tokens(size::message_bytes(added)),
            estimate_usd: Some(estimate),
            confirmed: true,
        }
    );
    assert!(live_events(&mut rx).contains(&LiveEvent::ModelSwitched {
        from: model(MODEL),
        to: model(OTHER),
        undone: None,
    }));
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
}

const OPUS: &str = "anthropic/claude-opus-5.5";
const HAIKU: &str = "anthropic/claude-haiku-5.5";
const LUNA: &str = "openai/gpt-6-luna";

fn upstream(id: &str) -> ModelRef {
    ModelRef {
        provider: ProviderId::OpenRouter,
        model: id.into(),
    }
}

/// A change a person confirmed, as the chat's warning has them do for another upstream.
fn routed_change(id: &str) -> SwitchRequest {
    SwitchRequest {
        confirmed: true,
        ..SwitchRequest::new(upstream(id), CacheIntent::Long, None)
    }
}

fn routed_session(
    e: &Env,
    script: Vec<Result<ScriptedTurn, ProviderError>>,
    inbox: Option<Arc<dyn Inbox>>,
) -> (Session, Arc<FakeProvider>) {
    routed_with(
        e,
        script,
        Opts {
            inbox,
            ..Opts::default()
        },
    )
}

fn routed_with(
    e: &Env,
    script: Vec<Result<ScriptedTurn, ProviderError>>,
    o: Opts,
) -> (Session, Arc<FakeProvider>) {
    use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};

    let fake = Arc::new(FakeProvider::new(script).with_id(ProviderId::OpenRouter));
    let mut deps = session_deps(e, fake.clone(), o);
    let bundled = load_price_table(BUILTIN_PRICES, None).unwrap();
    for id in [OPUS, HAIKU, LUNA] {
        let key = upstream(id).to_string();
        deps.prices
            .models
            .insert(key.clone(), bundled.models[&key].clone());
    }
    let mut config = cfg(None);
    config.model = upstream(OPUS);
    (Session::new(deps, config).unwrap(), fake)
}

/// Act at successive safe points and start a second turn after the first ends. An
/// interrupt is answered with what the person does then, and their "go on".
#[derive(Default)]
struct TwoTurns {
    actions: Mutex<VecDeque<Box<dyn FnOnce() + Send>>>,
    /// What each safe point brings, in order; nothing once they run out.
    brings: Mutex<VecDeque<Vec<LeadEvent>>>,
    /// Run once, before each tool call.
    before_call: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    interrupted: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    sent: std::sync::atomic::AtomicBool,
}

impl TwoTurns {
    fn then(&self, action: impl FnOnce() + Send + 'static) {
        self.actions.lock().unwrap().push_back(Box::new(action));
    }

    fn bring(&self, events: Vec<LeadEvent>) {
        self.brings.lock().unwrap().push_back(events);
    }

    fn when_interrupted(&self, action: impl FnOnce() + Send + 'static) {
        *self.interrupted.lock().unwrap() = Some(Box::new(action));
    }
}

#[async_trait]
impl Inbox for TwoTurns {
    async fn at_safe_point(&self) -> SafePoint {
        if let Some(action) = self.actions.lock().unwrap().pop_front() {
            action();
        }
        SafePoint {
            events: self.brings.lock().unwrap().pop_front().unwrap_or_default(),
            deadline: false,
        }
    }

    async fn before_call(&self) {
        if let Some(action) = self.before_call.lock().unwrap().take() {
            action();
        }
    }

    async fn wait(&self, why: Pause, _: &CancellationToken) -> Option<Vec<LeadEvent>> {
        if why == Pause::Interrupted {
            let action = self.interrupted.lock().unwrap().take();
            action.expect("one interrupt")();
            return Some(vec![LeadEvent::human("go on")]);
        }
        assert_eq!(why, Pause::EndTurn);
        (!self.sent.swap(true, std::sync::atomic::Ordering::Relaxed))
            .then(|| vec![LeadEvent::human("next")])
    }
}

/// The cache tier each request was logged with, in order.
fn tiers(log: &[LogEvent]) -> Vec<CacheTier> {
    log.iter()
        .filter_map(|event| match event {
            LogEvent::ModelTurn { request, .. } => Some(request.cache_tier),
            _ => None,
        })
        .collect()
}

fn has_result(m: &Message) -> bool {
    m.content
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolResult { .. }))
}

const GPT: &str = "gpt-6-luna";

fn openai() -> ModelRef {
    ModelRef {
        provider: ProviderId::OpenAi,
        model: GPT.into(),
    }
}

fn openai_fake(reply: Result<ScriptedTurn, ProviderError>) -> Arc<FakeProvider> {
    Arc::new(FakeProvider::new(vec![reply]).with_id(ProviderId::OpenAi))
}

/// A change a person confirmed: the session drops one to another destination otherwise.
fn to_openai(fake: Arc<FakeProvider>) -> SwitchRequest {
    SwitchRequest {
        provider: Some(fake),
        confirmed: true,
        ..SwitchRequest::new(openai(), CacheIntent::Short, None)
    }
}

fn invalid() -> Result<ScriptedTurn, ProviderError> {
    refusal(ErrorClass::Invalid, 400)
}

/// A provider's answer of `status`, classified as `class`.
fn refusal(class: ErrorClass, status: u16) -> Result<ScriptedTurn, ProviderError> {
    Err(ProviderError {
        class,
        status: Some(status),
        message: "private refusal text".into(),
        usage: None,
    })
}

/// Continue on the last lead, as a launch does.
fn resume(e: &Env, s: Session, fake: Arc<FakeProvider>) -> Session {
    let id = *s.id();
    drop(s);
    let mut cfg = cfg(Some(AT));
    for ev in events(&e.store, &id) {
        if let LogEvent::ModelSwitch { to, .. } = ev {
            cfg.model = to;
        }
    }
    let mut deps = session_deps(e, fake, Opts::default());
    deps.session = Some(fusor_agent::CreatedSession::reopen(&e.store, &id).unwrap());
    Session::resume(deps, cfg).unwrap()
}

/// One successful turn, a refused first request at OpenAI, and a resend at Anthropic.
async fn refused_trial(
    e: &Env,
    class: ErrorClass,
    status: u16,
    billed: Option<Usage>,
) -> (Session, Arc<FakeProvider>) {
    let inbox = Arc::new(TwoTurns::default());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (mut s, old) = session(
        e,
        vec![end("one"), end("two")],
        Opts {
            inbox: Some(inbox.clone()),
            live: Some(tx),
            ..Opts::default()
        },
    );
    let new = openai_fake(Err(ProviderError {
        class: class.clone(),
        status: Some(status),
        message: "private refusal text".into(),
        usage: billed,
    }));
    let switch = s.model_switch();
    let request = to_openai(new.clone());
    inbox.then(move || switch.request(request).unwrap());
    let outcome = s.run("go".into(), CancellationToken::new()).await;
    let sent = old.requests();
    assert_eq!(
        outcome,
        completed("two"),
        "Anthropic requests: {}",
        sent.len()
    );
    assert_eq!(sent.len(), 2);
    assert_eq!(new.requests().len(), 1);
    let refused = &new.requests()[0];
    assert_eq!(refused.model, GPT);
    assert_eq!(sent[1].model, MODEL);
    assert_eq!(sent[1].messages, refused.messages);
    assert_eq!(sent[1].origins, refused.origins);
    // No refused attempt left a turn behind: every reply is Anthropic's.
    let opus = Some(Destination::of(&model(MODEL)));
    assert_eq!(sent[1].origins, [None, opus, None]);
    assert_eq!(sent[1].cache_intent, CacheIntent::Long);
    assert_eq!(s.model_switch().waiting(), None);
    let log = events(&e.store, s.id());
    assert_eq!(switches(&log), [(MODEL, GPT), (GPT, MODEL)]);
    let i = log
        .iter()
        .position(|ev| matches!(ev, LogEvent::ProviderError { .. }))
        .unwrap();
    let [
        LogEvent::ModelSwitch {
            from: Some(old_model),
            to,
            ..
        },
        LogEvent::ProviderError {
            class: why,
            model: Some(failed),
            usage,
            ..
        },
        LogEvent::ModelSwitch {
            from: Some(from),
            to: restored,
            ..
        },
    ] = &log[i - 1..=i + 1]
    else {
        panic!("expected a switch, refusal and undo: {log:?}");
    };
    assert_eq!(old_model, &model(MODEL));
    assert_eq!(to, &openai());
    assert_eq!(why, &class);
    assert_eq!(failed, to);
    assert_eq!(*usage, billed);
    assert_eq!(from, to);
    assert_eq!(restored, old_model);
    assert!(live_events(&mut rx).contains(&LiveEvent::ModelSwitched {
        from: openai(),
        to: model(MODEL),
        undone: Some(class),
    }));
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), sent);
    (s, old)
}

#[tokio::test]
async fn a_first_request_refused_as_invalid_goes_back_to_the_old_provider() {
    let e = env();
    let (s, old) = refused_trial(&e, ErrorClass::Invalid, 400, None).await;
    let fake = Arc::new(FakeProvider::new(vec![end("three")]));
    let mut resumed = resume(&e, s, fake.clone());
    assert_eq!(
        resumed.run("again".into(), CancellationToken::new()).await,
        completed("three")
    );
    let mut sent = old.requests();
    let last = &fake.requests()[0];
    let n = sent[1].messages.len();
    assert_eq!(last.messages[..n], sent[1].messages);
    assert_eq!(last.origins[..n], sent[1].origins);
    assert_eq!(texts(&last.messages[n]), ["two"]);
    assert_eq!(last.origins[n], Some(Destination::of(&model(MODEL))));
    sent.push(last.clone());
    assert_eq!(rebuild_requests(&e.store, resumed.id()).unwrap(), sent);
}

async fn across_providers(e: &Env) -> (Session, Vec<ModelRequest>, ModelRequest) {
    let inbox = Arc::new(TwoTurns::default());
    let (mut s, old) = session(
        e,
        vec![read("r", "f.txt", 50), end("one")],
        Opts {
            inbox: Some(inbox.clone()),
            ..Opts::default()
        },
    );
    let new = openai_fake(end("two"));
    let switch = s.model_switch();
    let request = to_openai(new.clone());
    inbox.then(move || switch.request(request).unwrap());
    let (first, second) = (old.clone(), new.clone());
    inbox.then(move || {
        assert_eq!(first.requests().len(), 2);
        assert!(second.requests().is_empty());
    });
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("two")
    );
    let [last] = new.requests().try_into().unwrap();
    (s, old.requests(), last)
}

#[tokio::test]
async fn a_cross_provider_switch_waits_for_the_next_turn() {
    let e = env();
    let (s, mut sent, last) = across_providers(&e).await;
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|r| r.model == MODEL));
    assert_eq!(last.model, GPT);
    assert_eq!(texts(&last.messages[3]), ["one"]);
    let opus = Some(Destination::of(&model(MODEL)));
    assert_eq!(last.origins, [None, opus.clone(), None, opus, None]);
    let log = events(&e.store, s.id());
    let turns: Vec<_> = log
        .iter()
        .filter(|ev| {
            matches!(
                ev,
                LogEvent::ModelTurn { .. } | LogEvent::ModelSwitch { .. }
            )
        })
        .collect();
    assert!(matches!(turns.as_slice(), [
        LogEvent::ModelTurn { .. },
        LogEvent::ModelTurn { .. },
        LogEvent::ModelSwitch { from: Some(old), to, .. },
        LogEvent::ModelTurn { model: id, .. }
    ] if old == &model(MODEL) && to == &openai() && id == GPT));
    sent.push(last);
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), sent);
}

#[tokio::test]
async fn a_request_in_flight_is_answered_and_billed_on_the_old_model() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let held = Arc::new(HeldProvider::new(vec![read("r", "f.txt", 50), end("one")]));
    let new = openai_fake(end("two"));
    let mut s = session_on(
        &e,
        held.clone(),
        Opts {
            inbox: Some(Arc::new(TwoTurns::default())),
            live: Some(tx),
            ..Opts::default()
        },
    );
    let switch = s.model_switch();
    held.release();
    let choose = async {
        while let Some(event) = rx.recv().await {
            if let LiveEvent::TextDelta(delta) = event {
                assert_eq!(delta, "one");
                assert_eq!(held.requests()[1].model, MODEL);
                switch.request(to_openai(new.clone())).unwrap();
                held.release();
                return;
            }
        }
        panic!("no reply in flight");
    };
    let (outcome, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(s.run("go".into(), CancellationToken::new()), choose)
    })
    .await
    .expect("the held reply should be released after its first delta");
    assert_eq!(outcome, completed("two"));
    assert_eq!(texts(&new.requests()[0].messages[3]), ["one"]);
    let rows = prices();
    let costs: Vec<_> = events(&e.store, s.id())
        .into_iter()
        .filter_map(|ev| match ev {
            LogEvent::ModelTurn { cost_usd, .. } => Some(cost_usd),
            _ => None,
        })
        .collect();
    let first = turn_cost(&rows.models[MODEL], &usage(50, 10));
    let second = turn_cost(&rows.models[MODEL], &usage(100, 10));
    let third = turn_cost(rows.require_ref(&openai()).unwrap(), &usage(100, 10));
    assert_eq!(costs, [first, second, third]);
    assert_eq!(s.spend_usd(), first + second + third);
}

fn is_summary(r: &ModelRequest) -> bool {
    r.messages.last() == Some(&instruction())
}

/// Requests as their efforts and message counts.
fn asked(sent: &[ModelRequest]) -> Vec<(Effort, usize)> {
    sent.iter().map(|r| (r.effort, r.messages.len())).collect()
}

/// The effort each logged turn asked for.
fn logged_efforts(e: &Env, s: &Session) -> Vec<Effort> {
    let log = events(&e.store, s.id()).into_iter();
    log.filter_map(|ev| match ev {
        LogEvent::ModelTurn { request, .. } => Some(request.effort),
        _ => None,
    })
    .collect()
}

#[tokio::test]
async fn an_effort_change_during_a_request_leaves_that_request_alone() {
    let e = env();
    // The first attempt fails after the change, and its retry is still the same request.
    let dropped = Err(ProviderError {
        class: ErrorClass::Dropped,
        status: None,
        message: "cut".into(),
        usage: None,
    });
    let held = Arc::new(HeldProvider::indexed(
        vec![dropped, read("r", "f.txt", 50), end("one")],
        vec![],
    ));
    let mut s = session_on(&e, held.clone(), Opts::default());
    let effort = s.effort_switch();
    assert_eq!(effort.get(), Effort::Medium);
    let choose = async {
        held.wait_for(0).await;
        effort.set(Effort::High);
        for i in 0..3 {
            held.wait_for(i).await;
            held.release_at(i);
        }
    };
    let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), choose);
    assert_eq!(outcome, completed("one"));
    assert_eq!(
        asked(&held.requests()),
        [(Effort::Medium, 1), (Effort::Medium, 1), (Effort::High, 3)]
    );
    // The log says what each asked for, so the requests can be rebuilt.
    assert_eq!(logged_efforts(&e, &s), [Effort::Medium, Effort::High]);
    let rebuilt = rebuild_requests(&e.store, s.id()).unwrap();
    assert_eq!(rebuilt, held.requests()[1..]);
}

#[tokio::test]
async fn an_effort_change_keeps_the_prefix_threshold_and_waiting_lead() {
    let e = env();
    let inbox = Arc::new(AtSafePoint::default());
    let (tx, mut rx) = mpsc::unbounded_channel();
    // The second prompt is under the threshold, and the third reaches it.
    let (mut s, fake) = session(
        &e,
        vec![
            read("r1", "f.txt", 50),
            read("r2", "f.txt", AT),
            end("SUMMARY"),
            end("done"),
        ],
        Opts {
            background: false,
            inbox: Some(inbox.clone()),
            live: Some(tx),
            ..Opts::default()
        },
    );
    let (switch, effort) = (s.model_switch(), s.effort_switch());
    let new = openai_fake(end("never"));
    let (waits, set) = (switch.clone(), effort.clone());
    // A lead at another destination waits for the next turn, so it waits through this one.
    *inbox.0.lock().unwrap() = Some(Box::new(move || {
        waits.request(to_openai(new)).unwrap();
        set.set(Effort::Low);
    }));
    let outcome = s.run("go".into(), CancellationToken::new()).await;
    assert_eq!(outcome, completed("done"));
    assert_eq!(switch.waiting(), Some(openai()));
    let sent = fake.requests();
    let efforts: Vec<_> = sent.iter().map(|r| r.effort).collect();
    // The summary is a new request too.
    assert_eq!(
        efforts,
        [Effort::Medium, Effort::Low, Effort::Low, Effort::Low]
    );
    for r in &sent {
        assert_eq!(prefix_bytes(r), prefix_bytes(&sent[0]));
        assert_eq!(r.model, sent[0].model);
        assert_eq!(r.cache_intent, CacheIntent::Long);
        assert_eq!(r.session_key, sent[0].session_key);
        assert_eq!(r.max_tokens, sent[0].max_tokens);
    }
    // One summary, at the launch's threshold, and nothing said of the model.
    let summaries = sent.iter().filter(|r| is_summary(r)).count();
    assert_eq!(summaries, 1);
    assert!(is_summary(&sent[2]));
    while let Ok(ev) = rx.try_recv() {
        let moved = matches!(
            ev,
            LiveEvent::ModelSwitched { .. } | LiveEvent::ModelSwitchDropped { .. }
        );
        assert!(!moved, "{ev:?}");
    }
}

#[tokio::test]
async fn spend_restored_on_resume_equals_live_spend_after_a_cross_provider_switch() {
    let e = env();
    let (s, _, _) = across_providers(&e).await;
    let spend = s.spend_usd();
    let resumed = resume(&e, s, Arc::new(FakeProvider::default()));
    assert_eq!(resumed.spend_usd(), spend);
}

async fn dropped_client(given: bool) {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let inbox = Arc::new(TwoTurns::default());
    let (mut s, old) = session(
        &e,
        vec![end("one"), end("two")],
        Opts {
            live: Some(tx),
            inbox: Some(inbox.clone()),
            ..Opts::default()
        },
    );
    let switch = s.model_switch();
    let request = SwitchRequest {
        provider: given.then_some(old.clone() as Arc<dyn Provider>),
        compact_always: true,
        confirmed: true,
        ..SwitchRequest::new(openai(), CacheIntent::Short, Some(1))
    };
    inbox.then(move || switch.request(request).unwrap());
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("two")
    );
    let sent = old.requests();
    assert_eq!(sent.len(), 2);
    assert!(
        sent.iter()
            .all(|r| r.model == MODEL && r.cache_intent == CacheIntent::Long)
    );
    let log = events(&e.store, s.id());
    assert!(started(&log).is_empty());
    assert!(switches(&log).is_empty());
    assert_eq!(s.model_switch().waiting(), None);
    assert!(live_events(&mut rx).iter().any(|ev| matches!(ev,
        LiveEvent::ModelSwitchDropped { to, kept, size, limit: 0, why: SwitchDrop::NoProvider }
        if to == &openai() && kept == &model(MODEL) && *size >= 100
    )));
}

#[tokio::test]
async fn a_change_with_no_client_for_its_provider_is_dropped() {
    dropped_client(false).await;
}

#[tokio::test]
async fn a_client_of_another_provider_than_the_models_is_refused() {
    dropped_client(true).await;
}

const INVALID: TurnOutcome = TurnOutcome::Failed {
    class: ErrorClass::Invalid,
};

#[tokio::test]
async fn an_invalid_refusal_inside_the_destination_ends_the_run_as_before() {
    let e = env();
    let (mut s, fake) = session(&e, vec![invalid()], Opts::default());
    s.model_switch().request(change(OTHER, None)).unwrap();
    assert_eq!(s.run("go".into(), CancellationToken::new()).await, INVALID);
    assert_eq!(fake.requests().len(), 1);
    assert_eq!(switches(&events(&e.store, s.id())), [(MODEL, OTHER)]);
}

#[tokio::test]
async fn a_first_invalid_refusal_at_another_openrouter_vendor_is_undone() {
    let e = env();
    let (mut s, fake) = routed_session(&e, vec![invalid(), end("back")], None);
    s.model_switch().request(routed_change(LUNA)).unwrap();
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("back")
    );
    let reqs = fake.requests();
    assert_eq!(reqs[0].model, LUNA);
    assert_eq!(reqs[1].model, OPUS);
    assert_eq!(
        switches(&events(&e.store, s.id())),
        [(OPUS, LUNA), (LUNA, OPUS)]
    );
}

#[tokio::test]
async fn a_refusal_the_program_made_is_not_undone() {
    let e = env();
    let inbox = Arc::new(TwoTurns::default());
    let new = openai_fake(err(ErrorClass::Invalid));
    let (mut s, old) = session(
        &e,
        vec![end("one")],
        Opts {
            inbox: Some(inbox.clone()),
            ..Opts::default()
        },
    );
    let switch = s.model_switch();
    let request = to_openai(new.clone());
    inbox.then(move || switch.request(request).unwrap());
    assert_eq!(s.run("go".into(), CancellationToken::new()).await, INVALID);
    assert_eq!(old.requests().len(), 1);
    assert_eq!(new.requests().len(), 1);
    assert_eq!(switches(&events(&e.store, s.id())), [(MODEL, GPT)]);
}

#[tokio::test]
async fn a_second_invalid_refusal_ends_the_run() {
    let e = env();
    let inbox = Arc::new(TwoTurns::default());
    let (mut s, old) = session(
        &e,
        vec![end("one"), invalid()],
        Opts {
            inbox: Some(inbox.clone()),
            ..Opts::default()
        },
    );
    let new = openai_fake(invalid());
    let switch = s.model_switch();
    let request = to_openai(new.clone());
    inbox.then(move || switch.request(request).unwrap());
    assert_eq!(s.run("go".into(), CancellationToken::new()).await, INVALID);
    assert_eq!(old.requests().len(), 2);
    assert_eq!(new.requests().len(), 1);
    assert_eq!(
        switches(&events(&e.store, s.id())),
        [(MODEL, GPT), (GPT, MODEL)]
    );
}

#[tokio::test]
async fn a_first_request_refused_for_the_key_goes_back_to_the_old_provider() {
    refused_trial(&env(), ErrorClass::Auth, 401, None).await;
}

#[tokio::test]
async fn a_first_request_refused_for_no_credit_goes_back_to_the_old_provider() {
    refused_trial(&env(), ErrorClass::CreditsExhausted, 402, None).await;
}

#[tokio::test]
async fn a_first_request_refused_for_the_model_goes_back_to_the_old_provider() {
    refused_trial(&env(), ErrorClass::RetiredModel, 404, None).await;
}

/// The other classes that pause: each would leave the person at a provider that cannot
/// serve them.
#[tokio::test]
async fn every_refusal_the_session_does_not_retry_is_undone() {
    for (class, status) in [
        (ErrorClass::SpendCap, 429),
        (ErrorClass::SignInEnded, 401),
        (ErrorClass::PlanLimit, 429),
    ] {
        refused_trial(&env(), class, status, None).await;
    }
}

#[tokio::test]
async fn a_refusal_the_session_retries_is_retried_at_the_new_provider() {
    for (class, status) in [
        (ErrorClass::Overloaded, 529),
        (ErrorClass::Dropped, 408),
        (
            ErrorClass::RateLimited {
                retry_after: Some(std::time::Duration::from_secs(1)),
            },
            429,
        ),
    ] {
        let e = env();
        let inbox = Arc::new(TwoTurns::default());
        let (mut s, old) = session(
            &e,
            vec![end("one")],
            Opts {
                inbox: Some(inbox.clone()),
                ..Opts::default()
            },
        );
        let new = Arc::new(
            FakeProvider::new(vec![refusal(class.clone(), status), end("two")])
                .with_id(ProviderId::OpenAi),
        );
        let switch = s.model_switch();
        let request = to_openai(new.clone());
        inbox.then(move || switch.request(request).unwrap());
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            completed("two"),
            "{class:?}"
        );
        assert_eq!(old.requests().len(), 1);
        let sent = new.requests();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], sent[1]);
        assert_eq!(switches(&events(&e.store, s.id())), [(MODEL, GPT)]);
    }
}

#[tokio::test]
async fn a_refusal_that_pauses_inside_the_destination_pauses_as_before() {
    for (class, status) in [
        (ErrorClass::Auth, 401),
        (ErrorClass::CreditsExhausted, 402),
        (ErrorClass::RetiredModel, 404),
    ] {
        let e = env();
        let (mut s, fake) = session(&e, vec![refusal(class.clone(), status)], Opts::default());
        s.model_switch().request(change(OTHER, None)).unwrap();
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            TurnOutcome::Paused { class }
        );
        assert_eq!(fake.requests().len(), 1);
        assert_eq!(switches(&events(&e.store, s.id())), [(MODEL, OTHER)]);
    }
}

/// A 2xx answer that is not an event stream is made `Invalid` by the program, with the
/// status it came with. The provider did not refuse the conversation.
#[tokio::test]
async fn an_invalid_answer_with_a_success_status_is_not_undone() {
    let e = env();
    let inbox = Arc::new(TwoTurns::default());
    let new = openai_fake(refusal(ErrorClass::Invalid, 200));
    let (mut s, old) = session(
        &e,
        vec![end("one")],
        Opts {
            inbox: Some(inbox.clone()),
            ..Opts::default()
        },
    );
    let switch = s.model_switch();
    let request = to_openai(new.clone());
    inbox.then(move || switch.request(request).unwrap());
    assert_eq!(s.run("go".into(), CancellationToken::new()).await, INVALID);
    assert_eq!(old.requests().len(), 1);
    assert_eq!(new.requests().len(), 1);
    assert_eq!(switches(&events(&e.store, s.id())), [(MODEL, GPT)]);
}

/// Runs an action when its first request arrives: what a person does while it is in flight.
struct InFlight {
    inner: Arc<FakeProvider>,
    action: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

#[async_trait]
impl Provider for InFlight {
    fn id(&self) -> ProviderId {
        self.inner.id()
    }

    async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let action = self.action.lock().unwrap().take();
        if let Some(action) = action {
            action();
        }
        self.inner.stream(req).await
    }
}

/// Anthropic, then a change to OpenAI. While OpenAI's first request is in flight the
/// person chooses an OpenRouter model. OpenAI refuses and is undone; the resend starts
/// the same turn, so the waiting change takes it. `last` is OpenRouter's answer.
async fn a_change_waiting_through_an_undo(last: Result<ScriptedTurn, ProviderError>) {
    use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};

    let ends_at_anthropic = last.is_err();
    let e = env();
    let inbox = Arc::new(TwoTurns::default());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let old = Arc::new(FakeProvider::new(vec![end("one"), end("back")]));
    let mut deps = session_deps(
        &e,
        old.clone(),
        Opts {
            inbox: Some(inbox.clone()),
            live: Some(tx),
            ..Opts::default()
        },
    );
    let key = upstream(LUNA).to_string();
    let bundled = load_price_table(BUILTIN_PRICES, None).unwrap();
    deps.prices
        .models
        .insert(key.clone(), bundled.models[&key].clone());
    let mut s = Session::new(deps, cfg(Some(AT))).unwrap();

    let router = Arc::new(FakeProvider::new(vec![last]).with_id(ProviderId::OpenRouter));
    let refused = openai_fake(refusal(ErrorClass::Auth, 401));
    let switch = s.model_switch();
    let third = SwitchRequest {
        provider: Some(router.clone()),
        ..routed_change(LUNA)
    };
    let new = Arc::new(InFlight {
        inner: refused.clone(),
        action: Mutex::new(Some(Box::new(move || switch.request(third).unwrap()))),
    });
    let switch = s.model_switch();
    let second = SwitchRequest {
        provider: Some(new),
        confirmed: true,
        ..SwitchRequest::new(openai(), CacheIntent::Short, None)
    };
    inbox.then(move || switch.request(second).unwrap());

    let outcome = s.run("go".into(), CancellationToken::new()).await;
    let (first, at_openai, at_router) = (old.requests(), refused.requests(), router.requests());
    assert_eq!(at_openai.len(), 1);
    assert_eq!(at_router.len(), 1);
    assert_eq!(at_openai[0].model, GPT);
    assert_eq!(at_router[0].model, LUNA);
    // The same request at each hop.
    assert_eq!(at_router[0].messages, at_openai[0].messages);
    assert_eq!(at_router[0].origins, at_openai[0].origins);
    let log = events(&e.store, s.id());
    let mut hops = vec![(MODEL, GPT), (GPT, MODEL), (MODEL, LUNA)];
    let mut shown = vec![
        (model(MODEL), openai(), None),
        (openai(), model(MODEL), Some(ErrorClass::Auth)),
        (model(MODEL), upstream(LUNA), None),
    ];
    let mut answered = vec![first[0].clone()];
    if ends_at_anthropic {
        assert_eq!(outcome, completed("back"));
        assert_eq!(first.len(), 2);
        assert_eq!(first[1].model, MODEL);
        assert_eq!(first[1].messages, at_openai[0].messages);
        assert_eq!(first[1].origins, at_openai[0].origins);
        hops.push((LUNA, MODEL));
        shown.push((upstream(LUNA), model(MODEL), Some(ErrorClass::Invalid)));
        answered.push(first[1].clone());
    } else {
        assert_eq!(outcome, completed("two"));
        assert_eq!(first.len(), 1);
        answered.push(at_router[0].clone());
    }
    assert_eq!(switches(&log), hops);
    let live: Vec<_> = live_events(&mut rx)
        .into_iter()
        .filter_map(|ev| match ev {
            LiveEvent::ModelSwitched { from, to, undone } => Some((from, to, undone)),
            _ => None,
        })
        .collect();
    assert_eq!(live, shown);
    assert_eq!(s.model_switch().waiting(), None);
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), answered);
}

#[tokio::test]
async fn a_change_that_waited_through_an_undo_takes_the_resend() {
    a_change_waiting_through_an_undo(end("two")).await;
}

#[tokio::test]
async fn a_second_refusal_after_a_waiting_change_ends_at_the_first_provider() {
    a_change_waiting_through_an_undo(invalid()).await;
}

fn confirmations(log: &[LogEvent]) -> Vec<bool> {
    log.iter()
        .filter_map(|event| match event {
            LogEvent::ModelSwitch { confirmed, .. } => Some(*confirmed),
            _ => None,
        })
        .collect()
}

fn drops(rx: &mut mpsc::UnboundedReceiver<LiveEvent>) -> Vec<(ModelRef, ModelRef, SwitchDrop)> {
    live_events(rx)
        .into_iter()
        .filter_map(|ev| match ev {
            LiveEvent::ModelSwitchDropped { to, kept, why, .. } => Some((to, kept, why)),
            _ => None,
        })
        .collect()
}

/// Anthropic, then a confirmed change to OpenAI. While OpenAI's first request is in
/// flight the person chooses another OpenAI model: the same destination as the model in
/// use, so the chat asks nothing and the request is not confirmed. OpenAI refuses and is
/// undone. The waiting change would now move the conversation from Anthropic, which
/// nobody was asked about: it is dropped, and the resend is answered at Anthropic.
#[tokio::test]
async fn a_change_that_an_undo_turned_into_a_new_destination_is_dropped_unless_confirmed() {
    for confirmed in [false, true] {
        let e = env();
        let inbox = Arc::new(TwoTurns::default());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let old = Arc::new(FakeProvider::new(vec![end("one"), end("back")]));
        let mut deps = session_deps(
            &e,
            old.clone(),
            Opts {
                inbox: Some(inbox.clone()),
                live: Some(tx),
                ..Opts::default()
            },
        );
        let other = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-x".into(),
        };
        let price = deps.prices.require_ref(&openai()).unwrap().clone();
        deps.prices.models.insert(other.to_string(), price);
        let mut s = Session::new(deps, cfg(Some(AT))).unwrap();

        let refused = openai_fake(refusal(ErrorClass::Auth, 401));
        let later = openai_fake(end("at gpt-x"));
        let switch = s.model_switch();
        let third = SwitchRequest {
            provider: Some(later.clone()),
            confirmed,
            ..SwitchRequest::new(other.clone(), CacheIntent::Short, None)
        };
        let new = Arc::new(InFlight {
            inner: refused.clone(),
            action: Mutex::new(Some(Box::new(move || switch.request(third).unwrap()))),
        });
        let switch = s.model_switch();
        let second = SwitchRequest {
            provider: Some(new),
            confirmed: true,
            ..SwitchRequest::new(openai(), CacheIntent::Short, None)
        };
        inbox.then(move || switch.request(second).unwrap());

        let outcome = s.run("go".into(), CancellationToken::new()).await;
        let log = events(&e.store, s.id());
        assert_eq!(refused.requests().len(), 1);
        assert_eq!(s.model_switch().waiting(), None);
        if confirmed {
            // A person answered for it, so it applies as before.
            assert_eq!(outcome, completed("at gpt-x"));
            assert_eq!(
                switches(&log),
                [(MODEL, GPT), (GPT, MODEL), (MODEL, "gpt-x")]
            );
            assert_eq!(confirmations(&log), [true, false, true]);
            assert_eq!(later.requests().len(), 1);
            assert_eq!(old.requests().len(), 1);
            assert_eq!(drops(&mut rx), []);
            continue;
        }
        assert_eq!(outcome, completed("back"));
        // The first change, confirmed, and the session's own undo. No third.
        assert_eq!(switches(&log), [(MODEL, GPT), (GPT, MODEL)]);
        assert_eq!(confirmations(&log), [true, false]);
        assert!(later.requests().is_empty());
        let sent = old.requests();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1].model, MODEL);
        assert_eq!(sent[1].messages, refused.requests()[0].messages);
        assert_eq!(
            drops(&mut rx),
            [(other, model(MODEL), SwitchDrop::Unconfirmed)]
        );
    }
}

/// With no undo at all: a request to another destination that no person confirmed is
/// dropped where it would apply, and one inside the destination applies as before.
#[tokio::test]
async fn an_unconfirmed_change_applies_only_inside_the_destination() {
    let e = env();
    let inbox = Arc::new(TwoTurns::default());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (mut s, old) = session(
        &e,
        vec![end("one"), end("two")],
        Opts {
            inbox: Some(inbox.clone()),
            live: Some(tx),
            ..Opts::default()
        },
    );
    let new = openai_fake(end("never"));
    let switch = s.model_switch();
    let request = SwitchRequest {
        confirmed: false,
        ..to_openai(new.clone())
    };
    inbox.then(move || switch.request(request).unwrap());
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("two")
    );
    assert!(new.requests().is_empty());
    assert_eq!(old.requests()[1].model, MODEL);
    assert_eq!(switches(&events(&e.store, s.id())), []);
    assert_eq!(s.model_switch().waiting(), None);
    assert_eq!(
        drops(&mut rx),
        [(openai(), model(MODEL), SwitchDrop::Unconfirmed)]
    );

    let e = env();
    let inbox = Arc::new(TwoTurns::default());
    let (mut s, old) = session(
        &e,
        vec![end("one"), end("two")],
        Opts {
            inbox: Some(inbox.clone()),
            ..Opts::default()
        },
    );
    let switch = s.model_switch();
    inbox.then(move || switch.request(change(OTHER, None)).unwrap());
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("two")
    );
    assert_eq!(old.requests()[1].model, OTHER);
    let log = events(&e.store, s.id());
    assert_eq!(switches(&log), [(MODEL, OTHER)]);
    assert_eq!(confirmations(&log), [false]);
}

#[tokio::test]
async fn a_first_request_refused_for_size_goes_back_to_the_old_provider() {
    let e = env();
    let refused = usage(71, 8);
    let (s, _) = refused_trial(&e, ErrorClass::ContextOverflow, 400, Some(refused)).await;
    let rows = prices();
    let one = turn_cost(&rows.models[MODEL], &usage(100, 10));
    let failed = turn_cost(rows.require_ref(&openai()).unwrap(), &refused);
    let spend = s.spend_usd();
    assert_eq!(spend, one + failed + one);
    let log = e.store.read_log(s.id()).unwrap();
    assert_eq!(
        fusor_agent::billed_costs(&log, &rows).sum::<Option<Decimal>>(),
        Some(spend)
    );
    let resumed = resume(&e, s, Arc::new(FakeProvider::default()));
    assert_eq!(resumed.spend_usd(), spend);
}

#[tokio::test]
async fn a_change_back_to_the_first_provider_uses_the_client_it_is_given() {
    let e = env();
    let inbox = Arc::new(TwoTurns::default());
    let (mut s, first) = session(
        &e,
        vec![read("r", "f.txt", 100)],
        Opts {
            inbox: Some(inbox.clone()),
            ..Opts::default()
        },
    );
    let new = openai_fake(end("one"));
    let back = Arc::new(FakeProvider::new(vec![end("two")]));
    let switch = s.model_switch();
    let request = to_openai(new.clone());
    inbox.bring(vec![LeadEvent::human("continue")]);
    inbox.then(move || switch.request(request).unwrap());
    let switch = s.model_switch();
    let request = SwitchRequest {
        provider: Some(back.clone()),
        confirmed: true,
        ..change(MODEL, None)
    };
    inbox.then(move || switch.request(request).unwrap());
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("two")
    );
    assert_eq!(first.requests().len(), 1);
    assert_eq!(new.requests()[0].model, GPT);
    assert_eq!(back.requests()[0].model, MODEL);
    assert_eq!(
        back.requests()[0].origins,
        [
            None,
            Some(Destination::of(&model(MODEL))),
            None,
            Some(Destination::of(&openai())),
            None
        ]
    );
}

#[tokio::test]
async fn a_change_of_openrouter_upstream_waits_for_the_next_turn() {
    let e = env();
    let inbox = Arc::new(TwoTurns::default());
    let script = vec![read("r1", "f.txt", 100), end("one"), end("two")];
    let (mut s, fake) = routed_session(&e, script, Some(inbox.clone()));
    let switch = s.model_switch();
    inbox.then(move || switch.request(routed_change(LUNA)).unwrap());
    let switch = s.model_switch();
    let sent = fake.clone();
    inbox.then(move || {
        assert_eq!(sent.requests()[1].model, OPUS);
        assert_eq!(switch.waiting(), Some(upstream(LUNA)));
    });
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("two")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].model, OPUS);
    assert_eq!(reqs[1].model, OPUS);
    assert_eq!(reqs[2].model, LUNA);
    assert_eq!(s.model_switch().waiting(), None);
    let log = events(&e.store, s.id());
    let turns: Vec<_> = log
        .iter()
        .filter(|event| {
            matches!(
                event,
                LogEvent::ModelTurn { .. } | LogEvent::ModelSwitch { .. }
            )
        })
        .collect();
    assert!(matches!(turns.as_slice(), [
        LogEvent::ModelTurn { .. },
        LogEvent::ModelTurn { .. },
        LogEvent::ModelSwitch { from: Some(from), to, .. },
        LogEvent::ModelTurn { .. },
    ] if *from == upstream(OPUS) && *to == upstream(LUNA)));
    // The tier is the new upstream's from the request that names it.
    assert_eq!(tiers(&log), [CacheTier::H1, CacheTier::H1, CacheTier::H12]);
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
}

/// The person leaves a failing upstream: Esc, the other vendor, "go on". The change does
/// not wait for the old vendor to end the turn it could not finish.
#[tokio::test]
async fn after_an_interrupt_a_change_of_destination_applies_when_the_person_speaks() {
    // The interrupt lands on the request that carries the results, or on the call itself.
    for during_call in [false, true] {
        let e = env();
        let inbox = Arc::new(TwoTurns::default());
        let interrupt = Arc::new(TurnInterrupt::new());
        let script = vec![read("r1", "f.txt", 100), end("one"), end("two")];
        let (mut s, fake) = routed_with(
            &e,
            script,
            Opts {
                inbox: Some(inbox.clone()),
                interrupt: Some(interrupt.clone()),
                ..Opts::default()
            },
        );
        let fire = move || interrupt.fire();
        if during_call {
            *inbox.before_call.lock().unwrap() = Some(Box::new(fire));
        } else {
            inbox.then(fire);
        }
        let switch = s.model_switch();
        inbox.when_interrupted(move || switch.request(routed_change(LUNA)).unwrap());
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            completed("two")
        );
        let reqs = fake.requests();
        assert_eq!(reqs.len(), 3, "{during_call}");
        assert_eq!(reqs[0].model, OPUS);
        // The interrupted request never reached the old vendor; the next goes to the new.
        assert_eq!(reqs[1].model, LUNA);
        assert_eq!(reqs[2].model, LUNA);
        let sent = &reqs[1].messages;
        assert_eq!(sent.len(), if during_call { 3 } else { 4 });
        assert!(has_result(&sent[2]));
        assert_eq!(texts(sent.last().unwrap()), ["go on"]);
        let log = events(&e.store, s.id());
        assert_eq!(switches(&log), [(OPUS, LUNA)]);
        let turns: Vec<_> = log
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    LogEvent::ModelTurn { .. } | LogEvent::ModelSwitch { .. }
                )
            })
            .collect();
        assert!(matches!(
            turns.as_slice(),
            [
                LogEvent::ModelTurn { .. },
                LogEvent::ModelSwitch { .. },
                LogEvent::ModelTurn { .. },
                LogEvent::ModelTurn { .. },
            ]
        ));
        assert_eq!(s.model_switch().waiting(), None);
        assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
    }
}

/// What the safe point between two tool rounds brings decides: the person's message
/// starts a turn there, the runtime's event does not.
#[tokio::test]
async fn between_tool_rounds_only_the_persons_message_starts_a_turn() {
    for (event, second) in [
        (LeadEvent::human("and the tests"), LUNA),
        (LeadEvent::runtime("<event>task 1 is done</event>"), OPUS),
    ] {
        let e = env();
        let inbox = Arc::new(TwoTurns::default());
        let script = vec![read("r1", "f.txt", 100), end("one"), end("two")];
        let (mut s, fake) = routed_session(&e, script, Some(inbox.clone()));
        let switch = s.model_switch();
        inbox.then(move || switch.request(routed_change(LUNA)).unwrap());
        inbox.bring(vec![event.clone()]);
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            completed("two")
        );
        let reqs = fake.requests();
        assert_eq!(reqs.len(), 3);
        // The event follows the results in their message.
        let carried = reqs[1].messages.last().unwrap();
        assert!(has_result(carried));
        assert_eq!(texts(carried), [event.text.as_str()]);
        assert_eq!(reqs[1].model, second, "{event:?}");
        assert_eq!(reqs[2].model, LUNA);
        assert_eq!(switches(&events(&e.store, s.id())), [(OPUS, LUNA)]);
        assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
    }
}

/// A tool round that loads an instruction file puts a system message after the user
/// message that carries its results and what the person typed. The person still spoke.
#[tokio::test]
async fn a_loaded_instruction_file_does_not_hide_that_the_person_spoke() {
    let e = env();
    fs::create_dir_all(e.root.join("sub")).unwrap();
    fs::write(e.root.join("sub/CLAUDE.md"), "Nested rule: use tabs.\n").unwrap();
    fs::write(e.root.join("sub/f.txt"), "content\n").unwrap();
    let inbox = Arc::new(TwoTurns::default());
    let script = vec![read("r1", "sub/f.txt", 100), end("one"), end("two")];
    let (mut s, fake) = routed_with(
        &e,
        script,
        Opts {
            inbox: Some(inbox.clone()),
            on_demand: Some(on_demand(&e)),
            ..Opts::default()
        },
    );
    let switch = s.model_switch();
    inbox.then(move || switch.request(routed_change(LUNA)).unwrap());
    inbox.bring(vec![LeadEvent::human("and the tests")]);
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("two")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 3);
    // [.., assistant(call), user(results and typed), system(files)]
    let sent = &reqs[1].messages;
    let [.., call, carried, files] = sent.as_slice() else {
        panic!("too few messages: {sent:?}");
    };
    assert_eq!(call.role, Role::Assistant);
    assert_eq!(carried.role, Role::User);
    assert!(has_result(carried));
    assert_eq!(texts(carried), ["and the tests"]);
    assert_eq!(files.role, Role::System);
    assert!(texts(files)[0].contains("Nested rule: use tabs."));
    assert_eq!(reqs[1].model, LUNA);
    assert_eq!(reqs[2].model, LUNA);
    assert_eq!(switches(&events(&e.store, s.id())), [(OPUS, LUNA)]);
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
}

/// Runs an action once, when a compaction asks for the state to re-inject: after its
/// summary, before the history is replaced.
struct DuringCompaction(Mutex<Option<Box<dyn FnOnce() + Send>>>);

impl Compactor for DuringCompaction {
    fn reinject(&self) -> Result<Vec<ContentBlock>, String> {
        if let Some(action) = self.0.lock().unwrap().take() {
            action();
        }
        Ok(Vec::new())
    }
}

/// An overflow compaction keeps the messages the refused request added. Who wrote the
/// last user message of that tail is still known when the request is sent again.
#[tokio::test]
async fn an_overflow_compaction_that_keeps_a_tail_keeps_who_spoke_last() {
    for (event, resend) in [
        (LeadEvent::human("and the tests"), LUNA),
        (LeadEvent::runtime("<event>task 1 is done</event>"), OPUS),
    ] {
        let e = env();
        let inbox = Arc::new(TwoTurns::default());
        let hook = Arc::new(DuringCompaction(Mutex::new(None)));
        let detail = json!({"type":"reasoning.text","text":"opus-only detail"});
        let script = vec![
            turn(
                vec![
                    ContentBlock::Raw(detail.clone()),
                    tool_use("r1", "Read", json!({"file_path": "f.txt"})),
                ],
                StopReason::ToolUse,
                usage(100, 10),
            ),
            err(ErrorClass::ContextOverflow),
            summary("SUMMARY", 100, 10),
            end("one"),
            end("two"),
        ];
        let (mut s, fake) = routed_with(
            &e,
            script,
            Opts {
                inbox: Some(inbox.clone()),
                compactor: Some(hook.clone()),
                ..Opts::default()
            },
        );
        inbox.bring(vec![event.clone()]);
        // Asked for during the summary, so the refused request was the old vendor's.
        let switch = s.model_switch();
        *hook.0.lock().unwrap() = Some(Box::new(move || {
            switch.request(routed_change(LUNA)).unwrap();
        }));
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            completed("two")
        );
        let reqs = fake.requests();
        let models: Vec<_> = reqs.iter().map(|r| r.model.as_str()).collect();
        assert_eq!(models, [OPUS, OPUS, OPUS, resend, LUNA], "{event:?}");
        assert_eq!(reqs[2].messages.last(), Some(&instruction()));
        // The resend: the summary of the first request's one message, then the tail.
        let sent = &reqs[3].messages;
        assert_eq!(sent.len(), 3);
        assert_eq!(
            texts(&sent[0])[0],
            "<fusor_summary>\nSUMMARY\n</fusor_summary>"
        );
        assert_eq!(sent[1..], reqs[1].messages[1..]);
        assert!(has_result(&sent[2]));
        assert_eq!(texts(&sent[2]), [event.text.as_str()]);
        // The kept reply is still Opus's: its reasoning goes back to Opus and not to Luna.
        let opus = Some(Destination::of(&upstream(OPUS)));
        assert_eq!(reqs[3].origins, [None, opus, None], "{event:?}");
        assert_eq!(sent[1].content[0], ContentBlock::Raw(detail.clone()));
        let body = openrouter::build_body(&reqs[3], false);
        assert_eq!(
            body.to_string().contains("opus-only detail"),
            resend == OPUS,
            "{body}"
        );
        let log = events(&e.store, s.id());
        assert_eq!(started(&log), [(CompactionReason::Overflow, 1)]);
        assert_eq!(switches(&log), [(OPUS, LUNA)]);
        assert_eq!(
            rebuild_requests(&e.store, s.id()).unwrap(),
            [&reqs[0], &reqs[2], &reqs[3], &reqs[4]].map(Clone::clone)
        );
    }
}

/// A paused reply is resent with the reply last: no turn starts there, though no tool
/// result follows it.
#[tokio::test]
async fn a_change_of_destination_waits_through_a_paused_reply() {
    let e = env();
    let inbox = Arc::new(TwoTurns::default());
    let script = vec![
        read("r1", "f.txt", 100),
        turn(
            vec![text("thinking")],
            StopReason::PauseTurn,
            usage(100, 10),
        ),
        end("one"),
        end("two"),
    ];
    let (mut s, fake) = routed_session(&e, script, Some(inbox.clone()));
    let switch = s.model_switch();
    inbox.then(move || switch.request(routed_change(LUNA)).unwrap());
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("two")
    );
    let reqs = fake.requests();
    let models: Vec<_> = reqs.iter().map(|r| r.model.as_str()).collect();
    assert_eq!(models, [OPUS, OPUS, OPUS, LUNA]);
    assert_eq!(reqs[2].messages.last().unwrap().role, Role::Assistant);
    assert_eq!(switches(&events(&e.store, s.id())), [(OPUS, LUNA)]);
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
}

#[tokio::test]
async fn a_change_inside_the_destination_still_applies_between_tool_rounds() {
    let e = env();
    let inbox = Arc::new(TwoTurns::default());
    let script = vec![read("r1", "f.txt", 100), end("one"), end("two")];
    let (mut s, fake) = routed_session(&e, script, Some(inbox.clone()));
    let switch = s.model_switch();
    inbox.then(move || switch.request(routed_change(HAIKU)).unwrap());
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("two")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].model, OPUS);
    assert_eq!(reqs[1].model, HAIKU);
    assert_eq!(reqs[2].model, HAIKU);
    assert_eq!(switches(&events(&e.store, s.id())), [(OPUS, HAIKU)]);
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
}

#[tokio::test]
async fn a_waiting_change_of_destination_can_be_replaced_or_cancelled() {
    for replace in [false, true] {
        let e = env();
        let inbox = Arc::new(TwoTurns::default());
        // A second tool call gives us another safe point in the same turn.
        let script = vec![
            read("r1", "f.txt", 100),
            read("r2", "f.txt", 100),
            end("one"),
            end("two"),
        ];
        let (mut s, fake) = routed_session(&e, script, Some(inbox.clone()));
        let switch = s.model_switch();
        inbox.then(move || switch.request(routed_change(LUNA)).unwrap());
        let switch = s.model_switch();
        inbox.then(move || {
            assert_eq!(switch.waiting(), Some(upstream(LUNA)));
            if replace {
                switch.request(routed_change(HAIKU)).unwrap();
            } else {
                assert!(switch.cancel());
            }
        });
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            completed("two")
        );
        let reqs = fake.requests();
        let expected = if replace { HAIKU } else { OPUS };
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[1].model, OPUS);
        assert_eq!(reqs[2].model, expected);
        assert_eq!(reqs[3].model, expected);
        let log = events(&e.store, s.id());
        if replace {
            assert_eq!(switches(&log), [(OPUS, HAIKU)]);
        } else {
            assert!(switches(&log).is_empty());
        }
    }
}

#[tokio::test]
async fn a_change_of_destination_made_before_the_first_request_applies_to_it() {
    let e = env();
    let (mut s, fake) = routed_session(&e, vec![end("done")], None);
    s.model_switch().request(routed_change(LUNA)).unwrap();
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    assert_eq!(fake.requests()[0].model, LUNA);
}

#[tokio::test]
async fn a_switch_recomputes_compact_at() {
    for (old, new, compacts) in [
        (Some(BG_AT), Some(2 * BG_AT), false),
        (None, Some(BG_AT), true),
    ] {
        let e = env();
        // The old input can already exceed the new start. It was accepted
        // on a different model and must not supply the new model's snapshot.
        let prompt = if old.is_none() { BG_START } else { 100 };
        let mut script = vec![read("r1", "f.txt", prompt), read("r2", "f.txt", BG_AT)];
        if compacts {
            script.push(summary("SUMMARY", BG_AT, 10));
        }
        script.push(end("done"));
        let (mut s, fake) = session(
            &e,
            script,
            Opts {
                compact_at: old,
                after_first: Some(change(OTHER, new)),
                ..Opts::default()
            },
        );
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            completed("done")
        );
        let reqs = fake.requests();
        assert!(reqs[1..].iter().all(|r| r.model == OTHER));
        assert_eq!(reqs[1].messages.len(), 3);
        let log = events(&e.store, s.id());
        if compacts {
            assert_eq!(started(&log), [(CompactionReason::Threshold, 3)]);
            assert!(log.iter().any(|event| matches!(
                event,
                LogEvent::CompactionStarted { background: Some(true), model: Some(m), .. }
                    if m == &model(OTHER)
            )));
            assert_eq!(reqs[2].messages[..3], reqs[1].messages);
            assert_eq!(reqs[2].messages.last(), Some(&instruction()));
            assert_eq!(reqs[3].messages.len(), 3);
            assert_eq!(
                reqs[3].messages[1],
                read("r2", "f.txt", BG_AT).unwrap().message
            );
            assert!(has_result(&reqs[3].messages[2]));
            assert_eq!(replaced(&log), [(3, reqs[3].messages[0].clone())]);
        } else {
            assert!(started(&log).is_empty());
            assert_eq!(reqs[2].messages.len(), 5);
        }
    }
}

#[tokio::test]
async fn a_waiting_switch_can_be_replaced_or_cancelled() {
    for cancel in [false, true] {
        let e = env();
        let (mut s, fake) = session(&e, vec![end("done")], Opts::default());
        let switch = s.model_switch();
        switch.request(change(OTHER, None)).unwrap();
        assert!(switch.request(change("unpriced", None)).is_err());
        assert_eq!(switch.waiting(), Some(model(OTHER)));
        if cancel {
            assert!(switch.cancel());
            assert!(!switch.cancel());
            assert_eq!(switch.waiting(), None);
        } else {
            switch.request(change(NO_WINDOW, None)).unwrap();
            assert_eq!(switch.waiting(), Some(model(NO_WINDOW)));
        }
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            completed("done")
        );
        assert_eq!(switch.waiting(), None);
        let log = events(&e.store, s.id());
        if cancel {
            assert!(switches(&log).is_empty());
            assert_eq!(fake.requests()[0].model, MODEL);
        } else {
            assert_eq!(switches(&log), [(MODEL, NO_WINDOW)]);
            assert_eq!(fake.requests()[0].model, NO_WINDOW);
        }
    }
}

#[tokio::test]
async fn a_switch_to_the_model_in_use_writes_no_record() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (mut s, fake) = session(
        &e,
        vec![end("done")],
        Opts {
            live: Some(tx),
            ..Opts::default()
        },
    );
    s.model_switch().request(change(MODEL, Some(1))).unwrap();
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    assert!(switches(&events(&e.store, s.id())).is_empty());
    assert_eq!(fake.requests()[0].cache_intent, CacheIntent::Long);
    assert!(!live_events(&mut rx).iter().any(|event| matches!(
        event,
        LiveEvent::ModelSwitched { .. } | LiveEvent::ModelSwitchDropped { .. }
    )));
}

#[tokio::test]
async fn a_switch_too_large_for_the_new_model_is_dropped() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (mut s, fake) = session(
        &e,
        vec![read("r1", "f.txt", 2 * AT), end("done")],
        Opts {
            compact_at: None,
            after_first: Some(change(OTHER, Some(AT))),
            live: Some(tx),
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    assert!(switches(&events(&e.store, s.id())).is_empty());
    let reqs = fake.requests();
    assert_eq!(reqs[1].model, MODEL);
    let added = &reqs[1].messages[reqs[0].messages.len()..];
    assert!(
        live_events(&mut rx).contains(&LiveEvent::ModelSwitchDropped {
            to: model(OTHER),
            kept: model(MODEL),
            size: 2 * AT + size::tokens(size::message_bytes(added)),
            limit: AT,
            why: SwitchDrop::TooLarge,
        })
    );
}

/// Run one tool round, then ask for OTHER with `limit` as its threshold.
async fn change_at_limit(limit: u64) -> (Vec<LogEvent>, Vec<LiveEvent>) {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (mut s, _) = session(
        &e,
        vec![read("r1", "f.txt", 100), end("done")],
        Opts {
            compact_at: None,
            after_first: Some(change(OTHER, Some(limit))),
            live: Some(tx),
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    (events(&e.store, s.id()), live_events(&mut rx))
}

#[tokio::test]
async fn a_size_equal_to_the_limit_drops_the_change_and_one_under_applies() {
    let dropped = |live: &[LiveEvent]| {
        live.iter().find_map(|event| match event {
            LiveEvent::ModelSwitchDropped { size, limit, .. } => Some((*size, *limit)),
            _ => None,
        })
    };
    // A limit of one only measures the history.
    let (_, live) = change_at_limit(1).await;
    let (size, _) = dropped(&live).unwrap();
    assert!(size > 100);

    let (log, live) = change_at_limit(size).await;
    assert_eq!(dropped(&live), Some((size, size)));
    assert!(switches(&log).is_empty());

    let (log, live) = change_at_limit(size + 1).await;
    assert_eq!(dropped(&live), None);
    assert!(log.iter().any(|event| matches!(
        event,
        LogEvent::ModelSwitch { to, prompt_tokens, .. }
            if *to == model(OTHER) && *prompt_tokens == size
    )));
}

#[tokio::test]
async fn with_no_threshold_the_size_is_compared_with_the_window() {
    for to in [OTHER, NO_WINDOW] {
        let e = env();
        let (mut s, fake) = session(
            &e,
            vec![read("r1", "f.txt", 2 * WINDOW), end("done")],
            Opts {
                compact_at: None,
                after_first: Some(change(to, None)),
                ..Opts::default()
            },
        );
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            completed("done")
        );
        let log = events(&e.store, s.id());
        if to == OTHER {
            assert_eq!(fake.requests()[1].model, MODEL);
            assert!(switches(&log).is_empty());
        } else {
            assert_eq!(fake.requests()[1].model, NO_WINDOW);
            assert_eq!(switches(&log), [(MODEL, NO_WINDOW)]);
        }
    }
}

fn compact_first(limit: u64, live: mpsc::UnboundedSender<LiveEvent>) -> Opts {
    Opts {
        compact_at: Some(200 * AT),
        after_first: Some(SwitchRequest {
            compact_first: true,
            ..change(OTHER, Some(limit))
        }),
        live: Some(live),
        ..Opts::default()
    }
}

fn compact_first_script() -> Vec<Result<ScriptedTurn, ProviderError>> {
    vec![
        read("r1", "f.txt", 100 * AT),
        summary("SUMMARY", 100 * AT, 10),
        end("done"),
    ]
}

#[tokio::test]
async fn compact_first_runs_on_the_old_model_before_the_switch() {
    let e = env();
    let (tx, _rx) = mpsc::unbounded_channel();
    let (mut s, fake) = session(&e, compact_first_script(), compact_first(50 * AT, tx));
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[1].model, MODEL);
    assert_eq!(reqs[1].cache_intent, CacheIntent::Long);
    assert_eq!(reqs[1].messages.last(), Some(&instruction()));
    assert_eq!(reqs[2].model, OTHER);
    assert_eq!(reqs[2].messages.len(), 1);
    assert_eq!(
        texts(&reqs[2].messages[0])[0],
        "<fusor_summary>\nSUMMARY\n</fusor_summary>"
    );
    let log = events(&e.store, s.id());
    let changes: Vec<_> = log
        .iter()
        .filter(|event| {
            matches!(
                event,
                LogEvent::CompactionStarted { .. }
                    | LogEvent::HistoryReplaced { .. }
                    | LogEvent::ModelSwitch { .. }
            )
        })
        .collect();
    let [
        LogEvent::CompactionStarted {
            reason: CompactionReason::Requested,
            messages: 3,
            ..
        },
        LogEvent::HistoryReplaced { messages: 3, .. },
        LogEvent::ModelSwitch { prompt_tokens, .. },
    ] = changes.as_slice()
    else {
        panic!("unexpected history changes: {changes:?}");
    };
    assert_eq!(
        *prompt_tokens,
        size::tokens(prefix_bytes(&reqs[2]).len() + size::message_bytes(&reqs[2].messages))
    );
}

#[tokio::test]
async fn a_forced_compaction_runs_when_the_history_fits() {
    let e = env();
    let (tx, _rx) = mpsc::unbounded_channel();
    let mut opts = compact_first(900 * AT, tx);
    opts.after_first.as_mut().unwrap().compact_always = true;
    let (mut s, fake) = session(&e, compact_first_script(), opts);
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].model, MODEL);
    assert_eq!(reqs[1].model, MODEL);
    assert_eq!(reqs[1].messages.last(), Some(&instruction()));
    assert_eq!(reqs[2].model, OTHER);
    assert_eq!(
        texts(&reqs[2].messages[0])[0],
        "<fusor_summary>\nSUMMARY\n</fusor_summary>"
    );
    let log = events(&e.store, s.id());
    let mut events = log.iter();
    assert!(matches!(
        events.find(|e| matches!(e, LogEvent::CompactionStarted { .. })),
        Some(LogEvent::CompactionStarted {
            reason: CompactionReason::Requested,
            ..
        })
    ));
    assert!(events.any(|e| matches!(e, LogEvent::HistoryReplaced { .. })));
    assert!(events.any(|e| matches!(e, LogEvent::ModelSwitch { .. })));
}

#[tokio::test]
async fn a_rejected_forced_compaction_with_no_limit_is_reported() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let opts = Opts {
        compact_at: None,
        after_first: Some(SwitchRequest {
            compact_first: true,
            compact_always: true,
            ..change(NO_WINDOW, None)
        }),
        live: Some(tx),
        ..Opts::default()
    };
    let (mut s, fake) = session(&e, rejected_summary_script(), opts);
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[1].messages.last(), Some(&instruction()));
    assert_eq!(reqs[2].model, MODEL);
    assert!(switches(&events(&e.store, s.id())).is_empty());
    assert!(live_events(&mut rx).iter().any(|event| matches!(
        event,
        LiveEvent::ModelSwitchDropped {
            to, kept, limit: 0, why: SwitchDrop::CompactionFailed, ..
        } if *to == model(NO_WINDOW) && *kept == model(MODEL)
    )));
}

#[tokio::test]
async fn a_history_still_over_the_window_drops_the_change() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let (mut s, fake) = session(&e, compact_first_script(), compact_first(50, tx));
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let log = events(&e.store, s.id());
    assert!(switches(&log).is_empty());
    assert_eq!(replaced(&log).len(), 1);
    let req = &fake.requests()[2];
    assert_eq!(req.model, MODEL);
    assert!(
        live_events(&mut rx).contains(&LiveEvent::ModelSwitchDropped {
            to: model(OTHER),
            kept: model(MODEL),
            size: size::tokens(prefix_bytes(req).len() + size::message_bytes(&req.messages)),
            limit: 50,
            why: SwitchDrop::StillTooLarge,
        })
    );
}

#[tokio::test]
async fn a_rejected_requested_compaction_drops_the_change() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let script = vec![
        read("r1", "f.txt", 100 * AT),
        read("bad-summary", "f.txt", 100 * AT),
        read("r2", "f.txt", 400 * AT),
        summary("AUTOMATIC", 400 * AT, 10),
        end("done"),
    ];
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            background: false,
            ..compact_first(50 * AT, tx)
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 5);
    assert!(reqs.iter().all(|req| req.model == MODEL));
    assert_eq!(reqs[1].messages.last(), Some(&instruction()));
    assert_eq!(reqs[2].messages, reqs[1].messages[..3]);
    assert_eq!(reqs[3].messages.last(), Some(&instruction()));
    let log = events(&e.store, s.id());
    assert_eq!(
        started(&log),
        [
            (CompactionReason::Requested, 3),
            (CompactionReason::Threshold, 5)
        ]
    );
    assert_eq!(replaced(&log).len(), 1);
    assert!(switches(&log).is_empty());
    assert!(live_events(&mut rx).iter().any(|event| matches!(
        event,
        LiveEvent::ModelSwitchDropped {
            why: SwitchDrop::CompactionFailed,
            ..
        }
    )));
}

#[tokio::test]
async fn a_failed_serial_request_still_checks_the_threshold_before_sending() {
    let e = env();
    let (tx, _rx) = mpsc::unbounded_channel();
    let (mut s, fake) = session(
        &e,
        vec![
            read("r1", "f.txt", 300_000),
            read("bad-summary", "f.txt", 300_000),
            summary("AUTOMATIC", 300_000, 10),
            end("done"),
        ],
        Opts {
            background: false,
            ..compact_first(50_000, tx)
        },
    );
    let outcome = s.run("go".into(), CancellationToken::new()).await;
    let log = events(&e.store, s.id());
    assert_eq!(
        started(&log),
        [
            (CompactionReason::Requested, 3),
            (CompactionReason::Threshold, 3)
        ]
    );
    assert_eq!(closed(&log), [CompactionDisposition::Rejected]);
    assert!(switches(&log).is_empty());
    assert_eq!(outcome, completed("done"));
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 4);
    assert!(reqs.iter().all(|r| r.model == MODEL));
    assert_eq!(reqs[1].messages.last(), Some(&instruction()));
    assert_eq!(reqs[2], reqs[1]);
    assert_eq!(reqs[3].messages.len(), 1);
    assert_eq!(
        texts(&reqs[3].messages[0]),
        [
            "<fusor_summary>\nAUTOMATIC\n</fusor_summary>",
            "Continue from here."
        ]
    );
    assert_eq!(replaced(&log), [(3, reqs[3].messages[0].clone())]);
}

async fn wait_for_summary(rx: &mut mpsc::UnboundedReceiver<LiveEvent>) {
    while let Some(event) = rx.recv().await {
        match event {
            LiveEvent::CompactionStarted {
                reason: CompactionReason::Requested,
            } => return,
            LiveEvent::ModelSwitchDropped { .. } | LiveEvent::ModelSwitched { .. } => {
                panic!("change resolved before the summary: {event:?}")
            }
            _ => {}
        }
    }
    panic!("missing requested compaction");
}

/// What a change that compacts first left behind once its held summary was let go.
struct Summarised {
    requests: Vec<ModelRequest>,
    log: Vec<LogEvent>,
    drops: Vec<LiveEvent>,
    switched: bool,
    waiting: Option<ModelRef>,
}

/// Ask for OTHER with a compaction first, run `act` on the choice while the summary is
/// held, then let the summary and the last request go.
async fn while_summary_is_held(
    script: Vec<Result<ScriptedTurn, ProviderError>>,
    act: impl FnOnce(&ModelSwitch),
) -> Summarised {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let held = Arc::new(HeldProvider::new(script));
    let mut s = session_on(&e, held.clone(), compact_first(50 * AT, tx));
    let switch = s.model_switch();
    held.release();
    let watch = async {
        wait_for_summary(&mut rx).await;
        assert_eq!(switch.waiting(), Some(model(OTHER)));
        act(&switch);
        held.release();
        held.release();
    };
    let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), watch);
    assert_eq!(outcome, completed("done"));
    let live = live_events(&mut rx);
    Summarised {
        requests: held.requests(),
        log: events(&e.store, s.id()),
        switched: live
            .iter()
            .any(|event| matches!(event, LiveEvent::ModelSwitched { .. })),
        drops: live
            .into_iter()
            .filter(|event| matches!(event, LiveEvent::ModelSwitchDropped { .. }))
            .collect(),
        waiting: switch.waiting(),
    }
}

fn rejected_summary_script() -> Vec<Result<ScriptedTurn, ProviderError>> {
    vec![
        read("r1", "f.txt", 100 * AT),
        read("bad-summary", "f.txt", 100 * AT),
        end("done"),
    ]
}

#[tokio::test]
async fn a_choice_that_replaces_one_being_summarised_is_used_for_the_next_request() {
    for accepted in [false, true] {
        let script = if accepted {
            compact_first_script()
        } else {
            rejected_summary_script()
        };
        let run = while_summary_is_held(script, |switch| {
            switch.request(change(NO_WINDOW, None)).unwrap();
        })
        .await;
        let models: Vec<_> = run.requests.iter().map(|req| req.model.as_str()).collect();
        assert_eq!(models, [MODEL, MODEL, NO_WINDOW], "accepted: {accepted}");
        assert_eq!(run.requests[1].messages.last(), Some(&instruction()));
        assert_eq!(replaced(&run.log).len(), usize::from(accepted));
        assert_eq!(switches(&run.log), [(MODEL, NO_WINDOW)]);
        assert_eq!(run.waiting, None);
        // Only a rejected summary is reported, against the choice that asked for it.
        if accepted {
            assert!(run.drops.is_empty(), "{:?}", run.drops);
        } else {
            let [
                LiveEvent::ModelSwitchDropped {
                    to,
                    kept,
                    why: SwitchDrop::CompactionFailed,
                    ..
                },
            ] = run.drops.as_slice()
            else {
                panic!("expected one drop: {:?}", run.drops);
            };
            assert_eq!((to, kept), (&model(OTHER), &model(MODEL)));
        }
    }
}

#[tokio::test]
async fn a_change_cancelled_while_its_summary_is_held_is_not_applied() {
    for accepted in [false, true] {
        let script = if accepted {
            compact_first_script()
        } else {
            rejected_summary_script()
        };
        let run = while_summary_is_held(script, |switch| assert!(switch.cancel())).await;
        assert_eq!(replaced(&run.log).len(), usize::from(accepted));
        assert!(switches(&run.log).is_empty());
        assert_eq!(run.requests[2].model, MODEL);
        assert_eq!(run.waiting, None);
        // The person took the choice back, so there is nothing to report either way.
        assert!(
            run.drops.is_empty(),
            "accepted: {accepted}: {:?}",
            run.drops
        );
        assert!(!run.switched);
    }
}

/// A paused turn is resent as it stands: a compaction would summarise away the paused
/// message the resend continues.
#[tokio::test]
async fn a_compact_first_change_waits_through_a_resend() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let paused = Message {
        role: Role::Assistant,
        content: vec![text("thinking")],
    };
    let held = Arc::new(HeldProvider::new(vec![
        turn(
            paused.content.clone(),
            StopReason::PauseTurn,
            usage(100 * AT, 10),
        ),
        turn(
            vec![
                text("more"),
                tool_use("r1", "Read", json!({"file_path": "f.txt"})),
            ],
            StopReason::ToolUse,
            usage(100 * AT, 10),
        ),
        summary("SUMMARY", 100 * AT, 10),
        end("done"),
    ]));
    let mut s = session_on(
        &e,
        held.clone(),
        Opts {
            compact_at: Some(200 * AT),
            live: Some(tx),
            ..Opts::default()
        },
    );
    let switch = s.model_switch();
    let watch = async {
        let mut asked = false;
        while let Some(event) = rx.recv().await {
            match event {
                // The paused reply is streaming: the change arrives before the resend.
                LiveEvent::TextDelta(_) if !asked => {
                    asked = true;
                    switch
                        .request(SwitchRequest {
                            compact_first: true,
                            ..change(OTHER, Some(50 * AT))
                        })
                        .unwrap();
                    held.release();
                }
                // The next request has started, as a resend or as a summary.
                LiveEvent::TextDelta(_) | LiveEvent::CompactionStarted { .. } => {
                    let waiting = switch.waiting();
                    for _ in 0..3 {
                        held.release();
                    }
                    return waiting;
                }
                _ => {}
            }
        }
        panic!("the paused turn was not resent");
    };
    let (outcome, waiting) = tokio::join!(s.run("go".into(), CancellationToken::new()), watch);
    assert_eq!(outcome, completed("done"));
    let reqs = held.requests();
    let models: Vec<_> = reqs.iter().map(|req| req.model.as_str()).collect();
    assert_eq!(models, [MODEL, MODEL, MODEL, OTHER]);
    assert_eq!(reqs[1].messages.last(), Some(&paused));
    assert_eq!(waiting, Some(model(OTHER)));
    assert_eq!(reqs[2].messages.last(), Some(&instruction()));
    let log = events(&e.store, s.id());
    assert_eq!(started(&log), [(CompactionReason::Requested, 4)]);
    assert_eq!(switches(&log), [(MODEL, OTHER)]);
    assert_eq!(switch.waiting(), None);
}

#[tokio::test]
async fn an_interrupted_requested_compaction_leaves_the_change_waiting() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let held = Arc::new(HeldProvider::new(compact_first_script()));
    let mut s = session_on(&e, held.clone(), compact_first(50 * AT, tx));
    held.release();
    let cancel = CancellationToken::new();
    let watch = async {
        wait_for_summary(&mut rx).await;
        cancel.cancel();
    };
    let (outcome, ()) = tokio::join!(s.run("go".into(), cancel.clone()), watch);
    assert_eq!(outcome, TurnOutcome::Interrupted);
    assert_eq!(s.model_switch().waiting(), Some(model(OTHER)));
    let log = events(&e.store, s.id());
    assert!(replaced(&log).is_empty());
    assert!(switches(&log).is_empty());
}

#[tokio::test]
async fn a_first_request_refused_for_size_goes_back_to_the_old_model() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let script = vec![
        read("r1", "f.txt", 2 * AT),
        err(ErrorClass::ContextOverflow),
        // Back on the old model, whose threshold the undo restores: this prompt is over it.
        read("r2", "f.txt", 2 * AT),
        summary("SUMMARY", 2 * AT, 10),
        end("done"),
    ];
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            background: false,
            after_first: Some(SwitchRequest {
                profile: Some("work".into()),
                confirmed: true,
                estimate_usd: Some(Decimal::ONE),
                ..change(OTHER, None)
            }),
            live: Some(tx),
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 5);
    assert_eq!(reqs[1].model, OTHER);
    assert_eq!(reqs[2].model, MODEL);
    assert_eq!(reqs[1].messages, reqs[2].messages);
    assert_eq!(reqs[2].cache_intent, CacheIntent::Long);
    assert!(reqs[2..].iter().all(|req| req.model == MODEL));
    let log = events(&e.store, s.id());
    // The new model had no threshold. The old model's is back: its next turn compacts.
    assert_eq!(started(&log), [(CompactionReason::Threshold, 5)]);
    assert_eq!(reqs[3].messages.last(), Some(&instruction()));
    assert_eq!(switches(&log), [(MODEL, OTHER), (OTHER, MODEL)]);
    // Four billed requests, all on the old model at $5 a million input tokens and $25
    // output; the refused one reported no usage. The new model's rates are $3 and $15.
    //   r1, r2 and the summary: 2,000 in, 10 out = 0.01 + 0.00025 = 0.01025 each
    //   the last turn: 100 in, 10 out = 0.0005 + 0.00025 = 0.00075
    //   3 * 0.01025 + 0.00075 = 0.0315
    // Kept at the refused model's rates after the undo, the last three would cost
    // 2 * 0.00615 + 0.00045, and the total would be 0.023.
    assert_eq!(s.spend_usd(), "0.0315".parse::<Decimal>().unwrap());
    let refusal = log
        .iter()
        .position(|event| matches!(event, LogEvent::ProviderError { .. }))
        .unwrap();
    let [
        LogEvent::ModelSwitch { .. },
        LogEvent::ProviderError {
            class: ErrorClass::ContextOverflow,
            model: Some(refused),
            ..
        },
        undo @ LogEvent::ModelSwitch { .. },
        LogEvent::ModelTurn { .. },
    ] = &log[refusal - 1..refusal + 3]
    else {
        panic!("expected a switch, refusal and undo: {log:?}");
    };
    assert_eq!(refused, &model(OTHER));
    let added = &reqs[2].messages[reqs[0].messages.len()..];
    assert_eq!(
        undo,
        &LogEvent::ModelSwitch {
            role: AgentRole::Lead,
            from: Some(model(OTHER)),
            to: model(MODEL),
            fusion: None,
            // The request named the profile of the model that was refused.
            profile: None,
            prompt_tokens: 2 * AT + size::tokens(size::message_bytes(added)),
            estimate_usd: None,
            confirmed: false,
        }
    );
    assert!(live_events(&mut rx).contains(&LiveEvent::ModelSwitched {
        from: model(OTHER),
        to: model(MODEL),
        undone: Some(ErrorClass::ContextOverflow),
    }));
}

#[tokio::test]
async fn after_the_new_models_first_reply_an_overflow_compacts_as_today() {
    let e = env();
    let script = vec![
        read("r1", "f.txt", 100),
        read("r2", "f.txt", 100),
        err(ErrorClass::ContextOverflow),
        summary("SUMMARY", 100, 10),
        end("done"),
    ];
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            after_first: Some(change(OTHER, None)),
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 5);
    assert!(reqs[1..].iter().all(|req| req.model == OTHER));
    assert_eq!(reqs[3].messages.last(), Some(&instruction()));
    let log = events(&e.store, s.id());
    assert_eq!(started(&log), [(CompactionReason::Overflow, 3)]);
    assert_eq!(switches(&log), [(MODEL, OTHER)]);
}

/// Interrupt B mid-stream. The inbox resumes the same session and the next choice
/// overflows. Only a return to A should need a summary.
async fn interrupted_trial(next: &str) -> (Vec<ModelRequest>, Vec<LogEvent>, Vec<LiveEvent>) {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut script = vec![
        read("r1", "f.txt", 100),
        end("held"),
        err(ErrorClass::ContextOverflow),
    ];
    if next == MODEL {
        script.push(summary("SUMMARY", 100, 10));
    }
    script.push(end("done"));
    let held = Arc::new(HeldProvider::new(script));
    let interrupt = Arc::new(TurnInterrupt::new());
    let mut s = session_on(
        &e,
        held.clone(),
        Opts {
            after_first: Some(change(OTHER, None)),
            interrupt: Some(interrupt.clone()),
            live: Some(tx),
            ..Opts::default()
        },
    );
    let switch = s.model_switch();
    held.release();
    let watch = async {
        while let Some(event) = rx.recv().await {
            if let LiveEvent::TextDelta(delta) = event {
                assert_eq!(delta, "held");
                assert_eq!(held.requests()[1].model, OTHER);
                interrupt.fire();
                switch.request(change(next, None)).unwrap();
                held.release();
                held.release();
                return;
            }
        }
        panic!("B did not start streaming");
    };
    let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), watch);
    assert_eq!(outcome, completed("done"));
    let live = live_events(&mut rx);
    assert!(live.contains(&LiveEvent::Paused(Pause::Interrupted)));
    (held.requests(), events(&e.store, s.id()), live)
}

#[tokio::test]
async fn a_second_change_before_any_reply_goes_back_to_the_last_model_that_answered() {
    let (reqs, log, _) = interrupted_trial(NO_WINDOW).await;
    assert_eq!(reqs.len(), 4);
    assert_eq!(reqs[2].model, NO_WINDOW);
    assert_eq!(reqs[3].model, MODEL);
    assert_eq!(reqs[3].messages, reqs[2].messages);
    assert_eq!(
        switches(&log),
        [(MODEL, OTHER), (OTHER, NO_WINDOW), (NO_WINDOW, MODEL)]
    );
    assert!(started(&log).is_empty());
}

#[tokio::test]
async fn a_change_back_to_the_last_model_that_answered_clears_the_trial() {
    let (reqs, log, live) = interrupted_trial(MODEL).await;
    assert_eq!(reqs[2].model, MODEL);
    assert_eq!(switches(&log), [(MODEL, OTHER), (OTHER, MODEL)]);
    assert!(!live.iter().any(|event| matches!(
        event,
        LiveEvent::ModelSwitched {
            undone: Some(_),
            ..
        }
    )));
    assert_eq!(started(&log), [(CompactionReason::Overflow, 1)]);
    assert_eq!(reqs[3].messages.last(), Some(&instruction()));
}

/// The JSON size of a request's messages.
fn size(r: &ModelRequest) -> usize {
    serde_json::to_string(&r.messages).unwrap().len()
}

#[tokio::test]
async fn text_added_since_the_last_request_counts_toward_the_size() {
    let e = env();
    let (mut s, _) = session(
        &e,
        vec![
            read("r1", "f.txt", 10_000),
            turn(vec![text("done")], StopReason::EndTurn, usage(20_000, 10)),
        ],
        Opts {
            compact_at: None,
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reply = events(&e.store, s.id())
        .into_iter()
        .rev()
        .find_map(|event| match event {
            LogEvent::ModelTurn { message, .. } => Some(message),
            _ => None,
        })
        .unwrap();
    let actual = s.model_switch().size();
    assert!(actual > 20_000);
    assert_eq!(actual, 20_000 + size::tokens(size::message_bytes(&[reply])));
}

#[tokio::test]
async fn after_a_compaction_the_whole_request_is_estimated() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let held = Arc::new(HeldProvider::indexed(
        vec![read("r1", "f.txt", BG_AT), end("done")],
        vec![summary("SUMMARY", BG_AT, 10)],
    ));
    let mut s = session_on(
        &e,
        held.clone(),
        Opts {
            compact_at: Some(BG_AT),
            live: Some(tx),
            ..Opts::default()
        },
    );
    let switch = s.model_switch();
    let watch = async {
        let first = held.wait_for(0).await;
        held.release_at(0);
        let snapshot = held.wait_for(1).await;
        assert_eq!(
            snapshot.messages,
            [first.messages[0].clone(), instruction()]
        );
        held.release_at(1);
        let req = held.wait_for(2).await;
        assert_eq!(req.messages.len(), 3);
        assert_eq!(req.messages[1], read("r1", "f.txt", BG_AT).unwrap().message);
        assert!(has_result(&req.messages[2]));
        let tokens = size::tokens(prefix_bytes(&req).len() + size::message_bytes(&req.messages));
        assert_eq!(switch.size(), tokens);
        let live = live_events(&mut rx);
        assert!(live.contains(&LiveEvent::CompactionInstalled(
            fusor_agent::ContextReading {
                tokens,
                estimated: true
            }
        )));
        held.release_at(2);
    };
    let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), watch);
    assert_eq!(outcome, completed("done"));
    assert_eq!(replaced(&events(&e.store, s.id()))[0].0, 1);
}

#[tokio::test]
async fn resume_floor_does_not_trigger_compaction() {
    use CompactionReason::{Overflow, Threshold};

    let tail = [
        end("first").unwrap().message,
        Message {
            role: Role::User,
            content: vec![text("next")],
        },
    ];
    let growth = size::tokens(size::message_bytes(&tail));
    let compact = || summary("SUMMARY", 2 * AT, 10);
    for (expected, script) in [
        (None, vec![end("done")]),
        (
            Some((Overflow, 1)),
            vec![err(ErrorClass::ContextOverflow), compact(), end("done")],
        ),
        (Some((Threshold, 3)), vec![compact(), end("done")]),
    ] {
        let e = env();
        // The first request alone estimates above AT. With the next input the measured
        // prompt plus growth is one token below AT, or exactly AT in the threshold case.
        let prompt = AT - growth - u64::from(expected != Some((Threshold, 3)));
        let (mut s, first) = session(&e, vec![summary("first", prompt, 10)], Opts::default());
        assert_eq!(
            s.run("x".repeat(6_000), CancellationToken::new()).await,
            completed("first")
        );
        let fake = Arc::new(FakeProvider::new(script));
        let mut s = resume(&e, s, fake.clone());
        let req = &first.requests()[0];
        let whole = size::tokens(
            prefix_bytes(req).len()
                + size::message_bytes(&req.messages)
                + size::message_bytes(&tail[..1]),
        );
        assert!(whole > AT);
        assert_eq!(s.model_switch().size(), whole);
        assert_eq!(
            s.run("next".into(), CancellationToken::new()).await,
            completed("done")
        );
        let reqs = fake.requests();
        assert_eq!(reqs[0].messages[1..3], tail);
        assert_eq!(started(&events(&e.store, s.id())), expected.as_slice());
        match expected {
            None => assert_eq!(reqs.len(), 1),
            Some((Overflow, _)) => {
                assert_eq!(reqs[1].messages, [req.messages[0].clone(), instruction()]);
                assert_eq!(reqs[2].messages[1..], tail);
            }
            Some(_) => {
                assert_eq!(reqs[0].messages.last(), Some(&instruction()));
                assert_eq!(reqs[1].messages.len(), 1);
            }
        }
    }
}

#[tokio::test]
async fn threshold_counts_a_large_result() {
    async fn run(e: &Env, limit: Option<u64>, compacts: bool) -> u64 {
        let mut script = vec![read("r", "big.txt", 100)];
        if compacts {
            script.push(summary("SUMMARY", 2 * AT, 10));
        }
        script.push(end("done"));
        let (mut s, fake) = session(
            e,
            script,
            Opts {
                background: false,
                compact_at: limit,
                ..Opts::default()
            },
        );
        // Even a first prompt larger than the threshold must go through as is.
        assert_eq!(
            s.run("x".repeat(60_000), CancellationToken::new()).await,
            completed("done")
        );
        let reqs = fake.requests();
        assert_eq!(reqs[0].messages.len(), 1);
        let starts = started(&events(&e.store, s.id()));
        if compacts {
            assert_eq!(starts, [(CompactionReason::Threshold, 3)]);
            assert_eq!(reqs[1].messages.last(), Some(&instruction()));
            assert_eq!(reqs[2].messages.len(), 1);
        } else {
            assert!(starts.is_empty());
            assert_eq!(reqs[1].messages.len(), 3);
        }
        100 + size::tokens(size::message_bytes(&reqs[1].messages[1..3]))
    }

    let e = env();
    fs::write(e.root.join("big.txt"), "line of text\n".repeat(500)).unwrap();
    // Measure the actual Read framing with automatic compaction disabled.
    let count = run(&e, compact_at(Some(AT), false, None), false).await;
    assert!(count > AT);
    run(&e, compact_at(None, true, None), false).await;
    run(&e, Some(count + 1), false).await;
    run(&e, Some(count), true).await;
}

#[tokio::test]
async fn replacing_history_keeps_the_request_id_goal_and_original_snapshot() {
    use fusor_agent::{CreatedSession, changes::Revision};
    use fusor_config::TrustState;
    use fusor_protocol::{critic::Work, task::GitSha};

    let e = env();
    fs::remove_dir(e.root.join(".git")).unwrap();
    let inbox = Arc::new(TwoTurns {
        sent: true.into(), // No second request.
        ..TwoTurns::default()
    });
    let file = e.root.join("f.txt");
    inbox.then(move || fs::write(file, "edited before compaction").unwrap());
    inbox.bring(vec![LeadEvent::steering("and verify")]);
    let fake = Arc::new(FakeProvider::new(vec![
        read("r", "f.txt", 2 * AT),
        summary("summary without the goal", 2 * AT, 10),
        end("done"),
    ]));
    let mut deps = session_deps(
        &e,
        fake.clone(),
        Opts {
            inbox: Some(inbox),
            ..Opts::default()
        },
    );
    let mut config = cfg(Some(AT));
    config.compact_background = false;
    let meta = config.meta(
        &e.root,
        &e.root,
        false,
        deps.clock.utc_now(),
        AgentRole::Lead,
        None,
    );
    deps.session = Some(
        CreatedSession::lead(&e.store, meta)
            .unwrap()
            .with_snapshots(paths(&e), TrustState::Trusted, true),
    );
    let mut s = Session::new(deps, config).unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    s.on_proposal(move |p| {
        let Revision::Snapshots { repo, delta, .. } = p.revision else {
            panic!()
        };
        let [change] = delta.changes.as_slice() else {
            panic!()
        };
        assert_eq!(change.path, std::path::Path::new("f.txt"));
        let (_, sha) = change.before.as_ref().unwrap();
        let original = repo.read_blob(&GitSha::parse(sha).unwrap()).unwrap();
        tx.send((p.work, p.goal.to_owned(), original)).unwrap();
    });
    assert_eq!(
        s.run("update f.txt".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(
        replaced(&events(&e.store, s.id())),
        [(3, reqs[2].messages[0].clone())]
    );
    let id = e
        .store
        .read_log(s.id())
        .unwrap()
        .into_iter()
        .find_map(|r| match r.event {
            LogEvent::HistoryMessage { typed: Some(t), .. } => Some(Work::Request {
                seq: r.seq,
                block: *t.first()?,
            }),
            _ => None,
        })
        .unwrap();
    let (work, goal, original) = rx.try_recv().unwrap();
    assert_eq!(work, id);
    assert_eq!(goal, "update f.txt\nand verify");
    assert_eq!(original, b"content\n");
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn compaction_replaces_history_and_requests_rebuild() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let script = vec![
        read("r1", "f.txt", 2 * AT),
        summary("SUMMARY OF WORK", 2 * AT, 50),
        end("done"),
    ];
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            background: false,
            compactor: Some(Arc::new(Fixed("PLAN STATE"))),
            live: Some(tx),
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 3);

    // The summary request is the whole history plus the instruction, with the same system
    // blocks, tools and settings.
    assert_eq!(reqs[1].messages.len(), 4);
    assert_eq!(reqs[1].messages[0], reqs[0].messages[0]);
    assert_eq!(reqs[1].messages[1].role, Role::Assistant);
    assert_eq!(reqs[1].messages[2].role, Role::User);
    assert_eq!(reqs[1].messages[3], instruction());
    assert_eq!(reqs[1].system, reqs[0].system);
    assert_eq!(reqs[1].tools, reqs[0].tools);
    assert_eq!(reqs[1].max_tokens, reqs[0].max_tokens);

    // The next request starts from one user message: the summary, the re-injected blocks,
    // then "Continue from here."
    assert_eq!(reqs[2].messages.len(), 1);
    let m = &reqs[2].messages[0];
    assert_eq!(m.role, Role::User);
    assert_eq!(
        texts(m),
        vec![
            "<fusor_summary>\nSUMMARY OF WORK\n</fusor_summary>",
            "PLAN STATE",
            "Continue from here.",
        ]
    );
    // Neither the instruction nor the summary reply joined the history.
    assert!(
        reqs[2]
            .messages
            .iter()
            .all(|m| texts(m) != vec![COMPACT_INSTRUCTION])
    );

    let ev = events(&e.store, s.id());
    assert_eq!(started(&ev), vec![(CompactionReason::Threshold, 3)]);
    let r = replaced(&ev);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].0, 3);
    assert_eq!(&r[0].1, m);
    // The summary turn is an ordinary logged, priced turn.
    let turns = ev
        .iter()
        .filter(|e| matches!(e, LogEvent::ModelTurn { .. }))
        .count();
    assert_eq!(turns, 3);
    assert!(s.spend_usd() > Decimal::ZERO);

    // Every request, the summary's included, rebuilds byte for byte.
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);

    // The UI saw it start and finish, and never saw the summary's text as model text.
    let mut live = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        live.push(ev);
    }
    assert!(live.contains(&LiveEvent::CompactionStarted {
        reason: CompactionReason::Threshold
    }));
    assert!(live.contains(&LiveEvent::CompactionDone { accepted: true }));
    assert!(
        !live
            .iter()
            .any(|e| matches!(e, LiveEvent::TextDelta(t) if t.contains("SUMMARY"))),
        "{live:?}"
    );
}

#[tokio::test]
async fn failed_summary_keeps_history() {
    // A reply that calls a tool is not a summary; neither is a request that fails with an
    // error retrying cannot fix.
    let replies = [
        turn(
            vec![
                text("let me look"),
                tool_use("x", "Read", json!({"file_path": "f.txt"})),
            ],
            StopReason::ToolUse,
            usage(2 * AT, 10),
        ),
        err(ErrorClass::Invalid),
    ];
    for (reply, logged) in replies.into_iter().zip([true, false]) {
        let e = env();
        let script = vec![
            read("r1", "f.txt", 2 * AT),
            reply,
            read("r2", "f.txt", 3 * AT),
            end("done"),
        ];
        let (mut s, fake) = session(
            &e,
            script,
            Opts {
                background: false,
                ..Opts::default()
            },
        );
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            completed("done")
        );
        let reqs = fake.requests();
        // No second attempt after r2's prompt also passed the threshold.
        assert_eq!(reqs.len(), 4);
        // The history is kept: the next request is the history the summary would have
        // replaced.
        assert_eq!(reqs[2].messages[..], reqs[1].messages[..3]);
        assert_eq!(reqs[3].messages.len(), 5);
        let ev = events(&e.store, s.id());
        assert_eq!(started(&ev).len(), 1);
        assert!(replaced(&ev).is_empty());
        assert_eq!(
            closed(&ev),
            [if logged {
                CompactionDisposition::Rejected
            } else {
                CompactionDisposition::Failed
            }]
        );
        // Replay stays where the live session is.
        let rebuilt = rebuild_requests(&e.store, s.id()).unwrap();
        // A failed request logs no turn and is not rebuilt.
        let mut sent = reqs.clone();
        if !logged {
            sent.remove(1);
        }
        assert_eq!(rebuilt, sent);
    }
}

#[tokio::test]
async fn an_overflowing_summary_leaves_threshold_compaction_enabled() {
    use CompactionReason::{Overflow, Threshold};

    let e = env();
    fs::write(e.root.join("big.txt"), "line of text\n".repeat(500)).unwrap();
    let script = vec![
        read("r1", "big.txt", 100),
        err(ErrorClass::ContextOverflow), // Whole-history summary.
        err(ErrorClass::ContextOverflow), // Ordinary request.
        summary("RECOVERED", AT, 10),
        read("r2", "f.txt", 2 * AT),
        summary("SHORTER", 2 * AT, 10),
        end("done"),
    ];
    let (mut s, fake) = session(&e, script, Opts::default());
    let outcome = s.run("go".into(), CancellationToken::new()).await;
    let log = events(&e.store, s.id());
    assert_eq!(
        started(&log),
        [(Threshold, 3), (Overflow, 1), (Threshold, 5)]
    );
    assert_eq!(outcome, completed("done"));
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 7);
    assert_eq!(reqs[1].messages[..3], reqs[2].messages);
    assert_eq!(reqs[1].messages.last(), Some(&instruction()));
    assert_eq!(
        reqs[3].messages,
        [reqs[0].messages[0].clone(), instruction()]
    );
    assert_eq!(reqs[4].messages[1..], reqs[2].messages[1..]);
    assert_eq!(reqs[5].messages.last(), Some(&instruction()));
    assert_eq!(
        replaced(&log),
        [
            (1, reqs[4].messages[0].clone()),
            (5, reqs[6].messages[0].clone())
        ]
    );
}

#[tokio::test]
async fn retryable_summary_failure_tries_again_at_the_next_safe_point() {
    // A rate limit, an overload or a dropped connection fails this cycle's one attempt and
    // keeps the history, but the next safe point past the threshold tries again.
    let classes = [
        ErrorClass::RateLimited { retry_after: None },
        ErrorClass::Overloaded,
        ErrorClass::Dropped,
    ];
    for class in classes {
        let e = env();
        let script = vec![
            read("r1", "f.txt", 2 * AT),
            err(class.clone()),
            read("r2", "f.txt", 3 * AT),
            summary("SUMMARY", 3 * AT, 10),
            end("done"),
        ];
        let (mut s, fake) = session(
            &e,
            script,
            Opts {
                background: false,
                ..Opts::default()
            },
        );
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            completed("done"),
            "{class:?}"
        );
        let reqs = fake.requests();
        assert_eq!(reqs.len(), 5, "{class:?}");
        // The failed attempt kept the history.
        assert_eq!(reqs[2].messages[..], reqs[1].messages[..3]);
        // The second attempt summarized the whole history and replaced it.
        assert_eq!(reqs[3].messages.len(), 6);
        assert_eq!(reqs[4].messages.len(), 1);
        let ev = events(&e.store, s.id());
        assert_eq!(
            started(&ev),
            vec![
                (CompactionReason::Threshold, 3),
                (CompactionReason::Threshold, 5)
            ]
        );
        assert_eq!(replaced(&ev).len(), 1);
        // A failed request logs no turn and is not rebuilt.
        let mut sent = reqs.clone();
        sent.remove(1);
        assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), sent);
    }
}

#[tokio::test]
async fn non_shrinking_summary_keeps_history() {
    let e = env();
    let script = vec![
        read("r1", "f.txt", 2 * AT),
        // Output at half the prompt: not under it.
        summary("A LONG SUMMARY", 2 * AT, AT),
        end("done"),
    ];
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            background: false,
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[2].messages[..], reqs[1].messages[..3]);
    let ev = events(&e.store, s.id());
    assert_eq!(started(&ev).len(), 1);
    assert!(replaced(&ev).is_empty());
}

#[tokio::test]
async fn an_unanswered_paused_call_prevents_compaction_but_allows_ordinary_requests() {
    let e = env();
    let script = vec![
        turn(
            vec![tool_use("r", "Read", json!({"file_path": "f.txt"}))],
            StopReason::PauseTurn,
            usage(2 * AT, 10),
        ),
        turn(vec![text("one")], StopReason::EndTurn, usage(2 * AT, 10)),
        turn(vec![text("two")], StopReason::EndTurn, usage(2 * AT, 10)),
    ];
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            inbox: Some(Arc::new(TwoTurns::default())),
            ..Opts::default()
        },
    );
    let outcome = s.run("go".into(), CancellationToken::new()).await;
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 3);
    assert_eq!(outcome, completed("two"));
    assert_eq!(reqs[2].messages[..2], reqs[1].messages);
    assert_eq!(reqs[2].messages[2].content, [text("one")]);
    assert_eq!(reqs[2].messages[3].content, [text("next")]);

    // The old exchange is still in history after reopening.
    let next = Arc::new(FakeProvider::new(vec![end("three")]));
    let mut s = resume(&e, s, next.clone());
    assert_eq!(
        s.run("again".into(), CancellationToken::new()).await,
        completed("three")
    );
    let log = events(&e.store, s.id());
    assert!(started(&log).is_empty());
    assert!(replaced(&log).is_empty());
    assert!(!log.iter().any(|e| matches!(e, LogEvent::ToolResult { .. })));
    let resumed = next.requests();
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].messages[..4], reqs[2].messages);
    assert_eq!(
        rebuild_requests(&e.store, s.id()).unwrap(),
        [reqs, resumed].concat()
    );
}

#[tokio::test]
async fn overflow_keeps_the_whole_paused_exchange() {
    for pauses in [1, 2] {
        let e = env();
        let mut script = vec![turn(
            vec![tool_use("r", "Read", json!({"file_path": "f.txt"}))],
            StopReason::PauseTurn,
            usage(AT, 10),
        )];
        if pauses == 2 {
            script.push(turn(
                vec![text("still going")],
                StopReason::PauseTurn,
                usage(AT, 10),
            ));
        }
        script.extend([
            err(ErrorClass::ContextOverflow),
            summary("SUMMARY", AT, 10),
            end("done"),
        ]);
        let (mut s, fake) = session(&e, script, Opts::default());
        let outcome = s.run("go".into(), CancellationToken::new()).await;
        let reqs = fake.requests();
        let log = events(&e.store, s.id());
        if pauses == 1 {
            assert_eq!(outcome, completed("done"));
            assert_eq!(started(&log), [(CompactionReason::Overflow, 1)]);
            assert_eq!(
                reqs[2].messages,
                [reqs[0].messages[0].clone(), instruction()]
            );
            assert_eq!(reqs[3].messages[1..], reqs[1].messages[1..]);
            assert_eq!(reqs[3].origins[1..], reqs[1].origins[1..]);
        } else {
            assert_eq!(
                outcome,
                TurnOutcome::Failed {
                    class: ErrorClass::ContextOverflow
                }
            );
            assert!(started(&log).is_empty());
            assert_eq!(reqs.len(), 3);
            assert_eq!(reqs[2].messages[..2], reqs[1].messages);
        }
        assert!(!log.iter().any(|e| matches!(e, LogEvent::ToolResult { .. })));
        // Stopping here leaves a call in an earlier reply. Repair the complete
        // run on resume, before considering a new boundary.
        let mut script = vec![end("done")];
        if pauses == 2 {
            script.insert(0, summary("fresh", AT, 10));
        }
        let next = Arc::new(FakeProvider::new(script));
        let mut s = resume(&e, s, next.clone());
        assert_eq!(
            s.run("again".into(), CancellationToken::new()).await,
            completed("done")
        );
        let requests = next.requests();
        let repair = &requests[0].messages[3];
        assert!(
            matches!(&repair.content[..], [ContentBlock::ToolResult { tool_use_id, is_error: true, .. }] if tool_use_id == "r")
        );
    }
}

#[tokio::test]
async fn overflow_compacts_and_retries_once() {
    let e = env();
    let script = vec![
        read("r1", "f.txt", 100),
        err(ErrorClass::ContextOverflow),
        summary("SUMMARY", 100, 10),
        end("done"),
    ];
    // No threshold: only the overflow compacts.
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            compact_at: None,
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 4);
    // The summary covers only the messages of the last request that succeeded.
    assert_eq!(reqs[2].messages.len(), reqs[0].messages.len() + 1);
    assert_eq!(reqs[2].messages[..1], reqs[0].messages[..]);
    assert_eq!(reqs[2].messages[1], instruction());
    // The retry carries the summary, then the messages added since, unchanged.
    assert_eq!(reqs[3].messages.len(), 3);
    assert_eq!(
        texts(&reqs[3].messages[0])[0],
        "<fusor_summary>\nSUMMARY\n</fusor_summary>"
    );
    assert_eq!(reqs[3].messages[1..], reqs[1].messages[1..]);
    let ev = events(&e.store, s.id());
    assert_eq!(started(&ev), vec![(CompactionReason::Overflow, 1)]);
    assert_eq!(replaced(&ev)[0].0, 1);
    // Failed requests are not rebuilt; every other one is.
    assert_eq!(
        rebuild_requests(&e.store, s.id()).unwrap(),
        vec![reqs[0].clone(), reqs[2].clone(), reqs[3].clone()]
    );
}

#[tokio::test]
async fn overflow_summary_sends_less_than_the_rejected_request() {
    let e = env();
    fs::write(e.root.join("big.txt"), "line of text\n".repeat(1_500)).unwrap();
    let script = vec![
        read("r1", "big.txt", 100),
        err(ErrorClass::ContextOverflow),
        summary("SUMMARY", 100, 10),
        end("done"),
    ];
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            compact_at: None,
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert!(
        size(&reqs[2]) < size(&reqs[1]),
        "{} >= {}",
        size(&reqs[2]),
        size(&reqs[1])
    );
}

#[tokio::test]
async fn compactor_error_keeps_the_history_and_fails_the_compaction() {
    let e = env();
    let script = vec![
        read("r1", "f.txt", 2 * AT),
        summary("SUMMARY", 2 * AT, 10),
        read("r2", "f.txt", 2 * AT),
        end("done"),
    ];
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            background: false,
            compactor: Some(Arc::new(Unreadable)),
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 4);
    // The summary was asked for, but the history it would replace stays whole.
    assert_eq!(reqs[1].messages.last(), Some(&instruction()));
    assert_eq!(reqs[2].messages[..], reqs[1].messages[..3]);
    // The cycle failed like a rejected summary: no second threshold compaction.
    assert_eq!(reqs[3].messages.len(), 5);
    assert!(replaced(&events(&e.store, s.id())).is_empty());
    assert_eq!(
        closed(&events(&e.store, s.id())),
        [CompactionDisposition::Rejected]
    );
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
}

#[tokio::test]
async fn rejected_summary_then_ordinary_turn_rebuilds() {
    let e = env();
    let (mut s, mut d) = Driver::new(
        &e,
        vec![summary("one", BG_START, 10), end("two"), end("done")],
        vec![summary("NOT SMALLER", BG_START, BG_START)],
        false,
    );
    let outcome = d
        .run(&mut s, async |d| {
            d.idle().await;
            d.chat.send("again");
            d.release(2).await;
            d.chat.wait(Pause::EndTurn).await;
            d.held.release_at(1);
            let log = wait_log(&e, &d.id, |event| {
                matches!(event, LogEvent::CompactionClosed { .. })
            })
            .await;
            assert_eq!(closed(&log), [CompactionDisposition::Rejected]);
            d.chat.send("last");
            assert_eq!(d.release(3).await.messages.len(), 5);
            d.chat.wait(Pause::EndTurn).await;
            d.chat.quit();
        })
        .await;
    assert_eq!(outcome, completed("done"));
    let mut reqs = d.held.requests();
    assert_eq!(reqs.len(), 4);
    reqs.swap(1, 2);
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
}

#[tokio::test]
async fn loaded_instructions_survive_compaction() {
    let e = env();
    fs::create_dir_all(e.root.join("sub")).unwrap();
    fs::write(e.root.join("sub/CLAUDE.md"), "Nested rule: use tabs.\n").unwrap();
    fs::write(e.root.join("sub/f.txt"), "content\n").unwrap();
    let od = on_demand(&e);
    let script = vec![
        read("r1", "sub/f.txt", 2 * AT),
        summary("SUMMARY", 2 * AT, 10),
        end("done"),
    ];
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            background: false,
            on_demand: Some(od),
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    // The nested file arrived as a system message before compaction.
    let placed = reqs[1]
        .messages
        .iter()
        .find(|m| m.role == Role::System)
        .expect("the nested instructions were placed");
    let body = texts(placed)[0];
    assert!(body.contains("Nested rule: use tabs."), "{body}");
    // The replaced history holds it byte for byte, before "Continue from here."
    let after = texts(&reqs[2].messages[0]);
    assert_eq!(after.len(), 3);
    assert_eq!(after[1], body);
    assert_eq!(after[2], "Continue from here.");
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
}

#[tokio::test]
async fn second_overflow_fails_the_turn() {
    let e = env();
    let script = vec![
        read("r1", "f.txt", 100),
        err(ErrorClass::ContextOverflow),
        summary("SUMMARY", 100, 10),
        err(ErrorClass::ContextOverflow),
    ];
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            compact_at: None,
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        TurnOutcome::Failed {
            class: ErrorClass::ContextOverflow
        }
    );
    assert_eq!(fake.requests().len(), 4);
    assert_eq!(started(&events(&e.store, s.id())).len(), 1);
}

#[tokio::test]
async fn no_window_no_compaction() {
    // An unknown window, or compaction turned off, sets no threshold.
    assert_eq!(compact_at(None, true, None), None);
    assert_eq!(compact_at(None, true, Some(200_000)), None);
    assert_eq!(compact_at(Some(1_000_000), false, None), None);
    // 85% of the smaller of the window and `autoCompactWindow`.
    assert_eq!(compact_at(Some(1_000_000), true, None), Some(850_000));
    assert_eq!(
        compact_at(Some(1_000_000), true, Some(200_000)),
        Some(170_000)
    );
    assert_eq!(
        compact_at(Some(128_000), true, Some(200_000)),
        Some(108_800)
    );

    let e = env();
    let script = vec![
        read("r1", "f.txt", 900_000),
        read("r2", "f.txt", 950_000),
        end("done"),
    ];
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            compact_at: None,
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    assert_eq!(fake.requests().len(), 3);
    assert!(started(&events(&e.store, s.id())).is_empty());
}

#[tokio::test]
async fn overflow_does_not_repeat_instructions_loaded_after_the_summarized_range() {
    // The read whose result overflowed also brought in a nested CLAUDE.md. Its system message
    // stays in the kept tail, so the summary message must not carry it a second time.
    let e = env();
    fs::create_dir_all(e.root.join("sub")).unwrap();
    fs::write(e.root.join("sub/CLAUDE.md"), "Nested rule: use tabs.\n").unwrap();
    fs::write(e.root.join("sub/f.txt"), "content\n").unwrap();
    let script = vec![
        read("r1", "sub/f.txt", 100),
        err(ErrorClass::ContextOverflow),
        summary("SUMMARY", 100, 10),
        end("done"),
    ];
    let (mut s, fake) = session(
        &e,
        script,
        Opts {
            compact_at: None,
            on_demand: Some(on_demand(&e)),
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 4);
    assert_eq!(
        texts(&reqs[3].messages[0]),
        vec![
            "<fusor_summary>\nSUMMARY\n</fusor_summary>",
            "Continue from here."
        ]
    );
    let copies = reqs[3]
        .messages
        .iter()
        .flat_map(texts)
        .filter(|t| t.contains("Nested rule: use tabs."))
        .count();
    assert_eq!(copies, 1);
    assert_eq!(
        rebuild_requests(&e.store, s.id()).unwrap(),
        vec![reqs[0].clone(), reqs[2].clone(), reqs[3].clone()]
    );
}

#[tokio::test]
async fn interrupted_compaction_tells_the_ui_it_ended() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let held = Arc::new(HeldProvider::new(vec![
        read("r1", "f.txt", 2 * AT),
        summary("SUMMARY", 2 * AT, 10),
    ]));
    let mut s = session_on(
        &e,
        held.clone(),
        Opts {
            background: false,
            live: Some(tx),
            ..Opts::default()
        },
    );
    // The first request goes through; the summary request is held until the cancel.
    held.release();
    let cancel = CancellationToken::new();
    let watch = async {
        while let Some(ev) = rx.recv().await {
            if matches!(ev, LiveEvent::CompactionStarted { .. }) {
                cancel.cancel();
                break;
            }
        }
    };
    let (outcome, ()) = tokio::join!(s.run("go".into(), cancel.clone()), watch);
    assert_eq!(outcome, TurnOutcome::Interrupted);
    assert_eq!(
        closed(&events(&e.store, s.id())),
        [CompactionDisposition::Cancelled]
    );
    let mut rest = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        rest.push(ev);
    }
    assert!(
        rest.contains(&LiveEvent::CompactionDone { accepted: false }),
        "{rest:?}"
    );
}

#[tokio::test]
async fn exhausted_overflow_refusal_wins_over_a_simultaneous_interrupt() {
    interrupt_before_overflow_summary(true).await;
}

#[tokio::test]
async fn serial_overflow_interrupted_before_send_logs_cancellation_and_ends_its_notice() {
    interrupt_before_overflow_summary(false).await;
}

async fn interrupt_before_overflow_summary(exhaust: bool) {
    use fusor_protocol::SessionOutcome;

    let e = env();
    let billed = usage(50, 1);
    let fake = Arc::new(FakeProvider::new(vec![
        read("r", "f.txt", 100),
        Err(ProviderError {
            usage: Some(billed),
            ..err(ErrorClass::ContextOverflow).unwrap_err()
        }),
        end("done"),
    ]));
    let provider = Arc::new(InFlight {
        inner: fake.clone(),
        action: Mutex::new(None),
    });
    let interrupt = Arc::new(TurnInterrupt::new());
    let (tx, mut live) = mpsc::unbounded_channel();
    let inbox = Arc::new(AtSafePoint::default());
    let mut deps = session_deps(
        &e,
        provider.clone(),
        Opts {
            inbox: Some(inbox.clone()),
            live: Some(tx),
            interrupt: Some(interrupt.clone()),
            ..Opts::default()
        },
    );
    // Arm Esc for the poll that returns the second request's refusal.
    *inbox.0.lock().unwrap() = Some(Box::new(move || {
        *provider.action.lock().unwrap() = Some(Box::new(move || interrupt.fire()));
    }));
    let price = &prices().models[MODEL];
    let cost = turn_cost(price, &usage(100, 10)) + turn_cost(price, &billed);
    let mut config = cfg(None);
    config.budget_usd = exhaust.then_some(cost);
    deps.meter = Arc::new(SpendMeter::new(config.budget_usd, None));
    let mut s = Session::new(deps, config).unwrap();
    let out = s.run("go".into(), CancellationToken::new()).await;
    let records = e.store.read_log(s.id()).unwrap();
    let log: Vec<_> = records.iter().map(|r| &r.event).collect();
    let notices: Vec<_> = live_events(&mut live)
        .into_iter()
        .filter(|ev| {
            matches!(
                ev,
                LiveEvent::CompactionStarted { .. }
                    | LiveEvent::CompactionDone { .. }
                    | LiveEvent::Paused(Pause::Interrupted | Pause::BudgetReached)
            )
        })
        .collect();
    assert!(matches!(log[..], [
        LogEvent::SessionStarted { .. }, LogEvent::HistoryMessage { .. },
        LogEvent::ModelTurn { compaction: None, .. }, LogEvent::ToolCall { .. },
        LogEvent::ToolResult { .. }, LogEvent::HistoryMessage { .. },
        LogEvent::ProviderError { class: ErrorClass::ContextOverflow, usage: Some(u), compaction: None, .. },
        ..
    ] if *u == billed));
    if exhaust {
        assert_eq!(
            out,
            TurnOutcome::Failed {
                class: ErrorClass::ContextOverflow
            }
        );
        assert_eq!(s.spend_usd(), cost);
        assert_eq!(fake.requests().len(), 2);
        assert!(notices.is_empty());
        assert!(matches!(
            log[7..],
            [LogEvent::SessionEnded {
                outcome: SessionOutcome::Failed {
                    class: ErrorClass::ContextOverflow
                }
            }]
        ));
    } else {
        assert_eq!(out, completed("done"));
        assert!(matches!(log[7..], [
            LogEvent::CompactionStarted { reason: CompactionReason::Overflow, messages: 1, background: Some(false), .. },
            LogEvent::CompactionClosed { id, disposition: CompactionDisposition::Cancelled, join_reason: None, waited_ms: None },
            LogEvent::HistoryMessage { .. }, LogEvent::ModelTurn { compaction: None, .. },
            LogEvent::SessionEnded { outcome: SessionOutcome::Completed }
        ] if *id == records[7].seq));
        assert_eq!(
            notices,
            [
                LiveEvent::CompactionStarted {
                    reason: CompactionReason::Overflow
                },
                LiveEvent::CompactionDone { accepted: false },
                LiveEvent::Paused(Pause::Interrupted),
            ]
        );
        let sent = fake.requests();
        assert_eq!(sent.len(), 3);
        assert_eq!(texts(sent[2].messages.last().unwrap()), ["go on"]);
    }
}

#[tokio::test]
async fn interrupted_overflow_compaction_leaves_the_next_overflow_its_attempt() {
    // Esc during an overflow's summary pauses the session; the request after the resume
    // overflows again and gets its own compaction rather than failing the turn.
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let held = Arc::new(HeldProvider::new(vec![
        read("r1", "f.txt", 100),
        err(ErrorClass::ContextOverflow),
        summary("FIRST", 100, 10),
        err(ErrorClass::ContextOverflow),
        summary("SECOND", 100, 10),
        end("done"),
    ]));
    let interrupt = Arc::new(TurnInterrupt::new());
    let mut s = session_on(
        &e,
        held.clone(),
        Opts {
            compact_at: None,
            live: Some(tx),
            inbox: Some(Arc::new(Waits(Mutex::new(
                vec![Some(vec![LeadEvent::human("go on")])].into(),
            )))),
            interrupt: Some(interrupt.clone()),
            ..Opts::default()
        },
    );
    held.release();
    let watch = async {
        while let Some(ev) = rx.recv().await {
            if matches!(ev, LiveEvent::CompactionStarted { .. }) {
                // The first summary is held: interrupt it, then let the rest through.
                interrupt.fire();
                for _ in 0..3 {
                    held.release();
                }
                break;
            }
        }
    };
    let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), watch);
    assert_eq!(outcome, completed("done"));
    let reqs = held.requests();
    assert_eq!(reqs.len(), 6);
    assert_eq!(
        texts(&reqs[5].messages[0])[0],
        "<fusor_summary>\nSECOND\n</fusor_summary>"
    );
    let ev = events(&e.store, s.id());
    assert_eq!(
        started(&ev).into_iter().map(|(r, _)| r).collect::<Vec<_>>(),
        vec![CompactionReason::Overflow, CompactionReason::Overflow]
    );
    assert_eq!(replaced(&ev).len(), 1);
    // The failed requests and the interrupted summary log no turn and are not rebuilt.
    assert_eq!(
        rebuild_requests(&e.store, s.id()).unwrap(),
        vec![reqs[0].clone(), reqs[4].clone(), reqs[5].clone()]
    );
}

#[tokio::test]
async fn each_reply_is_filed_under_the_destination_that_produced_it() {
    let e = env();
    let inbox = Arc::new(TwoTurns::default());
    let script = vec![read("r1", "f.txt", 100), end("one"), end("two")];
    let (mut s, fake) = routed_session(&e, script, Some(inbox.clone()));
    let switch = s.model_switch();
    inbox.then(move || switch.request(routed_change(LUNA)).unwrap());
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("two")
    );
    let reqs = fake.requests();
    let a = Some(Destination::of(&upstream(OPUS)));
    assert_eq!(reqs[0].origins, [None]);
    assert_eq!(reqs[1].origins, [None, a.clone(), None]);
    assert_eq!(reqs[2].model, LUNA);
    assert_eq!(reqs[2].origins, [None, a.clone(), None, a, None]);
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
}

// The person speaks alongside a Read result, then again after the second vendor answers.
async fn there_and_back(compact: bool) -> Vec<ModelRequest> {
    let e = env();
    let inbox = Arc::new(TwoTurns::default());
    let first = turn(
        vec![
            ContentBlock::Raw(json!({"type":"reasoning.text","text":"first detail"})),
            tool_use("read:1", "Read", json!({"file_path":"f.txt"})),
        ],
        StopReason::ToolUse,
        usage(100, 10),
    );
    let second = turn(
        vec![
            ContentBlock::Raw(json!({"type":"reasoning.encrypted","data":"second detail"})),
            text("second"),
        ],
        StopReason::EndTurn,
        usage(100, 10),
    );
    let mut script = vec![first, second];
    if compact {
        script.push(summary("SUMMARY", 1000, 10));
    }
    script.push(end("back"));
    let (mut s, fake) = routed_session(&e, script, Some(inbox.clone()));
    let switch = s.model_switch();
    inbox.bring(vec![LeadEvent::human("go on")]);
    inbox.then(move || switch.request(routed_change(LUNA)).unwrap());
    let switch = s.model_switch();
    let mut back = routed_change(OPUS);
    back.compact_always = compact;
    inbox.then(move || switch.request(back).unwrap());
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("back")
    );
    let reqs = fake.requests();
    assert_eq!(
        switches(&events(&e.store, s.id())),
        [(OPUS, LUNA), (LUNA, OPUS)]
    );
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
    reqs
}

#[tokio::test]
async fn a_change_back_sends_the_first_destinations_turns_as_they_were() {
    let reqs = there_and_back(false).await;
    assert_eq!(reqs.len(), 3);
    let away = openrouter::build_body(&reqs[1], false);
    assert!(!away.to_string().contains("first detail"));
    assert!(!away.to_string().contains("read:1"));
    assert_eq!(reqs[2].messages[..reqs[1].messages.len()], reqs[1].messages);
    let back = openrouter::build_body(&reqs[2], false);
    let messages = back["messages"].as_array().unwrap();
    let assistants: Vec<_> = messages
        .iter()
        .filter(|m| m["role"] == "assistant")
        .collect();
    assert_eq!(assistants.len(), 2);
    assert_eq!(
        assistants[0]["reasoning_details"],
        json!([{"type":"reasoning.text","text":"first detail"}])
    );
    assert_eq!(assistants[0]["tool_calls"][0]["id"], "read:1");
    assert!(
        messages
            .iter()
            .any(|m| m["role"] == "tool" && m["tool_call_id"] == "read:1")
    );
    assert_eq!(assistants[1]["content"], "second");
    assert!(assistants[1].get("reasoning_details").is_none());
    assert!(!back.to_string().contains("second detail"));
}

#[tokio::test]
async fn a_summary_has_no_origin_and_its_request_carries_the_origins_it_summarises() {
    let reqs = there_and_back(true).await;
    assert_eq!(reqs.len(), 4);
    let summary = &reqs[2];
    assert_eq!(summary.model, LUNA);
    assert_eq!(summary.messages.last(), Some(&instruction()));
    assert_eq!(
        summary.origins,
        [
            None,
            Some(Destination::of(&upstream(OPUS))),
            None,
            Some(Destination::of(&upstream(LUNA))),
            None,
            None,
        ]
    );
    let wire = openrouter::build_body(summary, false).to_string();
    assert!(!wire.contains("first detail"));
    assert!(wire.contains("second detail"));
    assert_eq!(reqs[3].model, OPUS);
    assert_eq!(reqs[3].origins, [None]);
    assert_eq!(
        texts(&reqs[3].messages[0])[0],
        "<fusor_summary>\nSUMMARY\n</fusor_summary>"
    );
}

#[tokio::test]
async fn blocking_summary_round_trips() {
    use CompactionReason::{Overflow, Requested, Threshold};

    for (reason, cut) in [(Threshold, 4), (Requested, 4), (Overflow, 1)] {
        let e = env();
        fs::create_dir(e.root.join("sub")).unwrap();
        fs::write(e.root.join("sub/CLAUDE.md"), "Use tabs.").unwrap();
        fs::write(e.root.join("sub/f.txt"), "content").unwrap();
        let mut script = vec![read("r1", "sub/f.txt", 2 * AT)];
        if reason == Overflow {
            script.push(err(ErrorClass::ContextOverflow));
        }
        script.extend([summary(" SUMMARY ", 3 * AT, 20), end("done")]);
        let (mut s, fake) = session(
            &e,
            script,
            Opts {
                background: false,
                compact_at: (reason == Threshold).then_some(AT),
                after_first: (reason == Requested).then(|| SwitchRequest {
                    compact_always: true,
                    ..change(OTHER, None)
                }),
                on_demand: Some(on_demand(&e)),
                ..Opts::default()
            },
        );
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            completed("done")
        );
        let log = events(&e.store, s.id());
        assert_eq!(started(&log), [(reason, cut)]);
        let mut sent = fake.requests();
        let refused = (reason == Overflow).then(|| sent.remove(1));
        let [first, summary, next] = sent.as_slice() else {
            panic!("expected three successful calls for {reason:?}");
        };
        let origin = Some(Destination::of(&model(MODEL)));
        let history = refused.as_ref().unwrap_or(summary);
        assert_eq!(history.origins[..4], [None, origin, None, None]);
        assert_eq!(history.messages[0], first.messages[0]);
        assert!(has_result(&history.messages[2]));
        let body = texts(&history.messages[3])[0];
        assert!(body.contains("Use tabs."));
        let mut expected = first.clone();
        expected.messages = history.messages[..cut as usize].to_vec();
        expected.origins = history.origins[..cut as usize].to_vec();
        expected.messages.push(instruction());
        expected.origins.push(None);
        assert_eq!(*summary, expected);
        assert_eq!(replaced(&log), [(cut, next.messages[0].clone())]);
        assert_eq!(next.origins[0], None);
        let mut blocks = vec!["<fusor_summary>\nSUMMARY\n</fusor_summary>"];
        if reason == Overflow {
            assert_eq!(next.messages[1..], history.messages[1..]);
            assert_eq!(next.origins[1..], history.origins[1..]);
        } else {
            assert_eq!(next.messages.len(), 1);
            blocks.push(body);
        }
        blocks.push("Continue from here.");
        assert_eq!(texts(&next.messages[0]), blocks);
        let last = if reason == Requested { OTHER } else { MODEL };
        assert_eq!(next.model, last);
        let rates = prices().models;
        let spend = turn_cost(&rates[MODEL], &usage(2 * AT, 10))
            + turn_cost(&rates[MODEL], &usage(3 * AT, 20))
            + turn_cost(&rates[last], &usage(100, 10));
        assert_eq!(s.spend_usd(), spend);
        assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), sent);
        assert_eq!(resume(&e, s, fake).spend_usd(), spend);
    }
}

#[tokio::test]
async fn a_shared_plan_stop_does_not_repeat_a_serial_threshold_summary() {
    serial_with_plan_stop(CompactionReason::Threshold, false).await;
}

#[tokio::test]
async fn a_shared_plan_stop_does_not_repeat_a_serial_overflow_summary() {
    serial_with_plan_stop(CompactionReason::Overflow, false).await;
}

#[tokio::test]
async fn a_shared_plan_stop_during_reinjection_keeps_the_serial_summary() {
    for reason in [CompactionReason::Threshold, CompactionReason::Overflow] {
        serial_with_plan_stop(reason, true).await;
    }
}

async fn serial_with_plan_stop(reason: CompactionReason, during_install: bool) {
    use fusor_protocol::{Access, Billing, CompactionLink};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Plan {
        epoch: AtomicU64,
        during_install: bool,
    }
    impl Compactor for Plan {
        fn plan_epoch(&self) -> Option<u64> {
            Some(self.epoch.load(Ordering::Relaxed))
        }
        fn reinject(&self) -> Result<Vec<ContentBlock>, String> {
            if self.during_install {
                self.epoch.fetch_add(1, Ordering::Relaxed);
            }
            Ok(vec![text("current plan")])
        }
    }

    let e = env();
    let overflow = reason == CompactionReason::Overflow;
    let cut = if overflow { 1 } else { 3 };
    let plan = Arc::new(Plan {
        epoch: AtomicU64::new(0),
        during_install,
    });
    let mut ordinary = vec![summary("one", 2 * AT, 10)];
    if overflow {
        ordinary.push(err(ErrorClass::ContextOverflow));
    }
    ordinary.push(end("done"));
    let held = Arc::new(
        HeldProvider::indexed(
            ordinary,
            vec![summary("first", 3 * AT, 20), summary("second", 4 * AT, 30)],
        )
        .with_id(ProviderId::OpenAi)
        .on_plan(),
    );
    let mut deps = session_deps(
        &e,
        held.clone(),
        Opts {
            compactor: Some(plan.clone()),
            inbox: Some(Arc::new(TwoTurns::default())),
            ..Opts::default()
        },
    );
    deps.policy.unattended = false;
    let meter = deps.meter.clone();
    let mut config = cfg((!overflow).then_some(AT));
    config.model = openai();
    config.compact_background = false;
    let mut s = Session::new(deps, config).unwrap();

    // A sidekick stops and reopens shared plan access once per summary.
    // Even an erroneous second attempt gets a complete, billable response.
    let release = async {
        for i in 0.. {
            let req = held.wait_for(i).await;
            assert!(i < 4, "more than two serial attempts");
            if !during_install && req.messages.last() == Some(&instruction()) {
                plan.epoch.fetch_add(1, Ordering::Relaxed);
            }
            held.release_at(i);
        }
    };
    let outcome = tokio::select! {
        out = s.run("go".into(), CancellationToken::new()) => out,
        () = release => unreachable!(),
    };
    let records = e.store.read_log(s.id()).unwrap();
    let log: Vec<_> = records.iter().map(|r| r.event.clone()).collect();
    assert_eq!(started(&log), [(reason, cut)]);
    assert!(closed(&log).is_empty());
    assert_eq!(plan.epoch.load(Ordering::Relaxed), 1);
    assert_eq!(outcome, completed("done"));
    assert_eq!(s.spend_usd(), Decimal::ZERO);
    assert_eq!(
        meter.totals(),
        (Decimal::ZERO, true, Some(usage(5 * AT + 100, 40)))
    );

    let mut sent = held.requests();
    let mut full = sent[0].clone();
    full.messages.extend([
        end("one").unwrap().message,
        Message {
            role: Role::User,
            content: vec![text("next")],
        },
    ]);
    full.origins
        .extend([Some(Destination::of(&openai())), None]);
    if overflow {
        assert_eq!(sent.remove(1), full);
    }
    let mut private = if overflow {
        sent[0].clone()
    } else {
        full.clone()
    };
    private.messages.push(instruction());
    private.origins.push(None);
    let replacement = Message {
        role: Role::User,
        content: vec![
            text("<fusor_summary>\nfirst\n</fusor_summary>"),
            text("current plan"),
            text("Continue from here."),
        ],
    };
    full.messages.splice(..cut as usize, [replacement.clone()]);
    full.origins.splice(..cut as usize, [None]);
    assert_eq!(sent[1..], [private, full]);
    assert_eq!(replaced(&log), [(cut, replacement)]);
    let i = records
        .iter()
        .position(|r| matches!(r.event, LogEvent::CompactionStarted { .. }))
        .unwrap();
    let id = records[i].seq;
    let expected = CompactionLink { id, messages: cut };
    if overflow {
        assert!(matches!(
            &log[i - 1],
            LogEvent::ProviderError {
                class: ErrorClass::ContextOverflow,
                billing: Some(Billing::Plan),
                compaction: None,
                ..
            }
        ));
    }
    assert!(matches!(&log[i..], [
        LogEvent::CompactionStarted {
            background: Some(false), access: Some(Access::Plan), model: Some(m), ..
        },
        LogEvent::ModelTurn {
            compaction: Some(link), billing: Some(Billing::Plan), usage: billed, cost_usd, ..
        },
        LogEvent::HistoryReplaced {
            id: Some(installed), join_reason: None, waited_ms: None, ..
        },
        LogEvent::ModelTurn { compaction: None, .. },
        LogEvent::SessionEnded { .. }
    ] if *m == openai() && *link == expected && *installed == id
        && *billed == usage(3 * AT, 20) && cost_usd.is_zero()));
    // Plan requests carry no output limit on the wire.
    for request in &mut sent {
        request.max_tokens = 0;
    }
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), sent);
}

#[tokio::test]
async fn late_interrupt_installs_the_threshold_summary() {
    late_summary_interrupt(CompactionReason::Threshold, 3).await;
}

#[tokio::test]
async fn late_interrupt_installs_the_overflow_summary() {
    late_summary_interrupt(CompactionReason::Overflow, 1).await;
}

async fn late_summary_interrupt(reason: CompactionReason, cut: u32) {
    struct InterruptOnDone(Arc<FakeProvider>, Arc<TurnInterrupt>);

    #[async_trait]
    impl Provider for InterruptOnDone {
        fn id(&self) -> ProviderId {
            self.0.id()
        }

        async fn stream(
            &self,
            req: &ModelRequest,
        ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
            use futures::StreamExt;
            let stream = self.0.stream(req).await?;
            let interrupt = self.1.clone();
            Ok(stream
                .inspect(move |event| {
                    // Only the first summary reports this prompt size. Esc fires in
                    // the poll that returns its final event, never on the next turn.
                    if matches!(event, Ok(StreamEvent::Done { usage, .. }) if usage.input == 3 * AT)
                    {
                        interrupt.fire();
                    }
                })
                .boxed())
        }
    }

    let e = env();
    let overflow = reason == CompactionReason::Overflow;
    let mut script = vec![read("r1", "f.txt", 2 * AT)];
    if overflow {
        script.push(err(ErrorClass::ContextOverflow));
    }
    script.extend([summary("SUMMARY", 3 * AT, 20), end("done")]);
    let fake = Arc::new(FakeProvider::new(script));
    let interrupt = Arc::new(TurnInterrupt::new());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut s = session_on(
        &e,
        Arc::new(InterruptOnDone(fake.clone(), interrupt.clone())),
        Opts {
            background: false,
            compact_at: (!overflow).then_some(AT),
            interrupt: Some(interrupt),
            live: Some(tx),
            inbox: Some(Arc::new(AtSafePoint::default())),
            ..Opts::default()
        },
    );
    let outcome = s.run("go".into(), CancellationToken::new()).await;
    let log = events(&e.store, s.id());
    assert_eq!(started(&log), [(reason, cut)]);
    assert!(log.windows(4).any(|w| matches!(w, [
        LogEvent::CompactionStarted { .. },
        LogEvent::ModelTurn { usage: billed, .. },
        LogEvent::HistoryReplaced { .. },
        LogEvent::HistoryMessage { message, .. },
    ] if *billed == usage(3 * AT, 20) && texts(message) == ["go on"])));
    let notices: Vec<_> = live_events(&mut rx)
        .into_iter()
        .filter(|event| {
            matches!(
                event,
                LiveEvent::CompactionDone { .. } | LiveEvent::Paused(Pause::Interrupted)
            )
        })
        .collect();
    assert_eq!(
        notices,
        [
            LiveEvent::CompactionDone { accepted: true },
            LiveEvent::Paused(Pause::Interrupted),
        ]
    );
    assert_eq!(outcome, completed("done"));
    let mut sent = fake.requests();
    if overflow {
        let refused = sent.remove(1);
        assert_eq!(sent[2].messages[1..3], refused.messages[1..]);
    }
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[1].messages.last(), Some(&instruction()));
    assert_eq!(replaced(&log), [(cut, sent[2].messages[0].clone())]);
    assert_eq!(texts(sent[2].messages.last().unwrap()), ["go on"]);
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), sent);
    let price = &prices().models[MODEL];
    let spend = turn_cost(price, &usage(2 * AT, 10))
        + turn_cost(price, &usage(3 * AT, 20))
        + turn_cost(price, &usage(100, 10));
    assert_eq!(s.spend_usd(), spend);
    assert_eq!(resume(&e, s, fake).spend_usd(), spend);
}

// Leave space for the tools and deliberately choose a threshold that isn't a multiple of ten.
const BG_AT: u64 = 100_001;
const BG_START: u64 = 90_001;

struct Chat {
    pauses: mpsc::UnboundedReceiver<Pause>,
    messages: mpsc::UnboundedSender<Option<Vec<LeadEvent>>>,
}

impl Chat {
    async fn wait(&mut self, why: Pause) {
        assert_eq!(self.pauses.recv().await, Some(why));
    }

    fn send(&self, message: &str) {
        self.messages
            .send(Some(vec![LeadEvent::human(message)]))
            .unwrap();
    }

    fn quit(&self) {
        self.messages.send(None).unwrap();
    }
}

fn chat() -> (Arc<dyn Inbox>, Chat) {
    struct ChatInbox {
        pauses: mpsc::UnboundedSender<Pause>,
        messages: tokio::sync::Mutex<mpsc::UnboundedReceiver<Option<Vec<LeadEvent>>>>,
    }

    #[async_trait]
    impl Inbox for ChatInbox {
        async fn at_safe_point(&self) -> SafePoint {
            SafePoint::default()
        }

        async fn wait(&self, why: Pause, cancel: &CancellationToken) -> Option<Vec<LeadEvent>> {
            self.pauses.send(why).unwrap();
            let mut messages = self.messages.lock().await;
            tokio::select! {
                _ = cancel.cancelled() => None,
                reply = messages.recv() => reply.flatten(),
            }
        }
    }

    let (pauses, rx) = mpsc::unbounded_channel();
    let (tx, messages) = mpsc::unbounded_channel();
    (
        Arc::new(ChatInbox {
            pauses,
            messages: tokio::sync::Mutex::new(messages),
        }),
        Chat {
            pauses: rx,
            messages: tx,
        },
    )
}

async fn wait_log(e: &Env, id: &SessionId, ready: impl Fn(&LogEvent) -> bool) -> Vec<LogEvent> {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let log = events(&e.store, id);
            if log.iter().any(&ready) {
                return log;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("expected a log record")
}

fn summary_logged(event: &LogEvent) -> bool {
    matches!(
        event,
        LogEvent::ModelTurn {
            compaction: Some(_),
            ..
        }
    )
}

type Reply = Result<ScriptedTurn, ProviderError>;

/// Hold foreground retries until the test has observed the wait notice.
#[derive(Default)]
struct RetryClock {
    time: FakeClock,
    retry: tokio::sync::Notify,
}

#[async_trait]
impl Clock for RetryClock {
    fn now(&self) -> std::time::Instant {
        self.time.now()
    }

    fn utc_now(&self) -> fusor_protocol::Timestamp {
        self.time.utc_now()
    }

    async fn sleep(&self, d: Duration) {
        self.retry.notified().await;
        self.time.sleep(d).await;
    }
}

/// Drive both streams independently. The first answer pauses at the inbox so
/// the test can observe the snapshot before allowing any further sends.
struct Driver<'a> {
    e: &'a Env,
    id: SessionId,
    chat: Chat,
    held: Arc<HeldProvider>,
    live: mpsc::UnboundedReceiver<LiveEvent>,
    meter: Arc<SpendMeter>,
    interrupt: Arc<TurnInterrupt>,
    cancel: CancellationToken,
    clock: Arc<RetryClock>,
}

impl<'a> Driver<'a> {
    fn new(e: &'a Env, ordinary: Vec<Reply>, summaries: Vec<Reply>, plan: bool) -> (Session, Self) {
        Self::with_compactor(e, ordinary, summaries, plan, None)
    }

    fn with_compactor(
        e: &'a Env,
        ordinary: Vec<Reply>,
        summaries: Vec<Reply>,
        plan: bool,
        compactor: Option<Arc<dyn Compactor>>,
    ) -> (Session, Self) {
        let mut config = cfg(Some(BG_AT));
        let mut held = HeldProvider::indexed(ordinary, summaries);
        if plan {
            config.model = openai();
            held = held.with_id(ProviderId::OpenAi).on_plan();
        }
        let held = Arc::new(held);
        let (inbox, chat) = chat();
        let (tx, live) = mpsc::unbounded_channel();
        let interrupt = Arc::new(TurnInterrupt::new());
        let mut deps = session_deps(
            e,
            held.clone(),
            Opts {
                compactor,
                live: Some(tx),
                inbox: Some(inbox),
                interrupt: Some(interrupt.clone()),
                ..Opts::default()
            },
        );
        deps.policy.unattended = false;
        let clock = Arc::new(RetryClock::default());
        deps.clock = clock.clone();
        let meter = deps.meter.clone();
        let s = Session::new(deps, config).unwrap();
        let id = *s.id();
        (
            s,
            Self {
                e,
                id,
                held,
                chat,
                live,
                meter,
                interrupt,
                clock,
                cancel: CancellationToken::new(),
            },
        )
    }

    async fn run(&mut self, s: &mut Session, script: impl AsyncFnOnce(&mut Self)) -> TurnOutcome {
        let cancel = self.cancel.clone();
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(s.run("go".into(), cancel), script(self)).0
        })
        .await
        .expect("the lead and the worker should both make progress")
    }

    fn log(&self) -> Vec<LogEvent> {
        events(&self.e.store, &self.id)
    }

    async fn release(&self, index: usize) -> ModelRequest {
        let req = self.held.wait_for(index).await;
        self.held.release_at(index);
        req
    }

    async fn idle(&mut self) {
        let req = self.release(0).await;
        self.chat.wait(Pause::EndTurn).await;
        assert_eq!(
            self.held.wait_for(1).await.messages,
            [req.messages[0].clone(), instruction()]
        );
        assert_eq!(started(&self.log()), [(CompactionReason::Threshold, 1)]);
    }

    async fn ready(&self) {
        self.held.release_at(1);
        wait_log(self.e, &self.id, summary_logged).await;
    }

    async fn joining(&mut self, want: CompactionReason) {
        while let Some(event) = self.live.recv().await {
            if let LiveEvent::CompactionStarted { reason } = event {
                assert_eq!(reason, want);
                return;
            }
        }
        panic!("missing wait notice for {want:?}");
    }
}

#[tokio::test]
async fn preparation_starts_before_idle() {
    let growth = size::tokens(size::message_bytes(&[end("hi").unwrap().message]));
    for (at, background, trigger, starts) in [
        (Some(BG_AT), true, BG_START - 1, false),
        (Some(BG_AT), true, BG_START, true),
        (Some(BG_AT), true, BG_START + 1, true),
        (Some(BG_AT), true, BG_AT + 1, true),
        (Some(BG_AT), false, BG_AT + 1, false),
        (None, true, BG_AT + 1, false),
    ] {
        let e = env();
        let (inbox, mut chat) = chat();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let prompt = trigger - growth;
        let held = Arc::new(HeldProvider::indexed(
            vec![summary("hi", prompt, 10)],
            vec![summary("PRIVATE", BG_AT, 20)],
        ));
        let mut deps = session_deps(
            &e,
            held.clone(),
            Opts {
                inbox: Some(inbox),
                live: Some(tx),
                ..Opts::default()
            },
        );
        deps.policy.unattended = false;
        let meter = deps.meter.clone();
        let mut config = cfg(at);
        config.compact_background = background;
        let mut session = Session::new(deps, config).unwrap();
        let id = *session.id();
        let check = async {
            held.wait_for(0).await;
            held.release_at(0);
            chat.wait(Pause::EndTurn).await;
            let log = events(&e.store, &id);
            assert_eq!(started(&log).len(), usize::from(starts));
            if starts {
                assert!(matches!(
                    log.last(),
                    Some(LogEvent::CompactionStarted {
                        reason: CompactionReason::Threshold,
                        messages: 1,
                        background: Some(true),
                        ..
                    })
                ));
                assert_eq!(held.wait_for(1).await.messages.last(), Some(&instruction()));
                held.release_at(1);
                let log = wait_log(&e, &id, summary_logged).await;
                assert!(replaced(&log).is_empty());
                assert!(closed(&log).is_empty());
                assert_eq!(meter.totals().2, Some(usage(prompt + BG_AT, 30)));
            }
            let live = live_events(&mut rx);
            assert_eq!(live.contains(&LiveEvent::SpendChanged), starts);
            assert!(!live.iter().any(|event| matches!(
                event,
                LiveEvent::CompactionStarted { .. }
                    | LiveEvent::CompactionDone { .. }
                    | LiveEvent::CompactionInstalled(_)
                    | LiveEvent::Resumed
            )));
            assert_eq!(
                live.iter()
                    .filter(|event| matches!(event, LiveEvent::TurnDone { .. }))
                    .count(),
                1
            );
            chat.quit();
        };
        let (outcome, ()) = tokio::join!(session.run("go".into(), CancellationToken::new()), check);
        assert_eq!(outcome, completed("hi"));
        assert_eq!(session.spend_usd(), meter.spent());
        assert_eq!(held.requests().len(), 1 + usize::from(starts));
        assert_eq!(
            closed(&events(&e.store, &id)),
            vec![CompactionDisposition::Discarded; usize::from(starts)]
        );
    }

    // Only the next flush takes the combined count into the band. Either
    // request can reach the provider first, but the snapshot is already fixed.
    let e = env();
    let (mut s, mut d) = Driver::new(
        &e,
        vec![summary("hi", BG_START - 500, 10), end("done")],
        vec![summary("PRIVATE", BG_AT, 20)],
        false,
    );
    let out = d
        .run(&mut s, async |d| {
            let first = d.release(0).await;
            d.chat.wait(Pause::EndTurn).await;
            assert!(started(&d.log()).is_empty());
            d.chat.send(&"x".repeat(3000));
            d.held.wait_for(2).await;
            let reqs = d.held.requests();
            let index = if reqs[1].messages.last() == Some(&instruction()) {
                1
            } else {
                2
            };
            assert_eq!(
                reqs[index].messages,
                [first.messages[0].clone(), instruction()]
            );
            assert_eq!(reqs[3 - index].messages.len(), 3);
            assert_eq!(started(&d.log()), [(CompactionReason::Threshold, 1)]);
            d.held.release_at(index);
            wait_log(d.e, &d.id, summary_logged).await;
            d.held.release_at(3 - index);
            d.chat.wait(Pause::EndTurn).await;
            d.chat.quit();
        })
        .await;
    assert_eq!(out, completed("done"));
    assert_eq!(closed(&d.log()), [CompactionDisposition::Discarded]);
}

#[tokio::test]
async fn two_turns_pass_a_held_summary() {
    for rate_limit in [false, true] {
        let e = env();
        let mut ordinary = vec![
            summary("start", BG_START, 10),
            read("r", "f.txt", BG_START + 500),
            summary("read", BG_START + 800, 10),
            summary("two", BG_START + 1_000, 10),
        ];
        if rate_limit {
            ordinary.push(err(ErrorClass::RateLimited {
                retry_after: Some(Duration::from_secs(5)),
            }));
            ordinary.push(end("retry"));
        }
        ordinary.push(end("done"));
        let (mut session, mut d) =
            Driver::new(&e, ordinary, vec![summary("PRIVATE", BG_AT, 50)], false);
        let out = d
            .run(&mut session, async |d| {
                d.idle().await;
                let mut snapshot = d.held.requests()[0].clone();
                snapshot.messages.push(instruction());
                snapshot.origins.push(None);
                assert_eq!(d.held.requests()[1], snapshot);

                d.chat.send("read the file");
                d.release(2).await;
                let tools = d.release(3).await;
                assert_eq!(tools.messages[3], read("r", "f.txt", 100).unwrap().message);
                assert!(has_result(&tools.messages[4]));
                d.chat.wait(Pause::EndTurn).await;
                d.chat.send("again");
                let mut last = d.release(4).await;
                assert_eq!(last.messages[..5], tools.messages);
                d.chat.wait(Pause::EndTurn).await;
                assert!(!d.log().iter().any(summary_logged));
                assert!(replaced(&d.log()).is_empty());
                if rate_limit {
                    d.chat.send("try");
                    let refused = d.release(5).await;
                    wait_log(d.e, &d.id, |e| matches!(e, LogEvent::ProviderError { .. })).await;
                    assert_eq!(d.held.requests().len(), 6);
                    d.ready().await;
                    d.clock.retry.notify_one();
                    last = d.release(6).await;
                    assert_eq!(last, refused);
                    d.chat.wait(Pause::EndTurn).await;
                } else {
                    d.ready().await;
                }
                assert!(replaced(&d.log()).is_empty());
                d.chat.send("continue");
                let index = if rate_limit { 7 } else { 5 };
                let next = d.held.wait_for(index).await;
                let mut tail = last.messages[1..].to_vec();
                let mut origins = last.origins[1..].to_vec();
                tail.push(
                    end(if rate_limit { "retry" } else { "two" })
                        .unwrap()
                        .message,
                );
                tail.push(Message {
                    role: Role::User,
                    content: vec![text("continue")],
                });
                origins.extend([Some(Destination::of(&model(MODEL))), None]);
                assert_eq!(
                    texts(&next.messages[0]),
                    [
                        "<fusor_summary>\nPRIVATE\n</fusor_summary>",
                        "Continue from here."
                    ]
                );
                assert_eq!(next.messages[1..], tail);
                assert_eq!(next.origins[0], None);
                assert_eq!(next.origins[1..], origins);
                let log = d.log();
                assert_eq!(replaced(&log), [(1, next.messages[0].clone())]);
                assert!(log.iter().any(|event| matches!(
                    event,
                    LogEvent::HistoryReplaced {
                        join_reason: None,
                        waited_ms: None,
                        ..
                    }
                )));
                let live = live_events(&mut d.live);
                assert!(
                    !live
                        .iter()
                        .any(|ev| matches!(ev, LiveEvent::CompactionStarted { .. }))
                );
                assert_eq!(
                    live.iter()
                        .filter(|ev| matches!(ev, LiveEvent::CompactionInstalled(_)))
                        .count(),
                    1
                );
                assert!(
                    !live
                        .iter()
                        .any(|ev| matches!(ev, LiveEvent::TextDelta(t) if t.contains("PRIVATE")))
                );
                let readings: Vec<_> =
                    live.iter()
                        .filter_map(|ev| match ev {
                            LiveEvent::Context(reading)
                            | LiveEvent::CompactionInstalled(reading) => Some(*reading),
                            _ => None,
                        })
                        .collect();
                assert!(!readings.iter().any(|r| !r.estimated && r.tokens == BG_AT));
                assert_eq!(
                    readings.last(),
                    Some(&fusor_agent::ContextReading {
                        estimated: true,
                        tokens: size::tokens(
                            prefix_bytes(&next).len() + size::message_bytes(&next.messages)
                        )
                    })
                );
                if rate_limit {
                    assert!(live.contains(&LiveEvent::RateLimitWait {
                        provider: ProviderId::Anthropic,
                        until: d.clock.utc_now()
                    }));
                }
                d.held.release_at(index);
                d.chat.wait(Pause::EndTurn).await;
                d.chat.quit();
            })
            .await;
        assert_eq!(out, completed("done"));
        let mut sent = d.held.requests();
        if rate_limit {
            sent.remove(5); // The unsuccessful request does not rebuild.
        }
        let snapshot = sent.remove(1);
        sent.insert(4, snapshot); // Delivery, not dispatch, orders the log.
        assert_eq!(rebuild_requests(&e.store, &d.id).unwrap(), sent);
        let expected = usage(
            4 * BG_START + 2_300 + BG_AT + if rate_limit { 200 } else { 100 },
            if rate_limit { 110 } else { 100 },
        );
        let spend = turn_cost(&prices().models[MODEL], &expected);
        assert_eq!(session.spend_usd(), spend);
        assert_eq!(d.meter.totals(), (spend, false, Some(expected)));
        drop(session);
        reopen_each_prefix(&e, &d.id, &sent).await;
    }

    // The usual foreground wait remains interruptible. Two ten-minute waits
    // would exceed the default fifteen-minute budget, so the second must pause.
    for interrupt in [false, true] {
        let e = env();
        let class = ErrorClass::RateLimited {
            retry_after: Some(Duration::from_secs(600)),
        };
        let retry = if interrupt {
            end("done")
        } else {
            err(class.clone())
        };
        let (mut s, mut d) = Driver::new(
            &e,
            vec![summary("start", BG_START, 10), err(class.clone()), retry],
            vec![summary("private", BG_AT, 10)],
            false,
        );
        let outcome = d
            .run(&mut s, async |d| {
                d.idle().await;
                d.chat.send("more");
                let request = d.release(2).await;
                while !matches!(
                    d.live.recv().await.unwrap(),
                    LiveEvent::RateLimitWait { .. }
                ) {}
                if interrupt {
                    d.interrupt.fire();
                    d.chat.wait(Pause::Interrupted).await;
                    d.ready().await;
                    d.chat.send("instead");
                    assert_eq!(texts(&d.release(3).await.messages[3]), ["instead"]);
                    d.chat.wait(Pause::EndTurn).await;
                    d.chat.quit();
                } else {
                    d.clock.retry.notify_one();
                    assert_eq!(d.release(3).await, request);
                }
            })
            .await;
        if interrupt {
            assert_eq!(outcome, completed("done"));
            assert_eq!(replaced(&d.log()).len(), 1);
        } else {
            assert_eq!(outcome, TurnOutcome::Paused { class });
            assert_eq!(closed(&d.log()), [CompactionDisposition::Cancelled]);
        }
    }
}

/// Simulate stopping after each committed line. The next ordinary request must
/// retain the live prefix up to that point, including a repaired tool round.
async fn reopen_each_prefix(e: &Env, id: &SessionId, requests: &[ModelRequest]) {
    let path = e.store.log_path(id);
    let bytes = fs::read_to_string(&path).unwrap();
    let log = events(&e.store, id);
    let mut history = Vec::new();
    let mut origins = Vec::new();
    let mut spend = Decimal::ZERO;
    let mut turns = 0;
    let mut len = 0;
    let mut pending = None;
    for (line, event) in bytes.split_inclusive('\n').zip(&log) {
        len += line.len();
        match event {
            LogEvent::HistoryMessage { message, .. } => {
                history.push(message.clone());
                origins.push(None);
                pending = None;
            }
            LogEvent::ModelTurn {
                message,
                cost_usd,
                compaction,
                ..
            } => {
                turns += 1;
                spend += cost_usd;
                if compaction.is_none() {
                    history.push(message.clone());
                    origins.push(Some(Destination::of(&model(MODEL))));
                    if matches!(message.content.first(), Some(ContentBlock::ToolUse { .. })) {
                        pending = Some(true);
                    }
                }
            }
            LogEvent::ToolResult { is_error, .. } => pending = Some(*is_error),
            LogEvent::HistoryReplaced { message, .. } => history[0] = message.clone(),
            _ => {}
        }
        fs::write(&path, &bytes[..len]).unwrap();
        let fake = Arc::new(FakeProvider::new(vec![end("ok")]));
        let mut deps = session_deps(e, fake.clone(), Opts::default());
        deps.store = Arc::new(SessionStore::open(&e.base.join("fusor")).unwrap());
        deps.session = Some(fusor_agent::CreatedSession::reopen(&deps.store, id).unwrap());
        let mut resumed = Session::resume(deps, cfg(Some(BG_AT))).unwrap();
        assert_eq!(resumed.spend_usd(), spend);
        assert_eq!(rebuild_requests(&e.store, id).unwrap(), requests[..turns]);
        assert_eq!(
            resumed.run("verify".into(), CancellationToken::new()).await,
            completed("ok")
        );
        let req = &fake.requests()[0];
        assert_eq!(req.messages[..history.len()], history);
        assert_eq!(req.origins[..history.len()], origins);
        assert_eq!(
            req.messages.len(),
            history.len() + 1 + usize::from(pending.is_some())
        );
        if let Some(error) = pending {
            assert!(
                matches!(&req.messages[history.len()].content[..], [ContentBlock::ToolResult {tool_use_id, is_error, ..}] if tool_use_id == "r" && *is_error == error)
            );
        }
        assert_eq!(texts(req.messages.last().unwrap()).last(), Some(&"verify"));
    }
}

#[tokio::test]
async fn ready_during_tools_or_resend_waits() {
    // Hold the second call of the pair after its sibling has reported.
    struct BetweenCalls {
        calls: std::sync::atomic::AtomicUsize,
        allow: tokio::sync::Notify,
    }

    #[async_trait]
    impl Inbox for BetweenCalls {
        async fn before_call(&self) {
            if self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                == 2
            {
                self.allow.notified().await;
            }
        }

        async fn at_safe_point(&self) -> SafePoint {
            SafePoint::default()
        }

        async fn wait(&self, _: Pause, _: &CancellationToken) -> Option<Vec<LeadEvent>> {
            None
        }
    }

    let e = env();
    for path in ["before", "after"] {
        let dir = e.root.join(path);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("CLAUDE.md"), format!("Rule {path}")).unwrap();
        fs::write(dir.join("file"), "data").unwrap();
    }
    let pair = turn(
        vec![
            tool_use("one", "Read", json!({"file_path": "f.txt"})),
            tool_use("two", "Read", json!({"file_path": "after/file"})),
        ],
        StopReason::ToolUse,
        usage(BG_START, 10),
    );
    let held = Arc::new(HeldProvider::indexed(
        vec![read("setup", "before/file", 100), pair, end("done")],
        vec![summary("PRIVATE", BG_AT, 20)],
    ));
    let gate = Arc::new(BetweenCalls {
        calls: Default::default(),
        allow: Default::default(),
    });
    let mut session = session_on(
        &e,
        held.clone(),
        Opts {
            compact_at: Some(BG_AT),
            on_demand: Some(on_demand(&e)),
            inbox: Some(gate.clone()),
            ..Opts::default()
        },
    );
    let id = *session.id();
    let watch = async {
        held.wait_for(0).await;
        held.release_at(0);
        let input = held.wait_for(1).await;
        held.release_at(1);
        let snapshot = held.wait_for(2).await;
        assert_eq!(snapshot.messages[..4], input.messages);
        wait_log(
            &e,
            &id,
            |event| matches!(event, LogEvent::ToolResult { id, .. } if id == "one"),
        )
        .await;
        held.release_at(2);
        let log = wait_log(&e, &id, summary_logged).await;
        assert!(replaced(&log).is_empty());
        assert!(
            !log.iter()
                .any(|event| matches!(event, LogEvent::ToolResult { id, .. } if id == "two"))
        );
        gate.allow.notify_one();
        let next = held.wait_for(3).await;
        assert_eq!(next.messages.len(), 4);
        assert_eq!(texts(&next.messages[0])[1], texts(&input.messages[3])[0]);
        assert!(texts(&next.messages[0])[1].contains("Rule before"));
        assert!(matches!(&next.messages[2].content[..], [
            ContentBlock::ToolResult { tool_use_id: a, .. },
            ContentBlock::ToolResult { tool_use_id: b, .. },
        ] if a == "one" && b == "two"));
        assert_eq!(next.messages[3].role, Role::System);
        assert!(texts(&next.messages[3])[0].contains("Rule after"));
        assert_eq!(texts(&next.messages[0]).len(), 3);
        held.release_at(3);
    };
    let (out, ()) = tokio::join!(session.run("go".into(), CancellationToken::new()), watch);
    assert_eq!(out, completed("done"));
    assert_eq!(rebuild_requests(&e.store, &id).unwrap(), held.requests());

    let e = env();
    let (mut s, mut d) = Driver::new(
        &e,
        vec![
            summary("one", BG_START, 10),
            turn(vec![text("pause")], StopReason::PauseTurn, usage(BG_AT, 10)),
            read("r", "f.txt", BG_AT),
            end("done"),
        ],
        vec![summary("PRIVATE", BG_AT, 20)],
        false,
    );
    let out = d
        .run(&mut s, async |d| {
            d.idle().await;
            d.chat.send("next");
            let before = d.release(2).await;
            let resend = d.held.wait_for(3).await;
            assert_eq!(resend.messages[..3], before.messages);
            assert_eq!(texts(&resend.messages[3]), ["pause"]);
            d.ready().await;
            assert!(replaced(&d.log()).is_empty());
            d.held.release_at(3);
            let installed = d.release(4).await;
            assert_eq!(installed.messages[1..4], resend.messages[1..]);
            assert_eq!(
                installed.messages[4],
                read("r", "f.txt", BG_AT).unwrap().message
            );
            assert!(has_result(&installed.messages[5]));
            assert_eq!(replaced(&d.log()), [(1, installed.messages[0].clone())]);
            d.chat.wait(Pause::EndTurn).await;
            d.chat.quit();
        })
        .await;
    assert_eq!(out, completed("done"));
}

#[tokio::test]
async fn hard_threshold_joins_one_job() {
    use CompactionReason::Threshold;

    for running in [false, true] {
        let e = env();
        fs::write(
            e.root.join("big.txt"),
            format!("{}\n", "é".repeat(100)).repeat(260),
        )
        .unwrap();
        let read = read("r", "big.txt", BG_START - 1000);
        let ordinary = if running {
            vec![summary("one", BG_START, 10), read, end("done")]
        } else {
            vec![read, end("done")]
        };
        let (mut s, mut d) = Driver::new(&e, ordinary, vec![summary("small", BG_AT, 10)], false);
        let out = d
            .run(&mut s, async |d| {
                if running {
                    d.idle().await;
                    d.chat.send("read");
                    d.release(2).await;
                    d.joining(Threshold).await;
                    d.clock.time.sleep(Duration::from_micros(1700)).await;
                    d.interrupt.fire();
                    d.chat.wait(Pause::Interrupted).await;
                    assert!(closed(&d.log()).is_empty());
                    assert!(replaced(&d.log()).is_empty());
                    d.clock.time.sleep(Duration::from_secs(60)).await;
                    d.chat.send("after Esc");
                    d.joining(Threshold).await;
                    d.clock.time.sleep(Duration::from_micros(2600)).await;
                    d.held.release_at(1);
                    let next = d.release(3).await;
                    assert_eq!(texts(&next.messages[5]), ["after Esc"]);
                    assert!(has_result(&next.messages[4]));
                    let log = d.log();
                    assert_eq!(started(&log), [(Threshold, 1)]);
                    assert!(log.iter().any(|e| matches!(
                        e,
                        LogEvent::HistoryReplaced {
                            join_reason: Some(Threshold),
                            waited_ms: Some(4),
                            ..
                        }
                    )));
                } else {
                    d.release(0).await;
                    let snapshot = d.release(1).await;
                    assert!(has_result(&snapshot.messages[2]));
                    assert_eq!(snapshot.messages.last(), Some(&instruction()));
                    assert_eq!(d.release(2).await.messages.len(), 1);
                    let log = d.log();
                    assert_eq!(started(&log), [(Threshold, 3)]);
                    assert!(log.iter().any(|e| matches!(
                        e,
                        LogEvent::CompactionStarted {
                            background: Some(false),
                            ..
                        }
                    )));
                }
                d.chat.wait(Pause::EndTurn).await;
                d.chat.quit();
            })
            .await;
        assert_eq!(out, completed("done"));
    }

    for (ready, fits) in [(false, true), (false, false), (true, false)] {
        check_tail_limit(ready, fits).await;
    }
    speculative_attempt_allowance().await;
}

async fn check_tail_limit(ready: bool, fits: bool) {
    let e = env();
    let mut ordinary = vec![summary("one", BG_START, 10)];
    if !fits && !ready {
        ordinary.push(summary("kept", BG_AT, 10));
    }
    ordinary.push(end("done"));
    let (mut s, mut d) = Driver::new(
        &e,
        ordinary,
        vec![summary("short", BG_AT, 10), summary("serial", BG_AT, 10)],
        false,
    );
    let out = d
        .run(&mut s, async |d| {
            d.idle().await;
            if ready {
                d.ready().await;
            }
            // Include the complete framing of the replacement and both tail messages.
            let candidate = [
                Message {
                    role: Role::User,
                    content: vec![
                        text("<fusor_summary>\nshort\n</fusor_summary>"),
                        text("Continue from here."),
                    ],
                },
                end("one").unwrap().message,
                Message {
                    role: Role::User,
                    content: vec![text("")],
                },
            ];
            let framing =
                prefix_bytes(&d.held.requests()[0]).len() + size::message_bytes(&candidate);
            let tokens = BG_START - u64::from(fits);
            let tail = "x".repeat(3 * tokens as usize - framing);
            d.chat.send(&tail);
            if !ready {
                d.joining(CompactionReason::Threshold).await;
                d.held.release_at(1);
            }
            let next = d.release(2).await;
            if fits {
                assert_eq!(texts(&next.messages[0]), texts(&candidate[0]));
                assert_eq!(
                    size::tokens(prefix_bytes(&next).len() + size::message_bytes(&next.messages)),
                    tokens
                );
                assert!(closed(&d.log()).is_empty());
            } else {
                assert_eq!(closed(&d.log()), [CompactionDisposition::Discarded]);
                assert_eq!(texts(&next.messages[2]), [tail.as_str()]);
                assert_eq!(next.messages[0], d.held.requests()[0].messages[0]);
                let serial = if ready {
                    next
                } else {
                    assert_eq!(next.messages.len(), 3);
                    d.chat.wait(Pause::EndTurn).await;
                    assert_eq!(started(&d.log()).len(), 1);
                    d.chat.send("again");
                    d.release(3).await
                };
                assert_eq!(serial.messages.last(), Some(&instruction()));
                assert_eq!(serial.messages.len(), if ready { 4 } else { 6 });
                let after = d.release(if ready { 3 } else { 4 }).await;
                assert_eq!(after.messages.len(), 1);
                assert!(texts(&after.messages[0])[0].contains("serial"));
            }
            d.chat.wait(Pause::EndTurn).await;
            d.chat.quit();
        })
        .await;
    assert_eq!(out, completed("done"));
    assert_eq!(replaced(&d.log()).len(), 1);
}

async fn speculative_attempt_allowance() {
    let e = env();
    let billed = Err(ProviderError {
        usage: Some(usage(800, 5)),
        ..err(ErrorClass::Dropped).unwrap_err()
    });
    let (mut s, mut d) = Driver::new(
        &e,
        vec![
            summary("one", BG_START, 10),
            summary("two", BG_START, 10),
            summary("three", BG_START, 10),
        ],
        vec![billed],
        false,
    );
    let switch = s.model_switch();
    let out = d
        .run(&mut s, async |d| {
            d.idle().await;
            d.held.release_at(1);
            let log = wait_log(d.e, &d.id, |ev| {
                matches!(ev, LogEvent::CompactionClosed { .. })
            })
            .await;
            assert_eq!(closed(&log), [CompactionDisposition::Failed]);
            assert_eq!(d.meter.totals().2, Some(usage(BG_START + 800, 15)));
            d.chat.send("again");
            d.release(2).await;
            d.chat.wait(Pause::EndTurn).await;
            switch.request(change(OTHER, Some(BG_AT))).unwrap();
            d.chat.send("switch");
            assert_eq!(d.release(3).await.model, OTHER);
            d.chat.wait(Pause::EndTurn).await;
            assert_eq!(started(&d.log()).len(), 1);
            d.chat.quit();
        })
        .await;
    assert_eq!(out, completed("three"));
    let spend = s.spend_usd();
    assert_eq!(spend, d.meter.spent());
    drop(s);
    // Reopening restores the allowance. A whole-history serial replacement
    // replenishes it and the first large successful input can start a new job.
    let fake = Arc::new(FakeProvider::new(vec![
        read("r1", "f.txt", BG_START),
        read("r2", "f.txt", BG_AT),
        summary("SERIAL", BG_AT, 10),
        read("r3", "f.txt", BG_AT),
        summary("NEXT", BG_AT, 10),
        end("done"),
    ]));
    let mut deps = session_deps(&e, fake.clone(), Opts::default());
    deps.session = Some(fusor_agent::CreatedSession::reopen(&e.store, &d.id).unwrap());
    let mut config = cfg(Some(BG_AT));
    config.model = model(OTHER);
    let mut resumed = Session::resume(deps, config).unwrap();
    assert_eq!(resumed.spend_usd(), spend);
    assert_eq!(
        resumed.run("resume".into(), CancellationToken::new()).await,
        completed("done")
    );
    let log = d.log();
    let modes: Vec<_> = log
        .iter()
        .filter_map(|ev| match ev {
            LogEvent::CompactionStarted {
                background,
                messages,
                ..
            } => Some((background.unwrap(), *messages)),
            _ => None,
        })
        .collect();
    assert_eq!(modes, [(true, 1), (false, 11), (true, 1)]);
    assert_eq!(replaced(&log).len(), 2);
    assert_eq!(fake.requests().len(), 6);
}
