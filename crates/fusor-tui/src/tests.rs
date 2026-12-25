//! The chat driven by keys on a test terminal, with a scripted provider.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{FakeProvider, HeldProvider, ScriptedTurn, SpendMeter, size};
use fusor_policy::{PermissionMode, Policy, PolicyOverlay};
use fusor_protocol::CacheTier::{H1, M5};
use fusor_protocol::{
    AgentRole, CacheIntent, ContentBlock, Effort, LogEvent, Message, ModelRef, ProviderId, Role,
    SessionOutcome, StopReason, Usage,
};
use fusor_provider::pricing::{ModelPrice, PriceTable, Rates};
use fusor_provider::retry::{FakeClock, RetryPolicy};
use fusor_provider::{Provider, ProviderError};
use fusor_secrets::{KnownSecrets, Scanner};
use fusor_store::SessionStore;
use fusor_tools::{ProcessGroups, ToolRegistry};
use ratatui::backend::TestBackend;
use rust_decimal::Decimal;
use serde_json::{Map, json};
use tempfile::TempDir;

use super::*;
use crate::chat_inbox::Steering;
use crate::editor::{History, history_path};

const MODEL: &str = "claude-opus-5-5";

/// A ceiling for a chat step, including real Git and supervisor work on loaded runners.
pub(crate) const WAIT_LIMIT: Duration = Duration::from_secs(60);

