//! Changing the sidekick from a chat with a real supervisor, by typing and from the screen.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};

use crossterm::event::KeyCode;
use fusor_agent::{FakeProvider, HeldProvider, ScriptedTurn};
use fusor_protocol::ProviderId::{Anthropic, OpenAi};
use fusor_protocol::task::TaskKind;
use fusor_protocol::{
    AgentRole, CacheIntent, Effort, ErrorClass, LogEvent, ModelRef, ProviderId, SessionMeta,
};
use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};
use fusor_provider::{Provider, ProviderError};
use fusor_store::SessionId;
use fusor_supervisor::Supervisor;
use ratatui::backend::TestBackend;
use serde_json::json;

use crate::panel::tests::{
    Fx, brief, call, delegate, delegating_with, fixture, key, panel_row, report,
};
use crate::tests::{TestRoles, chat_sized, end, has, pick, wait_until};
use crate::{Chat, PairProfile, TuiLaunch};

pub(crate) type Script = Vec<Result<ScriptedTurn, ProviderError>>;
pub(crate) type TestChat = Chat<TestBackend>;

fn model(provider: ProviderId, id: &str) -> ModelRef {
    ModelRef {
        provider,
        model: id.into(),
    }
}

pub(crate) fn haiku() -> ModelRef {
    model(Anthropic, "claude-haiku-5-5")
}

pub(crate) fn luna() -> ModelRef {
    model(OpenAi, "gpt-6-luna")
}

pub(crate) fn openai(script: Script) -> Arc<FakeProvider> {
    Arc::new(FakeProvider::new(script).with_id(OpenAi))
}

/// Opus leads and Haiku is the sidekick, with a client for OpenAI too. Each pair has a
/// profile and an effort of its own.
pub(crate) async fn launched(
    fx: &Fx,
    lead: Script,
    side: Arc<dyn Provider>,
    openai: Arc<FakeProvider>,
) -> (TuiLaunch, Arc<Supervisor>) {
    launched_on(fx, lead, side, openai, None).await
}

async fn launched_on(
    fx: &Fx,
    lead: Script,
    side: Arc<dyn Provider>,
    openai: Arc<FakeProvider>,
    resume: Option<SessionId>,
) -> (TuiLaunch, Arc<Supervisor>) {
    let prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    let lead = Arc::new(FakeProvider::new(lead));
    let table = prices.clone();
    let (mut l, sup) = delegating_with(fx, lead, side, None, resume, |d| d.prices = table).await;
    l.deps.prices = prices;
    l.providers.add_fake(l.deps.provider.clone());
    l.providers.add_fake(openai);
    l.solo = Arc::new(|_| "alone".into());
    l.pair = Arc::new(|lead, side| PairProfile {
        label: format!("{}+{}@1/max", lead.model, side.model),
        sidekick_effort: Effort::High,
        cache_intent: CacheIntent::Long,
    });
    (l, sup)
}

async fn opened(
    fx: &Fx,
    lead: Script,
    side: Arc<dyn Provider>,
    openai: Arc<FakeProvider>,
) -> (TestChat, Arc<Supervisor>) {
    let (l, sup) = launched(fx, lead, side, openai).await;
    (chat_sized(l, 80, 40), sup)
}

pub(crate) async fn idle_chat(fx: &Fx) -> (TestChat, Arc<Supervisor>) {
    opened(
        fx,
        vec![],
        Arc::new(FakeProvider::default()),
        openai(vec![]),
    )
    .await
}

pub(crate) fn press(c: &mut TestChat, code: KeyCode) {
    c.on_event(key(code));
    c.draw().unwrap();
}

fn shown(c: &mut TestChat) -> String {
    let live = c.live_region();
    let rows: Vec<_> = live.lines().map(str::trim_end).collect();
    let from = rows.iter().position(|r| r.starts_with("Change the"));
    rows[from.unwrap_or(0)..].join("\n").trim_end().to_owned()
}

/// The question once its keys work.
pub(crate) fn question(c: &mut TestChat) -> String {
    assert!(c.app.warning.is_some(), "{:?}", c.app.notice);
    c.app.pause();
    c.draw().unwrap();
    shown(c)
}

pub(crate) fn confirm(c: &mut TestChat) {
    question(c);
    press(c, KeyCode::Enter);
}

/// The transcript without its spaces, as its rows break inside words.
pub(crate) struct Said(pub(crate) String);

impl Said {
    pub(crate) fn times(&self, text: &str) -> usize {
        let text: String = text.split_whitespace().collect();
        self.0.matches(&text).count()
    }

    pub(crate) fn contains(&self, text: &str) -> bool {
        self.times(text) > 0
    }
}

pub(crate) fn said(c: &mut TestChat) -> Said {
    c.draw().unwrap();
    let rows = c.committed();
    Said(rows.iter().flat_map(|r| r.split_whitespace()).collect())
}

/// Each delegated session's meta, in the order they started.
pub(crate) fn attempts(fx: &Fx, c: &TestChat) -> Vec<SessionMeta> {
    let children = fx.store.children(&c.id).unwrap();
    children
        .ids
        .iter()
        .map(|id| fx.store.meta(id).unwrap())
        .collect()
}

fn records(fx: &Fx, c: &TestChat) -> Vec<LogEvent> {
    let log = fx.store.read_log(&c.id).unwrap();
    let switch = |e: &LogEvent| {
        matches!(
            e,
            LogEvent::ModelSwitch { .. } | LogEvent::RoleDisabled { .. }
        )
    };
    log.into_iter().map(|r| r.event).filter(switch).collect()
}

fn waiting(c: &TestChat) -> Option<String> {
    let ctl = c.app.ctl.as_ref().unwrap();
    ctl.waiting().map(|m| m.model)
}

/// Starts a turn and waits for the lead's change to take effect. In a [`busy`] chat the news of
/// the restarted task starts a turn too, just before or after the change is requested, so
/// whether the change is still waiting is not certain.
async fn until_led_by(c: &mut TestChat, model: &str) {
    c.send("go on");
    c.pump_until(|c| c.app.ctl.as_ref().unwrap().model.model == model)
        .await;
}

fn failed(class: ErrorClass) -> Result<ScriptedTurn, ProviderError> {
    Err(ProviderError {
        class,
        status: None,
        message: "scripted".into(),
        usage: None,
    })
}

/// A second step and its delegation, as [`delegate`] gives the first.
fn delegate_next(n: u32, goal: &str) -> Script {
    let b = serde_json::to_value(brief(TaskKind::Query, goal, &[])).unwrap();
    let add = json!({"action": "add", "text": "another step"});
    let start = json!({"action": "start", "step": format!("s{n}"), "brief": b});
    vec![
        call(&format!("p{n}"), "Plan", add),
        call(&format!("d{n}"), "Delegate", start),
    ]
}

const LUNA_QUESTION: &str = "\
Change the sidekick to GPT-6 Luna?
  Sent to    OpenAI, using your API key: new task briefs and the files they name
  When       from the next attempt
  Effort     high, its default here
Enter change · Esc keep Haiku 5.5";

