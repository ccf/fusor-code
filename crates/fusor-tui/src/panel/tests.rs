//! The task panel, the journal's labelled rows and attended delegation, driven by keys on a
//! test terminal: a real supervisor over a fixture repo, with the lead and the sidekick each
//! answered by its own scripted provider.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{
    ChannelApprover, CreatedSession, FakeProvider, HeldProvider, LeadConfig, SIDEKICK_PROMPT,
    ScriptedTurn, SessionDeps, SpendMeter, TurnOutcome,
};
use fusor_config::{ConfigPaths, RuleOrigin, Scope};
use fusor_git::fusorignore::SessionIgnore;
use fusor_git::{HarnessRepo, UserEnv, UserRepo};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay, parse_rule};
use fusor_protocol::CacheTier::{H1, M5};
use fusor_protocol::journal::{JournalEntry, LandMode};
use fusor_protocol::task::{
    AcceptanceCommand, Budget, Capabilities, CheckOutcome, TaskBrief, TaskKind,
};
use fusor_protocol::{
    AgentRole, CacheIntent, ContentBlock, Effort, ModelRef, ProviderId, StopReason, Timestamp,
};
use fusor_provider::pricing::{ModelPrice, PriceTable, Rates};
use fusor_provider::retry::{Clock, FakeClock, RetryPolicy};
use fusor_provider::{ModelRequest, Provider, ProviderError, Providers, StreamEvent};
use fusor_secrets::{KnownSecrets, Scanner};
use fusor_supervisor::{Limits, ReloadPolicy, SidekickConfig, SupervisorDeps};
use fusor_tools::envelope::Nonces;
use fusor_tools::{LocalExec, ProcessGroups, StoredBlobs, ToolRegistry};
use futures::stream::BoxStream;
use rust_decimal::Decimal;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::TuiLaunch;
use crate::tests::{chat, end, env, has, launch, turn};

const LEAD: &str = "claude-opus-5-5";
const SIDEKICK: &str = "claude-haiku-5-5";

// ---- the panel on its own ----

fn row(id: u32, state: TaskState) -> TaskRow {
    TaskRow {
        id: TaskId(id),
        title: format!("task number {id}"),
        state,
        model: model(SIDEKICK),
        spent: Decimal::new(123, 4),
        since: SystemTime::now() - Duration::from_secs(65),
        on_plan: false,
        paused: None,
    }
}

fn texts(p: &Panel, width: u16) -> Vec<String> {
    p.lines(width, SystemTime::now())
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
        .collect()
}

#[test]
fn a_row_shows_id_title_state_model_spend_and_time() {
    let mut p = Panel::default();
    p.update(vec![row(1, TaskState::Running)], SystemTime::now());
    let t = texts(&p, 100);
    assert_eq!(t.len(), 1);
    for part in [
        "t1",
        "task number 1",
        "running",
        SIDEKICK,
        "$0.0123",
        "1m05s",
    ] {
        assert!(t[0].contains(part), "{part} in {t:?}");
    }
    // A narrow panel cuts the title, never the rest.
    let t = texts(&p, 50);
    assert!(t[0].contains('…') && t[0].contains("1m05s"), "{t:?}");
}

#[test]
fn a_plan_task_row_shows_plan_not_dollars() {
    let mut panel = Panel::default();
    for (spent, on_plan, want) in [
        (Decimal::ZERO, true, "plan"),
        (Decimal::new(12, 2), true, "$0.1200 + plan"),
        (Decimal::new(123, 4), false, "$0.0123"),
    ] {
        let mut t = row(1, TaskState::Running);
        t.spent = spent;
        t.on_plan = on_plan;
        panel.update(vec![t], SystemTime::now());
        let line = &texts(&panel, 100)[0];
        assert!(
            line.contains(&format!("{SIDEKICK}  {want}  1m05s")),
            "{line}"
        );
        assert_eq!(line.contains('$'), !spent.is_zero());
    }
}

#[test]
fn provider_waits_and_pauses_show_with_their_reason() {
    let mut p = Panel::default();
    let mut waiting = row(1, TaskState::Waiting);
    waiting.paused = Some(fusor_protocol::ErrorClass::RateLimited { retry_after: None });
    let mut paused = row(2, TaskState::Running);
    paused.paused = Some(fusor_protocol::ErrorClass::CreditsExhausted);
    p.update(vec![waiting, paused], SystemTime::now());
    let t = texts(&p, 120);
    assert!(t[0].contains("waiting: rate limit"), "{t:?}");
    assert!(t[1].contains("running, paused: out of credits"), "{t:?}");
}

#[test]
fn each_new_class_has_a_hint_and_a_panel_text_and_the_static_hint_names_no_key() {
    let mut p = Panel::default();
    let mut ended = row(1, TaskState::Running);
    ended.paused = Some(ErrorClass::SignInEnded);
    let mut limited = row(2, TaskState::Running);
    limited.paused = Some(ErrorClass::PlanLimit);
    p.update(vec![ended, limited], SystemTime::now());
    let t = texts(&p, 120);
    assert!(
        t[0].contains("running, paused: ChatGPT sign-in ended"),
        "{t:?}"
    );
    assert!(
        t[1].contains("running, paused: ChatGPT plan limit reached"),
        "{t:?}"
    );
}

#[test]
fn ended_tasks_drop_off_after_the_next_prompt_and_the_bell_marks_each_stop() {
    let mut p = Panel::default();
    assert!(!p.update(vec![row(1, TaskState::Running)], SystemTime::now()));
    // Ending rings once; the same state again does not.
    assert!(p.update(vec![row(1, TaskState::Delivered)], SystemTime::now()));
    assert!(!p.update(vec![row(1, TaskState::Delivered)], SystemTime::now()));
    // Parked rings, though it is not an end.
    assert!(p.update(
        vec![row(1, TaskState::Delivered), row(2, TaskState::Parked)],
        SystemTime::now()
    ));
    p.prompt_sent();
    // The ended task is gone for good; the parked one stays.
    p.update(
        vec![row(1, TaskState::Delivered), row(2, TaskState::Parked)],
        SystemTime::now(),
    );
    let t = texts(&p, 100);
    assert_eq!(t.len(), 1, "{t:?}");
    assert!(t[0].starts_with("t2"), "{t:?}");
}