/// Wait for background progress while intentionally leaving the chat's events queued.
pub(crate) async fn wait_until(what: &str, ready: impl Fn() -> bool) {
    tokio::time::timeout(WAIT_LIMIT, async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

pub(crate) async fn run_to_end<B: Backend + Clone>(c: Chat<B>) -> Ended {
    tokio::time::timeout(WAIT_LIMIT, c.run_loop(futures::stream::pending()))
        .await
        .expect("the chat closes once the run has ended")
}

pub(crate) struct Env {
    _tmp: TempDir,
    pub(crate) base: PathBuf,
    pub(crate) root: PathBuf,
    pub(crate) store: Arc<SessionStore>,
}

pub(crate) fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let root = base.join("project");
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::create_dir_all(base.join("home")).unwrap();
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
    let base = Rates {
        input: d("5"),
        output: d("25"),
        cache_read: d("0.5"),
        cache_write: [(M5, d("6.25")), (H1, d("10"))].into(),
    };
    PriceTable {
        as_of: fusor_protocol::timestamp::parse_date("2026-11-01").unwrap(),
        source: "test".into(),
        models: BTreeMap::from([(
            MODEL.to_owned(),
            ModelPrice {
                base,
                long_prompt: None,
                context_window: Some(1_000_000),
            },
        )]),
    }
}

pub(crate) fn launch(
    e: &Env,
    provider: Arc<dyn Provider>,
    scanner: Option<Arc<Scanner>>,
) -> TuiLaunch {
    let (approver, requests) = fusor_agent::ChannelApprover::new();
    let deps = SessionDeps {
        provider,
        tools: ToolRegistry::m0_default(),
        // Attended, as the interactive launch builds it.
        policy: Policy::new(
            PermissionMode::Default,
            false,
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
        session: None,
        approver: Arc::new(approver),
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
        scanner,
        live: None,
        compactor: None,
        interrupt: None,
    };
    let cfg = LeadConfig {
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
    };
    TuiLaunch {
        deps,
        cfg,
        model_aliases: Default::default(),
        providers: no_providers(),
        plan_hooks: None,
        key_before: false,
        requests: Some(requests),
        sup: None,
        cancel: CancellationToken::new(),
        stand_in: None,
        critic: crate::CriticChoice::Off("built-in default".into()),
        roles: Arc::new(TestRoles::default()),
        fixed: Default::default(),
        solo: Arc::new(|_| "generic@2/standard".into()),
        none_chosen: false,
        pair: Arc::new(|_, _| crate::PairProfile {
            label: "generic@2/standard".into(),
            sidekick_effort: Effort::Medium,
            cache_intent: CacheIntent::Long,
        }),
        text: test_text(),
        cache_note: None,
        delegation_off: None,
        cache_intent: Arc::new(|_| CacheIntent::Long),
        compact_at: Arc::new(|_| None),
        auto_compact: false,
        resume: None,
        update_notice: None,
        version: "test",
        banner: None,
        motion: true,
        fresh_screen: false,
        first_run: Default::default(),
        switch_extension: Arc::new(|_, _| Ok(())),
    }
}

pub(crate) fn no_providers() -> LeadProviders {
    LeadProviders {
        openai_label: OpenAiLabel::Plain,
        check_model: None,
        build: Arc::new(|id| {
            let (var, name) = match id {
                ProviderId::Anthropic => ("ANTHROPIC_API_KEY", "Anthropic"),
                ProviderId::OpenAi => ("OPENAI_API_KEY", "OpenAI"),
                ProviderId::OpenRouter => ("OPENROUTER_API_KEY", "OpenRouter"),
                ProviderId::Local => return Err("provider local is not available yet".into()),
            };
            Err(format!(
                "set {var} to an {name} API key, or run `fusor setup`"
            ))
        }),
    }
}

pub(crate) fn test_cost(amount: Decimal, plan: bool) -> SessionCost {
    let total = Charge::Known(amount);
    let mut rows = BTreeMap::from([(
        (CostRole::Lead, format!("anthropic:{MODEL}")),
        ModelCost {
            metered: Some(total),
            plan: false,
        },
    )]);
    if plan {
        rows.insert(
            (CostRole::Lead, "openai:gpt-6-luna".into()),
            ModelCost {
                metered: None,
                plan: true,
            },
        );
    }
    SessionCost {
        total,
        rows,
        lead_log_missing: false,
        stale: false,
        issue: None,
    }
}

/// The text `fusor-code` passes, as stand-ins.
pub(crate) fn test_text() -> TuiText {
    TuiText {
        describe: |o| format!("{o:?}"),
        budget_note: |o, plan| {
            (plan && matches!(o, TurnOutcome::BudgetReached))
                .then_some("the dollar budget is used up; plan turns are stopped too")
        },
        // As `fusor`'s: anything the run left for a person is 7.
        exit_code: |o, r| match o {
            TurnOutcome::Interrupted => 130,
            _ if r.is_some_and(RunReport::needs_you) => 7,
            TurnOutcome::Completed { .. } => 0,
            _ => 1,
        },
        stats: |_, id, _| format!("stats for {id}\nmodel  input  output"),
        cost: |_, _, _, _| Ok(test_cost(Decimal::new(1, 2), false)),
        destinations: |lead, _, _, _| format!("{} (lead {})", lead.provider, lead.model),
        reconcile_notes: |_| Vec::new(),
    }
}

pub(crate) fn chat(launch: TuiLaunch) -> Chat<TestBackend> {
    chat_sized(launch, 80, 30)
}

impl<B: Backend + Clone> Chat<B> {
    pub(crate) fn type_str(&mut self, s: &str) {
        for c in s.chars() {
            self.on_event(Event::Key(KeyEvent::new(
                KeyCode::Char(c),
                KeyModifiers::NONE,
            )));
        }
    }

    pub(crate) async fn run_loop(self, events: impl Stream<Item = Timed> + Unpin) -> Ended {
        self.run_with_history(events, &mut StartHistory::default())
            .await
    }

    pub(crate) fn for_test(launch: TuiLaunch, backend: B) -> Self {
        Self::start(
            launch,
            backend,
            false,
            watch::channel(None).1,
            &mut StartHistory::default(),
        )
        .unwrap_or_else(|(code, msg)| panic!("start failed ({code}): {msg}"))
    }
}

pub(crate) fn chat_sized(launch: TuiLaunch, cols: u16, rows: u16) -> Chat<TestBackend> {
    Chat::for_test(launch, TestBackend::new(cols, rows))
}

pub(crate) fn text(s: &str) -> ContentBlock {
    ContentBlock::Text {
        text: s.into(),
        extra: Map::new(),
    }
}

pub(crate) fn turn(
    blocks: Vec<ContentBlock>,
    stop: StopReason,
) -> Result<ScriptedTurn, ProviderError> {
    Ok(ScriptedTurn {
        message: Message {
            role: Role::Assistant,
            content: blocks,
        },
        usage: Usage {
            input: 100,
            output: 10,
            ..Usage::default()
        },
        stop,
    })
}

pub(crate) fn end(s: &str) -> Result<ScriptedTurn, ProviderError> {
    turn(vec![text(s)], StopReason::EndTurn)
}

pub(crate) fn limit() -> Result<ScriptedTurn, ProviderError> {
    Err(ProviderError {
        class: fusor_protocol::ErrorClass::PlanLimit,
        status: None,
        message: "scripted limit".into(),
        usage: None,
    })
}

pub(crate) fn rows(buf: &ratatui::buffer::Buffer) -> Vec<String> {
    let w = usize::from(buf.area.width);
    buf.content()
        .chunks(w)
        .map(|r| {
            r.iter()
                .map(|c| c.symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

impl Chat<TestBackend> {
    pub(crate) fn send(&mut self, s: &str) {
        self.type_str(s);
        self.on_event(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        self.draw().unwrap();
    }

    /// Applies the session's live events, drawing after each, until `done` holds.
    pub(crate) async fn pump_until(&mut self, done: impl Fn(&mut Self) -> bool) {
        let deadline = tokio::time::Instant::now() + WAIT_LIMIT;
        loop {
            self.poll_tasks();
            self.draw().unwrap();
            if done(self) {
                return;
            }
            if self.app.withdraw() {
                continue;
            }
            let step = tokio::time::timeout_at(deadline, async {
                tokio::select! {
                    ev = self.live.recv() => ev.map(Step::Live),
                    Some((req, tx)) = recv(&mut self.requests) => Some(Step::Ask(Box::new(req), tx)),
                    _ = self.app.files.receive(&mut self.app.editor) => Some(Step::Again),
                    Some(result) = self.app.costs.join_next() => {
                        commands::cost::finish(&mut self.app, result);
                        Some(Step::Again)
                    }
                    // A withdrawn ask is noticed on the next pass.
                    _ = tokio::time::sleep(Duration::from_millis(10)) => Some(Step::Again),
                }
            })
            .await;
            match step {
                Ok(Some(Step::Live(ev))) => self.on_live(ev),
                Ok(Some(Step::Ask(req, tx))) => self.on_request(*req, tx),
                Ok(Some(Step::Again)) => {}
                Ok(None) => panic!("the session ended first:\n{}", self.screen()),
                Err(_) => panic!("timed out:\n{}", self.screen()),
            }
        }
    }

    pub(crate) async fn idle(&mut self) {
        self.pump_until(|c| !c.app.busy).await;
    }

    /// The rows above the live region, the scrollback's included.
    pub(crate) fn committed(&mut self) -> Vec<String> {
        let top = usize::from(self.term.get_frame().area().y);
        let backend = self.term.backend();
        let mut out = rows(backend.scrollback());
        out.extend(rows(backend.buffer()).into_iter().take(top));
        out
    }

    /// Only this report, joining its wrapped and aligned columns for wording checks.
    pub(crate) fn report(&mut self, command: &str) -> String {
        self.draw().unwrap();
        let before = self.committed().len();
        self.send(command);
        self.report_since(before)
    }

    pub(crate) async fn cost_report(&mut self) -> String {
        self.draw().unwrap();
        let before = self.committed().len();
        self.send("/cost");
        self.app.finish_costs().await;
        self.draw().unwrap();
        self.report_since(before)
    }

    fn report_since(&mut self, before: usize) -> String {
        self.committed()[before..]
            .iter()
            .flat_map(|line| line.split_whitespace())
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub(crate) fn live_region(&mut self) -> String {
        let top = usize::from(self.term.get_frame().area().y);
        rows(self.term.backend().buffer())[top..].join("\n")
    }

    /// The status row and model picker agree about the size of the next request.
    pub(crate) fn assert_estimate(&mut self, tokens: u64) {
        assert_eq!(self.app.ctl.as_ref().unwrap().switch.size(), tokens);
        let reading = self.app.status.context.unwrap();
        assert_eq!(reading.tokens, tokens);
        assert!(reading.estimated);
        let percent = tokens * 100 / self.app.status.window.unwrap();
        assert!(self.live_region().contains(&format!("~{percent}% context")));
    }

    pub(crate) fn screen(&mut self) -> String {
        let mut all = self.committed().join("\n");
        all.push_str("\n----\n");
        all.push_str(&self.live_region());
        all
    }

    /// Quits, parking what is live when the quit dialog asks (Ruling T13), and runs the chat
    /// to its end.
    pub(crate) async fn quit(mut self) -> Ended {
        if self.app.approval_enter_blocked(Instant::now()) {
            self.draw().unwrap();
        }
        self.send("/quit");
        if self.app.quit_dialog.is_some() {
            self.on_event(Event::Key(KeyEvent::new(
                KeyCode::Enter,
                KeyModifiers::NONE,
            )));
        }
        run_to_end(self).await
    }
}

enum Step {
    Live(LiveEvent),
    Ask(Box<ApprovalRequest>, oneshot::Sender<Answered>),
    Again,
}

pub(crate) fn has(lines: &[String], s: &str) -> bool {
    lines.iter().any(|l| l.contains(s))
}

#[tokio::test]
async fn a_delegating_chat_keeps_start_notes_on_the_first_100_by_24_screen() {
    use crate::panel::tests::{delegating, fixture};

    let fx = fixture();
    let provider = Arc::new(FakeProvider::default());
    let (mut launch, _) = delegating(&fx, provider.clone(), provider, None).await;
    launch.banner = Some(Banner::Static);
    let note = "Saved to ~/.fusor/settings.json: lead openai:gpt-6.3-astra";
    let sidekick = launch.sup.as_ref().unwrap().sidekick().unwrap();
    launch.first_run.start = Some(Start::new(
        [
            Some((&launch.cfg.model, fusor_protocol::Access::Metered)),
            Some((&sidekick, fusor_protocol::Access::Metered)),
            None,
        ],
        Default::default(),
        |_| None,
        true,
        (0, 0),
        &Scanner::empty(),
    ));
    launch.first_run.notes.extend([
        note.to_owned(),
        "The permission mode comes from a file in this folder.".into(),
    ]);
    let mut c = chat_sized(launch, 100, 24);
    c.draw().unwrap();
    let visible = rows(c.term.backend().buffer());
    assert!(has(&visible, note), "{visible:?}");
    assert!(
        has(&visible, "Ready") && has(&visible, "Sidekick Haiku"),
        "{visible:?}"
    );
    assert_eq!(c.committed().iter().filter(|l| l.contains(note)).count(), 1);
    c.quit().await;
}

#[tokio::test]
async fn the_list_grows_by_task_count_and_shrinks_without_reprinting_the_chat() {
    use crate::panel::tests::row;
    use fusor_protocol::task::TaskState::{Delivered, Running};

    let e = env();
    let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 100, 24);
    c.app.delegating = true;
    for i in 1..=30 {
        c.app.transcript.note(&format!("earlier line {i}"));
    }
    c.draw().unwrap();
    let base = c.height;
    let mut expected = c.committed();
    c.app.busy = true;
    for (count, state) in [(1, Running), (2, Running), (8, Running), (8, Delivered)] {
        let note = format!("snapshot {count} {state:?}");
        c.app.transcript.note(&note);
        expected.extend([String::new(), format!("  {note}")]);
        c.app
            .on_tasks((1..=count).map(|i| row(i, state)).collect(), vec![]);
        c.draw().unwrap();
        assert_eq!(c.height, base + c.app.panel.height() + 1);
        assert_eq!(c.committed(), expected);
    }
    c.app.busy = false;
    c.app.panel.prompt_sent();
    c.app.transcript.note("after dismissal");
    expected.extend([String::new(), "  after dismissal".into()]);
    c.draw().unwrap();
    assert_eq!(c.height, base);
    assert_eq!(c.committed(), expected);
    assert!(!c.live_region().contains("task number"));
    c.quit().await;
}

#[tokio::test]
async fn a_finished_answer_stays_on_screen_with_delegation_at_18_and_19_rows() {
    use crate::panel::tests::{delegating, fixture};

    for (width, height) in [(60, 18), (100, 19)] {
        let fx = fixture();
        let provider = Arc::new(FakeProvider::new(vec![end("Short answer")]));
        let (launch, _) = delegating(&fx, provider.clone(), provider, None).await;
        let mut chat = chat_sized(launch, width, height);
        chat.send("start");
        chat.idle().await;
        let visible = rows(chat.term.backend().buffer());
        assert!(
            has(&visible, "● Short answer"),
            "{width}×{height}: {visible:?}"
        );
        chat.quit().await;
    }
}

async fn check_released_answer(height: u16) {
    use crate::panel::tests::row;
    use fusor_agent::Pause;
    use fusor_protocol::{Timestamp, task::TaskState};

    let e = env();
    let launch = launch(&e, Arc::new(FakeProvider::default()), None);
    let mut c = chat_sized(launch, 80, height);
    c.app.delegating = true;
    c.app.on_tasks(vec![row(1, TaskState::Running)], vec![]);
    c.on_live(LiveEvent::Resumed);
    c.on_live(LiveEvent::TurnDone {
        ts: Timestamp::now(),
        usage: Usage::default(),
        cost_usd: Decimal::ZERO,
    });
    c.on_live(LiveEvent::Released {
        ts: Timestamp::now(),
        text: "Reviewed answer".into(),
    });
    let streaming = c.app.transcript.streaming();
    c.on_live(LiveEvent::BlockDone);
    c.on_live(LiveEvent::Paused(Pause::EndTurn));
    c.draw().unwrap();
    let visible = rows(c.term.backend().buffer());
    assert!(has(&visible, "● Reviewed answer"), "{visible:?}");
    assert!(has(&visible, "Ready"), "{visible:?}");
    assert_eq!(c.height, 12);
    assert!(!streaming);

    // A task wakes the lead without a new user message.
    c.on_live(LiveEvent::Resumed);
    c.on_live(LiveEvent::Paused(Pause::Interrupted));
    c.draw().unwrap();
    assert_eq!(c.committed(), ["● Reviewed answer", "", "  interrupted"]);
    c.quit().await;
}

#[tokio::test]
async fn a_released_answer_returns_the_streaming_rows_at_80_by_24() {
    check_released_answer(24).await;
}

#[tokio::test]
async fn a_released_answer_stays_visible_at_80_by_16() {
    check_released_answer(16).await;
}

#[tokio::test]
async fn the_viewport_takes_a_single_spare_row_at_launch_and_on_resize() {
    use crate::panel::tests::{delegating, fixture};

    let e = env();
    let fx = fixture();
    let provider = Arc::new(FakeProvider::default());
    let plain = launch(&e, provider.clone(), None);
    let (with_panel, _) = delegating(&fx, provider.clone(), provider, None).await;
    let live = LIVE_HEIGHT;
    for launch in [plain, with_panel] {
        let mut chat = Chat::for_test(launch, TestBackend::new(80, live + 1));
        chat.draw().unwrap();
        assert_eq!(chat.term.get_frame().area().height, live + 1);
        let mut sizes = vec![(live + 2, live), (live + 1, live + 1), (live, live)];
        if chat.app.delegating {
            sizes.extend([(20, 10), (19, 10), (18, 10)]);
        }
        for (rows, expected) in sizes {
            chat.term.backend_mut().resize(80, rows);
            chat.draw().unwrap();
            assert_eq!(chat.term.get_frame().area().height, expected, "{rows} rows");
        }
        if chat.app.delegating {
            chat.app.on_tasks(crate::panel::tests::full_panel(), vec![]);
            for (rows, expected) in [(20, 17), (19, 16), (18, 16), (17, 17)] {
                chat.term.backend_mut().resize(80, rows);
                chat.draw().unwrap();
                assert_eq!(chat.term.get_frame().area().height, expected, "{rows} rows");
            }
            chat.app.on_tasks(vec![], vec![]);
        }
        chat.quit().await;
    }
}

// ratatui reads the size again as it draws, and places the area from where the cursor is.
#[tokio::test]
async fn a_resize_between_the_finished_rows_and_the_frame_keeps_those_rows() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.draw().unwrap();
    // As after a frame that places no cursor.
    let top = c.term.get_frame().area().as_position();
    c.term.set_cursor_position(top).unwrap();
    c.cursor_row = 0;
    c.app.transcript.note("the finished row");
    c.flush_transcript(80).unwrap();
    c.term.backend_mut().resize(80, 36);
    let app = &c.app;
    c.term
        .draw(|f| {
            render::render_cursor(app, f);
        })
        .unwrap();
    let committed = c.committed();
    assert!(has(&committed, "the finished row"), "{committed:#?}");
    c.draw().unwrap();
    c.quit().await;
}

#[tokio::test]
async fn the_approval_drain_stops_at_the_events_already_queued() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let (tx, rx) = mpsc::unbounded_channel();
    c.live = rx;
    tx.send(delta("first")).unwrap();
    tx.send(LiveEvent::BlockDone).unwrap();

    c.drain_before_prompt(|c, ev| {
        if ev == LiveEvent::BlockDone {
            tx.send(delta("later")).unwrap();
        }
        c.on_live(ev);
    });
    assert_eq!(c.app.transcript.take_pending()[0].text, "● first");
    assert_eq!(c.live.try_recv(), Ok(delta("later")));
    c.quit().await;
}

#[tokio::test]
async fn a_command_or_report_during_a_pending_resize_appears_once() {
    for (command, result) in [
        ("/status", "  Models"),
        (
            "/permissions",
            "  mode: default · /permissions default, acceptEdits or plan",
        ),
        ("/cost", "  $0.01 so far in this session"),
    ] {
        let e = env();
        let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 100, 30);
        c.app.transcript.user("earlier");
        c.draw().unwrap();
        // The /cost reply can arrive on its own after the resize.
        if command == "/cost" {
            c.send(command);
        }
        c.term.backend_mut().resize(60, 30);
        c.draw().unwrap();
        let before = c.committed().len();
        *c.replay_at.as_mut().unwrap() = Instant::now() + WAIT_LIMIT;
        if command == "/cost" {
            c.app.finish_costs().await;
            c.draw().unwrap();
        } else {
            c.send(command);
        }
        if let Some(at) = &mut c.replay_at {
            *at = Instant::now();
        }
        c.draw().unwrap();
        let rows = &c.committed()[before..];
        for row in ["› earlier", &format!("› {command}"), result] {
            assert_eq!(rows.iter().filter(|r| *r == row).count(), 1, "{rows:?}");
        }
        c.quit().await;
    }
}

#[tokio::test]
async fn a_line_finished_before_resize_replay_is_printed_once() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.app.transcript.user("earlier");
    c.app.transcript.delta("streaming");
    c.draw().unwrap();
    c.term.backend_mut().resize(70, 30);
    c.draw().unwrap();
    let before = c.committed().len();
    *c.replay_at.as_mut().unwrap() = Instant::now() + WAIT_LIMIT;

    c.app.transcript.block_done();
    c.draw().unwrap();
    if let Some(at) = &mut c.replay_at {
        *at = Instant::now();
    }
    c.draw().unwrap();
    assert_eq!(&c.committed()[before..], ["› earlier", "", "● streaming"]);
    c.quit().await;
}

#[tokio::test]
async fn a_resize_replay_cut_mid_answer_starts_with_the_mark() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.app.transcript.delta(&format!(
        "dropped\n**visible**\n{}",
        "more\n".repeat(resume::TAIL_LINES - 1)
    ));
    c.app.transcript.finish();
    c.draw().unwrap();
    assert_eq!(c.committed()[..2], ["● dropped", "  visible"]);

    c.term.backend_mut().resize(100, 30);
    c.draw().unwrap();
    let start = c.committed().len();
    *c.replay_at.as_mut().unwrap() = Instant::now();
    c.draw().unwrap();
    let replay = &c.committed()[start..];
    assert_eq!(replay.len(), resume::TAIL_LINES);
    assert_eq!(replay[..2], ["● visible", "  more"]);
    c.quit().await;
}

#[tokio::test]
async fn the_banner_uses_the_new_width_after_resize() {
    let e = env();
    let directory = format!("work/{}/my-project", "a".repeat(70));
    for (width, path) in [
        (100, format!("…{}/my-project", "a".repeat(68))),
        (120, format!("~/{directory}")),
    ] {
        let mut launch = launch(&e, Arc::new(FakeProvider::default()), None);
        launch.deps.cwd = launch.deps.policy.home.join(&directory);
        launch.banner = Some(Banner::Animated);
        let mut chat = chat(launch);
        chat.draw().unwrap();
        assert!(chat.banner.is_some());
        chat.term.backend_mut().resize(width, 30);
        chat.draw().unwrap();
        assert_eq!(chat.committed()[9], format!("  Fusor Code vtest  {path}"));
        chat.quit().await;
    }
}

#[tokio::test]
async fn the_resumed_chat_keeps_the_resting_banner_above_its_launch_notes() {
    let e = env();
    let mut original = launch(
        &e,
        Arc::new(FakeProvider::new(vec![end("earlier reply")])),
        None,
    );
    original.banner = Some(Banner::Static);
    let mut previous = chat_sized(original, 100, 24);
    previous.draw().unwrap();
    let resting = previous.committed();
    assert_eq!(resting.len(), usize::from(banner::HEIGHT));
    previous.send("earlier prompt");
    previous.idle().await;
    let id = previous.quit().await.id;

    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.deps.session = Some(fusor_agent::CreatedSession::reopen(&e.store, &id).unwrap());
    l.resume = Some(Resumed::default());
    l.banner = Some(Banner::Animated);
    l.first_run.start = Some(Start::new(
        [
            Some((&l.cfg.model, fusor_protocol::Access::Metered)),
            None,
            None,
        ],
        ["--model".into(), "--no-delegate".into(), String::new()],
        |_| None,
        false,
        (0, 0),
        &Scanner::empty(),
    ));
    l.first_run.notes.push("permission mode default".into());
    let mut c = chat_sized(l, 100, 24);
    c.draw().unwrap();
    assert!(c.banner.is_some());
    c.finish_banner();
    c.draw().unwrap();
    // The settled artwork can straddle the scrollback and the screen.
    let committed = c.committed();
    assert_eq!(&committed[..resting.len()], &resting);
    assert!(!has(&committed, "/extensions"));
    for text in [
        "earlier prompt",
        "earlier reply",
        "Lead      Opus 5.5  Anthropic API key  --model",
        "Sidekick  None      --no-delegate",
        "Critic    None",
        "Your code goes to Anthropic.",
        "resumed session",
    ] {
        assert_eq!(
            committed.iter().filter(|row| row.contains(text)).count(),
            1,
            "{committed:?}"
        );
    }
    c.quit().await;
}

#[tokio::test]
async fn an_empty_task_list_leaves_room_for_the_whole_banner() {
    use crate::panel::tests::{delegating, fixture};

    let fx = fixture();
    let live = LIVE_HEIGHT;
    for (rows, mode) in [
        (21, Banner::Animated),
        (22, Banner::Static),
        (23, Banner::Plain),
        (24, Banner::Animated),
        (25, Banner::Animated),
        (26, Banner::Animated),
        (27, Banner::Animated),
        (28, Banner::Animated),
        (29, Banner::Animated),
    ] {
        let provider = Arc::new(FakeProvider::new(vec![]));
        let (mut launch, _) = delegating(&fx, provider.clone(), provider, None).await;
        launch.banner = Some(mode);
        let mut chat = Chat::for_test(launch, TestBackend::new(100, rows));
        chat.draw().unwrap();
        assert_eq!(chat.term.get_frame().area().height, live, "{rows} rows");
        assert_eq!(
            chat.banner.is_some(),
            mode == Banner::Animated,
            "{rows} rows"
        );
        chat.finish_banner();
        chat.draw().unwrap();
        assert!(chat.banner.is_none(), "{rows} rows");
        let committed = chat.committed();
        assert_eq!(committed.len(), 10);
        assert!(has(&committed, "sidekicks do the legwork"));
        assert!(committed[9].starts_with("  Fusor Code vtest  "));
        assert!(committed[9].ends_with("/user"));
        chat.quit().await;
    }
}

#[tokio::test]
async fn chat_shows_the_cache_fallback_once_before_the_first_message() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one"), end("two")]));
    let mut l = launch(&e, fake, None);
    let note = "Using the 1h cache tier because this model has no 12h tier.";
    l.cache_note = Some(note.into());
    let mut c = chat(l);
    c.draw().unwrap();
    assert!(has(&c.committed(), note), "{}", c.screen());
    for prompt in ["first", "second"] {
        c.send(prompt);
        c.idle().await;
    }
    assert_eq!(c.screen().matches(note).count(), 1);
    let id = c.quit().await.id;

    // On resume the note belongs below the replayed history, with this launch's notes.
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.deps.session = Some(fusor_agent::CreatedSession::reopen(&e.store, &id).unwrap());
    l.resume = Some(Resumed::default());
    l.cache_note = Some(note.into());
    let mut c = chat(l);
    c.draw().unwrap();
    let screen = c.screen();
    assert_eq!(screen.matches(note).count(), 1);
    let pos = screen.find(note).unwrap();
    assert!(screen.find("two").unwrap() < pos && pos < screen.find("resumed session").unwrap());
    c.quit().await;
}

#[tokio::test]
async fn typed_prompt_streams_the_answer() {
    let e = env();
    let held = Arc::new(HeldProvider::new(vec![end(
        "Hello there!\nHow can I help?",
    )]));
    let mut c = chat(launch(&e, held.clone(), None));
    c.send("hello");
    assert!(has(&c.committed(), "› hello"), "{}", c.screen());
    // The first line is on screen while the rest is still to come.
    c.pump_until(|c| has(&c.committed(), "Hello there!")).await;
    assert!(!c.screen().contains("How can I help?"));
    assert!(c.live_region().contains("Working"), "{}", c.screen());
    held.release();
    c.idle().await;
    assert!(has(&c.committed(), "How can I help?"), "{}", c.screen());
    assert!(c.live_region().contains("Ready"), "{}", c.screen());
    assert_eq!(c.quit().await.code, 0);
}

#[tokio::test]
async fn compaction_shows_a_line_when_it_starts_and_ends() {
    let e = env();
    // Every scripted prompt holds 100 tokens, so the first answer passes the threshold and
    // the next message compacts first. The summary's 10 output tokens are accepted.
    let fake = Arc::new(FakeProvider::new(vec![
        end("one"),
        end("SUMMARY TEXT"),
        end("two"),
    ]));
    let mut l = launch(&e, fake.clone(), None);
    l.cfg.compact_background = false;
    l.cfg.compact_at = Some(50);
    let mut c = chat(l);
    c.send("hello");
    c.idle().await;
    c.send("again");
    c.idle().await;
    let lines = c.committed();
    assert!(has(&lines, "Compacting the conversation"), "{}", c.screen());
    assert!(has(&lines, "Conversation compacted"), "{}", c.screen());
    assert!(has(&lines, "two"), "{}", c.screen());
    // The summary is not the lead's answer to anyone.
    assert!(!has(&lines, "SUMMARY TEXT"), "{}", c.screen());
    assert_eq!(fake.requests().len(), 3);
    c.quit().await;
}

#[tokio::test]
async fn background_compaction_tracks_the_live_turn_and_replacement() {
    for ready in [false, true] {
        for replace in [false, true] {
            let e = env();
            let (mut c, held) = background_chat(&e, 850_000).await;
            c.send("second");
            c.pump_until(|c| c.live_region().contains("in flight"))
                .await;
            let interrupted = held.wait_for(2).await;
            c.assert_estimate(
                800_000 + size::tokens(size::message_bytes(&interrupted.messages[1..])),
            );
            if ready {
                finish_in_background(&mut c, &held).await;
            }
            if replace {
                c.type_str("instead");
                c.on_event(ctrl('x'));
                c.on_event(ctrl('s'));
            } else {
                c.on_event(key(KeyCode::Esc));
                c.idle().await;
                assert!(!has(&c.committed(), "Conversation compacted"));
                c.send("instead");
            }
            c.pump_until(|c| c.live_region().contains("replacement answer"))
                .await;
            let resumed = held.wait_for(3).await;
            assert_eq!(last_texts(&held.requests(), 3), ["instead"]);
            assert_eq!(resumed.messages[1..3], interrupted.messages[1..3]);
            assert_eq!(resumed.messages[0] != interrupted.messages[0], ready);
            if ready {
                c.assert_estimate(size::tokens(
                    size::prefix_len(&resumed.system, &resumed.tools)
                        + size::message_bytes(&resumed.messages),
                ));
            } else {
                finish_in_background(&mut c, &held).await;
            }
            held.release_at(3);
            c.idle().await;
            assert_eq!(c.app.status.context.unwrap().tokens, 100);
            assert!(!c.app.status.context.unwrap().estimated);
            c.send("continue");
            c.pump_until(|c| c.live_region().contains("last answer"))
                .await;
            let last = held.wait_for(4).await;
            assert!(
                json!(last.messages[0])
                    .to_string()
                    .contains("private summary")
            );
            if !ready {
                c.assert_estimate(size::tokens(
                    size::prefix_len(&last.system, &last.tools)
                        + size::message_bytes(&last.messages),
                ));
            }
            held.release_at(4);
            c.idle().await;
            let lines = c.committed().join("\n");
            assert_eq!(
                lines.matches("Conversation compacted").count(),
                1,
                "{lines}"
            );
            assert!(
                !lines.contains("Compacting") && !lines.contains("private summary"),
                "{lines}"
            );
            c.quit().await;
        }
    }
}

#[tokio::test]
async fn esc_interrupts_only_the_wait_for_background_compaction() {
    let e = env();
    let (mut c, held) = background_chat(&e, 800_000).await;
    c.send("second");
    c.pump_until(|c| has(&c.committed(), "Compacting the conversation"))
        .await;
    c.on_event(key(KeyCode::Esc));
    c.idle().await;
    let lines = c.committed().join("\n");
    assert!(lines.contains("interrupted"), "{lines}");
    assert!(!lines.contains("did not finish"), "{lines}");
    assert!(!lines.contains("Conversation compacted"), "{lines}");
    finish_in_background(&mut c, &held).await;
    c.send("continue");
    let req = held.wait_for(2).await;
    assert!(
        json!(req.messages[0])
            .to_string()
            .contains("private summary")
    );
    held.release_at(2);
    c.idle().await;
    let lines = c.committed().join("\n");
    assert_eq!(
        lines.matches("Conversation compacted").count(),
        1,
        "{lines}"
    );
    assert!(!lines.contains("did not finish"), "{lines}");
    c.quit().await;
}

async fn background_chat(e: &Env, threshold: u64) -> (Chat<TestBackend>, Arc<HeldProvider>) {
    let mut first = end("first").unwrap();
    first.usage.input = 800_000;
    let mut summary = end("private summary").unwrap();
    summary.usage.input = 930_000;
    let held = Arc::new(HeldProvider::indexed(
        vec![
            Ok(first),
            end("in flight"),
            end("replacement answer"),
            end("last answer"),
        ],
        vec![Ok(summary)],
    ));
    let mut l = launch(e, held.clone(), None);
    l.cfg.compact_at = Some(threshold);
    l.compact_at = Arc::new(move |_| Some(threshold));
    l.auto_compact = true;
    let mut c = chat_sized(l, 160, 30);
    c.send("hello");
    held.wait_for(0).await;
    held.release_at(0);
    c.idle().await;
    held.wait_for(1).await;
    assert!(c.live_region().contains("80% context"));
    assert!(c.live_region().contains("$4.00"));
    (c, held)
}

async fn finish_in_background(c: &mut Chat<TestBackend>, held: &HeldProvider) {
    let reading = c.app.status.context;
    held.release_at(1);
    let event = tokio::time::timeout(WAIT_LIMIT, c.live.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event, LiveEvent::SpendChanged);
    c.on_live(event);
    c.draw().unwrap();
    assert_eq!(c.app.status.context, reading);
    assert!(c.live_region().contains("$8.65"), "{}", c.screen());
    assert!(!c.screen().contains("private summary"));
    assert!(!has(&c.committed(), "Conversation compacted"));
}

#[tokio::test]
async fn background_compaction_ends_with_the_chat() {
    use fusor_protocol::CompactionDisposition::{Cancelled, Discarded};

    for ready in [false, true] {
        for command in ["/quit", "/clear", "/resume"] {
            let e = env();
            let (mut c, held) = background_chat(&e, 850_000).await;
            if ready {
                finish_in_background(&mut c, &held).await;
            }
            c.on_event(key(KeyCode::Esc));
            assert!(!c.app.busy && !c.app.interrupting);
            assert!(c.live_region().contains("80% context"));
            c.send(command);
            let ended = run_to_end(c).await;
            assert_eq!(ended.cleared, command == "/clear");
            assert_eq!(ended.resume, command == "/resume");
            assert_eq!(held.requests().len(), 2);
            let log = e.store.read_log(&ended.id).unwrap();
            let closed: Vec<_> = log
                .iter()
                .filter_map(|r| match r.event {
                    LogEvent::CompactionClosed { disposition, .. } => Some(disposition),
                    LogEvent::HistoryReplaced { .. } => panic!("unexpected install on {command}"),
                    _ => None,
                })
                .collect();
            assert_eq!(closed, [if ready { Discarded } else { Cancelled }]);
            assert!(matches!(
                log.last().unwrap().event,
                LogEvent::SessionEnded { .. }
            ));
            if ended.cleared || ended.resume {
                let fake = Arc::new(FakeProvider::new(vec![end("ok")]));
                let mut next = launch(&e, fake.clone(), None);
                if ended.resume {
                    next.deps.session =
                        Some(fusor_agent::CreatedSession::reopen(&e.store, &ended.id).unwrap());
                    next.resume = Some(Resumed::default());
                }
                let mut next = chat(next);
                next.send("new");
                next.idle().await;
                let messages = &fake.requests()[0].messages;
                assert_eq!(messages.len(), if ended.resume { 3 } else { 1 });
                assert!(!json!(messages).to_string().contains("private summary"));
                assert!(!has(&next.committed(), "Conversation compacted"));
                next.quit().await;
            }
        }
    }
}

#[tokio::test]
async fn context_tracks_the_installed_history() {
    let mut first = end("first").unwrap();
    first.usage.input = 60_000;
    let mut summary = end("private summary").unwrap();
    summary.usage.input = 90_000;
    let refused = Err(ProviderError {
        class: fusor_protocol::ErrorClass::Invalid,
        status: None,
        message: "summary refused".into(),
        usage: Some(summary.usage),
    });
    let mut rejected = summary.clone();
    rejected.usage.output = 45_000;
    for (attempt, installed) in [(Ok(summary), true), (refused, false), (Ok(rejected), false)] {
        let e = env();
        let streamed = attempt.is_ok();
        let held = Arc::new(HeldProvider::new(vec![
            Ok(first.clone()),
            attempt,
            end("ordinary reply"),
        ]));
        let mut l = launch(&e, held.clone(), None);
        l.cfg.compact_background = false;
        l.deps.prices.models.get_mut(MODEL).unwrap().context_window = Some(100_000);
        l.cfg.compact_at = Some(60_000);
        l.compact_at = Arc::new(|_| Some(60_000));
        let mut c = chat_sized(l, 160, 30);
        c.app.colour_enabled = true;
        held.release();
        c.send("hello");
        c.idle().await;
        assert!(c.live_region().contains("60% context"));
        c.send("again");
        if streamed {
            held.release();
        }
        c.pump_until(|c| {
            assert_ne!(c.app.status.context.unwrap().tokens, 90_000);
            c.live_region().contains("ordinary reply")
        })
        .await;
        let req = &held.requests()[2];
        let expected = if installed {
            assert_eq!(req.messages.len(), 1);
            size::tokens(
                size::prefix_len(&req.system, &req.tools) + size::message_bytes(&req.messages),
            )
        } else {
            assert_eq!(req.messages.len(), 3);
            first.usage.input + size::tokens(size::message_bytes(&req.messages[1..]))
        };
        c.assert_estimate(expected);
        let percent = format!("~{}%", expected / 1_000);
        let palette = c.app.palette();
        let style = if installed {
            palette.plain
        } else {
            palette.plain.add_modifier(ratatui::style::Modifier::BOLD)
        };
        assert!(
            c.app.status_lines(160)[0]
                .spans
                .iter()
                .any(|s| s.content == percent && s.style == style)
        );
        c.send("/status");
        assert!(has(
            &c.committed(),
            &format!("Context        {percent}  of 100,000 tokens")
        ));
        held.release();
        c.idle().await;
        let measured = c.app.status.context.unwrap();
        assert_eq!(measured.tokens, 100);
        assert!(!measured.estimated);
        assert!(c.live_region().contains("0% context"));
        c.send("/status");
        assert!(has(&c.committed(), "Context        0%  of 100,000 tokens"));
        c.quit().await;
    }
}

#[tokio::test]
async fn partial_line_is_not_committed() {
    let e = env();
    let held = Arc::new(HeldProvider::new(vec![end("abc")]));
    let mut c = chat(launch(&e, held.clone(), None));
    c.send("hello");
    c.pump_until(|c| c.live_region().contains("abc")).await;
    assert!(!has(&c.committed(), "abc"), "{}", c.screen());
    held.release();
    c.idle().await;
    assert!(has(&c.committed(), "abc"), "{}", c.screen());
    assert!(!c.live_region().contains("abc"), "{}", c.screen());
    c.quit().await;
}

#[tokio::test]
async fn second_prompt_continues_the_same_session() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        end("first answer"),
        end("second answer"),
    ]));
    let mut c = chat(launch(&e, fake.clone(), None));
    c.send("one");
    c.idle().await;
    c.send("two");
    c.idle().await;
    let lines = c.committed();
    assert!(has(&lines, "second answer"), "{}", c.screen());
    let ended = c.quit().await;
    let reqs = fake.requests();
    assert_eq!(reqs.len(), 2);
    let second = &reqs[1].messages;
    assert!(
        second
            .iter()
            .any(|m| m.role == Role::Assistant && m.content.contains(&text("first answer"))),
        "request 2 holds turn 1: {second:?}"
    );
    let last = second.last().unwrap();
    assert!(
        last.role == Role::User
            && last
                .content
                .iter()
                .any(|b| matches!(b, ContentBlock::Text { text, .. } if text.contains("two")))
    );
    // One session, from first prompt to quit.
    let log = e.store.read_log(&ended.id).unwrap();
    let starts = log
        .iter()
        .filter(|r| matches!(r.event, LogEvent::SessionStarted { .. }))
        .count();
    let turns = log
        .iter()
        .filter(|r| matches!(r.event, LogEvent::ModelTurn { .. }))
        .count();
    assert_eq!((starts, turns), (1, 2));
}

