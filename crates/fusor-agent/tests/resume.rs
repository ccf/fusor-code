//! Resuming a lead session: its history comes back from the log, and a crash mid-tool leaves
//! every call answered without running any again.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use fusor_agent::{
    CreatedSession, DenyAll, FakeProvider, LeadConfig, ScriptedTurn, Session, SessionDeps,
    SpendMeter, TurnOutcome, rebuild_requests, size,
};
use fusor_config::{ConfigPaths, OnDemand, StdFs};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
use fusor_protocol::{
    AgentRole, CacheIntent, CacheTier, ContentBlock, Decision, Effort, InstructionPlacement,
    LogEvent, Message, ModelRef, ProviderId, RequestMeta, Role, StopReason, Usage,
};
use fusor_provider::prefix::prefix_bytes;
use fusor_provider::pricing::{BUILTIN_PRICES, ModelPrice, PriceTable, Rates, load_price_table};
use fusor_provider::retry::{FakeClock, RetryPolicy};
use fusor_provider::{ModelRequest, ProviderError, SystemBlock};
use fusor_store::{LogRecord, SessionId, SessionStore};
use fusor_tools::{ProcessGroups, ToolRegistry};
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

const MODEL: &str = "claude-opus-5-5";
const INTERRUPTED: &str = "interrupted: the session stopped before this call finished";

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
    fs::write(root.join("a.txt"), "alpha\n").unwrap();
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
    PriceTable {
        as_of: fusor_protocol::timestamp::parse_date("2026-11-01").unwrap(),
        source: "test".into(),
        models: BTreeMap::from([(
            MODEL.to_owned(),
            ModelPrice {
                base: Rates {
                    input: d("5"),
                    output: d("25"),
                    cache_read: d("0.5"),
                    cache_write: [(CacheTier::M5, d("6.25")), (CacheTier::H1, d("10"))].into(),
                },
                long_prompt: None,
                context_window: None,
            },
        )]),
    }
}

fn cfg() -> LeadConfig {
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
        compact_at: None,
        compact_background: true,
    }
}

fn deps(
    e: &Env,
    script: Vec<Result<ScriptedTurn, ProviderError>>,
    session: Option<CreatedSession>,
) -> (SessionDeps, Arc<FakeProvider>) {
    let fake = Arc::new(FakeProvider::new(script));
    let deps = SessionDeps {
        provider: fake.clone(),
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
        on_demand: None,
        groups: Arc::new(ProcessGroups::new()),
        clock: Arc::new(FakeClock::new()),
        cwd: e.root.clone(),
        project_root: e.root.clone(),
        session,
        approver: Arc::new(DenyAll),
        overlay: Arc::new(PolicyOverlay::new()),
        inbox: None,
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
        live: None,
        compactor: None,
        interrupt: None,
    };
    (deps, fake)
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

fn usage() -> Usage {
    Usage {
        input: 100,
        output: 10,
        ..Usage::default()
    }
}

fn turn(blocks: Vec<ContentBlock>, stop: StopReason) -> Result<ScriptedTurn, ProviderError> {
    Ok(ScriptedTurn {
        message: Message {
            role: Role::Assistant,
            content: blocks,
        },
        usage: usage(),
        stop,
    })
}

fn end(s: &str) -> Result<ScriptedTurn, ProviderError> {
    turn(vec![text(s)], StopReason::EndTurn)
}

fn events(store: &SessionStore, id: &SessionId) -> Vec<LogEvent> {
    store
        .read_log(id)
        .unwrap()
        .into_iter()
        .map(|r| r.event)
        .collect()
}

fn user_text(m: &Message) -> Option<&str> {
    match (m.role, m.content.as_slice()) {
        (Role::User, [ContentBlock::Text { text, .. }]) => Some(text),
        _ => None,
    }
}

#[tokio::test]
async fn resumed_session_sends_the_old_history() {
    let e = env();
    // The first run: a Read, then an answer.
    let (d, first) = deps(
        &e,
        vec![
            turn(
                vec![tool_use("t1", "Read", json!({"file_path": "a.txt"}))],
                StopReason::ToolUse,
            ),
            end("it says alpha"),
        ],
        None,
    );
    let mut s = Session::new(d, cfg()).unwrap();
    let id = *s.id();
    let out = s
        .run("what is in a.txt?".into(), CancellationToken::new())
        .await;
    assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");
    let old = first.requests().last().unwrap().messages.clone();
    drop(s);

    // Reopened, the next prompt goes after the whole old history.
    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (d, second) = deps(&e, vec![end("again")], Some(created));
    let mut s = Session::resume(d, cfg()).unwrap();
    assert_eq!(*s.id(), id);
    let out = s.run("and now?".into(), CancellationToken::new()).await;
    assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");

    let sent = &second.requests()[0].messages;
    assert_eq!(sent.len(), old.len() + 2, "{sent:#?}");
    assert_eq!(sent[..old.len()], old[..]);
    assert_eq!(
        sent[old.len()].content,
        vec![text("it says alpha")],
        "the old answer"
    );
    // The new prompt alone: no second environment block.
    assert_eq!(user_text(&sent[old.len() + 1]), Some("and now?"));

    // The log says it was resumed, and still rebuilds every request byte for byte.
    let log = events(&e.store, &id);
    let resumed = log
        .iter()
        .filter(|ev| matches!(ev, LogEvent::SessionResumed { .. }))
        .count();
    let started = log
        .iter()
        .filter(|ev| matches!(ev, LogEvent::SessionStarted { .. }))
        .count();
    assert_eq!((started, resumed), (1, 1));
    let rebuilt = rebuild_requests(&e.store, &id).unwrap();
    let mut all = first.requests();
    all.extend(second.requests());
    assert_eq!(rebuilt, all);
}

#[test]
fn a_resumed_session_starts_with_metered_spend_only() {
    use fusor_protocol::{Billing, ErrorClass, Timestamp};
    use fusor_provider::pricing::turn_cost;

    let e = env();
    let model = |name: &str| ModelRef {
        provider: ProviderId::OpenAi,
        model: name.into(),
    };
    let cfg = LeadConfig {
        model: model("gpt-6-luna"),
        ..cfg()
    };
    let meta = cfg.meta(
        &e.root,
        &e.root,
        true,
        Timestamp::now(),
        AgentRole::Lead,
        None,
    );
    let (id, lock) = e.store.create_session(&meta).unwrap();
    let prefix = e
        .store
        .put_blob(&lock, br#"{"tools":[],"system":[]}"#)
        .unwrap();
    let turn = |billing: Option<Billing>, cost_usd, message_count| LogEvent::ModelTurn {
        model: cfg.model.model.clone(),
        request: RequestMeta {
            effort: cfg.effort,
            cache_intent: cfg.cache_intent,
            cache_tier: if billing.is_some() {
                CacheTier::Auto
            } else {
                cfg.cache_tier()
            },
            max_tokens: billing.is_none().then_some(cfg.max_tokens),
            prefix: prefix.clone(),
            message_count,
        },
        message: Message {
            role: Role::Assistant,
            content: vec![text("ok")],
        },
        usage: usage(),
        cost_usd,
        stop: StopReason::EndTurn,
        duration_ms: 1,
        billing,
        compaction: None,
    };
    let failure = |model, billing| LogEvent::ProviderError {
        class: ErrorClass::Overloaded,
        attempt: 1,
        model: Some(model),
        usage: Some(usage()),
        message: None,
        billing,
        compaction: None,
    };
    let metered = Decimal::new(50, 2);
    let marked = Some(Billing::Plan);
    for event in [
        LogEvent::SessionStarted { meta },
        turn(None, metered, 0),
        turn(marked, Decimal::new(999, 2), 1),
        failure(cfg.model.clone(), marked),
        failure(model("no-such-model"), marked),
        failure(cfg.model.clone(), None),
    ] {
        e.store.append(&lock, &event).unwrap();
    }
    drop(lock);

    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (mut d, _) = deps(&e, vec![], Some(created));
    d.provider = Arc::new(FakeProvider::default().with_id(ProviderId::OpenAi));
    d.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    let cost = turn_cost(d.prices.require_ref(&cfg.model).unwrap(), &usage());
    assert!(cost > Decimal::ZERO);
    let session = Session::resume(d, cfg).unwrap();
    assert_eq!(session.spend_usd(), metered + cost);
    assert!(matches!(
        events(&e.store, &id).last(),
        Some(LogEvent::SessionResumed { .. })
    ));
    let requests = rebuild_requests(&e.store, &id).unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].max_tokens, LeadConfig::DEFAULT_MAX_TOKENS);
    assert_eq!(requests[1].max_tokens, 0);
}