#[test]
fn over_six_rows_it_shows_the_five_newest_live_and_a_count() {
    let mut p = Panel::default();
    let mut rows: Vec<TaskRow> = (1..=8).map(|i| row(i, TaskState::Running)).collect();
    rows[7].state = TaskState::Merged;
    p.update(rows, SystemTime::now());
    let t = texts(&p, 100);
    assert_eq!(t.len(), 6, "{t:?}");
    let ids: Vec<&str> = t[..5].iter().map(|l| &l[..2]).collect();
    assert_eq!(ids, ["t3", "t4", "t5", "t6", "t7"], "{t:?}");
    assert!(t[5].contains("+3 more"), "{t:?}");
    assert_eq!(p.height(), 6);
}

#[tokio::test]
async fn gate_override_shows_as_a_labelled_row() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    let meta = lead_cfg(false).meta(
        &e.root,
        &e.root,
        false,
        Timestamp::now(),
        AgentRole::Lead,
        None,
    );
    let (id, lock) = e.store.create_session(&meta).unwrap();
    let mut cursor = JournalCursor::new(e.store.clone(), id);
    assert!(cursor.poll().is_empty());
    let landing = fusor_protocol::journal::LandingId(1);
    let entries = [
        JournalEntry::GateOverride {
            task: TaskId(1),
            reason: "the test is known to flake".into(),
            checks: BTreeMap::from([("cargo test".to_owned(), CheckOutcome::Flaky)]),
        },
        JournalEntry::HumanMessage { text: "hi".into() },
        JournalEntry::RouterOverride {
            step: fusor_protocol::task::StepId(2),
            advice: "the brief names src/auth/login.rs, kept on the lead".into(),
            reason: "a mechanical rename".into(),
        },
        JournalEntry::LandingQueued {
            landing,
            kind: fusor_protocol::journal::LandingKind::Merge {
                task: TaskId(1),
                commit: fusor_protocol::task::GitSha::try_from("ab".repeat(20)).unwrap(),
            },
        },
        JournalEntry::Landed {
            landing,
            fallback: vec![],
            stage_kept: None,
            not_landed: vec![],
        },
    ];
    for en in &entries {
        e.store.journal_append(&lock, en).unwrap();
    }
    let notes = cursor.poll();
    assert_eq!(
        notes,
        [
            "gate override · t1: the lead accepted it with failing checks: the test is known \
             to flake",
            "router override · s2: a mechanical rename (the router said: the brief names \
             src/auth/login.rs, kept on the lead)",
            "landed · L1 (t1) in your working tree",
        ]
    );
    // Read once: the next poll has nothing new.
    assert!(cursor.poll().is_empty());
    c.app.on_tasks(vec![], notes);
    c.draw().unwrap();
    assert!(has(&c.committed(), "gate override · t1"), "{}", c.screen());
    c.quit().await;
}

/// An app on its own, delegating as `delegating` says, with the person's channel.
fn bare_app(
    e: &crate::tests::Env,
    delegating: bool,
) -> (
    crate::app::App,
    tokio::sync::mpsc::UnboundedReceiver<crate::UserInput>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let mut a = crate::app::App::new(
        crate::status::Status::default(),
        None,
        tx,
        e.root.clone(),
        Arc::new(crate::Steering::default()),
        Arc::new(fusor_agent::TurnInterrupt::new()),
        crate::editor::History::load(None),
    );
    a.delegating = delegating;
    (a, rx)
}

fn type_and(a: &mut crate::app::App, s: &str, then: KeyCode) {
    for ch in s.chars() {
        a.on_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
    }
    a.on_key(KeyEvent::new(then, KeyModifiers::NONE));
}

#[test]
fn with_delegation_an_interrupt_leaves_queued_messages_for_the_lead() {
    let e = env();
    let (mut a, _rx) = bare_app(&e, true);
    type_and(&mut a, "first", KeyCode::Enter);
    type_and(&mut a, "queued", KeyCode::Enter);
    a.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    // The app reads the pause before the inbox takes the queue.
    a.on_live(fusor_agent::LiveEvent::Paused(
        fusor_agent::Pause::Interrupted,
    ));
    assert!(a.editor.is_empty(), "{:?}", a.editor.text());
    assert_eq!(a.queued(), ["queued"]);
    assert!(a.busy, "the lead goes on with it");
    // Without delegation it comes back to the editor (Ruling T7).
    let (mut a, _rx) = bare_app(&e, false);
    type_and(&mut a, "first", KeyCode::Enter);
    type_and(&mut a, "queued", KeyCode::Enter);
    a.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    a.on_live(fusor_agent::LiveEvent::Paused(
        fusor_agent::Pause::Interrupted,
    ));
    assert_eq!(a.editor.text(), "queued");
    assert!(!a.busy);
}