#[tokio::test]
async fn tool_call_shows_one_row() {
    let e = env();
    fs::create_dir_all(e.root.join("src")).unwrap();
    fs::write(e.root.join("src/lib.rs"), "pub fn f() {}\n").unwrap();
    let read = ContentBlock::ToolUse {
        id: "t1".into(),
        name: "Read".into(),
        input: json!({"file_path": "src/lib.rs"}),
        extra: Map::new(),
    };
    let fake = Arc::new(FakeProvider::new(vec![
        turn(vec![text("Let me look."), read], StopReason::ToolUse),
        end("done"),
    ]));
    let mut c = chat(launch(&e, fake, None));
    c.send("read it");
    c.idle().await;
    let lines = c.committed();
    let tool: Vec<&String> = lines.iter().filter(|l| l.contains("Read 1 file")).collect();
    assert_eq!(tool.len(), 1, "{}", c.screen());
    assert_eq!(tool[0], "  Read 1 file");
    let order: Vec<usize> = ["● Let me look.", "  Read 1 file", "● done"]
        .iter()
        .map(|s| lines.iter().position(|l| l.contains(s)).unwrap())
        .collect();
    assert!(order.is_sorted(), "{}", c.screen());
    c.on_event(ctrl('o'));
    c.draw().unwrap();
    let calls: Vec<_> = c
        .committed()
        .into_iter()
        .filter(|l| l.contains("Read src/lib.rs"))
        .collect();
    assert_eq!(calls.len(), 1);
    assert!(calls[0] == "✓ Read src/lib.rs", "{}", calls[0]);
    c.quit().await;
}

