//! Compaction: the lead summarizes its history at a threshold and on a context overflow,
//! driven by a scripted provider.

use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use fusor_agent::{
    COMPACT_INSTRUCTION, Compactor, DenyAll, FakeProvider, HeldProvider, Inbox, LeadConfig,
    LeadEvent, LiveEvent, Pause, SafePoint, ScriptedTurn, Session, SessionDeps, SpendMeter,
    TurnInterrupt, TurnOutcome, compact_at, rebuild_requests,
};
use fusor_config::{ConfigPaths, OnDemand, StdFs};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
use fusor_protocol::{
    AgentRole, CacheIntent, CacheTier, CompactionReason, ContentBlock, Effort, ErrorClass,
    LogEvent, Message, ModelRef, ProviderId, Role, StopReason, Usage,
};
use fusor_provider::pricing::{ModelPrice, PriceTable, Rates};
use fusor_provider::retry::{FakeClock, RetryPolicy};
use fusor_provider::{ModelRequest, Provider, ProviderError};
use fusor_store::{SessionId, SessionStore};
use fusor_tools::{ProcessGroups, ToolRegistry};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const MODEL: &str = "claude-opus-5-5";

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
            compact_at: Some(AT),
            compactor: None,
            on_demand: None,
            live: None,
            inbox: None,
            interrupt: None,
        }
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

fn session_on(e: &Env, provider: Arc<dyn Provider>, o: Opts) -> Session {
    let deps = SessionDeps {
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
    };
    Session::new(deps, cfg(o.compact_at)).unwrap()
}

/// On-demand instructions for the project, which load a nested `CLAUDE.md` on a read below it.
fn on_demand(e: &Env) -> OnDemand {
    let paths = ConfigPaths {
        home: e.base.join("home"),
        claude_dir: e.base.join("home/.claude"),
        fusor_dir: e.base.join("fusor"),
        managed_dir: None,
        cwd: e.root.clone(),
        project_root: e.root.clone(),
        tasks_dir: e.base.join("tasks"),
    };
    OnDemand::new(&paths, &[], &StdFs::new(&BTreeMap::new()))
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
            LogEvent::CompactionStarted { reason, messages } => Some((*reason, *messages)),
            _ => None,
        })
        .collect()
}

fn replaced(ev: &[LogEvent]) -> Vec<(u32, Message)> {
    ev.iter()
        .filter_map(|e| match e {
            LogEvent::HistoryReplaced { messages, message } => Some((*messages, message.clone())),
            _ => None,
        })
        .collect()
}

fn completed(s: &str) -> TurnOutcome {
    TurnOutcome::Completed { text: s.into() }
}

/// The JSON size of a request's messages.
fn size(r: &ModelRequest) -> usize {
    serde_json::to_string(&r.messages).unwrap().len()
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
        let (mut s, fake) = session(&e, script, Opts::default());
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
        let (mut s, fake) = session(&e, script, Opts::default());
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
    let (mut s, fake) = session(&e, script, Opts::default());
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
    assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), reqs);
}

#[tokio::test]
async fn rejected_summary_then_ordinary_turn_rebuilds() {
    let e = env();
    let script = vec![
        read("r1", "f.txt", 2 * AT),
        summary("NOT SMALLER", 2 * AT, 2 * AT),
        read("r2", "f.txt", 100),
        end("done"),
    ];
    let (mut s, fake) = session(&e, script, Opts::default());
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 4);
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