#[test]
fn a_resume_marks_the_chat_busy_and_a_refusal_hands_the_text_back() {
    let e = env();
    let (mut a, _rx) = bare_app(&e, true);
    type_and(&mut a, "first", KeyCode::Enter);
    a.on_live(fusor_agent::LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    assert!(!a.busy);
    // A task's result resumes the lead, with nothing from the person.
    a.on_live(fusor_agent::LiveEvent::Resumed);
    assert!(a.busy);
    a.on_live(fusor_agent::LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    type_and(&mut a, "a draft", KeyCode::Home);
    a.on_live(fusor_agent::LiveEvent::Refused {
        texts: vec!["use it".into()],
        reason: "it holds MY_TOKEN".into(),
        waiting: true,
    });
    assert_eq!(a.editor.text(), "use it\na draft");
    assert!(a.notice.as_deref().is_some_and(|n| n.contains("MY_TOKEN")));
    assert!(!a.busy);
}

// ---- attended delegation ----

fn git(home: &Path, dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A user repo with one commit, its harness repo and a session store.
pub(crate) struct Fx {
    pub(crate) _tmp: TempDir,
    pub(crate) home: PathBuf,
    pub(crate) fusor: PathBuf,
    pub(crate) user: PathBuf,
    pub(crate) tasks: PathBuf,
    pub(crate) store: Arc<fusor_store::SessionStore>,
    pub(crate) harness: Arc<HarnessRepo>,
    pub(crate) repo: UserRepo,
}

pub(crate) fn fixture() -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (home, fusor, user, tasks) = (
        root.join("home"),
        root.join("fusor"),
        root.join("user"),
        root.join("tasks"),
    );
    fs::create_dir_all(&home).unwrap();
    git(
        &home,
        &root,
        &["init", "-q", "-b", "main", user.to_str().unwrap()],
    );
    fs::write(user.join("README.md"), "hello\n").unwrap();
    git(&home, &user, &["add", "-A"]);
    git(&home, &user, &["commit", "-q", "-m", "first"]);
    let repo = UserRepo::discover_with(&user, UserEnv::isolated(&home)).unwrap();
    let store = Arc::new(fusor_store::SessionStore::open(&fusor).unwrap());
    let harness = Arc::new(HarnessRepo::open_or_create(&fusor, &repo).unwrap());
    Fx {
        _tmp: tmp,
        home,
        fusor,
        user,
        tasks,
        store,
        harness,
        repo,
    }
}

/// Answers the lead and the sidekick each from its own provider.
struct Router {
    lead: Arc<dyn Provider>,
    sidekick: Arc<dyn Provider>,
}

#[async_trait]
impl Provider for Router {
    fn id(&self) -> ProviderId {
        ProviderId::Anthropic
    }

    /// The lead's access. The method has no request to route by, so it answers for the
    /// lead, the role the session is launched as; every caller passes two metered fakes.
    fn access(&self) -> fusor_provider::Access {
        self.lead.access()
    }

    /// The lead's check, for the same reason as its access.
    async fn check(&self) -> Result<Option<Vec<String>>, ProviderError> {
        self.lead.check().await
    }

    async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        if req
            .system
            .first()
            .is_some_and(|b| b.text == SIDEKICK_PROMPT)
        {
            self.sidekick.stream(req).await
        } else {
            self.lead.stream(req).await
        }
    }
}

fn prices() -> PriceTable {
    let d = |s: &str| s.parse::<Decimal>().unwrap();
    let price = ModelPrice {
        base: Rates {
            input: d("5"),
            output: d("25"),
            cache_read: d("0.5"),
            cache_write: [(M5, d("6.25")), (H1, d("10"))].into(),
        },
        long_prompt: None,
        context_window: None,
    };
    PriceTable {
        as_of: fusor_protocol::timestamp::parse_date("2026-11-01").unwrap(),
        source: "test".into(),
        models: BTreeMap::from([
            (LEAD.to_owned(), price.clone()),
            (SIDEKICK.to_owned(), price),
        ]),
    }
}

fn model(m: &str) -> ModelRef {
    ModelRef {
        provider: ProviderId::Anthropic,
        model: m.into(),
    }
}

fn lead_cfg(delegation: bool) -> LeadConfig {
    LeadConfig {
        model: model(LEAD),
        effort: Effort::Medium,
        max_tokens: LeadConfig::DEFAULT_MAX_TOKENS,
        cache_intent: CacheIntent::Long,
        max_turns: None,
        budget_usd: None,
        retry: RetryPolicy::default(),
        cap_chars: 30_000,
        final_tool: None,
        role: AgentRole::Lead,
        delegation,
        compact_at: None,
    }
}

pub(crate) fn call(id: &str, name: &str, input: Value) -> Result<ScriptedTurn, ProviderError> {
    turn(
        vec![ContentBlock::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
            extra: Map::new(),
        }],
        StopReason::ToolUse,
    )
}

pub(crate) fn report(notes: &str) -> Value {
    json!({"claimed_status": "done", "findings": [], "open_questions": [], "notes": notes})
}

pub(crate) fn brief(kind: TaskKind, goal: &str, acceptance: &[&str]) -> TaskBrief {
    TaskBrief {
        kind,
        goal: goal.into(),
        files: vec![],
        constraints: vec![],
        acceptance: acceptance
            .iter()
            .map(|c| AcceptanceCommand {
                command: (*c).into(),
                timeout_s: 30,
            })
            .collect(),
        may_edit_tests: false,
        capabilities: Capabilities::default(),
        budget: Budget {
            usd_cents: 100,
            wall_clock_s: 600,
        },
        hints: vec![],
    }
}

/// The lead's calls that plan step s1 and delegate `b` on it.
pub(crate) fn delegate(b: &TaskBrief) -> Vec<Result<ScriptedTurn, ProviderError>> {
    vec![
        call("p1", "Plan", json!({"action": "add", "text": "the step"})),
        call(
            "d1",
            "Delegate",
            json!({"action": "start", "step": "s1", "brief": serde_json::to_value(b).unwrap()}),
        ),
    ]
}

/// The chat's launch with delegation on, as `fusor`'s interactive launch builds it: one
/// approver for the lead's and the supervisor's asks, the supervisor's inbox and tools.
/// `sup_scanner` is the supervisor's; the app's has none, so only the supervisor refuses.
pub(crate) async fn delegating(
    fx: &Fx,
    lead: Arc<dyn Provider>,
    sidekick: Arc<dyn Provider>,
    sup_scanner: Option<Arc<Scanner>>,
) -> (TuiLaunch, Arc<Supervisor>) {
    delegating_at(fx, lead, sidekick, sup_scanner, None).await
}