#[tokio::test]
async fn quit_ends_the_session_cleanly() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("hi")]));
    let mut c = chat(launch(&e, fake, None));
    c.send("hello");
    c.idle().await;
    let ended = c.quit().await;
    assert_eq!(ended.code, 0);
    let log = e.store.read_log(&ended.id).unwrap();
    assert_eq!(
        log.last().map(|r| &r.event),
        Some(&LogEvent::SessionEnded {
            outcome: SessionOutcome::Completed
        })
    );
}

#[tokio::test]
async fn refused_message_stays_in_the_editor() {
    let e = env();
    let secret = ["fake-known-", "value-3b9f01aa"].concat();
    let scanner = Arc::new(Scanner::new(KnownSecrets::from_env(
        &BTreeMap::from([("MY_SECRET_TOKEN".to_owned(), secret.clone())]),
        &[],
    )));
    let fake = Arc::new(FakeProvider::new(vec![end("never")]));
    let mut c = chat(launch(&e, fake.clone(), Some(scanner)));
    let typed = format!("use {secret}");
    c.send(&typed);
    assert_eq!(c.app.editor.text(), typed);
    let screen = c.screen();
    assert!(
        screen.contains("not sent:") && screen.contains("MY_SECRET_TOKEN"),
        "{screen}"
    );
    assert!(!c.app.busy);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(fake.requests().is_empty(), "nothing was sent");
    // Quitting clears nothing it should not: the editor is emptied by hand first.
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    assert!(c.app.editor.is_empty());
    let ended = c.quit().await;
    assert_eq!((ended.outcome, ended.code), (None, 0));
}

/// A provider whose first response streams two lines' worth of text and then fails with
/// `class`; every later request goes to the scripted fake.
struct DropsOnce {
    dropped: std::sync::atomic::AtomicBool,
    class: fusor_protocol::ErrorClass,
    then: FakeProvider,
}

#[async_trait::async_trait]
impl Provider for DropsOnce {
    fn id(&self) -> ProviderId {
        ProviderId::Anthropic
    }

    fn access(&self) -> fusor_provider::Access {
        self.then.access()
    }

    async fn check(&self) -> Result<Option<Vec<String>>, ProviderError> {
        self.then.check().await
    }

    async fn stream(
        &self,
        req: &fusor_provider::ModelRequest,
    ) -> Result<
        futures::stream::BoxStream<'static, Result<fusor_provider::StreamEvent, ProviderError>>,
        ProviderError,
    > {
        use fusor_provider::StreamEvent;
        if self.dropped.swap(true, Ordering::SeqCst) {
            return self.then.stream(req).await;
        }
        let events = vec![
            Ok(StreamEvent::TextDelta("Let me think.\n".into())),
            Ok(StreamEvent::TextDelta("The answer is ".into())),
            Err(ProviderError {
                class: self.class.clone(),
                status: None,
                message: "connection reset".into(),
                usage: None,
            }),
        ];
        Ok(futures::stream::iter(events).boxed())
    }
}

#[tokio::test]
async fn retried_request_replaces_the_failed_attempts_text() {
    let e = env();
    let provider = Arc::new(DropsOnce {
        dropped: AtomicBool::new(false),
        class: fusor_protocol::ErrorClass::Dropped,
        then: FakeProvider::new(vec![end("Let me think.\nThe answer is 42")]),
    });
    let mut c = chat(launch(&e, provider, None));
    c.send("question");
    c.idle().await;
    let lines = c.committed();
    assert!(
        !c.screen().contains("The answer is The answer is")
            && !c.screen().contains("The answer is Let me think."),
        "{}",
        c.screen()
    );
    assert!(has(&lines, "The answer is 42"), "{}", c.screen());
    // The line committed from the failed attempt stays, marked as such.
    let retry = lines
        .iter()
        .position(|l| l.contains("retrying"))
        .expect("a retry note");
    let first = lines
        .iter()
        .position(|l| l.contains("Let me think."))
        .unwrap();
    assert!(first < retry, "{}", c.screen());
    assert!(
        lines[retry].contains("the line above is from the failed attempt"),
        "{}",
        lines[retry]
    );
    c.quit().await;
}

/// A rate limit mid-answer: the wait note comes after the failed attempt's lines, which are
/// marked as such without claiming a dropped connection, and its unfinished line is dropped.
#[tokio::test]
async fn rate_limit_mid_answer_drops_the_unfinished_line_and_notes_the_wait() {
    let e = env();
    let provider = Arc::new(DropsOnce {
        dropped: AtomicBool::new(false),
        class: fusor_protocol::ErrorClass::RateLimited {
            retry_after: Some(Duration::from_secs(120)),
        },
        then: FakeProvider::new(vec![end("Let me think.\nThe answer is 42")]),
    });
    let mut c = chat(launch(&e, provider, None));
    c.send("question");
    c.idle().await;
    let lines = c.committed();
    let screen = c.screen();
    assert!(!has(&lines, "connection dropped"), "{screen}");
    // Only the retried attempt's line holds "The answer is": the failed one's tail is gone.
    let answers: Vec<_> = lines
        .iter()
        .filter(|l| l.contains("The answer is"))
        .collect();
    assert_eq!(answers.len(), 1, "{screen}");
    assert!(answers[0].contains("The answer is 42"), "{screen}");
    let pos = |s: &str| lines.iter().position(|l| l.contains(s)).expect(s);
    let (first, mark, wait) = (
        pos("Let me think."),
        pos("the line above is from the failed attempt"),
        pos("anthropic rate limit; waiting until "),
    );
    assert!(first < mark && mark < wait, "{screen}");
    assert!(wait < pos("The answer is 42"), "{screen}");
    c.quit().await;
}

#[tokio::test]
async fn at_completes_a_tracked_file() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("done")]));
    let mut l = launch(&e, fake.clone(), None);
    l.deps.cwd = e.root.join("src");
    fs::create_dir(&l.deps.cwd).unwrap();
    fs::write(l.deps.cwd.join("editor.rs"), "").unwrap();
    let mut c = chat(l);
    c.type_str("check @edtr");
    c.pump_until(|c| !c.app.files.waiting()).await;
    assert!(c.live_region().contains("› editor.rs"), "{}", c.screen());
    c.on_event(key(KeyCode::Tab));
    assert_eq!(c.app.editor.text(), "check @editor.rs");
    assert!(!c.app.busy);
    c.on_event(key(KeyCode::Enter));
    c.idle().await;
    assert_eq!(
        last_texts(&fake.requests(), 0).last().unwrap(),
        "check @editor.rs"
    );
    c.quit().await;
}

#[tokio::test]
async fn a_file_outside_the_working_directory_is_inserted_relative_to_it() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    l.deps.cwd = e.root.join("src");
    fs::create_dir(&l.deps.cwd).unwrap();
    fs::write(l.deps.cwd.join("README.md"), "local").unwrap();
    fs::write(e.root.join("README.md"), "root").unwrap();
    let mut c = chat(l);
    c.type_str("@read");
    c.pump_until(|c| !c.app.files.waiting()).await;
    let list = c.live_region();
    assert!(
        list.contains("› README.md") && list.contains("  ../README.md"),
        "{list}"
    );
    c.on_event(key(KeyCode::Down));
    c.on_event(key(KeyCode::Enter));
    assert_eq!(c.app.editor.text(), "@../README.md");
    assert!(!c.app.busy);
    c.on_event(ctrl('u'));
    c.quit().await;
}

#[tokio::test]
async fn completion_follows_the_tools_working_directory() {
    let e = env();
    fs::create_dir(e.root.join("src")).unwrap();
    fs::write(e.root.join("README.md"), "root").unwrap();
    fs::write(e.root.join("src/README.md"), "local").unwrap();
    let bash = tool("b1", "Bash", json!({"command": "cd src"}));
    let back = tool("b2", "Bash", json!({"command": "cd .. && mv src old"}));
    let held = Arc::new(HeldProvider::new(vec![
        turn(vec![bash], StopReason::ToolUse),
        end("done"),
        turn(vec![back], StopReason::ToolUse),
        end("done"),
    ]));
    let mut l = launch(&e, held.clone(), None);
    l.deps.policy.mode = PermissionMode::BypassPermissions;
    let mut c = chat(l);
    c.send("change directory");

    // The root README is selected when Bash changes directory under the popup.
    c.type_str("@read");
    c.pump_until(|c| !c.app.files.waiting()).await;
    assert_eq!(c.app.files.paths[0], "README.md");
    held.release();
    held.release();
    c.idle().await;
    assert!(has(&c.committed(), "✓ Bash cd src"), "{}", c.screen());
    c.on_event(key(KeyCode::Tab));
    assert_eq!(c.app.editor.take(), "@../README.md");

    // A fresh popup lists the local README first and the root README second.
    c.type_str("@read");
    c.pump_until(|c| !c.app.files.waiting()).await;
    assert_eq!(c.app.files.paths, ["README.md", "../README.md"]);
    c.on_event(key(KeyCode::Down));
    c.on_event(key(KeyCode::Enter));
    assert_eq!(c.app.editor.take(), "@../README.md");

    // Returning to the root must not leave the old directory in the inserted path.
    c.send("move back");
    c.type_str("@read");
    c.pump_until(|c| !c.app.files.waiting()).await;
    c.on_event(key(KeyCode::Down));
    held.release();
    held.release();
    c.idle().await;
    assert!(!e.root.join("src").exists());
    c.on_event(key(KeyCode::Tab));
    assert_eq!(c.app.editor.text(), "@README.md");
    c.on_event(ctrl('u'));
    c.quit().await;
}

#[tokio::test]
async fn ignored_files_are_not_offered() {
    let e = env();
    fs::write(e.root.join(".gitignore"), "item-a.rs\n").unwrap();
    fs::write(e.root.join(".fusorignore"), "item-b.rs\n").unwrap();
    for file in ["item-a.rs", "item-b.rs", "item-c.rs"] {
        fs::write(e.root.join(file), "").unwrap();
    }
    let l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    let ignore =
        fusor_git::fusorignore::SessionIgnore::load(&e.root, &e.base.join("fusor"), None, None)
            .unwrap();
    l.deps
        .overlay
        .set_ignored(Some(Arc::new(fusor_tools::IgnoreMatcher::new(Arc::new(
            ignore,
        )))));
    let mut c = chat(l);
    c.type_str("@item");
    c.pump_until(|c| c.live_region().contains("item-c.rs"))
        .await;
    let list = c.live_region();
    assert!(
        !list.contains("item-a.rs") && !list.contains("item-b.rs"),
        "{list}"
    );
    c.on_event(key(KeyCode::Enter));
    assert_eq!(c.app.editor.text(), "@item-c.rs");
    assert!(!c.app.busy);
    c.on_event(ctrl('u'));
    c.quit().await;
}

#[tokio::test]
async fn file_selection_replaces_only_the_query_at_the_cursor() {
    let e = env();
    fs::create_dir(e.root.join("src")).unwrap();
    for file in ["src/@one.rs", "src/@two.rs"] {
        fs::write(e.root.join(file), "").unwrap();
    }
    let mut c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    c.type_str("résumé !");
    c.on_event(key(KeyCode::Left));
    c.type_str("@SR@");
    c.pump_until(|c| c.live_region().contains("src/@two.rs"))
        .await;
    c.on_event(key(KeyCode::Down));
    c.on_event(key(KeyCode::Enter));
    c.type_str(" please");
    assert_eq!(c.app.editor.text(), "résumé @src/@two.rs please!");
    c.on_event(key(KeyCode::End));
    c.on_event(ctrl('u'));
    c.quit().await;
}

#[tokio::test]
async fn file_completion_keeps_text_typed_after_a_quick_tab() {
    let e = env();
    fs::write(e.root.join("demo.rs"), "").unwrap();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    c.type_str("@dm");
    // All the keys arrive before the UI processes a result from the walk.
    c.on_event(key(KeyCode::Tab));
    c.type_str(" too");
    c.pump_until(|c| !c.app.files.waiting()).await;
    c.type_str("!");
    assert_eq!(c.app.editor.text(), "@demo.rs too!");
    c.on_event(ctrl('u'));
    c.quit().await;
}