#[test]
fn an_old_openai_log_restores_the_same_spend() {
    let e = env();
    let log = include_str!("fixtures/old_openai.jsonl");
    let first: LogRecord = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    let LogEvent::SessionStarted { meta } = first.event else {
        panic!("missing session metadata");
    };
    let (id, lock) = e.store.create_session(&meta).unwrap();
    fs::write(e.store.log_path(&id), log).unwrap();
    drop(lock);

    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (mut d, _) = deps(&e, vec![], Some(created));
    d.provider = Arc::new(FakeProvider::default().with_id(ProviderId::OpenAi));
    d.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    let session = Session::resume(
        d,
        LeadConfig {
            model: meta.model,
            ..cfg()
        },
    )
    .unwrap();

    // The failed attempt had a 270,000-token prompt, below Luna's 272,000 threshold.
    // At the old base rates per million, 20,000*0.10 + 160,000*0.125 + 40,000*0.25
    // + 50,000*0.01 + 15,000*0.50 = 40,000 microdollars, exactly four cents.
    assert_eq!(session.spend_usd(), Decimal::new(4, 2));
    // The stored counts keep their old names. Only pricing interprets them for OpenAI.
    let failed = serde_json::to_value(&events(&e.store, &id)[2]).unwrap();
    assert_eq!(
        failed["usage"]["cache_writes"],
        json!({"5m": 160000, "1h": 40000})
    );
}

#[tokio::test]
async fn an_old_session_record_with_cache_ttl_still_resumes() {
    let e = env();
    let old = include_str!("fixtures/old_openai.jsonl");
    let first: Value = serde_json::from_str(old.lines().next().unwrap()).unwrap();
    let meta = &first["event"]["meta"];
    let (id, lock) = e
        .store
        .create_session(&serde_json::from_value(meta.clone()).unwrap())
        .unwrap();
    let log = e.store.log_path(&id);
    fs::write(log.with_file_name("meta.json"), meta.to_string()).unwrap();
    fs::write(&log, old).unwrap();
    drop(lock);

    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let model = created.meta().model.clone();
    let (mut d, _) = deps(&e, vec![], Some(created));
    d.provider = Arc::new(FakeProvider::new(vec![end("done")]).with_id(model.provider));
    d.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    let mut session = Session::resume(d, LeadConfig { model, ..cfg() }).unwrap();
    let out = session
        .run("continue".into(), CancellationToken::new())
        .await;
    assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");
    let meta = e.store.meta(&id).unwrap();
    assert_eq!(meta.cache_intent, CacheIntent::Long);
    assert_eq!(meta.cache_tier, CacheTier::H1);
    let log = events(&e.store, &id);
    assert_eq!(log[0], LogEvent::SessionStarted { meta });
    assert!(
        log.iter()
            .any(|ev| matches!(ev, LogEvent::ModelTurn { request, .. }
        if request.cache_intent == CacheIntent::Long && request.cache_tier == CacheTier::H12))
    );
}