pub(crate) async fn delegating_at(
    fx: &Fx,
    lead: Arc<dyn Provider>,
    sidekick: Arc<dyn Provider>,
    sup_scanner: Option<Arc<Scanner>>,
    resume: Option<SessionId>,
) -> (TuiLaunch, Arc<Supervisor>) {
    let router: Arc<dyn Provider> = Arc::new(Router { lead, sidekick });
    let mut policy = Policy::new(
        PermissionMode::Default,
        false,
        &fx.user,
        &fx.home,
        &fx.fusor,
    );
    policy.allow.push(
        parse_rule(
            "Bash(test -f done.txt)",
            RuleOrigin {
                scope: Scope::User,
                base_dir: fx.user.clone(),
            },
        )
        .unwrap(),
    );
    let meta = lead_cfg(true).meta(
        &fx.user,
        &fx.user,
        false,
        Timestamp::now(),
        AgentRole::Lead,
        None,
    );
    let lead_session = match resume {
        Some(id) => CreatedSession::reopen(&fx.store, &id).unwrap(),
        None => CreatedSession::lead(&fx.store, meta).unwrap(),
    };
    let (approver, requests) = ChannelApprover::new();
    let approver: Arc<dyn fusor_agent::Approver> = Arc::new(approver);
    let overlay = Arc::new(PolicyOverlay::new());
    let nonces = Arc::new(Nonces::default());
    let stored = Arc::new(StoredBlobs::default());
    let meter = Arc::new(SpendMeter::new(None, None));
    let cancel = CancellationToken::new();
    let clock = Arc::new(FakeClock::new());
    let p = policy.clone();
    let env: BTreeMap<String, String> = BTreeMap::from([
        ("PATH".into(), std::env::var("PATH").unwrap()),
        ("HOME".into(), fx.home.to_string_lossy().into_owned()),
    ]);
    let d = SupervisorDeps {
        store: fx.store.clone(),
        lead: lead_session.clone(),
        harness: fx.harness.clone(),
        user: fx.repo.clone(),
        paths: ConfigPaths {
            home: fx.home.clone(),
            claude_dir: fx.home.join(".claude"),
            fusor_dir: fx.fusor.clone(),
            managed_dir: None,
            cwd: fx.user.clone(),
            project_root: fx.user.clone(),
            tasks_dir: fx.tasks.clone(),
        },
        providers: Providers::new().with(router.clone()),
        prices: prices(),
        base_policy: policy.clone(),
        reload_policy: Arc::new(move || Ok(p.clone())) as ReloadPolicy,
        reviewer: None,
        lead_overlay: overlay.clone(),
        approver: approver.clone(),
        exec: Arc::new(LocalExec),
        checkouts: None,
        clock: clock.clone() as Arc<dyn Clock>,
        limits: Limits {
            min_free_bytes: 1,
            ..Limits::default()
        },
        sidekick: SidekickConfig {
            model: model(SIDEKICK),
            effort: Effort::Medium,
            cache_intent: fusor_protocol::CacheIntent::Long,
            keep_remote: false,
        },
        attended: true,
        land: LandMode::Attended,
        approve_exec_config: false,
        nonces: nonces.clone(),
        stored: stored.clone(),
        session_meter: meter.clone(),
        rng_seed: 7,
        cancel: cancel.clone(),
        parent_env: Some(env),
        settings_flag: None,
        scanner: sup_scanner.unwrap_or_else(|| Arc::new(Scanner::empty())),
        fusorignore: Arc::new(
            SessionIgnore::load(
                &fx.user,
                &fx.fusor,
                None,
                Some(&lead_session.id().to_string()),
            )
            .unwrap(),
        ),
    };
    let (sup, inbox) = match resume {
        Some(id) => Supervisor::resume(d, &fx.store.read_journal(&id).unwrap()).await,
        None => Supervisor::start(d).await,
    }
    .unwrap();
    let deps = SessionDeps {
        provider: router,
        tools: sup
            .lead_tools()
            .into_iter()
            .fold(ToolRegistry::m0_default(), |r, t| r.with(t)),
        policy,
        store: fx.store.clone(),
        prices: prices(),
        instructions: vec![],
        on_demand: None,
        groups: Arc::new(ProcessGroups::new()),
        clock,
        cwd: fx.user.clone(),
        project_root: fx.user.clone(),
        session: Some(lead_session),
        approver,
        overlay,
        inbox: Some(inbox),
        meter,
        task: None,
        parent_env: None,
        timeout_cap: None,
        system: None,
        stored: Some(stored),
        nonces: Some(nonces),
        on_demand_fs: None,
        task_mark: None,
        scanner: None,
        live: None,
        compactor: Some(sup.compactor()),
        interrupt: None,
    };
    let l = TuiLaunch {
        deps,
        cfg: lead_cfg(true),
        providers: crate::tests::no_providers(),
        requests: Some(requests),
        sup: Some(sup.clone()),
        cancel,
        sidekick: None,
        profile: "generic@2/standard".into(),
        text: crate::tests::test_text(),
        cache_note: None,
        delegation_off: None,
        cache_intent: Arc::new(|_| fusor_protocol::CacheIntent::Long),
        compact_at: Arc::new(|_| None),
        auto_compact: false,
        resume: resume.map(|_| crate::Resumed::default()),
        update_notice: None,
        version: "test",
        banner: None,
        fresh_screen: false,
        first_run: Default::default(),
    };
    (l, sup)
}

pub(crate) fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

/// The text of every message of `r`, in order.
fn request_text(r: &ModelRequest) -> String {
    let mut out = String::new();
    for m in &r.messages {
        for b in &m.content {
            match b {
                ContentBlock::Text { text, .. } => out.push_str(text),
                ContentBlock::ToolResult { content, .. } => {
                    out.push_str(&format!("{content:?}"));
                }
                _ => {}
            }
            out.push('\n');
        }
    }
    out
}

pub(crate) fn journal(fx: &Fx, sup: &Supervisor) -> Vec<JournalEntry> {
    fx.store
        .read_journal(&sup.session_id().parse().unwrap())
        .unwrap()
        .into_iter()
        .map(|r| r.entry)
        .collect()
}

/// The panel's row for `task`, as drawn.
fn panel_row(c: &mut crate::Chat<ratatui::backend::TestBackend>, task: &str) -> Option<String> {
    let prefix = format!("{task}  ");
    c.live_region()
        .lines()
        .find(|l| l.starts_with(&prefix))
        .map(str::to_owned)
}