#[tokio::test]
async fn no_file_matches_leaves_enter_to_the_editor() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("done")]));
    let mut c = chat(launch(&e, fake.clone(), None));
    c.type_str("ask @someone");
    c.pump_until(|c| !c.app.files.waiting()).await;
    c.on_event(key(KeyCode::Enter));
    c.idle().await;
    assert_eq!(
        last_texts(&fake.requests(), 0).last().unwrap(),
        "ask @someone"
    );
    c.quit().await;
}

#[tokio::test]
async fn file_popup_takes_tab_after_approval_and_before_a_held_landing() {
    use fusor_protocol::journal::{HoldReason, LandingId, LandingKind};
    use fusor_protocol::task::{GitSha, TaskId};
    use fusor_supervisor::landing::{LandingInfo, LandingState};

    let e = env();
    fs::write(e.root.join("demo.rs"), "").unwrap();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    c.app.on_landings(vec![LandingInfo {
        id: LandingId(1),
        kind: LandingKind::Merge {
            task: TaskId(1),
            commit: GitSha::try_from("ab".repeat(20)).unwrap(),
        },
        state: LandingState::Held(HoldReason::Requested),
        flags: vec![],
        landed: vec![],
    }]);
    c.type_str("@");
    c.pump_until(|c| c.live_region().contains("demo.rs")).await;
    let (tx, _rx) = oneshot::channel();
    c.app.on_request(
        ApprovalRequest {
            details: Default::default(),
            tool: "Bash".into(),
            input: json!({"command":"cargo doc"}),
            cwd: e.root.clone(),
            reason: "build docs".into(),
            asker: fusor_agent::Asker::Lead,
            class: fusor_protocol::AskClass::Person,
        },
        tx,
    );
    c.draw().unwrap();
    c.app.pause();
    c.on_event(key(KeyCode::Tab));
    assert!(matches!(c.app.prompt, app::PromptInput::Comment(_)));
    c.on_event(key(KeyCode::Enter));
    assert_eq!(c.app.editor.text(), "@");
    c.draw().unwrap();
    c.on_event(key(KeyCode::Tab));
    assert_eq!(c.app.editor.text(), "@demo.rs");
    c.on_event(key(KeyCode::Tab));
    c.draw().unwrap();
    assert!(c.live_region().contains("▌ Esc  Back to typing"));
    c.on_event(ctrl('u'));
    assert_eq!(c.app.editor.text(), "@demo.rs");
    c.on_event(key(KeyCode::Esc));
    c.draw().unwrap();
    assert!(c.live_region().contains("› @demo.rs"));
    c.on_event(ctrl('u'));
    assert!(c.app.editor.is_empty());
    c.quit().await;
}

#[tokio::test]
async fn esc_closes_file_completion_without_interrupting() {
    let e = env();
    fs::write(e.root.join("demo.rs"), "").unwrap();
    let held = Arc::new(HeldProvider::new(vec![end("done")]));
    let mut c = chat(launch(&e, held.clone(), None));
    c.send("first");
    c.type_str("@dm");
    c.pump_until(|c| c.live_region().contains("demo.rs")).await;
    c.on_event(key(KeyCode::Esc));
    c.draw().unwrap();
    assert!(!c.live_region().contains("demo.rs") && !c.app.interrupting);
    assert_eq!(c.app.editor.text(), "@dm");
    c.on_event(ctrl('u'));
    // Dismissing before the walk finishes must also leave the draft alone.
    c.type_str("@dm");
    c.on_event(key(KeyCode::Esc));
    held.release();
    c.idle().await;
    assert!(!c.live_region().contains("demo.rs"));
    assert_eq!(c.app.editor.text(), "@dm");
    c.on_event(ctrl('u'));
    c.quit().await;
}

#[tokio::test]
async fn paste_with_newlines_does_not_send() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![]));
    let mut c = chat(launch(&e, fake.clone(), None));
    c.type_str("review !");
    c.on_event(key(KeyCode::Left));
    let paste = format!("{}/quit\r\n", "line\r\n".repeat(10));
    c.on_event(Event::Paste(paste));
    c.draw().unwrap();
    assert!(!c.app.busy && !c.app.quitting && fake.requests().is_empty());
    assert_eq!(
        c.app.editor.text(),
        format!("review {}/quit\n!", "line\n".repeat(10))
    );
    assert!(
        c.live_region().contains("review [pasted 11 lines]!"),
        "{}",
        c.screen()
    );
    c.on_event(key(KeyCode::End));
    c.on_event(ctrl('u'));
    c.quit().await;
}

#[test]
fn a_typed_message_is_trimmed_and_a_paste_is_not() {
    let e = env();
    let (mut a, mut rx) = app(&e);
    type_into(&mut a, "  typed  ");
    press(&mut a, ctrl('j'));
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(rx.try_recv().unwrap(), UserInput::Message("  typed".into()));

    a.on_paste("  pasted  \n");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(a.queued(), ["  pasted  \n"]);
    type_into(&mut a, "next  ");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(a.queued(), ["  pasted  \n", "next"]);
}

#[test]
fn a_recalled_paste_keeps_its_trailing_whitespace() {
    let e = env();
    let (mut a, _rx) = app(&e);
    type_into(&mut a, "first");
    press(&mut a, key(KeyCode::Enter));
    let paste = "pasted  \n";
    a.on_paste(paste);
    press(&mut a, key(KeyCode::Enter));
    press(&mut a, key(KeyCode::Up));
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(a.queued(), [paste, paste]);

    // Walk back to the same paste with Down in a new session.
    let (mut b, mut rx) = app(&e);
    press(&mut b, key(KeyCode::Up));
    press(&mut b, key(KeyCode::Home));
    press(&mut b, key(KeyCode::Up));
    press(&mut b, key(KeyCode::Down));
    press(&mut b, key(KeyCode::Enter));
    assert_eq!(rx.try_recv().unwrap(), UserInput::Message(paste.into()));
}

#[test]
fn editing_inside_a_paste_keeps_its_trailing_whitespace() {
    let e = env();
    let (mut a, mut rx) = app(&e);
    a.on_paste("pste  \n");
    press(&mut a, key(KeyCode::Home));
    press(&mut a, key(KeyCode::Right));
    type_into(&mut a, "a");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(
        rx.try_recv().unwrap(),
        UserInput::Message("paste  \n".into())
    );
}

#[test]
fn history_remembers_a_paste_even_before_trailing_spaces_are_added() {
    let e = env();
    let (mut a, _rx) = app(&e);
    a.on_paste("pasted");
    press(&mut a, key(KeyCode::Enter));
    let (mut b, mut rx) = app(&e);
    press(&mut b, key(KeyCode::Up));
    type_into(&mut b, "  ");
    press(&mut b, key(KeyCode::Enter));
    assert_eq!(
        rx.try_recv().unwrap(),
        UserInput::Message("pasted  ".into())
    );
}

#[test]
fn walking_history_keeps_the_drafts_trimming_behavior() {
    let e = env();
    let (mut a, _rx) = app(&e);
    type_into(&mut a, "sent");
    press(&mut a, key(KeyCode::Enter));
    a.on_paste("draft  ");
    press(&mut a, key(KeyCode::Up));
    type_into(&mut a, "  ");
    assert_eq!(a.editor.message(), "sent");
    press(&mut a, key(KeyCode::Down));
    assert_eq!(a.editor.message(), "draft  ");

    press(&mut a, ctrl('u'));
    type_into(&mut a, "typed  ");
    press(&mut a, key(KeyCode::Up));
    press(&mut a, key(KeyCode::Down));
    assert_eq!(a.editor.message(), "typed");
}

#[test]
fn returning_messages_to_the_editor_keeps_pasted_whitespace() {
    let e = env();
    let (mut a, _rx) = app(&e);
    a.busy = true;
    a.on_paste("queued  \n");
    press(&mut a, key(KeyCode::Enter));
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::Interrupted));
    assert_eq!(a.editor.message(), "queued  \n");

    press(&mut a, ctrl('u'));
    a.on_paste("draft  ");
    a.on_live(LiveEvent::Refused {
        texts: vec!["refused".into()],
        reason: "busy".into(),
        waiting: false,
        more: false,
    });
    assert_eq!(a.editor.message(), "refused\ndraft  ");
}

#[tokio::test]
async fn long_paste_is_sent_in_full() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("done")]));
    let mut c = chat(launch(&e, fake.clone(), None));
    let paste = "    héllo\n".repeat(42);
    c.on_event(Event::Paste(paste.clone()));
    c.draw().unwrap();
    let shown = c.live_region();
    c.on_event(key(KeyCode::Enter));
    c.idle().await;
    assert_eq!(last_texts(&fake.requests(), 0).last().unwrap(), &paste);
    assert!(
        shown.contains("[pasted 42 lines]") && !shown.contains("héllo"),
        "{shown}"
    );
    c.on_event(key(KeyCode::Up));
    assert_eq!(c.app.editor.text(), paste);
    c.on_event(ctrl('u'));
    c.quit().await;
}

#[tokio::test]
async fn pasted_text_goes_into_the_editor() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("never")]));
    let mut c = chat(launch(&e, fake.clone(), None));
    c.on_event(Event::Paste("fn main() {\r\n    /quit\r\n}\n".into()));
    c.draw().unwrap();
    // Kept as text, newlines included: nothing is sent and the pasted `/quit` does not quit.
    assert_eq!(c.app.editor.text(), "fn main() {\n    /quit\n}\n");
    assert!(!c.app.busy && !c.app.quitting);
    assert!(c.live_region().contains("    /quit"), "{}", c.screen());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(fake.requests().is_empty(), "nothing was sent");
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    c.quit().await;
}

#[test]
fn bracketed_paste_is_turned_on_and_off() {
    let mut on = Vec::new();
    paste_mode(&mut on, true).unwrap();
    assert_eq!(on, b"\x1b[?2004h");
    let mut off = Vec::new();
    paste_mode(&mut off, false).unwrap();
    assert_eq!(off, b"\x1b[?2004l");
}

#[tokio::test]
async fn rate_limit_wait_shows_a_note() {
    let e = env();
    let limited = Err(ProviderError {
        class: fusor_protocol::ErrorClass::RateLimited {
            retry_after: Some(Duration::from_secs(120)),
        },
        status: None,
        message: "scripted failure".into(),
        usage: None,
    });
    let fake = Arc::new(FakeProvider::new(vec![limited, end("done")]));
    let mut c = chat(launch(&e, fake, None));
    c.send("hello");
    c.idle().await;
    let lines = c.committed();
    assert!(
        has(&lines, "anthropic rate limit; waiting until "),
        "{}",
        c.screen()
    );
    assert!(has(&lines, "done"), "{}", c.screen());
    assert_eq!(c.quit().await.code, 0);
}

// ---- interrupt, steer and input history (Rulings T6 and T7) ----

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

pub(crate) fn ctrl(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

pub(crate) fn read_call(id: &str) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: "Read".into(),
        input: json!({"file_path": "a.txt"}),
        extra: Map::new(),
    }
}

/// The texts of the last message of request `n`.
pub(crate) fn last_texts(reqs: &[fusor_provider::ModelRequest], n: usize) -> Vec<String> {
    reqs[n]
        .messages
        .last()
        .unwrap()
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn enter_while_busy_arrives_at_the_next_tool_boundary() {
    let e = env();
    fs::write(e.root.join("a.txt"), "a\n").unwrap();
    let held = Arc::new(HeldProvider::new(vec![
        turn(
            vec![text("Looking.\n"), read_call("r1")],
            StopReason::ToolUse,
        ),
        end("done"),
    ]));
    let mut c = chat(launch(&e, held.clone(), None));
    c.send("check a");
    c.pump_until(|c| has(&c.committed(), "Looking.")).await;
    c.send("also check b");
    // Queued, not yet the lead's: shown under the answer, not in the transcript.
    assert!(!has(&c.committed(), "› also check b"), "{}", c.screen());
    assert!(c.live_region().contains("also check b"), "{}", c.screen());
    held.release();
    c.pump_until(|c| has(&c.committed(), "› also check b"))
        .await;
    held.release();
    c.idle().await;
    let reqs = held.requests();
    assert_eq!(reqs.len(), 2);
    // The tool's result, then the message, in the request after the tool call.
    let last = reqs[1].messages.last().unwrap();
    assert!(matches!(last.content[0], ContentBlock::ToolResult { .. }));
    assert_eq!(last_texts(&reqs, 1), ["also check b"]);
    let lines = c.committed();
    let order: Vec<usize> = ["  Read 1 file", "› also check b", "● done"]
        .iter()
        .map(|s| lines.iter().position(|l| l.contains(s)).unwrap())
        .collect();
    assert!(order.is_sorted(), "{}", c.screen());
    c.on_event(ctrl('o'));
    c.draw().unwrap();
    assert!(has(&c.committed(), "✓ Read a.txt"), "{}", c.screen());
    c.quit().await;
}

#[tokio::test]
async fn send_now_interrupts_then_sends() {
    let e = env();
    let held = Arc::new(HeldProvider::new(vec![
        end("a long answer\nthat goes on"),
        end("ok"),
    ]));
    let mut c = chat(launch(&e, held.clone(), None));
    c.send("first");
    c.pump_until(|c| has(&c.committed(), "a long answer")).await;
    c.type_str("do this instead");
    c.on_event(ctrl('x'));
    c.on_event(ctrl('s'));
    assert!(c.app.editor.is_empty());
    c.pump_until(|c| has(&c.committed(), "› do this instead"))
        .await;
    held.release();
    c.idle().await;
    let reqs = held.requests();
    assert_eq!(reqs.len(), 2);
    assert_eq!(last_texts(&reqs, 1), ["do this instead"]);
    assert!(has(&c.committed(), "interrupted"), "{}", c.screen());
    assert!(has(&c.committed(), "ok"), "{}", c.screen());
    c.quit().await;
}

#[tokio::test]
async fn queued_messages_return_to_the_editor_on_interrupt() {
    let e = env();
    let held = Arc::new(HeldProvider::new(vec![end("an answer\nstill going")]));
    let mut c = chat(launch(&e, held.clone(), None));
    c.send("first");
    c.pump_until(|c| has(&c.committed(), "an answer")).await;
    c.send("queued one");
    c.send("queued two");
    c.on_event(key(KeyCode::Esc));
    c.idle().await;
    assert_eq!(c.app.editor.text(), "queued one\nqueued two");
    assert!(c.live_region().contains("Ready"), "{}", c.screen());
    assert_eq!(held.requests().len(), 1, "nothing more was sent");
    c.on_event(ctrl('u'));
    c.on_event(ctrl('u'));
    let ended = c.quit().await;
    assert_eq!(ended.code, 0);
}

#[tokio::test]
async fn ctrl_c_while_busy_interrupts_and_the_session_goes_on() {
    let e = env();
    let held = Arc::new(HeldProvider::new(vec![end("one\ntwo"), end("again")]));
    let mut c = chat(launch(&e, held.clone(), None));
    c.send("first");
    c.pump_until(|c| has(&c.committed(), "one")).await;
    assert!(
        c.live_region()
            .contains("Working · Esc stops · Enter queues"),
        "{}",
        c.screen()
    );
    assert!(
        c.report("/help")
            .contains("Esc interrupts · Ctrl+C interrupts")
    );
    c.on_event(ctrl('c'));
    c.idle().await;
    assert!(!c.cancel.is_cancelled());
    c.send("second");
    held.release();
    c.idle().await;
    assert!(has(&c.committed(), "again"), "{}", c.screen());
    c.quit().await;
}

#[tokio::test]
async fn esc_right_after_enter_interrupts_that_message() {
    let e = env();
    let held = Arc::new(HeldProvider::new(vec![end("unwanted"), end("ok")]));
    let mut c = chat(launch(&e, held.clone(), None));
    // The session task has not run yet: no turn is armed when Esc lands.
    c.send("first");
    c.on_event(key(KeyCode::Esc));
    c.idle().await;
    assert!(has(&c.committed(), "interrupted"), "{}", c.screen());
    assert_eq!(
        held.requests().len(),
        0,
        "the interrupted message sent nothing"
    );
    // Between turns the old turn's signal is gone: Esc reaches the next one.
    c.send("second");
    c.on_event(key(KeyCode::Esc));
    c.idle().await;
    assert_eq!(held.requests().len(), 0, "{}", c.screen());
    // A turn nobody interrupted runs.
    c.send("third");
    held.release();
    c.idle().await;
    assert_eq!(held.requests().len(), 1);
    assert!(has(&c.committed(), "unwanted"), "{}", c.screen());
    c.quit().await;
}

/// An app with no session behind it, and the receiver of what it sends.
pub(crate) fn app(e: &Env) -> (App, mpsc::UnboundedReceiver<UserInput>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let history = History::load(Some(history_path(&e.base.join("fusor"), &e.root)));
    let app = App::new(
        crate::status::Status::default(),
        None,
        tx,
        e.root.clone(),
        Arc::new(Steering::default()),
        Arc::new(fusor_agent::TurnInterrupt::new()),
        history,
    );
    (app, rx)
}

fn press(app: &mut App, ev: Event) {
    let Event::Key(k) = ev else { unreachable!() };
    app.on_key(k);
}

fn type_into(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, key(KeyCode::Char(c)));
    }
}