#[test]
fn a_request_rebuilt_from_an_old_openai_log_keeps_its_cache_options() {
    let e = env();
    let mut old = include_str!("fixtures/old_openai.jsonl").lines();
    let start = old.next().unwrap();
    let history = old.next().unwrap();
    let first: LogRecord = serde_json::from_str(start).unwrap();
    let LogEvent::SessionStarted { meta } = first.event else {
        panic!("missing session metadata");
    };
    let (id, lock) = e.store.create_session(&meta).unwrap();
    let prefix = e
        .store
        .put_blob(&lock, br#"{"tools":[],"system":[]}"#)
        .unwrap();
    // Replace the failed attempt in a temporary copy with a successful, old-style turn.
    // The session starts long. The request itself can be short or long.
    for (ttl, intent, options) in [
        ("5m", CacheIntent::Short, None),
        ("1h", CacheIntent::Long, Some(json!({"ttl": "12h"}))),
    ] {
        let turn = json!({"seq": 2, "ts": "2026-11-16T12:02:00Z", "schema": 2, "event": {
            "type": "model_turn", "model": meta.model.model,
            "request": {"effort": "medium", "cache_ttl": ttl, "max_tokens": 1000,
                        "prefix": prefix, "message_count": 1},
            "message": {"role": "assistant", "content": [{"type": "text", "text": "done"}]},
            "usage": {"input": 100, "cache_write_5m": 0, "cache_write_1h": 0,
                      "cache_read": 0, "output": 10, "thinking": null},
            "cost_usd": "0", "stop": "end_turn", "duration_ms": 0
        }});
        fs::write(
            e.store.log_path(&id),
            format!("{start}\n{history}\n{turn}\n"),
        )
        .unwrap();
        let reqs = rebuild_requests(&e.store, &id).unwrap();
        assert_eq!(reqs.len(), 1);
        let body = fusor_provider::openai::build_body(&reqs[0]);
        assert_eq!(body.get("prompt_cache_options"), options.as_ref());
        assert_eq!(reqs[0].cache_intent, intent);
    }
}

#[tokio::test]
async fn resume_rejects_a_provider_change_before_logging() {
    let e = env();
    let (d, _) = deps(&e, vec![end("done")], None);
    let mut s = Session::new(d, cfg()).unwrap();
    let id = *s.id();
    s.run("start".into(), CancellationToken::new()).await;
    drop(s);
    let before = events(&e.store, &id);
    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (mut d, _) = deps(&e, vec![], Some(created));
    let mut c = cfg();
    c.model.provider = ProviderId::OpenAi;
    c.model.model = "gpt-6-luna".into();
    d.provider = Arc::new(FakeProvider::default().with_id(ProviderId::OpenAi));
    d.prices
        .models
        .insert(c.model.to_string(), prices().models[MODEL].clone());
    let err = Session::resume(d, c)
        .err()
        .expect("provider change refused");
    assert!(
        err.to_string()
            .contains(&format!("--model anthropic:{MODEL}")),
        "{err}"
    );
    assert_eq!(events(&e.store, &id), before);
}

#[tokio::test]
async fn resume_of_an_open_session_is_refused() {
    let e = env();
    let (d, _) = deps(&e, vec![], None);
    let s = Session::new(d, cfg()).unwrap();
    let id = *s.id();
    let err = CreatedSession::reopen(&e.store, &id)
        .err()
        .expect("refused");
    assert!(err.to_string().contains("open elsewhere"), "{err}");
    drop(s);
    assert!(CreatedSession::reopen(&e.store, &id).is_ok());
}

#[tokio::test]
async fn resuming_the_lead_discards_abandoned_scout_indexes_under_each_child_lock() {
    let e = env();
    let (d, _) = deps(&e, vec![], None);
    let lead = Session::new(d, cfg()).unwrap();
    let id = *lead.id();
    let child = |n| {
        let mut meta = e.store.meta(&id).unwrap();
        meta.parent = Some(fusor_protocol::ParentRef {
            session: id.to_string(),
            task: fusor_protocol::task::TaskId(n),
            attempt: 1,
        });
        meta.role = AgentRole::Sidekick;
        let child = CreatedSession::child(&e.store, lead.lock(), meta).unwrap();
        let (_, spill) = e.store.spill_file(child.lock()).unwrap();
        let dir = spill.with_file_name("scout-index-abcd");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("index"), b"private").unwrap();
        (child, dir)
    };
    let (abandoned, stale) = child(1);
    let (live, running) = child(2);
    drop(abandoned);
    assert!(CreatedSession::reopen(&e.store, &id).is_err());
    assert!(stale.exists() && running.exists());
    drop(lead);
    let reopened = CreatedSession::reopen(&e.store, &id).unwrap();
    assert!(!stale.exists());
    assert!(running.exists());
    drop((reopened, live));
    let _reopened = CreatedSession::reopen(&e.store, &id).unwrap();
    assert!(!running.exists());
}