#[tokio::test(flavor = "multi_thread")]
async fn delegated_task_gets_a_panel_row_that_follows_its_state() {
    let fx = fixture();
    let mut lead = delegate(&brief(TaskKind::Query, "find the readme\nmore detail", &[]));
    lead.extend([
        end("t1 is looking"),
        end("t1 found it"),
        end("you're welcome"),
    ]);
    let sidekick = Arc::new(HeldProvider::new(vec![call(
        "k1",
        "Report",
        report("README.md says hello"),
    )]));
    let (l, _sup) = delegating(
        &fx,
        Arc::new(FakeProvider::new(lead)),
        sidekick.clone(),
        None,
    )
    .await;
    let mut c = chat(l);
    c.draw().unwrap();
    assert!(c.live_region().contains("Delegation: On"), "{}", c.screen());
    c.send("where is the readme?");
    // The sidekick is held mid-request: its task runs.
    c.pump_until(|c| panel_row(c, "t1").is_some_and(|r| r.contains("running")))
        .await;
    let r = panel_row(&mut c, "t1").unwrap();
    for part in ["find the readme", SIDEKICK, "$"] {
        assert!(r.contains(part), "{part} in {r}");
    }
    assert!(!r.contains("more detail"), "{r}");
    sidekick.release();
    // Its result resumes the lead, which works on it while the person waits.
    c.pump_until(|c| c.app.busy).await;
    c.pump_until(|c| {
        panel_row(c, "t1").is_some_and(|r| r.contains("delivered"))
            && has(&c.committed(), "t1 found it")
            && !c.app.busy
    })
    .await;
    // Ended, it stays until the next prompt, and goes then.
    c.send("thanks");
    c.idle().await;
    assert!(panel_row(&mut c, "t1").is_none(), "{}", c.screen());
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn typed_message_mid_run_is_journalled_and_reaches_the_lead() {
    let fx = fixture();
    let mut lead = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    lead.extend([end("t1 is looking"), end("noted"), end("t1 done")]);
    let lead = Arc::new(FakeProvider::new(lead));
    let sidekick = Arc::new(HeldProvider::new(vec![call(
        "k1",
        "Report",
        report("found"),
    )]));
    let (l, sup) = delegating(&fx, lead.clone(), sidekick.clone(), None).await;
    let mut c = chat(l);
    c.send("find the readme");
    // The lead has ended its turn while t1 runs: the person may type.
    c.pump_until(|c| {
        has(&c.committed(), "t1 is looking")
            && !c.app.busy
            && panel_row(c, "t1").is_some_and(|r| r.contains("running"))
    })
    .await;
    let before = lead.requests().len();
    c.send("also check docs/");
    c.pump_until(|c| has(&c.committed(), "noted") && !c.app.busy)
        .await;
    let reqs = lead.requests();
    assert_eq!(
        reqs.len(),
        before + 1,
        "the message resumed the lead at once"
    );
    let sent = request_text(&reqs[before]);
    assert_eq!(sent.matches("also check docs/").count(), 1, "{sent}");
    // Journalled once, through the supervisor.
    let journalled = journal(&fx, &sup)
        .iter()
        .filter(|e| matches!(e, JournalEntry::HumanMessage { text } if text == "also check docs/"))
        .count();
    assert_eq!(journalled, 1);
    assert!(has(&c.committed(), "› also check docs/"), "{}", c.screen());
    sidekick.release();
    c.pump_until(|c| has(&c.committed(), "t1 done") && !c.app.busy)
        .await;
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn attended_landing_applies_while_the_lead_waits() {
    let fx = fixture();
    let b = brief(TaskKind::Edit, "write done.txt", &["test -f done.txt"]);
    let mut lead = delegate(&b);
    lead.extend([
        end("waiting for t1"),
        call(
            "r1",
            "TaskReview",
            json!({"action": "accept", "task": "t1"}),
        ),
        end("waiting for the merge"),
        end("t1 is in your tree"),
    ]);
    let sidekick = Arc::new(FakeProvider::new(vec![
        call("k1", "Bash", json!({"command": "make --version"})),
        call(
            "k2",
            "Write",
            json!({"file_path": "done.txt", "content": "done\n"}),
        ),
        call("k3", "Report", report("wrote done.txt")),
    ]));
    let (l, sup) = delegating(&fx, Arc::new(FakeProvider::new(lead)), sidekick, None).await;
    let mut c = chat(l);
    c.send("write done.txt please");
    // The sidekick's command asks the person, naming the task and its model, with the
    // choice of scope.
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    c.app.pause();
    c.draw().unwrap();
    let shown = c.live_region();
    assert!(shown.contains(&format!("t1 · {SIDEKICK}")), "{shown}");
    assert!(shown.contains("don't ask again in t1"), "{shown}");
    assert!(shown.contains("make --version"), "{shown}");
    c.on_event(key(KeyCode::Char('a')));
    c.on_event(key(KeyCode::Enter));
    // Merged and landed while the lead waits at the end of its turn.
    c.pump_until(|c| has(&c.committed(), "t1 is in your tree") && !c.app.busy)
        .await;
    assert_eq!(
        fs::read_to_string(fx.user.join("done.txt")).unwrap(),
        "done\n"
    );
    let lines = c.committed();
    assert!(has(&lines, "merged · t1"), "{}", c.screen());
    assert!(
        has(&lines, "landed · L1 (t1) in your working tree"),
        "{}",
        c.screen()
    );
    assert!(
        has(&lines, "allowed, and not asked again in t1"),
        "{}",
        c.screen()
    );
    let r = panel_row(&mut c, "t1").unwrap();
    assert!(r.contains("merged"), "{r}");
    assert!(
        journal(&fx, &sup)
            .iter()
            .any(|e| matches!(e, JournalEntry::Landed { .. }))
    );
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn bell_rings_when_a_task_finishes() {
    let fx = fixture();
    let mut lead = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    lead.extend([end("t1 is looking"), end("t1 found it")]);
    let sidekick = Arc::new(HeldProvider::new(vec![call(
        "k1",
        "Report",
        report("found"),
    )]));
    let (l, _sup) = delegating(
        &fx,
        Arc::new(FakeProvider::new(lead)),
        sidekick.clone(),
        None,
    )
    .await;
    let mut c = chat(l);
    c.send("find the readme");
    c.pump_until(|c| panel_row(c, "t1").is_some_and(|r| r.contains("running")))
        .await;
    assert!(!c.app.bell);
    // The person has been away from the keys.
    c.app.away();
    sidekick.release();
    c.pump_until(|c| panel_row(c, "t1").is_some_and(|r| r.contains("delivered")))
        .await;
    assert!(c.app.bell, "{}", c.screen());
    c.idle().await;
    c.quit().await;
}

/// The lead's session ends on `--max-turns` while a sidekick works: before the chat closes,
/// the supervisor ends the run as `-p` does, parking the task, and the chat reports it.
#[tokio::test(flavor = "multi_thread")]
async fn a_limit_parks_live_tasks_before_the_chat_closes() {
    let fx = fixture();
    let lead = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    let sidekick = Arc::new(HeldProvider::new(vec![call(
        "k1",
        "Report",
        report("README.md says hello"),
    )]));
    let (mut l, sup) = delegating(&fx, Arc::new(FakeProvider::new(lead)), sidekick, None).await;
    // The lead plans and delegates; its next turn is past the limit, while the sidekick is
    // held mid-request.
    l.cfg.max_turns = Some(2);
    let mut c = chat(l);
    c.send("where is the readme?");
    let ended = tokio::time::timeout(
        Duration::from_secs(30),
        c.run_loop(futures::stream::pending()),
    )
    .await
    .expect("the chat closes once the run has ended");
    assert_eq!(ended.outcome, Some(TurnOutcome::MaxTurns));
    let report = ended.report.expect("the supervisor ended the run");
    assert_eq!(report.parked, [TaskId(1)]);
    assert!(
        journal(&fx, &sup)
            .iter()
            .any(|e| matches!(e, JournalEntry::Parked { task, .. } if *task == TaskId(1))),
        "{:?}",
        journal(&fx, &sup)
    );
}

/// Quitting keeps today's end: the run is not ended for the person (Task 22 decides that).
#[tokio::test(flavor = "multi_thread")]
async fn quitting_leaves_the_run_as_it_is() {
    let fx = fixture();
    let (l, _sup) = delegating(
        &fx,
        Arc::new(FakeProvider::new(vec![end("hi")])),
        Arc::new(FakeProvider::new(vec![])),
        None,
    )
    .await;
    let mut c = chat(l);
    c.send("hello");
    c.idle().await;
    assert!(c.quit().await.report.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn queued_messages_reach_the_lead_after_an_interrupt_with_delegation() {
    let fx = fixture();
    let lead = Arc::new(HeldProvider::new(vec![
        end("a long answer\nthat goes on"),
        end("got the extra"),
    ]));
    let (l, _sup) = delegating(&fx, lead.clone(), Arc::new(FakeProvider::new(vec![])), None).await;
    let mut c = chat(l);
    c.send("start");
    c.pump_until(|c| c.screen().contains("a long answer")).await;
    c.send("and this too");
    assert_eq!(c.app.queued(), ["and this too"]);
    c.on_event(key(KeyCode::Esc));
    // Not taken back: it reaches the lead after the interrupt (Ruling T7).
    lead.release();
    lead.release();
    c.pump_until(|c| has(&c.committed(), "got the extra") && !c.app.busy)
        .await;
    assert!(c.app.editor.is_empty(), "{:?}", c.app.editor.text());
    let reqs = lead.requests();
    assert_eq!(reqs.len(), 2);
    let second = request_text(&reqs[1]);
    assert_eq!(second.matches("and this too").count(), 1, "{second}");
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn esc_waits_for_the_person_before_task_results_restart_the_lead() {
    let fx = fixture();
    let mut script = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    script.extend([end("thinking it over\nat length"), end("saw both")]);
    let lead = Arc::new(HeldProvider::new(script));
    // The Plan and Delegate requests go straight through; the answer after them is held.
    lead.release();
    lead.release();
    let sidekick = Arc::new(FakeProvider::new(vec![call(
        "k1",
        "Report",
        report("found"),
    )]));
    let (l, sup) = delegating(&fx, lead.clone(), sidekick, None).await;
    let mut c = chat(l);
    c.send("find the readme");
    c.pump_until(|c| c.screen().contains("thinking it over"))
        .await;
    // t1's result waits for the lead.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while sup.task_state(TaskId(1)) != Some(TaskState::Delivered) {
        assert!(std::time::Instant::now() < deadline, "t1 never delivered");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    c.on_event(key(KeyCode::Esc));
    c.pump_until(|c| !c.app.busy).await;
    // The lead stays stopped though a result waits for it.
    for _ in 0..20 {
        c.pump_until(|_| true).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(lead.requests().len(), 3);
    assert!(!c.app.busy);
    lead.release();
    c.send("go on");
    c.pump_until(|c| has(&c.committed(), "saw both") && !c.app.busy)
        .await;
    let last = request_text(&lead.requests()[3]);
    assert!(last.contains("go on") && last.contains("t1"), "{last}");
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_the_supervisor_refuses_goes_back_to_the_editor() {
    let fx = fixture();
    let secret = ["fake-known-", "value-77aa01c3"].concat();
    let scanner = Arc::new(Scanner::new(KnownSecrets::from_env(
        &BTreeMap::from([("MY_SECRET_TOKEN".to_owned(), secret.clone())]),
        &[],
    )));
    let lead = Arc::new(FakeProvider::new(vec![end("first"), end("second")]));
    let (l, _sup) = delegating(
        &fx,
        lead.clone(),
        Arc::new(FakeProvider::new(vec![])),
        Some(scanner),
    )
    .await;
    let mut c = chat(l);
    c.send("hello");
    c.idle().await;
    // The app has no scanner here, so the supervisor is the one that refuses.
    let typed = format!("use {secret}");
    c.send(&typed);
    c.pump_until(|c| c.app.notice.is_some()).await;
    c.pump_until(|c| !c.app.busy).await;
    assert_eq!(c.app.editor.text(), typed);
    let notice = c.app.notice.clone().unwrap();
    assert!(
        notice.contains("not sent") && notice.contains("MY_SECRET_TOKEN"),
        "{notice}"
    );
    assert_eq!(lead.requests().len(), 1);
    // The person can go on.
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    c.send("never mind");
    c.pump_until(|c| has(&c.committed(), "second") && !c.app.busy)
        .await;
    c.quit().await;
}

// ---- delegation with the markdown answer and the diffs ----

fn sidekick_req(root: &Path, tool: &str, input: Value) -> fusor_agent::ApprovalRequest {
    fusor_agent::ApprovalRequest {
        tool: tool.into(),
        input,
        cwd: root.to_path_buf(),
        reason: "it changes files".into(),
        asker: fusor_agent::Asker::Sidekick {
            task: TaskId(1),
            model: SIDEKICK.into(),
        },
        class: fusor_protocol::AskClass::Person,
    }
}

/// The committed rows' text, and whether each is drawn in the plain code colour.
fn committed_code(a: &mut crate::app::App) -> Vec<(String, bool)> {
    let cyan = Some(ratatui::style::Color::Cyan);
    a.transcript
        .take_pending()
        .into_iter()
        .map(|r| {
            let code = r
                .line
                .as_ref()
                .is_some_and(|l| l.spans.iter().any(|s| s.style.fg == cyan));
            (r.text, code)
        })
        .collect()
}

/// A task's journal note and a sidekick's prompt arrive while the lead is half way through
/// a line of a code block: they go in above it, and the line and its block go on whole.
#[test]
fn task_notes_and_a_sidekick_prompt_leave_the_lead_s_line_whole() {
    let e = env();
    fs::write(e.root.join("a.txt"), "old\n").unwrap();
    let (mut a, _rx) = bare_app(&e, true);
    a.on_live(fusor_agent::LiveEvent::TextDelta("```\nhalf".into()));
    a.on_tasks(vec![], vec!["merged · t1 into the session".into()]);
    let (tx, _waiter) = tokio::sync::oneshot::channel();
    let edit = json!({"file_path": "a.txt", "old_string": "old", "new_string": "new"});
    a.on_request(sidekick_req(&e.root, "Edit", edit), tx);
    a.announce_prompt();
    a.on_live(fusor_agent::LiveEvent::TextDelta(
        " line\nnext\n```\n".into(),
    ));
    a.on_live(fusor_agent::LiveEvent::BlockDone);
    let rows = committed_code(&mut a);
    let at = rows
        .iter()
        .position(|(t, _)| t == "  half line")
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert!(rows[at].1, "{rows:#?}");
    assert_eq!(rows[at + 1], ("  next".to_owned(), true), "{rows:#?}");
    let before = |s: &str| rows[..at].iter().any(|(t, _)| t.contains(s));
    assert!(before("  merged · t1"), "{rows:#?}");
    assert!(before("asks to run Edit"), "{rows:#?}");
    assert!(before("    1 +new"), "{rows:#?}");
}

/// A sidekick's prompt for an `Edit` or an `apply_patch` shows the diff the lead's would,
/// against the file in the asker's own folder.
#[test]
fn a_sidekick_prompt_shows_the_same_diff_as_the_lead_s() {
    let e = env();
    fs::write(e.root.join("a.rs"), "fn a() {}\nfn b() {}\n").unwrap();
    let styled = |rows: Vec<crate::transcript::Row>| -> Vec<(String, bool)> {
        rows.into_iter()
            .map(|r| (r.text, r.line.is_some()))
            .collect()
    };
    for (tool, input) in [
        (
            "Edit",
            json!({"file_path": "a.rs", "old_string": "fn b() {}", "new_string": "fn c() {}"}),
        ),
        (
            "apply_patch",
            json!({"type": "update_file", "path": "a.rs", "diff": "@@\n fn a() {}\n-fn b() {}\n+fn c() {}\n"}),
        ),
    ] {
        let side = sidekick_req(&e.root, tool, input.clone());
        let lead = fusor_agent::ApprovalRequest {
            asker: fusor_agent::Asker::Lead,
            ..side.clone()
        };
        let side = styled(crate::diff::for_request(&side));
        assert!(
            side.iter().any(|(t, _)| t.contains("+fn c() {}")),
            "{tool}: {side:#?}"
        );
        // Every diff line is a styled row of its own.
        assert!(side.iter().all(|(_, s)| *s), "{tool}: {side:#?}");
        assert_eq!(side, styled(crate::diff::for_request(&lead)), "{tool}");
    }
}

/// Draw the inline viewport on a terminal of the given size.
fn layout(cols: u16, rows: u16) -> impl FnMut(&crate::app::App) -> Vec<String> {
    use ratatui::{Terminal, TerminalOptions, Viewport};
    let height = crate::render::LIVE_HEIGHT + MAX_ROWS as u16;
    let mut term = Terminal::with_options(
        ratatui::backend::TestBackend::new(cols, rows),
        TerminalOptions {
            viewport: Viewport::Inline(height),
        },
    )
    .unwrap();
    move |a| {
        term.draw(|f| crate::render::render(a, f)).unwrap();
        let buf = term.backend().buffer();
        // The viewport is the terminal's top rows.
        (0..height.min(rows))
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect()
    }
}

#[test]
fn a_narrow_terminal_keeps_the_quit_choices_in_view() {
    let e = env();
    let (mut a, _rx) = bare_app(&e, true);
    for (height, tasks) in [(8, 1), (14, 6)] {
        a.on_tasks(
            (1..=tasks).map(|id| row(id, TaskState::Running)).collect(),
            vec![],
        );
        type_and(&mut a, "/quit", KeyCode::Enter);
        let s = layout(30, height)(&a);
        for part in [
            "still running",
            "› Park and quit",
            "Wait",
            "Cancel the tasks",
            "Quit?",
        ] {
            assert!(has(&s, part), "{part} missing in {s:?}");
        }
        a.on_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    }
}

#[test]
fn a_wrapped_sidekick_heading_leaves_the_command_in_view() {
    let e = env();
    let (mut a, _rx) = bare_app(&e, true);
    a.on_tasks(vec![row(1, TaskState::Running)], vec![]);
    let (tx, _rx) = tokio::sync::oneshot::channel();
    a.on_request(
        sidekick_req(
            Path::new("/repo"),
            "Bash",
            json!({"command": "touch marker"}),
        ),
        tx,
    );
    // Six prompt rows, one task and one status row fit exactly. One row
    // shorter, the compact version must still include the command.
    for (height, detail) in [(8, "in: /repo"), (7, "shown in full above")] {
        let s = layout(30, height)(&a);
        for part in ["Allow Bash? · t1", "touch marker", detail, "[y] yes"] {
            assert!(has(&s, part), "{part} missing in {s:?}");
        }
    }
}

#[test]
fn the_quit_dialog_keeps_its_selected_choice_in_view() {
    let e = env();
    let (mut a, _rx) = bare_app(&e, true);
    a.on_tasks(
        (1..=8).map(|i| row(i, TaskState::Running)).collect(),
        vec![],
    );
    type_and(&mut a, "/quit", KeyCode::Enter);
    let mut screen = layout(80, 24);
    // The full panel leaves five rows. A pasted draft leaves fewer.
    let labels = ["Park and quit", "Wait", "Cancel the tasks"];
    for (room, mode, draft) in [
        (4, PermissionMode::Auto, ""),
        (5, PermissionMode::Default, ""),
        (3, PermissionMode::Default, "a\nb\nc"),
        (2, PermissionMode::Auto, "a\nb\nc"),
    ] {
        a.status.mode = mode;
        a.editor.set(draft);
        for choice in labels {
            let s = screen(&a);
            let all = s.join("\n");
            assert!(has(&s, "+3 more"), "{all}");
            assert!(has(&s, &format!("› {choice}")), "{all}");
            assert_eq!(has(&s, "8 tasks are still running"), room >= 4, "{all}");
            if room >= 3 {
                for label in labels {
                    assert!(has(&s, label), "{all}");
                }
            }
            a.on_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
    }
    // A short terminal could give every remaining row to the panel.
    let s = layout(80, 8)(&a);
    assert!(has(&s, "› Park and quit"), "{}", s.join("\n"));
}

/// The chat requested sixteen rows, but the terminal has only ten. A short command
/// must still be readable while answering, with the full card in scrollback.
#[tokio::test]
async fn a_short_terminal_with_a_full_panel_keeps_the_approval_command() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let height = crate::render::LIVE_HEIGHT + MAX_ROWS as u16;
    c.term = ratatui::Terminal::with_options(
        ratatui::backend::TestBackend::new(120, 10),
        ratatui::TerminalOptions {
            viewport: ratatui::Viewport::Inline(height),
        },
    )
    .unwrap();
    c.app.on_tasks(
        (1..=6).map(|i| row(i, TaskState::Running)).collect(),
        vec![],
    );
    let (tx, _rx) = tokio::sync::oneshot::channel();
    c.app.on_request(
        sidekick_req(&e.root, "Bash", json!({"command": "touch marker"})),
        tx,
    );
    c.draw().unwrap();
    let committed = c.committed();
    let live = c.live_region();
    assert!(has(&committed, "touch marker"), "{committed:?}\n{live}");
    assert!(
        live.contains("touch marker") && live.contains("[y] yes"),
        "{live}"
    );
    c.app.approvals.clear();
    c.quit().await;
}

/// The live region with everything in it at once on an 80x24 terminal: a full panel, a
/// running tool row, a half-streamed answer, a held landing's row, a two-row status line and
/// a four-line draft, then the command popup, then a sidekick's prompt for an edit. The
/// editor, then the prompt's command and its choices, stay in view.
#[test]
fn a_full_live_region_keeps_the_editor_and_the_prompt_in_view() {
    let mut screen = layout(80, 24);
    let e = env();
    let (mut a, _rx) = bare_app(&e, true);
    let rows: Vec<TaskRow> = (1..=8).map(|i| row(i, TaskState::Running)).collect();
    a.on_tasks(rows, vec![]);
    a.on_live(fusor_agent::LiveEvent::TextDelta("```\nhalf".into()));
    a.on_live(fusor_agent::LiveEvent::ToolCall {
        id: "b1".into(),
        name: "Bash".into(),
        input: json!({"command": "cargo test --workspace"}),
        decision: fusor_protocol::Decision::Allow,
        before: None,
        existing: false,
    });
    for (i, l) in ["one", "two", "three", "four"].iter().enumerate() {
        if i > 0 {
            a.on_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::CONTROL));
        }
        for ch in l.chars() {
            a.on_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE));
        }
    }
    // A held landing's row too.
    a.on_landings(vec![fusor_supervisor::landing::LandingInfo {
        id: fusor_protocol::journal::LandingId(1),
        kind: fusor_protocol::journal::LandingKind::Merge {
            task: TaskId(1),
            commit: fusor_protocol::task::GitSha::try_from("ab".repeat(20)).unwrap(),
        },
        state: fusor_supervisor::landing::LandingState::Held(
            fusor_protocol::journal::HoldReason::Flagged(vec![]),
        ),
        flags: vec![],
        landed: vec![],
    }]);
    let s = screen(&a);
    let all = s.join("\n");
    assert!(has(&s, "⋅ Bash(cargo test --workspace)"), "{all}");
    assert!(has(&s, "+3 more"), "{all}");
    assert!(has(&s, "L1 held: "), "{all}");
    // The editor scrolls to its cursor's line, above the lower rule and two status rows.
    assert_eq!(a.status_rows(80).len(), 2, "{all}");
    assert!(
        s[s.len() - 1].ends_with("Sandbox: Off · Auto reviewer: Off"),
        "{all}"
    );
    let n = s.len() - a.status_rows(80).len();
    assert_eq!(s[n - 1], "─".repeat(80), "{all}");
    assert_eq!(s[n - 6], "─".repeat(80), "{all}");
    assert!(s[n - 5].starts_with("L1 held: "), "{all}");
    assert!(
        s[n - 2].ends_with("four") && s[n - 4].ends_with("two"),
        "{all}"
    );
    // One row short of the full viewport, the panel and draft both stay.
    let short = layout(80, 15)(&a);
    assert!(!has(&short, "─"), "{short:?}");
    for text in [
        "⋅ Bash(cargo test --workspace)",
        "+3 more",
        "L1 held: ",
        "four",
    ] {
        assert!(has(&short, text), "{short:?}");
    }

    // The command popup: it fills the rows above the input, and the editor stays.
    let draft = a.editor.take();
    a.on_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
    let s = screen(&a);
    let all = s.join("\n");
    assert!(has(&s, "/quit"), "{all}");
    assert!(has(&s, "+3 more"), "{all}");
    assert_eq!(s[n - 2], "› /", "{all}");
    assert!(
        s[s.len() - 1].ends_with("Sandbox: Off · Auto reviewer: Off"),
        "{all}"
    );
    a.editor.set(&draft);

    let (tx, _waiter) = tokio::sync::oneshot::channel();
    // With a one-row working directory, a four-row path lets the full card fit
    // exactly. Force a fifth row at 78 columns per indented line.
    let file = format!("{}/a.txt", "nested".repeat(52));
    let edit = json!({"file_path": file, "old_string": "old", "new_string": "new"});
    a.on_request(sidekick_req(Path::new("/repo"), "Edit", edit), tx);
    let s = screen(&a);
    let all = s.join("\n");
    assert!(has(&s, "+3 more"), "{all}");
    // Its card and diff are written above, but a long diff scrolls the card away: the
    // command stays in the live region too.
    assert!(has(&s, "Allow Edit? · t1"), "{all}");
    assert!(has(&s, "  nestednested"), "{all}");
    assert!(has(&s, "(shown in full above)"), "{all}");
    assert!(has(&s, "[y] yes"), "{all}");
    assert!(
        s[s.len() - 1].ends_with("Sandbox: Off · Auto reviewer: Off"),
        "{all}"
    );
}