#[tokio::test]
async fn the_pulse_exists_only_while_the_lead_is_busy() {
    let e = env();
    let (mut a, _rx) = app(&e);
    let mut pulse = None;
    let now = tokio::time::Instant::now();

    sync_pulse(&mut pulse, &mut a, now);
    assert!(pulse.is_none());
    a.busy = true;
    sync_pulse(&mut pulse, &mut a, now);
    assert!(pulse.is_some());
    a.busy = false;
    sync_pulse(&mut pulse, &mut a, now);
    assert!(pulse.is_none());

    a.busy = true;
    sync_pulse(&mut pulse, &mut a, now);
    assert!(pulse.is_some());
    a.ending = true;
    sync_pulse(&mut pulse, &mut a, now);
    assert!(pulse.is_none());
}

#[tokio::test]
async fn running_calls_keep_the_pulse_until_the_last_result() {
    let e = env();
    let (mut a, _rx) = app(&e);
    let mut pulse = None;
    let now = tokio::time::Instant::now();
    for id in ["a", "b"] {
        a.on_live(call(id, "Read", json!({"file_path": id})));
    }
    sync_pulse(&mut pulse, &mut a, now);
    let (_, timer) = pulse.as_ref().expect("running tools need the pulse");
    assert!(timer.period() <= Duration::from_secs(1));
    a.on_live(result("a", "", false));
    sync_pulse(&mut pulse, &mut a, now);
    assert!(pulse.is_some());
    a.on_live(result("b", "", false));
    sync_pulse(&mut pulse, &mut a, now);
    assert!(pulse.is_none());
}

#[tokio::test]
async fn a_new_turn_restarts_the_pulse_at_the_dot() {
    let e = env();
    let (mut a, _rx) = app(&e);
    let mut pulse = None;
    let first = tokio::time::Instant::now();
    a.busy = true;
    sync_pulse(&mut pulse, &mut a, first);

    // A tick advances the spark. Staying busy must preserve that frame and its clock.
    a.spark = banner::spark(banner::SPARK_STEP);
    let tick = first + banner::SPARK_STEP;
    sync_pulse(&mut pulse, &mut a, tick);
    assert_eq!(pulse.as_ref().unwrap().0, first);
    assert_eq!(a.spark.0, '✧');

    a.busy = false;
    sync_pulse(&mut pulse, &mut a, tick);
    a.busy = true;
    let second = tick + banner::SPARK_STEP;
    sync_pulse(&mut pulse, &mut a, second);
    assert_eq!(pulse.as_ref().unwrap().0, second);
    assert_eq!(a.spark.0, '⋅');
}

#[test]
fn an_idle_chat_shows_no_spark() {
    let e = env();
    let (mut a, _rx) = app(&e);
    let ready = a.status_line();
    assert!(ready.starts_with("Ready  ") && !ready.contains("/help for commands"));
    a.on_live(LiveEvent::Resumed);
    assert!(
        a.status_line()
            .starts_with("⋅ Working · Esc stops · Enter queues")
    );
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    assert_eq!(a.status_line(), ready);
    a.quitting = true;
    assert!(a.status_line().starts_with("Quitting  "));
}

#[test]
fn a_busy_chat_leads_its_status_with_the_spark() {
    let e = env();
    let (mut a, _rx) = app(&e);
    let expected = |state: &str| {
        [
            format!("{state:<58}Window unknown · $0.00"),
            format!("{:<69}No sidekick", "Default mode"),
        ]
    };
    type_into(&mut a, "start");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(
        a.status_rows(80),
        expected("⋅ Working · Esc stops · Enter queues")
    );
    press(&mut a, key(KeyCode::Esc));
    assert_eq!(a.status_rows(80), expected("⋅ Interrupting…"));
    type_into(&mut a, "/quit");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(a.status_rows(80), expected("⋅ Quitting after this turn"));
}

#[test]
fn the_spark_is_plain_without_true_colour() {
    let e = env();
    let (mut a, _rx) = app(&e);
    a.true_colour = false;
    a.on_live(LiveEvent::Resumed);
    let mut term = Terminal::new(TestBackend::new(160, 8)).unwrap();
    for ms in [0, 220, 440, 660] {
        a.spark = banner::spark(Duration::from_millis(ms));
        term.draw(|frame| render(&a, frame)).unwrap();
        let buf = term.backend().buffer();
        assert_eq!(buf[(0, 6)].symbol(), a.spark.0.to_string());
        assert_eq!(buf[(2, 6)].symbol(), "W");
        assert_eq!(buf[(0, 6)].style(), buf[(1, 6)].style());
    }
}

#[test]
fn only_the_spark_pulses_beside_the_state() {
    use ratatui::style::{Color, Modifier};

    let e = env();
    let (mut a, _rx) = app(&e);
    a.colour_enabled = true;
    a.true_colour = true;
    a.light_background = false;
    a.on_live(LiveEvent::Resumed);
    let mut term = Terminal::new(TestBackend::new(160, 8)).unwrap();
    for ms in [0, 220, 440, 660] {
        a.spark = banner::spark(Duration::from_millis(ms));
        term.draw(|frame| render(&a, frame)).unwrap();
        let buf = term.backend().buffer();
        assert_eq!(buf[(0, 6)].symbol(), a.spark.0.to_string());
        assert_eq!(buf[(0, 6)].fg, a.spark.1);
        assert!(!buf[(0, 6)].modifier.contains(Modifier::DIM));
        assert_eq!(buf[(1, 6)].symbol(), " ");
        assert_eq!(buf[(2, 6)].symbol(), "W");
        assert_eq!(buf[(1, 6)].fg, Color::Reset);
        assert_eq!(buf[(2, 6)].fg, Color::Reset);
        for x in [1, 2] {
            assert!(!buf[(x, 6)].modifier.contains(Modifier::DIM));
        }
    }
}

#[tokio::test]
async fn queued_messages_that_resume_the_lead_keep_the_chat_busy() {
    use fusor_agent::Inbox as _;
    let e = env();
    let (inbox, _user) = crate::chat_inbox::ChatInbox::new(None, None);
    let (tx, mut rx) = mpsc::unbounded_channel();
    let history = History::load(Some(history_path(&e.base.join("fusor"), &e.root)));
    let mut a = App::new(
        crate::status::Status::default(),
        None,
        tx,
        e.root.clone(),
        inbox.steering(),
        Arc::new(fusor_agent::TurnInterrupt::new()),
        history,
    );
    type_into(&mut a, "first");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(rx.try_recv().unwrap(), UserInput::Message("first".into()));
    type_into(&mut a, "queued");
    press(&mut a, key(KeyCode::Enter));
    // The inbox resumes the lead with the queue before the app reads the pause.
    let cancel = tokio_util::sync::CancellationToken::new();
    assert_eq!(
        inbox.wait(fusor_agent::Pause::EndTurn, &cancel).await,
        Some(vec![fusor_agent::LeadEvent::steering("queued")])
    );
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    assert!(a.busy, "the lead works on the queued message");
    // Enter still queues, and Esc still interrupts.
    type_into(&mut a, "more");
    press(&mut a, key(KeyCode::Enter));
    assert!(rx.try_recv().is_err(), "nothing went to an idle lead");
    assert_eq!(a.queued(), ["more"]);
    a.on_live(LiveEvent::HumanSent {
        texts: vec!["queued".into()],
        ts: fusor_protocol::Timestamp::now(),
    });
    press(&mut a, key(KeyCode::Esc));
    assert!(a.interrupting);
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::Interrupted));
    assert!(!a.busy);
    // The draft that came back is on the screen before the next Enter.
    a.frame_drawn();
    assert_eq!(a.editor.take(), "more");
    // The resume was the one turn: the next end of turn with nothing queued is idle.
    type_into(&mut a, "next");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(rx.try_recv().unwrap(), UserInput::Message("next".into()));
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    assert!(!a.busy);
}

/// The session finished the turn, and so disarmed it, before the app read the pause: a
/// send-now in that gap fires for the next turn, which is the replacement's own.
#[test]
fn send_now_as_the_turn_ends_is_answered() {
    let e = env();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let history = History::load(Some(history_path(&e.base.join("fusor"), &e.root)));
    let interrupt = Arc::new(fusor_agent::TurnInterrupt::new());
    let mut a = App::new(
        crate::status::Status::default(),
        None,
        tx,
        e.root.clone(),
        Arc::new(Steering::default()),
        interrupt.clone(),
        history,
    );
    type_into(&mut a, "first");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(rx.try_recv().unwrap(), UserInput::Message("first".into()));
    // No turn is armed: the session has disarmed the one that ended.
    type_into(&mut a, "instead");
    press(&mut a, ctrl('x'));
    press(&mut a, ctrl('s'));
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    assert_eq!(rx.try_recv().unwrap(), UserInput::Message("instead".into()));
    let session = tokio_util::sync::CancellationToken::new();
    assert!(
        !interrupt.arm(&session).is_cancelled(),
        "the replacement's turn starts uninterrupted"
    );
}

/// A second send-now while the first waits for the interrupt is refused, and its text stays.
#[test]
fn second_send_now_while_interrupting_keeps_its_text() {
    let e = env();
    let (mut a, mut rx) = app(&e);
    type_into(&mut a, "first");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(rx.try_recv().unwrap(), UserInput::Message("first".into()));
    type_into(&mut a, "one");
    press(&mut a, ctrl('x'));
    press(&mut a, ctrl('s'));
    assert!(a.editor.is_empty());
    type_into(&mut a, "two");
    press(&mut a, ctrl('x'));
    press(&mut a, ctrl('s'));
    assert_eq!(a.editor.text(), "two");
    assert!(a.notice.is_some());
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::Interrupted));
    assert_eq!(rx.try_recv().unwrap(), UserInput::Message("one".into()));
    assert!(rx.try_recv().is_err());
    assert_eq!(a.editor.text(), "two");
}

#[test]
fn ctrl_j_adds_a_newline() {
    let e = env();
    let (mut a, mut rx) = app(&e);
    type_into(&mut a, "one");
    press(&mut a, ctrl('j'));
    type_into(&mut a, "two");
    assert_eq!(a.editor.text(), "one\ntwo");
    assert!(rx.try_recv().is_err(), "nothing was sent");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(
        rx.try_recv().unwrap(),
        UserInput::Message("one\ntwo".into())
    );
}