#[tokio::test]
async fn crash_mid_tool_resumes_with_every_call_answered() {
    let e = env();
    // A log as a crash leaves it: a turn with two calls, the first answered and logged, the
    // second still running, and no history message after the turn.
    let (d, _) = deps(&e, vec![], None);
    let mut c = cfg();
    c.max_turns = Some(0);
    let mut s = Session::new(d, c).unwrap();
    let id = *s.id();
    // Logs the first user message, then stops before any request.
    let _ = s
        .run("touch the marker".into(), CancellationToken::new())
        .await;
    drop(s);
    let lock = e.store.lock_session(&id).unwrap().unwrap();
    let first_user = events(&e.store, &id)
        .into_iter()
        .find_map(|ev| match ev {
            LogEvent::HistoryMessage { message, .. } => Some(message),
            _ => None,
        })
        .unwrap();
    let req = ModelRequest {
        model: MODEL.into(),
        system: vec![],
        messages: vec![first_user],
        origins: Vec::new(),
        tools: vec![],
        max_tokens: 1000,
        effort: Effort::Medium,
        cache_intent: CacheIntent::Long,
        session_key: Some(id.to_string()),
    };
    let prefix = e.store.put_blob(&lock, &prefix_bytes(&req)).unwrap();
    let calls = Message {
        role: Role::Assistant,
        content: vec![
            tool_use("t1", "Read", json!({"file_path": "a.txt"})),
            tool_use(
                "t2",
                "Write",
                json!({"file_path": "marker", "content": "x"}),
            ),
        ],
    };
    for ev in [
        LogEvent::ModelTurn {
            model: MODEL.into(),
            request: RequestMeta {
                effort: Effort::Medium,
                cache_intent: CacheIntent::Long,
                cache_tier: CacheTier::H1,
                max_tokens: Some(1000),
                prefix,
                message_count: 1,
            },
            message: calls.clone(),
            usage: usage(),
            cost_usd: Decimal::ZERO,
            stop: StopReason::ToolUse,
            duration_ms: 5,
            billing: None,
            compaction: None,
        },
        LogEvent::ToolCall {
            id: "t1".into(),
            name: "Read".into(),
            input: json!({"file_path": "a.txt"}),
            decision: Decision::Allow,
        },
        LogEvent::ToolResult {
            id: "t1".into(),
            content: "1\talpha".into(),
            pointer: None,
            pointer_source: None,
            skill_activation: None,
            is_error: false,
            duration_ms: 1,
        },
        LogEvent::ToolCall {
            id: "t2".into(),
            name: "Write".into(),
            input: json!({"file_path": "marker", "content": "x"}),
            decision: Decision::Allow,
        },
    ] {
        e.store.append(&lock, &ev).unwrap();
    }
    drop(lock);

    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (d, fake) = deps(&e, vec![end("picked up")], Some(created));
    let mut s = Session::resume(d, cfg()).unwrap();
    let out = s.run("go on".into(), CancellationToken::new()).await;
    assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");

    fake.assert_tool_pairing();
    let sent = &fake.requests()[0].messages;
    assert_eq!(sent[1], calls);
    let answers: Vec<(String, String, bool)> = sent[2]
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } => Some((tool_use_id.clone(), content.clone(), *is_error)),
            _ => None,
        })
        .collect();
    assert_eq!(
        answers,
        vec![
            ("t1".into(), "1\talpha".into(), false),
            ("t2".into(), INTERRUPTED.into(), true),
        ]
    );
    assert_eq!(user_text(&sent[3]), Some("go on"));
    // No call ran again.
    assert!(!e.root.join("marker").exists());
    let after: Vec<LogEvent> = events(&e.store, &id)
        .into_iter()
        .skip_while(|ev| !matches!(ev, LogEvent::SessionResumed { .. }))
        .collect();
    assert!(
        !after
            .iter()
            .any(|ev| matches!(ev, LogEvent::ToolCall { .. } | LogEvent::ToolResult { .. })),
        "{after:#?}"
    );
    // The answering message is logged, so the log still rebuilds what was sent.
    let rebuilt = rebuild_requests(&e.store, &id).unwrap();
    assert_eq!(rebuilt.last().unwrap(), &fake.requests()[0]);
}

/// The run ended with a call unanswered. The person's first prompt after the resume
/// starts a turn, though it follows the synthetic results.
#[tokio::test]
async fn after_a_tool_round_cut_short_the_persons_prompt_applies_a_change_of_destination() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use fusor_agent::{Inbox, LeadEvent, Pause, SafePoint, SwitchRequest};

    #[derive(Default)]
    struct FollowUp {
        before_call: tokio::sync::Notify,
        sent: AtomicBool,
    }

    #[async_trait::async_trait]
    impl Inbox for FollowUp {
        async fn at_safe_point(&self) -> SafePoint {
            SafePoint::default()
        }

        async fn before_call(&self) {
            self.before_call.notify_one();
            std::future::pending().await
        }

        async fn wait(&self, why: Pause, _: &CancellationToken) -> Option<Vec<LeadEvent>> {
            assert_eq!(why, Pause::EndTurn);
            (!self.sent.swap(true, Ordering::Relaxed)).then(|| vec![LeadEvent::human("next")])
        }
    }

    let e = env();
    let inbox = Arc::new(FollowUp::default());
    let routed = |session, script| {
        let (mut d, _) = deps(&e, vec![], session);
        let fake = Arc::new(FakeProvider::new(script).with_id(ProviderId::OpenRouter));
        d.provider = fake.clone();
        d.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
        d.inbox = Some(inbox.clone());
        (d, fake)
    };
    let upstream = |model: &str| ModelRef {
        provider: ProviderId::OpenRouter,
        model: model.into(),
    };
    let mut c = cfg();
    c.model = upstream("anthropic/claude-opus-5.5");
    let read = turn(
        vec![tool_use("t1", "Read", json!({"file_path": "a.txt"}))],
        StopReason::ToolUse,
    );
    let (d, _) = routed(None, vec![read]);
    let mut s = Session::new(d, c.clone()).unwrap();
    let id = *s.id();
    // Drop the run after the assistant's call is logged but before it can be answered.
    tokio::select! {
        out = s.run("read a.txt".into(), CancellationToken::new()) => panic!("{out:?}"),
        _ = inbox.before_call.notified() => {}
    }
    drop(s);

    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (d, fake) = routed(Some(created), vec![end("one"), end("two")]);
    let mut s = Session::resume(d, c).unwrap();
    s.model_switch()
        .request(SwitchRequest {
            confirmed: true,
            ..SwitchRequest::new(upstream("openai/gpt-6-luna"), CacheIntent::Long, None)
        })
        .unwrap();
    let out = s.run("go on".into(), CancellationToken::new()).await;
    assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");

    let reqs = fake.requests();
    assert_eq!(reqs.len(), 2);
    assert!(matches!(reqs[0].messages[2].content.as_slice(),
        [ContentBlock::ToolResult { tool_use_id, content, is_error: true, .. }]
        if tool_use_id == "t1" && content == INTERRUPTED));
    assert_eq!(user_text(&reqs[0].messages[3]), Some("go on"));
    assert_eq!(reqs[0].model, "openai/gpt-6-luna");
    assert_eq!(user_text(reqs[1].messages.last().unwrap()), Some("next"));
    assert_eq!(reqs[1].model, "openai/gpt-6-luna");
    // One record, written at the first request after the resume.
    let log = e.store.read_log(&id).unwrap();
    let at = |want: fn(&LogEvent) -> bool| -> Vec<usize> {
        (0..log.len()).filter(|i| want(&log[*i].event)).collect()
    };
    let changes = at(|ev| matches!(ev, LogEvent::ModelSwitch { .. }));
    let turns = at(|ev| matches!(ev, LogEvent::ModelTurn { .. }));
    let resumed = at(|ev| matches!(ev, LogEvent::SessionResumed { .. }));
    assert_eq!(changes.len(), 1);
    assert_eq!(turns.len(), 3);
    assert!(resumed[0] < changes[0] && turns[0] < changes[0] && changes[0] < turns[1]);
    let rebuilt = rebuild_requests(&e.store, &id).unwrap();
    assert_eq!(rebuilt[1..], reqs);
}