#[tokio::test(flavor = "multi_thread")]
async fn a_typed_sidekick_changes_the_next_attempt_and_the_status() {
    let fx = fixture();
    let mut lead = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    lead.extend([end("t1 is looking"), end("t1 found it")]);
    let away = openai(vec![call("k1", "Report", report("found"))]);
    let side = Arc::new(FakeProvider::default());
    let (mut c, sup) = opened(&fx, lead, side.clone(), away.clone()).await;
    let before = c.report("/status");
    assert!(
        before.contains("Sidekick Haiku 5.5 medium effort Anthropic API key"),
        "{before}"
    );
    assert!(
        before.contains("Anthropic the sidekick claude-haiku-5-5"),
        "{before}"
    );
    assert!(c.app.status_line().contains("Sidekick Haiku 5.5"));

    c.send("/model sidekick luna");
    assert_eq!(question(&mut c), LUNA_QUESTION);
    confirm(&mut c);
    assert!(c.app.warning.is_none());
    assert_eq!(sup.sidekick_model(), luna());
    let text = said(&mut c);
    let note = "sidekick: openai:gpt-6-luna from the next attempt. New task briefs, and the \
                files they name, are sent to OpenAI. Its effort is high, its default here. It \
                was medium.";
    assert!(text.contains(note), "{}", text.0);
    assert!(c.app.status_line().contains("Sidekick GPT-6 Luna"));
    let status = c.report("/status");
    assert!(
        status.contains("Profile claude-opus-5-5+gpt-6-luna@1/max"),
        "{status}"
    );
    assert!(
        status.contains("Sidekick GPT-6 Luna high effort OpenAI API key, set in this session"),
        "{status}"
    );
    assert!(
        status.contains("OpenAI the sidekick gpt-6-luna"),
        "{status}"
    );
    let cost = c.cost_report().await;
    assert!(cost.contains("Sidekick GPT-6 Luna $0.00"), "{cost}");
    assert!(!cost.contains("Haiku"), "{cost}");
    match records(&fx, &c).as_slice() {
        [
            LogEvent::ModelSwitch {
                role: AgentRole::Sidekick,
                from,
                to,
                profile,
                confirmed: true,
                ..
            },
        ] => {
            assert_eq!((from.as_ref(), to), (Some(&haiku()), &luna()));
            assert_eq!(profile.as_deref(), Some("claude-opus-5-5+gpt-6-luna@1/max"));
        }
        other => panic!("{other:?}"),
    }

    c.send("where is the readme?");
    c.pump_until(|c| has(&c.committed(), "t1 found it") && !c.app.busy)
        .await;
    let ran = attempts(&fx, &c);
    assert_eq!(ran.len(), 1);
    assert_eq!((&ran[0].model, ran[0].effort), (&luna(), Effort::High));
    assert_eq!(away.requests().len(), 1);
    assert!(side.requests().is_empty());
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sidekick_at_a_new_destination_is_asked_about_even_before_the_first_request() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    // The same destination with no task: nothing to ask.
    c.send("/model sidekick sonnet");
    assert!(c.app.warning.is_none());
    assert_eq!(sup.sidekick_model().model, "claude-sonnet-5-5");
    let text = said(&mut c);
    assert!(text.contains("sidekick: anthropic:claude-sonnet-5-5 from the next attempt."));
    assert!(!text.contains("are sent to"), "{}", text.0);
    c.send("/model sidekick sonnet");
    assert!(said(&mut c).contains("sidekick: already anthropic:claude-sonnet-5-5"));

    // Picked from the screen, it asks as a typed one does.
    c.send("/model sidekick");
    pick(&mut c, "GPT-6 Luna");
    assert!(
        c.live_region()
            .contains("Uses     OpenAI, your API key · openai:gpt-6-luna · new destination")
    );
    assert_eq!(sup.sidekick_model().model, "claude-sonnet-5-5");
    press(&mut c, KeyCode::Enter);
    let asked = question(&mut c);
    // Sonnet has the effort Luna gets, so the question says nothing of it.
    let expected = LUNA_QUESTION.replace("Haiku 5.5", "Sonnet 5.5");
    let expected = expected.replace("  Effort     high, its default here\n", "");
    assert_eq!(asked, expected);
    // There is no conversation to compact.
    press(&mut c, KeyCode::Char('c'));
    assert!(c.app.warning.is_some());
    confirm(&mut c);
    assert!(c.app.picker.is_none());
    assert_eq!(sup.sidekick_model(), luna());
    c.quit().await;
}