#[test]
fn up_recalls_the_previous_prompt() {
    let e = env();
    let (mut a, _rx) = app(&e);
    for m in ["first", "second"] {
        type_into(&mut a, m);
        press(&mut a, key(KeyCode::Enter));
        a.on_live(LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    }
    type_into(&mut a, "draft");
    press(&mut a, key(KeyCode::Up));
    assert_eq!(a.editor.text(), "second");
    press(&mut a, key(KeyCode::Up));
    assert_eq!(a.editor.text(), "first");
    press(&mut a, key(KeyCode::Up));
    assert_eq!(a.editor.text(), "first");
    press(&mut a, key(KeyCode::Down));
    press(&mut a, key(KeyCode::Down));
    assert_eq!(a.editor.text(), "draft");
    // Kept per repo, for the next session in it.
    let (mut b, _rx) = app(&e);
    press(&mut b, key(KeyCode::Up));
    assert_eq!(b.editor.text(), "second");
}

#[test]
fn up_and_down_move_between_lines_before_recalling() {
    let e = env();
    let (mut a, _rx) = app(&e);
    type_into(&mut a, "sent");
    press(&mut a, key(KeyCode::Enter));
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    type_into(&mut a, "ab");
    press(&mut a, ctrl('j'));
    type_into(&mut a, "cd");
    press(&mut a, key(KeyCode::Up));
    assert_eq!((a.editor.text(), a.editor.cursor()), ("ab\ncd", 2));
    press(&mut a, key(KeyCode::Down));
    assert_eq!(a.editor.cursor(), 5);
    press(&mut a, key(KeyCode::Up));
    press(&mut a, key(KeyCode::Up));
    assert_eq!(a.editor.text(), "sent");
}

#[test]
fn history_keeps_the_last_200() {
    let e = env();
    let (mut a, _rx) = app(&e);
    for i in 0..205 {
        type_into(&mut a, &format!("m{i}"));
        press(&mut a, key(KeyCode::Enter));
        a.on_live(LiveEvent::Paused(fusor_agent::Pause::EndTurn));
    }
    let (mut b, _rx) = app(&e);
    for _ in 0..300 {
        press(&mut b, key(KeyCode::Up));
    }
    assert_eq!(b.editor.text(), "m5");
}

#[test]
fn ctrl_c_twice_on_an_empty_editor_quits() {
    let e = env();
    let (mut a, mut rx) = app(&e);
    press(&mut a, ctrl('c'));
    assert!(!a.quitting);
    assert!(rx.try_recv().is_err());
    assert!(
        a.notice
            .as_deref()
            .is_some_and(|n| n.contains("Ctrl+C again"))
    );
    press(&mut a, ctrl('c'));
    assert!(a.quitting);
    assert_eq!(rx.try_recv().unwrap(), UserInput::Quit);
    // Another key in between starts the count again.
    let (mut b, mut rx) = app(&e);
    press(&mut b, ctrl('c'));
    press(&mut b, key(KeyCode::Left));
    press(&mut b, ctrl('c'));
    assert!(!b.quitting && rx.try_recv().is_err());
}

#[test]
fn a_message_typed_while_quitting_is_not_sent() {
    let e = env();
    let (mut a, mut rx) = app(&e);
    a.busy = true;
    type_into(&mut a, "/quit");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(rx.try_recv().unwrap(), UserInput::Quit);
    type_into(&mut a, "one more");
    press(&mut a, key(KeyCode::Enter));
    assert!(rx.try_recv().is_err());
    assert!(a.queued().is_empty());
    assert_eq!(a.editor.text(), "one more");
    assert!(
        a.transcript
            .take_pending()
            .iter()
            .all(|r| !r.text.contains("one more"))
    );
}

#[test]
fn quit_while_busy_drops_the_queued_messages() {
    let e = env();
    let (mut a, mut rx) = app(&e);
    a.busy = true;
    type_into(&mut a, "later");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(a.queued(), ["later"]);
    type_into(&mut a, "/quit");
    press(&mut a, key(KeyCode::Enter));
    assert_eq!(rx.try_recv().unwrap(), UserInput::Quit);
    assert!(a.queued().is_empty());
    let rows = a.transcript.take_pending();
    assert!(
        rows.iter()
            .any(|r| r.text.contains("1 queued message not sent")),
        "{rows:?}"
    );
    assert!(a.status_line().starts_with("⋅ Quitting after this turn"));
}

#[tokio::test]
async fn a_signal_before_the_first_message_exits_130() {
    let e = env();
    let c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    c.cancel.cancel();
    let ended = run_to_end(c).await;
    assert_eq!((ended.outcome, ended.code), (None, 130));
}

#[tokio::test]
async fn esc_during_a_summary_ends_the_compaction_and_the_chat_goes_on() {
    let e = env();
    // The first answer passes the threshold, so the next message compacts first; that
    // summary is held until Esc.
    let held = Arc::new(HeldProvider::new(vec![
        end("one"),
        end("FIRST SUMMARY"),
        end("SECOND SUMMARY"),
        end("two"),
    ]));
    let mut l = launch(&e, held.clone(), None);
    l.cfg.compact_background = false;
    l.cfg.compact_at = Some(50);
    let mut c = chat(l);
    held.release();
    c.send("hello");
    c.idle().await;
    c.send("again");
    c.pump_until(|c| has(&c.committed(), "Compacting the conversation"))
        .await;
    c.on_event(key(KeyCode::Esc));
    c.idle().await;
    let lines = c.committed();
    assert!(has(&lines, "Compaction did not finish"), "{}", c.screen());
    assert!(!c.app.interrupting, "{}", c.screen());
    assert!(!c.live_region().contains("Interrupting"), "{}", c.screen());
    held.release();
    held.release();
    c.send("go on");
    c.idle().await;
    assert!(has(&c.committed(), "two"), "{}", c.screen());
    c.quit().await;
}

#[tokio::test]
async fn esc_during_a_rate_limit_wait_ends_the_wait_and_the_chat_goes_on() {
    let e = env();
    let limited = Err(ProviderError {
        class: fusor_protocol::ErrorClass::RateLimited {
            retry_after: Some(Duration::from_secs(120)),
        },
        status: None,
        message: "scripted failure".into(),
        usage: None,
    });
    let fake = Arc::new(FakeProvider::new(vec![limited, end("after")]));
    let mut l = launch(&e, fake.clone(), None);
    l.deps.clock = Arc::new(fusor_provider::retry::SystemClock);
    let mut c = chat(l);
    c.send("hello");
    c.pump_until(|c| has(&c.committed(), "rate limit; waiting until"))
        .await;
    c.on_event(key(KeyCode::Esc));
    c.idle().await;
    assert!(!c.app.interrupting, "{}", c.screen());
    assert!(!c.live_region().contains("Interrupting"), "{}", c.screen());
    c.send("go on");
    c.idle().await;
    assert!(has(&c.committed(), "after"), "{}", c.screen());
    assert_eq!(fake.requests().len(), 2);
    c.quit().await;
}

pub(crate) fn tool(id: &str, name: &str, input: serde_json::Value) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
        extra: Map::new(),
    }
}

/// The diff a `Write` shows is against the file before the call, even when the UI reads the
/// call's event only after the write ran.
#[tokio::test]
async fn write_diff_uses_the_file_before_the_call() {
    let e = env();
    fs::write(e.root.join("notes.txt"), "keep\nold\n").unwrap();
    let write = tool(
        "w1",
        "Write",
        json!({"file_path": "notes.txt", "content": "keep\nnew\n"}),
    );
    let read = tool("r1", "Read", json!({"file_path": "notes.txt"}));
    let fake = Arc::new(FakeProvider::new(vec![
        turn(vec![read], StopReason::ToolUse),
        turn(vec![write], StopReason::ToolUse),
        end("done"),
    ]));
    let mut l = launch(&e, fake, None);
    // Edits run without a prompt.
    l.deps.policy = Policy::new(
        PermissionMode::AcceptEdits,
        false,
        &e.root,
        &e.base.join("home"),
        &e.base.join("fusor"),
    );
    let (tx, mut live) = mpsc::unbounded_channel();
    l.deps.live = Some(tx);
    let mut session = Session::new(l.deps, l.cfg).unwrap();
    let out = session
        .run("write it".into(), CancellationToken::new())
        .await;
    assert!(matches!(out, TurnOutcome::Completed { .. }), "{out:?}");
    // Only now does the UI read the events.
    let (mut a, _rx) = app(&e);
    while let Ok(ev) = live.try_recv() {
        a.on_live(ev);
    }
    let rows: Vec<String> = a
        .transcript
        .take_pending()
        .into_iter()
        .map(|r| r.text)
        .collect();
    assert_eq!(
        fs::read_to_string(e.root.join("notes.txt")).unwrap(),
        "keep\nnew\n",
        "{rows:#?}"
    );
    let at = rows
        .iter()
        .position(|r| r == "✓ Write notes.txt  +1 -1")
        .unwrap_or_else(|| panic!("{rows:#?}"));
    assert_eq!(
        rows[at + 1..at + 4],
        ["  1  keep", "  2 -old", "  2 +new"],
        "{rows:#?}"
    );
}

/// An `Edit` waiting on its prompt shows its diff above the prompt; its result row then
/// shows no second copy.
#[tokio::test]
async fn edit_prompt_shows_the_diff() {
    let e = env();
    // The path wraps to at least three rows. A tall screen can show the whole card.
    let dir = format!("src/{}", "nested".repeat(26));
    let file = format!("{dir}/lib.rs");
    fs::create_dir_all(e.root.join(&dir)).unwrap();
    fs::write(e.root.join(&file), "fn a() {}\nfn b() {}\n").unwrap();
    let edit = tool(
        "e1",
        "Edit",
        json!({"file_path": file, "old_string": "fn b() {}", "new_string": "fn c() {}"}),
    );
    let read = tool("r1", "Read", json!({"file_path": file}));
    let fake = Arc::new(FakeProvider::new(vec![
        turn(vec![read], StopReason::ToolUse),
        turn(vec![edit], StopReason::ToolUse),
        end("done"),
    ]));
    let mut c = chat(launch(&e, fake, None));
    c.send("rename b");
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    c.app.pause();
    c.draw().unwrap();
    let above = c.committed();
    assert!(!has(&above, "asks to run Edit") && !has(&above, "wants to change"));
    assert!(has(&above, "+1 -1"), "{}", c.screen());
    let at = above
        .iter()
        .position(|l| l == "  1  fn a() {}")
        .unwrap_or_else(|| panic!("{}", c.screen()));
    assert_eq!(
        above[at..at + 3],
        ["  1  fn a() {}", "  2 -fn b() {}", "  2 +fn c() {}"],
        "{}",
        c.screen()
    );
    // The live card points to the change, without repeating it.
    let live = c.live_region();
    assert!(
        live.contains("The lead wants to change")
            && live.contains("The change is above.")
            && live.contains("Yes, make this change")
            && !live.contains("▌ a "),
        "{}",
        c.screen()
    );
    c.on_event(key(KeyCode::Char('y')));
    c.idle().await;
    assert_eq!(
        fs::read_to_string(e.root.join(&file)).unwrap(),
        "fn a() {}\nfn c() {}\n"
    );
    let lines = c.committed();
    assert!(has(&lines, "✓ Edit src/nested"), "{}", c.screen());
    assert_eq!(
        lines.iter().filter(|l| l.contains("+fn c() {}")).count(),
        1,
        "{}",
        c.screen()
    );
    c.quit().await;
}

/// A long result keeps both ends. Ctrl+O reveals the missing middle once.
#[tokio::test]
async fn long_output_shows_both_ends_until_ctrl_o() {
    let e = env();
    let bash = tool("b1", "Bash", json!({"command": "seq 1 12"}));
    let fake = Arc::new(FakeProvider::new(vec![
        turn(vec![bash], StopReason::ToolUse),
        end("done"),
    ]));
    let mut l = launch(&e, fake, None);
    l.deps.policy = Policy::new(
        PermissionMode::BypassPermissions,
        false,
        &e.root,
        &e.base.join("home"),
        &e.base.join("fusor"),
    );
    let mut c = chat(l);
    c.send("count");
    c.idle().await;
    let lines = c.committed();
    let at = lines.iter().position(|l| l == "  │ 1").unwrap();
    assert_eq!(
        lines[at..at + 5],
        [
            "  │ 1",
            "  │ 2",
            "  │ … 8 more lines (Ctrl+O)",
            "  │ 11",
            "  │ 12"
        ]
    );
    assert!(!lines.iter().any(|l| l == "  │ 6"));
    c.on_event(ctrl('o'));
    c.draw().unwrap();
    let lines = c.committed();
    for n in 1..=12 {
        assert_eq!(
            lines.iter().filter(|l| **l == format!("  │ {n}")).count(),
            1,
            "{}",
            c.screen()
        );
    }
    c.quit().await;
}

// Markdown answers and tool rows together.

fn call(id: &str, name: &str, input: serde_json::Value) -> LiveEvent {
    LiveEvent::ToolCall {
        ts: fusor_protocol::Timestamp::now(),
        id: id.into(),
        name: name.into(),
        input,
        decision: fusor_protocol::Decision::Allow,
        before: None,
        existing: false,
    }
}

fn result(id: &str, content: &str, is_error: bool) -> LiveEvent {
    LiveEvent::ToolResult {
        ts: fusor_protocol::Timestamp::now(),
        id: id.into(),
        content: content.into(),
        is_error,
    }
}

fn delta(t: &str) -> LiveEvent {
    LiveEvent::TextDelta(t.into())
}

/// The committed rows, and whether each is drawn as highlighted code.
fn rows_and_code(a: &mut App) -> Vec<(String, bool)> {
    a.transcript
        .take_pending()
        .into_iter()
        .map(|r| {
            let code = r
                .line
                .as_ref()
                .is_some_and(|l| l.spans.iter().any(|s| s.style.fg.is_some()));
            (r.text, code)
        })
        .collect()
}

/// Text, a tool call with its output, then more text keep that order; an open code fence
/// and a held table are flushed when the call starts, and the text after it is a new block.
#[test]
fn answer_text_and_tool_rows_keep_their_order() {
    let e = env();
    let (mut a, _rx) = app(&e);
    a.set_colours(true, true, false);
    a.on_live(delta(
        "| a | b |\n|---|---|\n| 1 | 2 |\nthen\n```rust\nlet x",
    ));
    a.on_live(call("b1", "Bash", json!({"command": "echo hi"})));
    a.on_live(result("b1", "hi", false));
    a.on_live(delta("after `y`\n"));
    a.on_live(LiveEvent::BlockDone);
    let rows = rows_and_code(&mut a);
    let text: Vec<&str> = rows.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(
        text[..5],
        ["● a │ b", "  ──┼──", "  1 │ 2", "  then", "  let x"]
    );
    assert!(rows[4].1, "{rows:?}");
    assert_eq!(
        text[5..],
        ["", "✓ Bash echo hi", "    hi", "", "● after `y`"],
        "{rows:?}"
    );
    // The fence closed with its block: `after` is markdown.
    assert!(!rows[9].1, "{rows:?}");
}