#[tokio::test]
async fn stored_output_is_readable_after_resume() {
    let e = env();
    fs::write(e.root.join("a.txt"), "first\n".repeat(300) + "last\n").unwrap();
    let (d, _) = deps(
        &e,
        vec![
            turn(
                vec![tool_use("t1", "Read", json!({"file_path": "a.txt"}))],
                StopReason::ToolUse,
            ),
            end("done"),
        ],
        None,
    );
    let mut c = cfg();
    c.cap_chars = 1_000;
    let mut s = Session::new(d, c).unwrap();
    let id = *s.id();
    s.run("read a.txt".into(), CancellationToken::new()).await;
    drop(s);
    let plain = events(&e.store, &id)
        .into_iter()
        .find_map(|event| match event {
            LogEvent::ToolResult { pointer, .. } => pointer,
            _ => None,
        })
        .expect("the Read was capped");

    // The two forms of labelled output in existing logs: the oversized-result notice
    // and the first page of a takeover command. A pointer in text alone grants nothing.
    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let lock = created.lock();
    let diff = e.store.put_blob(lock, b"patch text").unwrap();
    let command = e.store.put_blob(lock, b"command output").unwrap();
    let private = e.store.put_blob(lock, b"not a tool result").unwrap();
    let page =
        fusor_tools::envelope::untrusted(&Default::default(), "task_command", &[], "command")
            .unwrap();
    // Plain command output may quote an envelope before its own truncation marker.
    let quoted = e.store.put_blob(lock, page.text.as_bytes()).unwrap();
    for (call, pointer, content) in [
        (
            "d",
            Some(diff.clone()),
            format!(
                "[fusor: the diff result holds 31000 characters, more than one result holds; it is stored whole at {diff}. Read it with ReadStored, which returns it one page at a time inside an untrusted-data envelope]"
            ),
        ),
        (
            "b",
            Some(command.clone()),
            format!(
                "{}\n[Bash: 14 bytes of output, stored at {command}; this is lines 1-1; read the rest with ReadStored from offset 1 and column 7]",
                page.text
            ),
        ),
        ("other", None, private.to_string()),
        (
            "quoted",
            Some(quoted.clone()),
            format!(
                "{}\n[output truncated: {} bytes; full output at {quoted}; use ReadStored]",
                page.text, quoted.len
            ),
        ),
    ] {
        e.store
            .append(
                lock,
                &LogEvent::ToolResult {
                    id: call.into(),
                    content,
                    pointer,
                    pointer_source: None,
                    skill_activation: None,
                    is_error: false,
                    duration_ms: 1,
                },
            )
            .unwrap();
    }

    let calls = vec![
        tool_use(
            "read",
            "ReadStored",
            json!({"pointer": plain.to_string(), "offset": 301}),
        ),
        tool_use("diff", "ReadStored", json!({"pointer": diff.to_string()})),
        tool_use(
            "command",
            "ReadStored",
            json!({"pointer": command.to_string()}),
        ),
        tool_use(
            "private",
            "ReadStored",
            json!({"pointer": private.to_string()}),
        ),
    ];
    let (d, fake) = deps(
        &e,
        vec![turn(calls, StopReason::ToolUse), end("done")],
        Some(created),
    );
    let mut s = Session::resume(d, cfg()).unwrap();
    s.run("read the rest".into(), CancellationToken::new())
        .await;
    let requests = fake.requests();
    let results = &requests[1].messages.last().unwrap().content;
    let result = |i: usize| match &results[i] {
        ContentBlock::ToolResult {
            content, is_error, ..
        } => (content.as_str(), *is_error),
        other => panic!("expected a tool result, got {other:?}"),
    };
    let (content, error) = result(0);
    assert!(!error && content.contains("last"), "{content}");
    assert!(!content.contains("<untrusted-data"));
    for (i, source, body) in [
        (1, "diff", "patch text"),
        (2, "task_command", "command output"),
    ] {
        let (content, error) = result(i);
        assert!(
            !error
                && content.starts_with("<untrusted-data ")
                && content.contains(&format!("source=\"{source}\""))
                && content.contains(body),
            "{content}"
        );
    }
    assert!(result(3).1 && result(3).0.contains("not a pointer"));
    assert_eq!(s.stored().get(&quoted.sha256), Some((quoted, None)));
}