/// t1 is paused for want of credits on Haiku, and t2 runs on it, held.
async fn busy(fx: &Fx, away: Arc<FakeProvider>) -> (TestChat, Arc<Supervisor>, Arc<HeldProvider>) {
    let mut lead = delegate(&brief(TaskKind::Query, "first", &[]));
    lead.extend([end("t1 is looking"), end("t1 is paused")]);
    lead.extend(delegate_next(2, "second"));
    lead.push(end("t2 is looking"));
    lead.extend((0..6).map(|_| end("noted")));
    let script = vec![
        failed(ErrorClass::CreditsExhausted),
        call("k1", "Report", report("found")),
    ];
    let side = Arc::new(HeldProvider::indexed(script, vec![]));
    let (mut c, sup) = opened(fx, lead, side.clone(), away).await;
    c.send("look");
    c.pump_until(|_| side.requests().len() == 1).await;
    side.release_at(0);
    c.pump_until(|c| {
        panel_row(c, "t1").is_some_and(|r| r.contains("paused"))
            && has(&c.committed(), "t1 is paused")
            && !c.app.busy
    })
    .await;
    c.send("look again");
    c.pump_until(|c| {
        panel_row(c, "t2").is_some_and(|r| r.contains("running"))
            && has(&c.committed(), "t2 is looking")
            && !c.app.busy
    })
    .await;
    side.wait_for(1).await;
    (c, sup, side)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sidekick_question_counts_running_waiting_and_paused_tasks() {
    let fx = fixture();
    let away = openai(vec![call("k2", "Report", report("found it"))]);
    let (mut c, sup, side) = busy(&fx, away.clone()).await;
    // Asked about for its tasks alone, and the pause is not this change's to end.
    c.send("/model sidekick sonnet");
    let asked = question(&mut c);
    assert!(
        asked.contains("Sent to    Anthropic, as now, using your API key"),
        "{asked}"
    );
    let tasks = "  Tasks      1 in progress finishes on Haiku 5.5 · 1 paused stays on Haiku 5.5";
    assert!(asked.contains(tasks), "{asked}");
    press(&mut c, KeyCode::Esc);

    c.send("/model sidekick luna");
    let asked = question(&mut c);
    let rows = "\
  Tasks      1 in progress finishes on Haiku 5.5 · 1 paused restarts on GPT-6
             Luna
Enter change · Esc keep Haiku 5.5";
    assert!(asked.ends_with(rows), "{asked}");
    confirm(&mut c);
    assert_eq!(sup.sidekick_model(), luna());
    let text = said(&mut c);
    let done = "Tasks: 1 in progress finishes on Haiku 5.5 · 1 paused restarts on GPT-6 Luna.";
    assert!(text.contains(done), "{}", text.0);
    // t2 still sends to Anthropic, and `/status` says so while it does. One task runs at a
    // time, so t1 starts after it.
    let other = "Anthropic tasks in progress claude-haiku-5-5";
    assert!(c.report("/status").contains(other), "{}", c.screen());
    side.release_at(1);
    c.pump_until(|c| {
        ["t1", "t2"]
            .iter()
            .all(|t| panel_row(c, t).is_some_and(|r| r.contains("delivered")))
    })
    .await;
    assert_eq!(away.requests().len(), 1);
    assert!(!c.report("/status").contains(other));
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn status_names_running_models_even_at_the_new_sidekicks_provider() {
    let fx = fixture();
    let (mut c, _sup, side) = busy(&fx, openai(vec![])).await;
    c.send("/model sidekick sonnet");
    confirm(&mut c);
    let status = c.report("/status");
    assert!(
        status.contains("Anthropic the sidekick claude-sonnet-5-5"),
        "{status}"
    );
    let route = "Anthropic tasks in progress claude-haiku-5-5";
    assert_eq!(status.matches(route).count(), 1, "{status}");
    side.release_at(1);
    c.pump_until(|c| panel_row(c, "t2").is_some_and(|r| r.contains("delivered")))
        .await;
    // The paused attempt on Haiku sends nothing.
    assert!(!c.report("/status").contains(route));
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn declining_the_sidekick_question_keeps_it_and_its_tasks() {
    let fx = fixture();
    let away = openai(vec![]);
    let (mut c, sup, _side) = busy(&fx, away.clone()).await;
    let before = sup.task_counts(&luna());
    c.send("/model sidekick luna");
    question(&mut c);
    press(&mut c, KeyCode::Esc);
    assert!(c.app.warning.is_none());
    assert_eq!(sup.sidekick_model(), haiku());
    assert_eq!(sup.task_counts(&luna()), before);
    assert!(records(&fx, &c).is_empty() && away.requests().is_empty());
    c.quit().await;
}

/// The counts are read again at the answer, which was to the question on screen.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_that_joins_the_question_is_asked_about_again() {
    let fx = fixture();
    let mut lead = delegate(&brief(TaskKind::Query, "first", &[]));
    lead.extend((0..4).map(|_| end("noted")));
    let script = vec![failed(ErrorClass::CreditsExhausted)];
    let side = Arc::new(HeldProvider::indexed(script, vec![]));
    let away = openai(vec![call("k2", "Report", report("found it"))]);
    let (mut c, sup) = opened(&fx, lead, side.clone(), away.clone()).await;
    c.send("look");
    c.pump_until(|c| !c.app.busy && side.requests().len() == 1)
        .await;
    c.send("/model sidekick luna");
    let asked = question(&mut c);
    assert!(
        asked.contains("1 in progress finishes on Haiku 5.5"),
        "{asked}"
    );
    side.release_at(0);
    wait_until("t1's pause", || {
        sup.task_counts(&luna()).paused.restarts.count == 1
    })
    .await;
    press(&mut c, KeyCode::Enter);
    assert_eq!(sup.sidekick_model(), haiku());
    assert!(question(&mut c).contains("1 paused restarts on GPT-6 Luna"));
    confirm(&mut c);
    assert_eq!(sup.sidekick_model(), luna());
    c.pump_until(|_| away.requests().len() == 1).await;
    c.quit().await;
}

/// One that ends while the question is open needs no other answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_that_ends_under_the_question_does_not_ask_again() {
    let fx = fixture();
    let (mut c, sup, side) = busy(&fx, openai(vec![end("x")])).await;
    c.send("/model sidekick luna");
    assert!(question(&mut c).contains("1 in progress"));
    side.release_at(1);
    wait_until("t2's end", || {
        sup.task_counts(&haiku()).in_progress.count == 0
    })
    .await;
    press(&mut c, KeyCode::Enter);
    assert!(c.app.warning.is_none());
    assert_eq!(sup.sidekick_model(), luna());
    let text = said(&mut c);
    assert!(
        text.contains("Tasks: 1 paused restarts on GPT-6 Luna."),
        "{}",
        text.0
    );
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sidekick_change_leaves_a_waiting_lead_change_alone() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    c.send("/model fable");
    assert_eq!(waiting(&c).as_deref(), Some("claude-fable-5-2"));
    c.send("/model sidekick luna");
    confirm(&mut c);
    assert_eq!(sup.sidekick_model(), luna());
    assert_eq!(waiting(&c).as_deref(), Some("claude-fable-5-2"));
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unpriced_or_unlisted_sidekick_is_refused_before_the_question() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    c.app.ctl.as_mut().unwrap().roles = Arc::new(TestRoles {
        missing: vec![("gpt-6.1-terra", "not on plan", "is absent from your plan")],
        ..Default::default()
    });
    for (typed, why) in [
        ("terra", "GPT-6.1 Terra is absent from your plan."),
        ("claude-unknown-9", "claude-unknown-9 has no price."),
        ("nowhere:x", ""),
        // No key was found for it, so no client can be built.
        ("openrouter:openai/gpt-6-luna", "set OPENROUTER_API_KEY to"),
    ] {
        c.send(&format!("/model sidekick {typed}"));
        let notice = c.app.notice.clone().unwrap_or_default();
        let start = format!("sidekick not changed: {why}");
        assert!(notice.starts_with(&start), "{typed}: {notice}");
        assert!(c.app.warning.is_none(), "{typed}");
    }
    assert_eq!(sup.sidekick_model(), haiku());
    assert!(records(&fx, &c).is_empty());
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn managed_policy_keeps_the_sidekick_from_chat() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    c.app.ctl.as_mut().unwrap().fixed.sidekick = Some("managed policy".into());
    let why = "This chat keeps Haiku 5.5: managed policy sets it for this session.";
    for typed in ["/model sidekick luna", "/model fable+luna"] {
        c.send(typed);
        let notice = c.app.notice.clone().unwrap_or_default();
        assert!(notice.ends_with(why), "{notice}");
        assert!(c.app.warning.is_none() && waiting(&c).is_none());
    }
    c.send("/model sidekick");
    let screen = shown(&mut c);
    assert!(
        screen.contains(why) && !screen.contains("Space pick"),
        "{screen}"
    );
    press(&mut c, KeyCode::Esc);
    assert_eq!(sup.sidekick_model(), haiku());
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn save_writes_the_sidekick_now_in_use() {
    let fx = fixture();
    let (mut l, _sup) = launched(
        &fx,
        vec![],
        Arc::new(FakeProvider::default()),
        openai(vec![]),
    )
    .await;
    let saved = Arc::new(Mutex::new(Vec::new()));
    l.roles = Arc::new(TestRoles {
        saved: saved.clone(),
        ..Default::default()
    });
    let mut c = chat_sized(l, 80, 40);
    c.send("/model sidekick luna");
    confirm(&mut c);
    c.send("/model save");
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    let saved = saved.lock().unwrap().join("\n");
    assert!(saved.contains("openai:gpt-6-luna"), "{saved}");
    assert!(!saved.contains("haiku"), "{saved}");
    c.quit().await;
}

/// The change is made, its tasks cannot be moved, and no more is delegated.
#[tokio::test(flavor = "multi_thread")]
async fn a_supervisor_that_stops_in_the_change_says_what_did_change() {
    let fx = fixture();
    let (mut c, sup, _side) = busy(&fx, openai(vec![])).await;
    let path = fx.store.log_path(&c.id).with_file_name("journal.jsonl");
    c.send("/model fable+luna");
    question(&mut c);
    // A torn line makes the next write reopen the file, which it may not.
    use std::io::Write;
    let mut journal = fs::OpenOptions::new().append(true).open(&path).unwrap();
    journal.write_all(b"x").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.warning.is_none());
    assert_eq!(sup.sidekick_model(), luna());
    assert_eq!(waiting(&c), None);
    let text = said(&mut c);
    assert!(text.contains("sidekick: changed to openai:gpt-6-luna. Then the supervisor stopped ("));
    assert!(text.contains("nothing more is delegated in this session. No task was restarted."));
    assert!(text.contains("The lead did not change."), "{}", text.0);
    c.send("/model sidekick haiku");
    let notice = c.app.notice.clone().unwrap_or_default();
    assert!(notice.contains("the supervisor stopped ("), "{notice}");
    c.quit().await;
}

// ---- a pair ----

#[tokio::test(flavor = "multi_thread")]
async fn a_typed_pair_asks_once_and_changes_both() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    for typed in ["/model astra+luna", "/model astra + luna"] {
        c.send(typed);
        let asked = question(&mut c);
        for row in [
            "Change the lead to GPT-6.3 Astra?",
            "Sent to    OpenAI as well, from the next turn",
            "Change the sidekick to GPT-6 Luna?",
            "Sent to    OpenAI, using your API key",
            "esc change nothing",
        ] {
            assert!(asked.contains(row), "{asked}");
        }
        press(&mut c, KeyCode::Esc);
        assert_eq!((waiting(&c), sup.sidekick_model()), (None, haiku()));
    }
    c.send("/model astra+luna");
    confirm(&mut c);
    assert!(c.app.warning.is_none());
    assert_eq!(waiting(&c).as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(sup.sidekick_model(), luna());
    // The sidekick is tuned for the lead chosen with it, which does not lead yet.
    match records(&fx, &c).as_slice() {
        [LogEvent::ModelSwitch { profile, .. }] => {
            assert_eq!(profile.as_deref(), Some("gpt-6.3-astra+gpt-6-luna@1/max"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(profile_shown(&mut c), "claude-opus-5-5+gpt-6-luna@1/max");
    // Both are chosen already.
    c.send("/model astra+luna");
    assert!(c.app.warning.is_none());
    let text = said(&mut c);
    let already = "models: already openai:gpt-6.3-astra with the sidekick openai:gpt-6-luna";
    assert!(text.contains(already), "{}", text.0);
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pair_with_one_bad_name_changes_nothing() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    for typed in [
        "claude-unknown-9+luna",
        "fable+claude-unknown-9",
        "nowhere:x+luna",
        "fable+",
        "+luna",
        "none+luna",
        "fable+openrouter:openai/gpt-6-luna",
        "openrouter:openai/gpt-6-luna+luna",
    ] {
        c.send(&format!("/model {typed}"));
        let notice = c.app.notice.clone().unwrap_or_default();
        assert!(notice.starts_with("nothing changed: "), "{typed}: {notice}");
        assert!(c.app.warning.is_none(), "{typed}");
        assert_eq!((waiting(&c), sup.sidekick_model()), (None, haiku()));
    }
    assert!(records(&fx, &c).is_empty());
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pair_cancels_a_waiting_change_to_another_lead() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    c.send("/model fable");
    assert!(waiting(&c).is_some());
    c.send("/model opus+luna");
    // The lead in use is not asked about, but the sidekick is.
    let asked = question(&mut c);
    let cancels = "  Lead       stays on Opus 5.5; the change to Fable 5.2 is cancelled";
    assert!(asked.contains(cancels), "{asked}");
    assert!(!asked.contains("Change the lead"), "{asked}");
    press(&mut c, KeyCode::Esc);
    assert_eq!(waiting(&c).as_deref(), Some("claude-fable-5-2"));
    // No answer is taken where that row has no room.
    let squeezed = |text: &str| text.split_whitespace().collect::<String>();
    let mut hidden = 0;
    for width in [24, 40, 80] {
        for height in 2..=14 {
            c.term.backend_mut().resize(width, height);
            c.app.set_rows(height);
            c.send("/model opus+luna");
            c.app.pause();
            c.draw().unwrap();
            let live = c.live_region();
            let seen = squeezed(&live).contains(&squeezed(cancels));
            let drawn = c.app.warning.as_ref().unwrap().drawn;
            assert!(!drawn || seen, "{width}x{height}: {live}");
            hidden += u32::from(!drawn);
            press(&mut c, KeyCode::Esc);
        }
    }
    assert!((1..39).contains(&hidden), "{hidden}");
    c.term.backend_mut().resize(80, 40);
    c.app.set_rows(40);
    c.send("/model opus+luna");
    confirm(&mut c);
    assert_eq!(waiting(&c), None);
    assert_eq!(sup.sidekick_model(), luna());
    let text = said(&mut c);
    assert!(
        text.contains("the change to anthropic:claude-fable-5-2 is cancelled"),
        "{}",
        text.0
    );
    c.quit().await;
}

/// The question asked only about the sidekick, so nothing about the lead was answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_lead_dropped_under_a_question_that_cancels_it_leaves_the_sidekicks_part() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    c.send("/model fable");
    let to = c.app.ctl.as_ref().unwrap().waiting().unwrap();
    c.send("/model opus+luna");
    question(&mut c);
    let kept = c.app.ctl.as_ref().unwrap().model.clone();
    c.on_live(fusor_agent::LiveEvent::ModelSwitchDropped {
        to,
        kept,
        size: 9,
        limit: 1,
        why: fusor_agent::SwitchDrop::TooLarge,
    });
    let text = said(&mut c);
    assert!(text.contains("model: not changed to"), "{}", text.0);
    assert!(!text.contains("is in use now"), "{}", text.0);
    let asked = question(&mut c);
    assert!(
        asked.contains("Change the sidekick to GPT-6 Luna?"),
        "{asked}"
    );
    confirm(&mut c);
    assert_eq!(sup.sidekick_model(), luna());
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_sidekick_leaves_the_lead_and_says_so() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    c.send("/model astra+luna");
    question(&mut c);
    // The record of the change goes to the lead's log, which takes no more.
    use std::io::Write;
    let path = fx.store.log_path(&c.id);
    let mut log = fs::OpenOptions::new().append(true).open(&path).unwrap();
    log.write_all(b"x").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    press(&mut c, KeyCode::Enter);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!((waiting(&c), sup.sidekick_model()), (None, haiku()));
    let notice = c.app.notice.clone().unwrap_or_default();
    assert!(
        notice.starts_with("sidekick not changed: writing the change")
            && notice.ends_with(". The lead did not change."),
        "{notice}"
    );
    c.quit().await;
}

/// The last profile `/status` gave.
fn profile_shown(c: &mut TestChat) -> String {
    let text = c.report("/status");
    let (_, profile) = text.rsplit_once("Profile ").unwrap();
    profile.to_owned()
}

/// A question about the critic alone says too that the change of lead is cancelled.
#[tokio::test(flavor = "multi_thread")]
async fn a_critic_question_says_that_it_cancels_a_waiting_lead() {
    let fx = fixture();
    let (mut c, _sup) = idle_chat(&fx).await;
    c.send("/model fable");
    c.send("/model");
    pick(&mut c, "Opus 5.5");
    press(&mut c, KeyCode::Tab);
    press(&mut c, KeyCode::Tab);
    pick(&mut c, "GPT-6.3 Astra");
    press(&mut c, KeyCode::Enter);
    let asked = question(&mut c);
    assert!(asked.starts_with("Change the critic to GPT-6.3 Astra?"));
    let cancels = "  Lead       stays on Opus 5.5; the change to Fable 5.2 is cancelled";
    assert!(asked.contains(cancels), "{asked}");
    confirm(&mut c);
    assert_eq!(waiting(&c), None);
    c.quit().await;
}

/// A lead that never leads names no profile, on screen or in a record.
#[tokio::test(flavor = "multi_thread")]
async fn the_profile_is_the_one_of_the_models_in_use() {
    let fx = fixture();
    let lead = vec![end("hello")];
    let side = Arc::new(FakeProvider::default());
    let (mut c, _sup) = opened(&fx, lead, side, openai(vec![])).await;
    c.send("/model astra");
    confirm(&mut c);
    c.send("/model sidekick luna");
    confirm(&mut c);
    let with_opus = "claude-opus-5-5+gpt-6-luna@1/max";
    assert_eq!(profile_shown(&mut c), with_opus);
    c.send("/model opus");
    assert_eq!(waiting(&c), None);
    assert_eq!(profile_shown(&mut c), with_opus);

    c.send("/model fable");
    c.send("hi");
    c.pump_until(|c| has(&c.committed(), "hello") && !c.app.busy)
        .await;
    match records(&fx, &c).as_slice() {
        [
            _,
            LogEvent::ModelSwitch {
                role: AgentRole::Lead,
                profile,
                ..
            },
        ] => assert_eq!(
            profile.as_deref(),
            Some("claude-fable-5-2+gpt-6-luna@1/max")
        ),
        other => panic!("{other:?}"),
    }
    assert_eq!(profile_shown(&mut c), "claude-fable-5-2+gpt-6-luna@1/max");
    c.quit().await;
}

/// Managed policy refuses a change of its role, and a pair that names the model already in
/// that role changes only the other.
#[tokio::test(flavor = "multi_thread")]
async fn a_pair_that_names_the_fixed_model_changes_the_other_role() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    c.app.ctl.as_mut().unwrap().fixed.lead = Some("managed policy".into());
    for typed in ["fable+luna", "fable+haiku"] {
        c.send(&format!("/model {typed}"));
        let why = "nothing changed: the lead stays: managed policy sets it for this session";
        assert_eq!(c.app.notice.as_deref(), Some(why), "{typed}");
        assert!(c.app.warning.is_none() && waiting(&c).is_none());
    }
    c.send("/model opus+luna");
    confirm(&mut c);
    assert_eq!(sup.sidekick_model(), luna());
    assert_eq!(c.app.notice, None);

    let ctl = c.app.ctl.as_mut().unwrap();
    ctl.fixed.lead = None;
    ctl.fixed.sidekick = Some("managed policy".into());
    c.send("/model fable+luna");
    assert_eq!(c.app.notice, None);
    assert_eq!(waiting(&c).as_deref(), Some("claude-fable-5-2"));
    c.quit().await;
}

/// Each refusal of a question about several roles accounts for every one of them.
#[tokio::test(flavor = "multi_thread")]
async fn a_refusal_accounts_for_every_role_in_the_question() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    // The session leads with Opus, whatever the chat believes, so it refuses this critic
    // after the sidekick has changed.
    c.app.ctl.as_mut().unwrap().model = model(Anthropic, "claude-fable-5-2");
    c.send("/model");
    pick(&mut c, "GPT-6.3 Astra");
    press(&mut c, KeyCode::Tab);
    pick(&mut c, "GPT-6 Luna");
    press(&mut c, KeyCode::Tab);
    pick(&mut c, "Opus 5.5");
    press(&mut c, KeyCode::Enter);
    confirm(&mut c);
    assert_eq!(sup.sidekick_model(), luna());
    assert_eq!(waiting(&c), None);
    let refused = c.app.notice.clone().unwrap_or_default();
    assert!(
        refused.starts_with("critic not changed: Opus 5.5 is the lead")
            && refused
                .ends_with(". The sidekick did change, to GPT-6 Luna. The lead did not change."),
        "{refused}"
    );

    c.send("/model astra+haiku");
    question(&mut c);
    sup.stop_for_tests("journal failed");
    press(&mut c, KeyCode::Enter);
    let notice = c.app.notice.clone().unwrap_or_default();
    assert!(
        notice.starts_with("sidekick not changed: ")
            && notice.ends_with(". The lead did not change."),
        "{notice}"
    );
    assert_eq!(waiting(&c), None);
    c.quit().await;
}

/// The lead's stop leaves a sidekick off the plan working, so nothing advises changing it.
#[tokio::test(flavor = "multi_thread")]
async fn a_plan_stop_of_the_lead_names_only_a_sidekick_on_the_plan() {
    use crate::plan_prompt::Raised;
    use fusor_protocol::journal::PlanCause::PlanLimit;

    let fx = fixture();
    let (mut c, _sup) = idle_chat(&fx).await;
    let ctl = c.app.ctl.as_mut().unwrap();
    ctl.providers.openai_label = crate::OpenAiLabel::Plan;
    ctl.model = model(OpenAi, "gpt-6.3-astra");
    let advice = "/model sidekick NAME";
    let lead = "type /model NAME for another lead";
    c.app.plan_note(Raised::New(PlanLimit, true, None));
    let text = said(&mut c);
    assert!(text.contains(lead) && !text.contains(advice), "{}", text.0);

    c.send("/model sidekick luna");
    confirm(&mut c);
    c.app.plan_note(Raised::New(PlanLimit, true, None));
    assert!(said(&mut c).contains(advice));
    c.quit().await;
}

/// A narrow window wraps both destinations and the tasks over more rows than one role needs.
#[tokio::test(flavor = "multi_thread")]
async fn a_typed_pair_can_be_answered_in_a_narrow_window() {
    let fx = fixture();
    let away = openai((0..9).map(|_| end("noted")).collect());
    let (mut c, sup, _side) = busy(&fx, away).await;
    c.term.backend_mut().resize(40, 50);
    c.app.set_rows(50);
    c.send("/model astra+luna");
    let asked = question(&mut c);
    assert!(!asked.contains("too small"), "{asked}");
    press(&mut c, KeyCode::Enter);
    assert_eq!(sup.sidekick_model(), luna());
    until_led_by(&mut c, "gpt-6.3-astra").await;
    c.quit().await;
}

const THREE_ROLES: &str = "\
Change the lead to GPT-6.3 Astra?
  Estimate   under $0.01 at this size; more if this turn adds to it
  Sent to    OpenAI as well, from the next turn
Change the sidekick to GPT-6 Luna?
  Sent to    OpenAI, using your API key: new task briefs and the files they name
  Tasks      1 in progress finishes on Haiku 5.5 · 1 paused restarts on GPT-6
             Luna
Change the critic to Fable 5.2?
  Sent to    Anthropic, using your API key
  It sees    your goal, the redacted changes with surrounding code, commands
             with their results, including text from files they read, and the
             draft answer
  (shown in full above)
enter change · c compact first, then change · esc change nothing";

/// Picks one model in each column and gives them all with Enter.
fn pick_three(c: &mut TestChat) {
    c.send("/model");
    pick(c, "GPT-6.3 Astra");
    press(c, KeyCode::Tab);
    pick(c, "GPT-6 Luna");
    press(c, KeyCode::Tab);
    pick(c, "Fable 5.2");
    press(c, KeyCode::Enter);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_question_holds_a_lead_a_sidekick_and_a_critic() {
    let fx = fixture();
    // The lead's turns after the change take from it too.
    let away = openai((0..9).map(|_| end("noted")).collect());
    let (mut c, sup, _side) = busy(&fx, away).await;
    pick_three(&mut c);
    assert_eq!(question(&mut c), THREE_ROLES);
    press(&mut c, KeyCode::Esc);
    let ctl = c.app.ctl.as_ref().unwrap();
    assert!(ctl.waiting().is_none() && ctl.critic_switch.model().is_none());
    assert_eq!(sup.sidekick_model(), haiku());

    // The picks are still there to give again.
    assert!(c.app.warning.is_none() && c.app.picker.is_some());
    press(&mut c, KeyCode::Enter);
    confirm(&mut c);
    assert!(c.app.warning.is_none() && c.app.picker.is_none());
    let ctl = c.app.ctl.as_ref().unwrap();
    assert_eq!(ctl.critic_switch.model().unwrap().model, "claude-fable-5-2");
    assert_eq!(sup.sidekick_model(), luna());
    until_led_by(&mut c, "gpt-6.3-astra").await;
    c.quit().await;
}

/// The question can be answered only where it names each new destination and what happens
/// to the tasks.
#[tokio::test(flavor = "multi_thread")]
async fn a_small_window_never_takes_an_answer_to_a_question_it_hides() {
    let needed = [
        "Change the sidekick to GPT-6 Luna?",
        "OpenAI, using your API key: new task briefs and the files they name",
        "1 in progress finishes on Haiku 5.5 · 1 paused restarts on GPT-6 Luna",
    ];
    let fx = fixture();
    let (mut c, sup, _side) = busy(&fx, openai(vec![])).await;
    let mut answerable = 0;
    for width in [24, 40, 60, 80, 100] {
        for height in 2..=20 {
            c.app.warning = None;
            c.term.backend_mut().resize(width, height);
            c.app.set_rows(height);
            c.send("/model sidekick luna");
            c.app.pause();
            c.draw().unwrap();
            let live: String = c.live_region().split_whitespace().collect();
            let seen = needed.iter().all(|text| {
                let text: String = text.split_whitespace().collect();
                live.contains(&text)
            });
            let drawn = c.app.warning.as_ref().unwrap().drawn;
            assert!(!drawn || seen, "{width}x{height}: {live}");
            answerable += u32::from(drawn);
            if !drawn {
                press(&mut c, KeyCode::Enter);
                assert_eq!(sup.sidekick_model(), haiku(), "{width}x{height}");
            }
        }
    }
    assert!(answerable > 20, "{answerable}");
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

/// The plan's stop is over once the sidekick has left the plan, and back with it.
#[cfg(debug_assertions)]
#[tokio::test(flavor = "multi_thread")]
async fn a_sidekick_off_a_stopped_plan_opens_delegation_again() {
    let fx = fixture();
    let mut lead = delegate(&brief(TaskKind::Query, "first", &[]));
    lead.extend((0..6).map(|_| end("noted")));
    let plan = FakeProvider::new(vec![crate::tests::limit()]);
    let plan = Arc::new(plan.with_id(OpenAi).on_plan());
    let side = Arc::new(FakeProvider::new(vec![call(
        "k1",
        "Report",
        report("found"),
    )]));
    let (mut l, sup) = launched(&fx, lead, side.clone(), plan.clone()).await;
    l.plan_hooks = Some(crate::PlanHooks::new(Arc::new(|| None), None));
    l.providers.openai_label = crate::OpenAiLabel::Plan;
    let mut c = chat_sized(l, 80, 40);
    c.send("/model sidekick luna");
    assert!(question(&mut c).contains("OpenAI, using your ChatGPT plan"));
    confirm(&mut c);
    c.send("look");
    c.pump_until(|c| c.app.plan_prompt.row().is_some() && !c.app.busy)
        .await;
    assert!(said(&mut c).contains("type /model sidekick NAME."));
    assert!(!sup.accepting_tasks() && !c.app.status.delegating);
    let status = c.report("/status");
    assert!(
        status.contains("Delegation Off ChatGPT plan limit reached"),
        "{status}"
    );

    // The task that the plan stopped goes on with the one chosen now.
    c.send("/model sidekick haiku");
    assert!(question(&mut c).contains("1 paused restarts on Haiku 5.5"));
    confirm(&mut c);
    assert!(sup.accepting_tasks() && c.app.status.delegating);
    assert!(c.app.plan_prompt.row().is_none());
    let text = c.report("/status");
    assert!(text.contains("ChatGPT plan limit reached"), "{text}");
    assert!(text.contains("the sidekick has left the plan"), "{text}");
    c.pump_until(|_| side.requests().len() == 1).await;
    c.pump_until(|c| panel_row(c, "t1").is_none_or(|r| r.contains("delivered")) && !c.app.busy)
        .await;

    // None closes delegation in its own right. The old stop still applies to Luna.
    c.send("/model sidekick none");
    assert_eq!(sup.sidekick(), None);
    let status = c.report("/status");
    assert!(
        said(&mut c).contains(NONE_SAID) && status.contains(NONE_STATUS),
        "{status}"
    );
    c.send("/model sidekick haiku");
    assert!(sup.accepting_tasks() && c.app.status.delegating);

    c.send("/model sidekick luna");
    let asked = question(&mut c);
    let when = "until then new tasks are refused";
    assert!(asked.contains(when), "{asked}");
    confirm(&mut c);
    assert!(!sup.accepting_tasks() && !c.app.status.delegating);
    assert!(c.app.plan_prompt.row().is_some());
    let text = said(&mut c);
    let refused = "New tasks are refused until your ChatGPT plan has usage again.";
    assert!(text.contains(refused), "{}", text.0);
    assert_eq!(plan.requests().len(), 1);
    c.quit().await;
}

const NONE_SAID: &str = "sidekick: None. The lead does the work itself, and new tasks are refused \
                         until you pick a sidekick.";
const NONE_STATUS: &str = "Delegation Off you chose no sidekick. /model sidekick NAME chooses one";

#[tokio::test(flavor = "multi_thread")]
async fn a_change_of_sidekick_does_not_fix_a_failed_policy_reload() {
    let fx = fixture();
    let settings = fx.home.join("settings.json");
    fs::write(&settings, "{}").unwrap();
    let provider = Arc::new(FakeProvider::default());
    let (mut l, sup) = delegating_with(&fx, provider.clone(), provider, None, None, |d| {
        d.settings_flag = Some(settings.clone());
        let path = settings.clone();
        let policy = d.base_policy.clone();
        d.reload_policy = Arc::new(move || {
            serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap())
                .map(|_| policy.clone())
                .map_err(|e| e.to_string())
        });
    })
    .await;
    l.providers.add_fake(l.deps.provider.clone());
    let inbox = l.deps.inbox.clone().unwrap();
    let mut c = chat_sized(l, 80, 40);
    assert!(sup.accepting_tasks());
    fs::write(&settings, "{").unwrap();
    inbox.at_safe_point().await;
    c.poll_tasks();
    let blocked = |c: &mut TestChat| {
        assert!(!sup.accepting_tasks() && !c.app.status.delegating);
        let status = c.report("/status");
        let reason = "Delegation Off policy reload failed. Check your settings files";
        assert!(status.contains(reason), "{status}");
        assert!(!status.contains("turns it on"), "{status}");
    };
    blocked(&mut c);
    c.send("/model sidekick none");
    assert_eq!(sup.sidekick(), None);
    blocked(&mut c);
    c.send("/model sidekick haiku");
    assert_eq!(sup.sidekick(), Some(haiku()));
    blocked(&mut c);
    let text = said(&mut c);
    assert!(!text.contains("The lead can delegate again."));
    assert!(!text.contains(NONE_SAID));
    assert_eq!(text.times("Delegation off · policy reload failed"), 2);

    fs::write(&settings, "{}").unwrap();
    inbox.at_safe_point().await;
    c.poll_tasks();
    assert!(sup.accepting_tasks() && c.app.status.delegating);
    assert!(c.report("/status").contains("Delegation On"));
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn none_works_alone_until_a_sidekick_is_picked() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    // Picked on the screen, it asks nothing: no code goes anywhere new.
    c.send("/model sidekick");
    pick(&mut c, "None");
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none() && c.app.warning.is_none());
    assert_eq!(sup.sidekick(), None);
    assert!(said(&mut c).contains(NONE_SAID));
    assert!(matches!(
        records(&fx, &c).as_slice(),
        [LogEvent::RoleDisabled {
            role: AgentRole::Sidekick,
            from: Some(from),
            unavailable: false,
            at_start: false,
        }] if *from == haiku()
    ));
    let line = c.app.status_line();
    assert!(line.ends_with("No sidekick"), "{line}");
    assert!(!line.contains("Sidekick "), "{line}");

    let status = c.report("/status");
    assert!(status.contains("Profile alone"), "{status}");
    assert!(status.contains("Sidekick None session"), "{status}");
    assert!(status.contains(NONE_STATUS), "{status}");
    assert!(!status.to_lowercase().contains("haiku"), "{status}");
    let cost = c.cost_report().await;
    assert!(cost.contains("Sidekick None Critic None"), "{cost}");
    assert!(!cost.contains("Haiku"), "{cost}");
    c.send("/model sidekick none");
    assert!(said(&mut c).contains("sidekick: already None"));
    assert_eq!(records(&fx, &c).len(), 1);

    // The screen marks it, and any row can take its place.
    c.send("/model sidekick");
    let screen = c.live_region();
    assert!(screen.contains("❯✓ None"), "{screen}");
    pick(&mut c, "GPT-6 Luna");
    assert!(c.live_region().contains("new destination"));
    press(&mut c, KeyCode::Enter);
    let asked = question(&mut c);
    assert_eq!(
        asked,
        "\
Change the sidekick to GPT-6 Luna?
  Sent to    OpenAI, using your API key: new task briefs and the files they name
  When       from the next attempt
Enter change · Esc keep None"
    );
    press(&mut c, KeyCode::Esc);
    c.app.pause();
    press(&mut c, KeyCode::Esc);
    assert_eq!(sup.sidekick(), None);

    // The one there was before, at the lead's destination, needs no answer.
    c.send("/model sidekick haiku");
    assert!(c.app.warning.is_none());
    assert_eq!(sup.sidekick(), Some(haiku()));
    let back = "sidekick: anthropic:claude-haiku-5-5. The lead can delegate again.";
    assert!(said(&mut c).contains(back));
    assert!(c.app.status.delegating);
    c.quit().await;
}

/// A sidekick that ran away from the lead before None is asked about again after it.
#[tokio::test(flavor = "multi_thread")]
async fn after_none_the_leads_destination_decides_what_is_asked() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    c.send("/model sidekick luna");
    confirm(&mut c);
    c.send("/model sidekick none");
    c.send("/model sidekick luna");
    assert!(question(&mut c).ends_with("Esc keep None"));
    confirm(&mut c);
    assert_eq!(sup.sidekick(), Some(luna()));
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn none_waits_until_no_task_is_unfinished() {
    let fx = fixture();
    let (mut c, sup, _side) = busy(&fx, openai(vec![])).await;
    let why = "t1 (running, paused: out of credits) and t2 (running) are not finished. Ask the \
               lead to finish or cancel them, then choose None.";
    c.send("/model sidekick none");
    assert_eq!(c.app.notice, Some(format!("sidekick not changed: {why}")));
    c.send("/model fable+none");
    assert_eq!(c.app.notice, Some(format!("nothing changed: {why}")));
    assert!(waiting(&c).is_none());

    c.send("/model sidekick");
    for _ in 0..4 {
        press(&mut c, KeyCode::Down);
    }
    let screen = c.live_region();
    assert!(screen.contains("❯  None           busy"), "{screen}");
    let squeezed: String = screen.split_whitespace().collect();
    assert!(squeezed.contains(&why.split_whitespace().collect::<String>()));
    press(&mut c, KeyCode::Char(' '));
    assert!(!c.live_region().contains("✓ None  "), "{screen}");
    press(&mut c, KeyCode::Esc);
    assert_eq!(sup.sidekick(), Some(haiku()));
    assert!(records(&fx, &c).is_empty());
    c.quit().await;
}

/// `/model A+none`, with a lead that asks nothing and one that does.
#[tokio::test(flavor = "multi_thread")]
async fn a_pair_can_leave_the_lead_alone() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    c.send("/model luna+none");
    let asked = question(&mut c);
    assert!(asked.contains("Turn the sidekick off?"), "{asked}");
    assert!(asked.ends_with("esc change nothing"), "{asked}");
    press(&mut c, KeyCode::Esc);
    assert_eq!((waiting(&c), sup.sidekick()), (None, Some(haiku())));

    c.send("/model luna+none");
    confirm(&mut c);
    assert_eq!(waiting(&c).as_deref(), Some("gpt-6-luna"));
    assert_eq!(sup.sidekick(), None);
    c.send("/model luna+none");
    let already = "models: already openai:gpt-6-luna with no sidekick";
    assert!(said(&mut c).contains(already));
    // The lead in use is what code goes to now, so its destination asks nothing.
    c.send("/model fable+haiku");
    assert!(c.app.warning.is_none(), "{}", question(&mut c));
    assert_eq!(waiting(&c).as_deref(), Some("claude-fable-5-2"));
    assert_eq!(sup.sidekick(), Some(haiku()));
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_effort_chosen_with_none_is_the_leads_and_a_later_sidekick_takes_it() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    let before = sup.sidekick_effort();
    assert_ne!(before, Effort::Low);
    c.send("/model sidekick none");
    c.send("/effort low");
    let text = said(&mut c);
    assert!(
        text.contains("effort: low from the lead's next request."),
        "{}",
        text.0
    );
    assert_eq!(sup.sidekick_effort(), before);
    c.send("/model sidekick haiku");
    assert_eq!(sup.sidekick_effort(), Effort::Low);
    c.quit().await;
}

/// A resume with `--sidekick-model haiku` of a session whose last choice was None. The flag
/// holds for that launch only, until the person picks Haiku.
#[tokio::test(flavor = "multi_thread")]
async fn picking_the_sidekick_in_use_keeps_it_for_a_resume() {
    const ALREADY: &str = "sidekick: already anthropic:claude-haiku-5-5";
    const KEPT: &str = "A resume of this session now starts on the sidekick \
                        anthropic:claude-haiku-5-5.";
    for how in ["typed", "screen", "pair", "question"] {
        let fx = fixture();
        let (mut c, sup) = idle_chat(&fx).await;
        c.send("/model sidekick none");
        let id = c.quit().await.id;
        drop(sup);
        wait_until("the lock is free", || !fx.store.is_live(&id).unwrap()).await;
        let side = Arc::new(FakeProvider::default());
        let (mut l, sup) = launched_on(&fx, vec![], side, openai(vec![]), Some(id)).await;
        l.resume = Some(crate::Resumed::default());
        l.first_run.sidekick_source = Some("--sidekick-model".into());
        let mut c = chat_sized(l, 80, 40);
        assert_eq!(sup.sidekick(), Some(haiku()), "{how}");
        assert!(
            c.report("/status")
                .contains("Anthropic API key, set by --sidekick-model")
        );
        match how {
            "typed" => c.send("/model sidekick haiku"),
            "screen" => {
                c.send("/model sidekick");
                pick(&mut c, "Haiku 5.5");
                press(&mut c, KeyCode::Enter);
                assert!(c.app.picker.is_none());
            }
            "pair" => c.send("/model opus+haiku"),
            _ => {
                // One answer decides, so Esc records nothing.
                c.send("/model luna+haiku");
                question(&mut c);
                press(&mut c, KeyCode::Esc);
                assert_eq!(records(&fx, &c).len(), 1);
                c.send("/model luna+haiku");
                confirm(&mut c);
            }
        }
        assert!(c.app.warning.is_none(), "{how}");
        let text = said(&mut c);
        assert_eq!(text.times(KEPT), 1, "{how}: {}", text.0);
        let alone = usize::from(matches!(how, "typed" | "screen"));
        assert_eq!(text.times(ALREADY), alone, "{how}: {}", text.0);
        assert!(!text.contains("The lead can delegate again."), "{how}");
        let status = c.report("/status");
        assert!(
            status.contains(
                "Sidekick Haiku 5.5 medium effort Anthropic API key, set in this session"
            ),
            "{how}: {status}"
        );
        assert!(!status.contains("--sidekick-model"), "{how}: {status}");
        let made = records(&fx, &c);
        assert!(
            matches!(&made[1..], [LogEvent::ModelSwitch {
                role: AgentRole::Sidekick, from: None, to, ..
            }] if *to == haiku()),
            "{how}: {made:?}"
        );
        // It is the session's own choice now, so picking it once more changes nothing.
        c.send("/model sidekick haiku");
        let text = said(&mut c);
        assert_eq!((text.times(ALREADY), text.times(KEPT)), (alone + 1, 1));
        assert_eq!(records(&fx, &c).len(), 2);
        c.quit().await;
    }
}

/// None is saved where a person chose it, in this chat or in the one it resumes. A chat that
/// is solo for another reason leaves the saved sidekick alone.
#[tokio::test(flavor = "multi_thread")]
async fn save_writes_none_only_when_a_person_chose_it() {
    let saved_by = async |c: &mut TestChat, saved: &Arc<Mutex<Vec<String>>>| {
        c.send("/model save");
        c.app.pause();
        press(c, KeyCode::Enter);
        std::mem::take(&mut *saved.lock().unwrap()).join("\n")
    };
    let roles = |saved: &Arc<Mutex<Vec<String>>>| {
        Arc::new(TestRoles {
            saved: saved.clone(),
            ..Default::default()
        })
    };
    // The line is wider than the chat.
    let unwrapped = |c: &mut TestChat| {
        let text = c.committed().join(" ");
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let fx = fixture();
    let saved = Arc::new(Mutex::new(Vec::new()));
    let side = Arc::new(FakeProvider::default());
    let (mut l, _sup) = launched(&fx, vec![], side, openai(vec![])).await;
    l.roles = roles(&saved);
    let mut c = chat_sized(l, 80, 40);
    c.send("/model sidekick none");
    let text = saved_by(&mut c, &saved).await;
    assert!(text.contains("/ Some(\"none\") /"), "{text}");
    c.send("/model sidekick haiku");
    let text = saved_by(&mut c, &saved).await;
    assert!(text.contains("claude-haiku-5-5"), "{text}");
    c.quit().await;

    for none_chosen in [false, true] {
        let e = crate::tests::env();
        let mut l = crate::tests::launch(&e, Arc::new(FakeProvider::default()), None);
        l.roles = roles(&saved);
        l.delegation_off = Some("--no-delegate".into());
        l.none_chosen = none_chosen;
        let mut c = chat_sized(l, 80, 40);
        let text = saved_by(&mut c, &saved).await;
        let expected = if none_chosen {
            "/ Some(\"none\") /"
        } else {
            "/ None /"
        };
        assert!(text.contains(expected), "{none_chosen}: {text}");
        let line =
            "The sidekick setting stays as it is. To save None, first type /model sidekick none.";
        let said = unwrapped(&mut c);
        assert_eq!(said.contains(line), !none_chosen, "{said}");
        // The line is right about how.
        c.send("/model sidekick none");
        let text = saved_by(&mut c, &saved).await;
        assert!(text.contains("/ Some(\"none\") /"), "{text}");
        let said = unwrapped(&mut c);
        assert_eq!(said.matches(line).count(), usize::from(!none_chosen));
        c.quit().await;
    }
    // Managed policy sets it in every chat.
    let e = crate::tests::env();
    let mut l = crate::tests::launch(&e, Arc::new(FakeProvider::default()), None);
    l.roles = roles(&saved);
    l.fixed.sidekick = Some("managed-settings.json".into());
    let mut c = chat_sized(l, 80, 40);
    saved_by(&mut c, &saved).await;
    assert!(!unwrapped(&mut c).contains("The sidekick setting"));
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn status_sources_follow_a_confirmed_sidekick_and_none() {
    let fx = fixture();
    let (mut l, sup) = launched(
        &fx,
        vec![],
        Arc::new(FakeProvider::default()),
        openai(vec![]),
    )
    .await;
    l.first_run.sidekick_source = Some("--sidekick-model".into());
    let mut c = chat_sized(l, 80, 40);
    c.send("/model sidekick luna");
    assert_eq!(
        c.app.ctl.as_ref().unwrap().sidekick_source.as_deref(),
        Some("--sidekick-model")
    );
    confirm(&mut c);
    assert_eq!(sup.sidekick(), Some(luna()));
    assert_eq!(
        c.app.ctl.as_ref().unwrap().sidekick_source.as_deref(),
        Some("session")
    );
    c.send("/model sidekick none");
    assert_eq!(sup.sidekick(), None);
    assert_eq!(
        c.app.ctl.as_ref().unwrap().sidekick_source.as_deref(),
        Some("session")
    );
    c.quit().await;
}