/// A retry drops the failed attempt's open fence: the retried answer is not code.
#[test]
fn retry_resets_the_markdown_state() {
    let e = env();
    let (mut a, _rx) = app(&e);
    a.set_colours(true, true, false);
    a.on_live(delta("```rust\nlet code\n"));
    a.on_live(LiveEvent::Retrying(fusor_protocol::ErrorClass::Dropped));
    a.on_live(delta("let plain\n"));
    let rows = rows_and_code(&mut a);
    assert_eq!(
        rows.last(),
        Some(&("● let plain".to_owned(), false)),
        "{rows:?}"
    );
}

/// An interrupt mid-call ends the running row with its result, and the fence the cut answer
/// left open does not colour the next answer.
#[test]
fn interrupt_resets_the_markdown_and_the_running_row() {
    let e = env();
    let (mut a, _rx) = app(&e);
    a.set_colours(true, true, false);
    a.on_live(delta("```rust\nlet half"));
    a.on_live(call("b1", "Bash", json!({"command": "sleep 9"})));
    assert!(a.tools.is_running());
    a.on_live(result(
        "b1",
        "interrupted by the user; the call was stopped",
        true,
    ));
    a.on_live(LiveEvent::Paused(fusor_agent::Pause::Interrupted));
    assert!(!a.tools.is_running());
    a.on_live(delta("let next\n"));
    let rows = rows_and_code(&mut a);
    assert!(
        rows.iter().any(|(t, _)| t == "× Bash sleep 9 · stopped"),
        "{rows:?}"
    );
    assert_eq!(
        rows.last(),
        Some(&("● let next".to_owned(), false)),
        "{rows:?}"
    );
}

/// Ctrl+O while an answer line is half streamed shows the output above it and leaves the
/// line, and the code block it is in, whole.
#[test]
fn ctrl_o_mid_line_keeps_the_answer_line_whole() {
    let e = env();
    let (mut a, _rx) = app(&e);
    a.set_colours(true, true, false);
    let long: Vec<String> = (1..=12).map(|n| n.to_string()).collect();
    a.on_live(call("b1", "Bash", json!({"command": "seq 1 12"})));
    a.on_live(result("b1", &long.join("\n"), false));
    a.on_live(delta("```rust\nlet half"));
    press(&mut a, ctrl('o'));
    a.on_live(delta(" line\nlet next\n```\n"));
    a.on_live(LiveEvent::BlockDone);
    let rows = rows_and_code(&mut a);
    let at = rows
        .iter()
        .position(|(t, _)| t == "  let half line")
        .unwrap_or_else(|| panic!("{rows:?}"));
    assert_eq!(rows[at - 1], ("●".to_owned(), false));
    assert!(
        rows[at].1 && rows[at + 1] == ("  let next".to_owned(), true),
        "{rows:?}"
    );
    // The rest of the output came before it.
    let ten = rows.iter().position(|(t, _)| t == "    10").unwrap();
    assert!(ten < at, "{rows:?}");
}

#[tokio::test]
async fn quitting_waits_only_briefly_for_a_stuck_reader() {
    let mut input = Input {
        events: Some(mpsc::channel(1).1),
        ..Input::default()
    };
    let events = input.events();
    std::thread::scope(|scope| {
        let _stuck = events.cursor.reading.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        scope.spawn(move || {
            let start = Instant::now();
            drop(events);
            let _ = tx.send(start.elapsed());
        });
        // A blocking lock would hang the test if we waited forever here.
        let elapsed = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(
            // At least the bound; well short of the second a hang would take. The upper
            // limit is loose so a slow runner does not fail it.
            (250..1000).contains(&elapsed.as_millis()),
            "waited {elapsed:?}"
        );
    });
}

mod cards;
mod cursor;

#[tokio::test]
async fn keys_left_over_from_one_chat_do_not_reach_the_next() {
    let key = |turn, c| {
        let event = Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        (turn, Instant::now(), Ok(event))
    };
    let (tx, rx) = mpsc::channel(8);
    let mut input = Input {
        events: Some(rx),
        ..Input::default()
    };
    // The first chat reads one key and ends with two more still queued.
    {
        let mut first = input.events();
        tx.send(key(1, 'a')).await.unwrap();
        tx.send(key(1, 'b')).await.unwrap();
        tx.send(key(1, 'c')).await.unwrap();
        assert!(
            matches!(first.next().await, Some(Ok(Event::Key(k))) if k.code == KeyCode::Char('a'))
        );
    }
    assert_eq!(input.cursor.active.load(Ordering::Acquire), 0);
    // A key the reader had already read lands after the next chat has started.
    let mut second = input.events();
    tx.send(key(1, 'd')).await.unwrap();
    tx.send(key(2, 'z')).await.unwrap();
    assert!(
        matches!(second.next().await, Some(Ok(Event::Key(k))) if k.code == KeyCode::Char('z')),
        "only a key typed for this chat arrives"
    );
}

mod colours;
mod conversation;
mod redraws;

#[tokio::test]
async fn a_line_the_launch_says_later_becomes_a_note() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    let (tx, rx) = mpsc::unbounded_channel();
    l.first_run.told = Some(rx);
    let mut c = chat(l);
    let note = "Restart Fusor to review the new ones.";
    c.draw().unwrap();
    assert!(!has(&c.committed(), note));
    tx.send(note.into()).unwrap();
    receive_note(&mut c.told, &mut c.app.transcript).await;
    c.draw().unwrap();
    assert!(has(&c.committed(), note));
    c.quit().await;
}

#[tokio::test]
async fn the_launchs_notes_open_the_chat() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    let note = "Trusted /work for this session.";
    l.first_run.notes.push(note.into());
    let mut c = chat(l);
    c.draw().unwrap();
    assert!(has(&c.committed(), note));
    let id = c.quit().await.id;

    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.deps.session = Some(fusor_agent::CreatedSession::reopen(&e.store, &id).unwrap());
    l.resume = Some(Resumed::default());
    l.first_run.notes.push(note.into());
    let mut c = chat(l);
    c.draw().unwrap();
    let screen = c.screen();
    assert!(screen.find(note).unwrap() < screen.find("resumed session").unwrap());
    c.quit().await;
}

/// The rules on what a critic may see of `root`.
pub(crate) fn ignore_in(
    root: &std::path::Path,
    fusor: &std::path::Path,
) -> Arc<fusor_git::fusorignore::SessionIgnore> {
    let ignore = fusor_git::fusorignore::SessionIgnore::load(root, fusor, None, None);
    Arc::new(ignore.unwrap())
}

/// Launch's rules, as far as the chat's own tests need them.
pub(crate) struct TestRoles {
    pub gateway: Option<(ProviderId, &'static str)>,
    pub fixed: Option<String>,
    pub chosen: Option<String>,
    /// Models that cannot be used, with their marks and reasons.
    pub missing: Vec<(&'static str, &'static str, &'static str)>,
    pub client: Arc<dyn Provider>,
    pub depth: fusor_protocol::critic::Depth,
    /// What a chosen critic may see. By default, nothing in the session's folder.
    pub ignore: Option<Arc<fusor_git::fusorignore::SessionIgnore>>,
    pub saves: Vec<&'static str>,
    pub saved: Arc<Mutex<Vec<String>>>,
}

impl Default for TestRoles {
    fn default() -> Self {
        Self {
            gateway: None,
            fixed: None,
            chosen: None,
            missing: vec![],
            client: Arc::new(FakeProvider::default().with_id(ProviderId::OpenAi)),
            depth: Default::default(),
            ignore: None,
            saves: vec!["~/.fusor/settings.json"],
            saved: Arc::default(),
        }
    }
}

impl crate::ModelRoles for TestRoles {
    fn gateway(&self, provider: ProviderId) -> Option<String> {
        let (id, host) = self.gateway?;
        (id == provider).then(|| host.to_owned())
    }

    fn fixed(&self) -> Option<String> {
        self.fixed.clone()
    }

    fn chosen(&self) -> Option<String> {
        self.chosen.clone()
    }

    fn usable(&self, model: &ModelRef, _: bool) -> Result<fusor_protocol::Access, crate::Unusable> {
        match self.missing.iter().find(|m| m.0 == model.model) {
            Some((_, mark, why)) => Err(crate::Unusable {
                mark,
                why: (*why).into(),
            }),
            None => Ok(fusor_protocol::Access::Metered),
        }
    }

    fn auto(&self, lead: &ModelRef, next: Option<&ModelRef>, key: bool) -> Option<ModelRef> {
        ["openai:gpt-6.3-astra", "claude-fable-5-2"]
            .map(|m| fusor_provider::models::parse_model_ref(m, &|_| None).unwrap())
            .into_iter()
            .find(|m| m != lead && Some(m) != next && self.usable(m, key).is_ok())
    }

    fn choose(
        &self,
        name: &str,
        lead: &ModelRef,
        next: Option<&ModelRef>,
        key: Option<Arc<dyn Provider>>,
    ) -> Result<crate::CriticPick, String> {
        let automatic = name == "auto";
        let model = match name {
            "none" => None,
            "auto" => self.auto(lead, next, key.is_some()),
            _ => Some(
                fusor_provider::models::parse_model_ref(name, &|_| None)
                    .map_err(|e| e.to_string())?,
            ),
        };
        if let Some(model) = &model {
            let name = crate::model_name(model);
            if fusor_provider::models::same_model(model, lead) {
                return Err(format!("{name} must be different from the lead."));
            }
            self.usable(model, key.is_some())
                .map_err(|no| format!("{name} {}.", no.why))?;
        }
        Ok(crate::CriticPick {
            choice: match &model {
                None => crate::CriticChoice::Off("session".into()),
                Some(model) => crate::CriticChoice::Active(crate::CriticRole {
                    model: model.clone(),
                    source: "session".into(),
                    access: key.as_ref().unwrap_or(&self.client).access(),
                    depth: self.depth,
                }),
            },
            client: model.as_ref().map(|model| {
                let ignore = self.ignore.clone().unwrap_or_else(|| {
                    let dir = tempfile::tempdir().unwrap();
                    ignore_in(dir.path(), &dir.path().join("fusor"))
                });
                Arc::new(fusor_agent::critic::Client {
                    depth: self.depth,
                    provider: key.unwrap_or_else(|| self.client.clone()),
                    model: model.clone(),
                    ignore,
                    context_percent: 75,
                    limits: Default::default(),
                })
            }),
            note: automatic.then(|| "Chose it for a reason.".into()),
            event: LogEvent::CriticChanged {
                choice: if automatic {
                    "auto".into()
                } else {
                    model
                        .as_ref()
                        .map_or_else(|| "none".into(), ToString::to_string)
                },
                source: "session".into(),
                model,
                depth: self.depth,
                destination: None,
                payer: None,
            },
        })
    }

    fn save(&self, models: &crate::InUse) -> Vec<crate::SaveOffer> {
        let offer = |file: &&'static str| {
            let saved = self.saved.clone();
            let file = (*file).to_owned();
            let mut line = format!(
                "{} / {:?} / {:?}",
                models.lead,
                models.sidekick.as_ref().map(ToString::to_string),
                models.critic
            );
            if let Some(effort) = models.effort {
                line.push_str(&format!(" / effort {}", effort.as_str()));
            }
            crate::SaveOffer {
                label: if file.starts_with('~') {
                    "Save for me"
                } else {
                    "Save for this repository"
                },
                file: file.clone(),
                lines: Ok(vec![line.clone()]),
                save: Box::new(move || {
                    saved.lock().unwrap().push(format!("{file}: {line}"));
                    Ok(vec![format!("Saved {file}.")])
                }),
            }
        };
        self.saves.iter().map(offer).collect()
    }
}

/// Record what each request changes, as launch does, so that a critic has work to review.
pub(crate) fn with_snapshots(e: &Env, l: &mut TuiLaunch) {
    use fusor_config::{ConfigPaths, StdFs, TrustState};
    let vars = [("HOME".into(), e.base.join("home").display().to_string())].into();
    let paths = ConfigPaths::from_env(&vars, &e.root, &StdFs::new(&vars));
    let now = fusor_protocol::Timestamp::now();
    let meta = l
        .cfg
        .meta(&e.root, &e.root, false, now, AgentRole::Lead, None);
    l.deps.session = Some(
        fusor_agent::CreatedSession::lead(&e.store, meta)
            .unwrap()
            .with_snapshots(paths, TrustState::Trusted, true),
    );
}

/// Moves the model screen's cursor to `name` in the column it is in. Moving picks nothing.
pub(crate) fn go_to(c: &mut Chat<TestBackend>, name: &str) {
    let press = |c: &mut Chat<TestBackend>, code| {
        c.on_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        c.draw().unwrap();
    };
    for _ in 0..12 {
        press(c, KeyCode::Up);
    }
    for _ in 0..12 {
        let live = c.live_region();
        let row = live.lines().find_map(|l| Some(l.split_once('❯')?.1));
        let row = row.unwrap_or_else(|| panic!("no cursor: {live}"));
        if row.trim_start_matches('✓').trim_start().starts_with(name) {
            return;
        }
        press(c, KeyCode::Down);
    }
    panic!("no row for {name}: {}", c.live_region());
}

/// Picks `name` in the column the cursor is in.
pub(crate) fn pick(c: &mut Chat<TestBackend>, name: &str) {
    go_to(c, name);
    c.type_str(" ");
    c.draw().unwrap();
}

/// Start with this OpenAI provider as the critic, as launch does.
pub(crate) fn with_critic(e: &Env, l: &mut TuiLaunch, provider: Arc<dyn Provider>) {
    with_snapshots(e, l);
    let model = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6.3-astra".into(),
    };
    let ignore = ignore_in(&e.root, &e.base.join("fusor"));
    l.critic = crate::CriticChoice::Active(crate::CriticRole {
        model: model.clone(),
        source: "session".into(),
        access: provider.access(),
        depth: Default::default(),
    });
    l.roles = Arc::new(TestRoles {
        chosen: Some(model.to_string()),
        ..Default::default()
    });
    let session = l.deps.session.take().unwrap();
    l.deps.session = Some(session.with_critic(fusor_agent::critic::Client {
        depth: Default::default(),
        provider,
        model,
        ignore,
        context_percent: 75,
        limits: Default::default(),
    }));
}