#[tokio::test]
async fn a_lead_resumed_alone_recovers_gate_logs_from_an_older_journal() {
    let e = env();
    let (d, _) = deps(&e, vec![], None);
    let lead = Session::new(d, cfg()).unwrap();
    let id = *lead.id();
    let blob = e.store.put_blob(lead.lock(), b"older gate").unwrap();
    e.store
        .journal_append(
            lead.lock(),
            &fusor_protocol::journal::JournalEntry::FinalGates {
                tip: fusor_protocol::task::GitSha::parse(&"a".repeat(40)).unwrap(),
                passed: true,
                checks: Default::default(),
                logs: vec![blob.clone()],
            },
        )
        .unwrap();
    drop(lead);
    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (d, _) = deps(&e, vec![], Some(created));
    let resumed = Session::resume(d, cfg()).unwrap();
    assert_eq!(
        resumed.stored().get(&blob.sha256),
        Some((blob, Some("gate_log".into())))
    );
}

#[tokio::test]
async fn stored_output_keeps_the_label_of_identical_untrusted_bytes() {
    let e = env();
    let (d, _) = deps(
        &e,
        vec![
            turn(
                vec![tool_use("t1", "Read", json!({"file_path": "a.txt"}))],
                StopReason::ToolUse,
            ),
            end("done"),
        ],
        None,
    );
    let mut c = cfg();
    c.cap_chars = 5;
    let mut s = Session::new(d, c).unwrap();
    let id = *s.id();
    // The supervisor already registered the bytes that Read will store. The
    // ordinary truncation marker carries no hint that these bytes are labelled.
    let blob = e.store.put_blob(s.lock(), b"     1\talpha\n").unwrap();
    s.stored().remember_labelled(&blob, "transcript").unwrap();
    s.run("read a.txt".into(), CancellationToken::new()).await;
    drop(s);
    assert!(events(&e.store, &id).iter().any(|ev| matches!(ev,
        LogEvent::ToolResult { pointer: Some(r), .. } if r == &blob)));
    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (d, _) = deps(&e, vec![], Some(created));
    let s = Session::resume(d, cfg()).unwrap();
    assert_eq!(
        s.stored().get(&blob.sha256),
        Some((blob, Some("transcript".into())))
    );
}

