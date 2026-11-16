//! Resuming a lead session: its history comes back from the log, and a crash mid-tool leaves
//! every call answered without running any again.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use fusor_agent::{
    CreatedSession, DenyAll, FakeProvider, LeadConfig, ScriptedTurn, Session, SessionDeps,
    SpendMeter, TurnOutcome, rebuild_requests,
};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
use fusor_protocol::{
    AgentRole, CacheTtl, ContentBlock, Decision, Effort, LogEvent, Message, ModelRef, ProviderId,
    RequestMeta, Role, StopReason, Usage,
};
use fusor_provider::prefix::prefix_bytes;
use fusor_provider::pricing::{ModelPrice, PriceTable, Rates};
use fusor_provider::retry::{FakeClock, RetryPolicy};
use fusor_provider::{ModelRequest, ProviderError};
use fusor_store::{SessionId, SessionStore};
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
        as_of: chrono::NaiveDate::from_ymd_opt(2026, 11, 1).unwrap(),
        source: "test".into(),
        models: BTreeMap::from([(
            MODEL.to_owned(),
            ModelPrice {
                base: Rates {
                    input: d("5"),
                    output: d("25"),
                    cache_read: d("0.5"),
                    cache_write_5m: d("6.25"),
                    cache_write_1h: d("10"),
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
        cache_ttl: CacheTtl::OneHour,
        max_turns: None,
        budget_usd: None,
        retry: RetryPolicy::default(),
        cap_chars: 30_000,
        final_tool: None,
        role: AgentRole::Lead,
        delegation: false,
        compact_at: None,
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
            LogEvent::HistoryMessage { message } => Some(message),
            _ => None,
        })
        .unwrap();
    let req = ModelRequest {
        model: MODEL.into(),
        system: vec![],
        messages: vec![first_user],
        tools: vec![],
        max_tokens: 1000,
        effort: Effort::Medium,
        cache_ttl: CacheTtl::OneHour,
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
                cache_ttl: CacheTtl::OneHour,
                max_tokens: 1000,
                prefix,
                message_count: 1,
            },
            message: calls.clone(),
            usage: usage(),
            cost_usd: Decimal::ZERO,
            stop: StopReason::ToolUse,
            duration_ms: 5,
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