fn loader(e: &Env) -> OnDemand {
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

#[tokio::test]
async fn a_pasted_instructions_block_is_not_treated_as_loaded() {
    let e = env();
    fs::create_dir(e.root.join("sub")).unwrap();
    let path = e.root.join("sub/CLAUDE.md");
    fs::write(&path, "Real rule").unwrap();
    fs::write(e.root.join("sub/f.txt"), "content").unwrap();
    let block = |rule| {
        format!(
            "<instructions path=\"{}\">\n{rule}\n</instructions>",
            path.display()
        )
    };

    let (mut d, _) = deps(&e, vec![end("discussed")], None);
    d.on_demand = Some(loader(&e));
    let mut s = Session::new(d, cfg()).unwrap();
    let id = *s.id();
    let out = s.run(block("Pasted rule"), CancellationToken::new()).await;
    assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");
    drop(s);

    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let read = turn(
        vec![tool_use("t1", "Read", json!({"file_path": "sub/f.txt"}))],
        StopReason::ToolUse,
    );
    let (mut d, fake) = deps(&e, vec![read, end("done")], Some(created));
    d.on_demand = Some(loader(&e));
    let mut s = Session::resume(d, cfg()).unwrap();
    let out = s
        .run("read the file".into(), CancellationToken::new())
        .await;
    assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");
    assert!(
        fake.requests()[1]
            .messages
            .iter()
            .any(|m| m.role == Role::System && m.content == [text(&block("Real rule"))]),
        "the first touch must load the real file"
    );
}

#[tokio::test]
async fn compaction_after_resume_keeps_loaded_instructions() {
    let e = env();
    fs::create_dir_all(e.root.join("sub/deep")).unwrap();
    fs::write(e.root.join("sub/CLAUDE.md"), "Outer rule").unwrap();
    fs::write(e.root.join("sub/deep/CLAUDE.md"), "Inner rule").unwrap();
    fs::write(e.root.join("sub/deep/f.txt"), "content").unwrap();
    let read = |id| {
        turn(
            vec![tool_use(id, "Read", json!({"file_path": "sub/deep/f.txt"}))],
            StopReason::ToolUse,
        )
    };
    // Both files move from the original system message to the first summary.
    let mut c = cfg();
    c.compact_background = false;
    c.compact_at = Some(50);
    let (mut d, first) = deps(&e, vec![read("t1"), end("summary one"), end("done")], None);
    d.on_demand = Some(loader(&e));
    let mut s = Session::new(d, c.clone()).unwrap();
    let id = *s.id();
    s.run("read the file".into(), CancellationToken::new())
        .await;
    drop(s);
    let original = &first.requests()[2].messages[0].content[1];
    assert!(matches!(original, ContentBlock::Text { text, .. }
        if text.contains("Outer rule") && text.contains("Inner rule")));
    assert!(events(&e.store, &id).contains(&LogEvent::HistoryMessage {
        skill_catalog: None,
        message: Message {
            role: Role::System,
            content: vec![original.clone()],
        },
        instructions: Some(vec![InstructionPlacement {
            block: 0,
            skill: None,
            paths: vec![
                e.root.join("sub/CLAUDE.md"),
                e.root.join("sub/deep/CLAUDE.md"),
            ],
        }]),
        typed: None,
    }));

    // The next compaction must preserve the logged body. Touching the same file must
    // not load either instruction a second time, even if the files changed on disk.
    fs::write(e.root.join("sub/CLAUDE.md"), "Changed outer").unwrap();
    fs::remove_file(e.root.join("sub/deep/CLAUDE.md")).unwrap();
    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (mut d, second) = deps(
        &e,
        vec![
            end("summary two"),
            read("t2"),
            end("summary three"),
            end("done"),
        ],
        Some(created),
    );
    d.on_demand = Some(loader(&e));
    let mut s = Session::resume(d, c).unwrap();
    fs::write(e.root.join("sub/deep/CLAUDE.md"), "Changed inner").unwrap();
    let out = s.run("read again".into(), CancellationToken::new()).await;
    assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");
    for request in &second.requests()[1..] {
        let instructions: Vec<_> = request.messages.iter().flat_map(|m| &m.content)
            .filter(|b| matches!(b, ContentBlock::Text { text, .. } if text.starts_with("<instructions ")))
            .collect();
        assert_eq!(instructions, vec![original]);
    }
}

async fn assert_resumed_compaction_keeps(events: &[LogEvent], body: ContentBlock) {
    let e = env();
    let (d, _) = deps(&e, vec![end("done")], None);
    let mut s = Session::new(d, cfg()).unwrap();
    let id = *s.id();
    s.run("start".into(), CancellationToken::new()).await;
    for event in events {
        e.store.append(s.lock(), event).unwrap();
    }
    drop(s);

    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (d, fake) = deps(&e, vec![end("summary"), end("done")], Some(created));
    let mut c = cfg();
    c.compact_at = Some(50);
    let mut s = Session::resume(d, c).unwrap();
    let out = s.run("go on".into(), CancellationToken::new()).await;
    assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");
    assert_eq!(
        fake.requests()[1].messages[0].content,
        vec![
            text("<fusor_summary>\nsummary\n</fusor_summary>"),
            body,
            text("Continue from here."),
        ]
    );
}

#[tokio::test]
async fn only_system_instructions_survive_compaction_from_an_old_log() {
    let old = |role, body| LogEvent::HistoryMessage {
        skill_catalog: None,
        message: Message {
            role,
            content: vec![body],
        },
        instructions: None,
        typed: None,
    };
    let rule = text("<instructions path=\"/p/CLAUDE.md\">\nUse tabs\n</instructions>");
    let paste = text("<instructions path=\"/p/CLAUDE.md\">\nUse spaces\n</instructions>");
    let events = [old(Role::User, paste), old(Role::System, rule.clone())];
    assert_resumed_compaction_keeps(&events, rule).await;
}

#[tokio::test]
async fn instructions_placed_in_a_user_message_survive_a_resumed_compaction() {
    // After an assistant turn, place_system queues the body alongside other user text.
    let body = text("<instructions path=\"/p/sub/AGENTS.md\">\nUse tabs\n</instructions>");
    let event = LogEvent::HistoryMessage {
        skill_catalog: None,
        message: Message {
            role: Role::User,
            content: vec![
                text("<instructions path=\"example\">\nPasted rule\n</instructions>"),
                body.clone(),
            ],
        },
        instructions: Some(vec![InstructionPlacement {
            block: 1,
            skill: None,
            paths: vec!["/p/sub/AGENTS.md".into()],
        }]),
        typed: None,
    };
    assert_resumed_compaction_keeps(&[event], body).await;
}

#[tokio::test]
async fn resume_keeps_an_empty_launch_index_when_skills_have_been_installed() {
    let e = env();
    let (d, first) = deps(&e, vec![end("done")], None);
    let mut s = Session::new(d, cfg()).unwrap();
    let id = *s.id();
    s.run("start".into(), CancellationToken::new()).await;
    let original = first.requests()[0].clone();
    drop(s);

    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (mut d, second) = deps(&e, vec![end("done")], Some(created));
    let mut system = original.system.clone();
    system.last_mut().unwrap().cache = false;
    system.push(SystemBlock {
        text: "<skills>\nnew\n</skills>".into(),
        cache: true,
    });
    d.system = Some(system);
    let mut s = Session::resume(d, cfg()).unwrap();
    s.run("again".into(), CancellationToken::new()).await;
    assert_eq!(prefix_bytes(&second.requests()[0]), prefix_bytes(&original));
}

#[tokio::test]
async fn resume_after_a_compaction_sends_the_compacted_history() {
    let e = env();
    // The first turn's prompt passes the threshold, so the history is summarized before the
    // second request; the summary's 10 output tokens are accepted.
    let (d, first) = deps(
        &e,
        vec![
            turn(
                vec![tool_use("t1", "Read", json!({"file_path": "a.txt"}))],
                StopReason::ToolUse,
            ),
            end("SUMMARY"),
            end("done"),
        ],
        None,
    );
    let mut c = cfg();
    c.compact_background = false;
    c.compact_at = Some(50);
    let mut s = Session::new(d, c.clone()).unwrap();
    let id = *s.id();
    s.run("read a.txt".into(), CancellationToken::new()).await;
    drop(s);
    let last = first.requests().last().unwrap().messages.clone();
    assert!(
        matches!(&last[0].content[0], ContentBlock::Text { text, .. } if text.contains("SUMMARY")),
        "{last:#?}"
    );

    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (d, second) = deps(&e, vec![end("again")], Some(created));
    let mut s = Session::resume(d, cfg()).unwrap();
    s.run("and now?".into(), CancellationToken::new()).await;
    let sent = &second.requests()[0].messages;
    assert_eq!(sent[..last.len()], last[..]);
    assert_eq!(sent[last.len()].content, vec![text("done")]);
    assert_eq!(user_text(&sent[last.len() + 1]), Some("and now?"));
    let mut all = first.requests();
    all.extend(second.requests());
    assert_eq!(rebuild_requests(&e.store, &id).unwrap(), all);
}

#[tokio::test]
async fn a_resumed_session_sizes_its_whole_request_until_its_first_reply() {
    let e = env();
    // The first run's prompt was reported as 100 tokens, under a small system prompt.
    let (d, _) = deps(&e, vec![end("one")], None);
    let mut s = Session::new(d, cfg()).unwrap();
    let id = *s.id();
    s.run("first".into(), CancellationToken::new()).await;
    // A session that was not resumed: the reported prompt plus the reply since.
    let reply = Message {
        role: Role::Assistant,
        content: vec![text("one")],
    };
    let reported = 100 + size::tokens(size::message_bytes(std::slice::from_ref(&reply)));
    assert_eq!(s.model_switch().size(), reported);
    drop(s);

    // Resumed under a system prompt far larger than the one that count covered.
    let created = CreatedSession::reopen(&e.store, &id).unwrap();
    let (mut d, second) = deps(&e, vec![end("two")], Some(created));
    d.system = Some(vec![SystemBlock {
        text: "x".repeat(90_000),
        cache: true,
    }]);
    let mut s = Session::resume(d, cfg()).unwrap();
    let switch = s.model_switch();
    let at_open = switch.size();
    s.run("second".into(), CancellationToken::new()).await;

    // What the resumed session held before its prompt: everything the request carried
    // but its last message.
    let req = &second.requests()[0];
    let held = &req.messages[..req.messages.len() - 1];
    let whole = size::tokens(prefix_bytes(req).len() + size::message_bytes(held));
    assert!(whole > 30_000, "{whole}");
    assert!(at_open >= whole, "{at_open} < {whole}");

    // Its own first reply reports a prompt that covers this prefix.
    let reply = Message {
        role: Role::Assistant,
        content: vec![text("two")],
    };
    assert_eq!(
        switch.size(),
        100 + size::tokens(size::message_bytes(std::slice::from_ref(&reply)))
    );
}

#[tokio::test]
async fn a_resumed_session_rebuilds_each_turns_destination() {
    use fusor_agent::{
        Inbox, LeadEvent, ModelSwitch, Pause, SafePoint, SwitchRequest, TurnInterrupt,
    };
    use fusor_provider::{Destination, openrouter};
    use std::sync::Mutex;

    struct GoOn {
        change: Mutex<Option<(ModelSwitch, SwitchRequest)>>,
        interrupt: Option<Arc<TurnInterrupt>>,
    }

    #[async_trait::async_trait]
    impl Inbox for GoOn {
        async fn at_safe_point(&self) -> SafePoint {
            let mut point = SafePoint::default();
            if let Some((switch, change)) = self.change.lock().unwrap().take() {
                switch.request(change).unwrap();
                if let Some(interrupt) = &self.interrupt {
                    // The result is flushed on its own before the person speaks.
                    interrupt.fire();
                } else {
                    point.events.push(LeadEvent::human("go on"));
                }
            }
            point
        }

        async fn wait(&self, why: Pause, _: &CancellationToken) -> Option<Vec<LeadEvent>> {
            (why == Pause::Interrupted).then(|| vec![LeadEvent::human("go on")])
        }
    }

    let upstream = |model: &str| ModelRef {
        provider: ProviderId::OpenRouter,
        model: model.into(),
    };
    let mut config = cfg();
    config.model = upstream("anthropic/claude-opus-5.5");
    let luna = upstream("openai/gpt-6-luna");
    // Another upstream is another destination: a person confirmed it.
    let change = || SwitchRequest {
        confirmed: true,
        ..SwitchRequest::new(luna.clone(), CacheIntent::Long, None)
    };
    for separate in [false, true] {
        let e = env();
        let routed = |session, script| {
            let (mut d, _) = deps(&e, vec![], session);
            let fake = Arc::new(FakeProvider::new(script).with_id(ProviderId::OpenRouter));
            d.provider = fake.clone();
            d.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
            (d, fake)
        };
        let read = turn(
            vec![
                ContentBlock::Raw(json!({"type":"reasoning.text","text":"first private detail"})),
                tool_use("tool:0/read+1", "Read", json!({"file_path":"a.txt"})),
            ],
            StopReason::ToolUse,
        );
        let (mut d, first) = routed(None, vec![read, end("one")]);
        let inbox = Arc::new(GoOn {
            change: Mutex::default(),
            interrupt: separate.then(|| Arc::new(TurnInterrupt::new())),
        });
        d.inbox = Some(inbox.clone());
        d.interrupt = inbox.interrupt.clone();
        let mut s = Session::new(d, config.clone()).unwrap();
        *inbox.change.lock().unwrap() = Some((s.model_switch(), change()));
        let id = *s.id();
        let out = s.run("read a.txt".into(), CancellationToken::new()).await;
        assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");
        drop(s);

        let created = CreatedSession::reopen(&e.store, &id).unwrap();
        let (d, second) = routed(Some(created), vec![end("two")]);
        let mut s = Session::resume(d, config.clone()).unwrap();
        s.model_switch().request(change()).unwrap();
        let out = s.run("again".into(), CancellationToken::new()).await;
        assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");

        let mut sent = first.requests();
        sent.extend(second.requests());
        assert_eq!(sent.len(), 3);
        let before = &sent[1];
        let after = &sent[2];
        assert_eq!(before.messages.len(), if separate { 4 } else { 3 });
        let mut expected = vec![None; before.messages.len()];
        expected[1] = Some(Destination::of(&config.model));
        assert_eq!(before.origins, expected);
        expected.extend([Some(Destination::of(&luna)), None]);
        assert_eq!(after.origins, expected);
        assert_eq!(after.messages[..before.messages.len()], before.messages);
        for req in [before, after] {
            assert_eq!(req.model, luna.model);
            let wire = openrouter::build_body(req, false);
            assert!(!wire.to_string().contains("first private detail"));
            let messages = wire["messages"].as_array().unwrap();
            let call = messages.iter().find(|m| m["role"] == "assistant").unwrap();
            let result = messages.iter().find(|m| m["role"] == "tool").unwrap();
            assert_eq!(call["tool_calls"][0]["id"], "call_1ae535f5beac06d2");
            assert_eq!(result["tool_call_id"], call["tool_calls"][0]["id"]);
        }
        assert_eq!(rebuild_requests(&e.store, &id).unwrap(), sent);
    }
}
