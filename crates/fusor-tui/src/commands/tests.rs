//! The status line and the slash commands, driven by keys.

use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{
    ContextReading, EffortSwitch, FakeProvider, LiveEvent, ScriptedTurn, SpendMeter, SwitchDrop,
};
use fusor_policy::PermissionMode;
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::{
    ContentBlock, Effort, ErrorClass, LogEvent, Message, ModelRef, ProviderId, Role, StopReason,
    Usage,
};
use fusor_provider::ProviderError;
use fusor_store::SessionId;
use ratatui::backend::TestBackend;
use serde_json::json;
use tokio::sync::mpsc;

use crate::app::App;
use crate::chat_inbox::{Steering, UserInput};
use crate::editor::History;
use crate::status::Status;
use crate::tests::{Env, chat, end, env, has, launch, run_to_end, text, turn, wait_until};
use crate::transcript::Row;
use crate::{Chat, TuiLaunch};

const OTHER: &str = "claude-sonnet-5-5";
const FIRST: &str = "claude-opus-5-5";
const OPUS: &str = "Opus 5.5";
const SONNET: &str = "Sonnet 5.5";
const HAIKU: &str = "Haiku 5.5";

/// An app with no session behind it, and the receiver of what it sends.
fn app(status: Status) -> (App, mpsc::UnboundedReceiver<UserInput>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let app = App::new(
        status,
        None,
        tx,
        std::env::temp_dir(),
        Arc::new(Steering::default()),
        Arc::new(fusor_agent::TurnInterrupt::new()),
        History::load(None),
    );
    (app, rx)
}

fn key(app: &mut App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn type_into(app: &mut App, s: &str) {
    for c in s.chars() {
        key(app, KeyCode::Char(c));
    }
}

fn texts(rows: &[Row]) -> Vec<String> {
    rows.iter().map(|r| r.text.clone()).collect()
}

impl crate::LeadProviders {
    /// Return the script for its provider, keeping the launch refusal for the others.
    pub(crate) fn add_fake(&mut self, fake: Arc<dyn fusor_provider::Provider>) {
        let previous = self.build.clone();
        self.build = Arc::new(move |id| {
            if id == fake.id() {
                Ok(fake.clone())
            } else {
                previous(id)
            }
        });
    }
}

/// A launch whose prices also hold [`OTHER`].
fn launch_with_other(e: &Env, fake: Arc<FakeProvider>) -> TuiLaunch {
    let mut l = launch(e, fake, None);
    l.providers.add_fake(l.deps.provider.clone());
    let price = l.deps.prices.models.values().next().unwrap().clone();
    l.deps.prices.models.insert(OTHER.into(), price);
    l
}

fn models(fake: &FakeProvider) -> Vec<String> {
    fake.requests().into_iter().map(|r| r.model).collect()
}

fn anthropic(name: &str) -> ModelRef {
    ModelRef {
        provider: ProviderId::Anthropic,
        model: name.into(),
    }
}

fn switched(from: &str, to: &str, undone: bool) -> LiveEvent {
    LiveEvent::ModelSwitched {
        from: anthropic(from),
        to: anthropic(to),
        undone: undone.then_some(ErrorClass::ContextOverflow),
    }
}

/// Waits until the session has made `n` requests, with their events still in the channel.
async fn requests_made(fake: &FakeProvider, n: usize) {
    wait_until("provider requests", || fake.requests().len() >= n).await;
}

#[test]
fn a_key_sessions_spend_text_is_unchanged() {
    let meter = Arc::new(SpendMeter::new(None, None));
    let status = Status {
        meter: Some(meter.clone()),
        ..Status::default()
    };
    assert_eq!(status.spend(), "$0.00");
    meter.charge("0.25".parse().unwrap());
    assert_eq!(status.spend(), "$0.25");
}

#[test]
fn status_rows_keep_mode_and_spend_and_leave_unavailable_features_to_status() {
    let meter = Arc::new(SpendMeter::new(None, None));
    meter.charge("0.5".parse().unwrap());
    let mut status = Status {
        model: "claude-opus-5-5".into(),
        effort: Some(EffortSwitch::new(Effort::Medium)),
        window: Some(1_000),
        context: Some(ContextReading {
            tokens: 250,
            estimated: false,
        }),
        meter: Some(meter),
        mode: PermissionMode::AcceptEdits,
        delegating: true,
    };
    let (a, _rx) = app(status.clone());
    let line = a.status_line();
    for part in [
        "claude-opus-5-5",
        "medium effort",
        "25% context",
        "$0.50",
        "Accept edits mode",
        "Sidekick on",
    ] {
        assert!(line.contains(part), "{part}: {line}");
    }
    assert!(
        !line.contains("Auto reviewer") && !line.contains("Sandbox"),
        "{line}"
    );
    // `auto` has no reviewer in this build (Ruling T1).
    status.mode = PermissionMode::Auto;
    status.delegating = false;
    let (a, _rx) = app(status);
    let line = a.status_line();
    assert!(
        !line.contains("Auto reviewer") && !line.contains("Sandbox"),
        "{line}"
    );
    assert!(
        line.contains("No sidekick") && line.contains("Auto mode"),
        "{line}"
    );
    // At 80 columns all the facts fit on two rows.
    let rows = a.status_rows(80);
    assert!(
        rows.len() > 1 && rows.iter().all(|r| r.chars().count() <= 80),
        "{rows:?}"
    );
    assert!(rows[0].ends_with("25% context · $0.50") && rows[1].ends_with("No sidekick"));
}

#[tokio::test]
async fn the_status_line_shows_the_models_name_and_status_keeps_the_reference() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    let line = c.app.status_line();
    assert!(line.contains(OPUS) && !line.contains(FIRST), "{line}");
    c.send("/status");
    let screen = c.screen();
    assert!(
        screen.contains(&format!("Lead           {OPUS}  medium effort"))
            && screen.contains(&format!("Anthropic      the lead  {FIRST}")),
        "{screen}"
    );
    c.quit().await;
}

#[tokio::test]
async fn the_status_line_shows_the_id_of_a_model_with_no_name() {
    const UNKNOWN: &str = "claude-unknown-9";
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    l.cfg.model = anthropic(UNKNOWN);
    let price = l.deps.prices.models.remove(FIRST).unwrap();
    l.deps.prices.models.insert(UNKNOWN.into(), price);
    let c = chat(l);
    let line = c.app.status_line();
    assert!(line.contains(UNKNOWN), "{line}");
    c.quit().await;
}

#[tokio::test]
async fn typed_model_uses_launch_aliases_including_best_and_leaves_ids_alone() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        end("one"),
        end("two"),
        end("three"),
    ]));
    let mut l = launch_with_other(&e, fake.clone());
    l.model_aliases
        .insert("ANTHROPIC_DEFAULT_OPUS_MODEL".into(), OTHER.into());
    let mut c = chat(l);
    for name in ["best", FIRST, "opus"] {
        c.send(&format!("/model {name}"));
        c.send("hello");
        c.idle().await;
    }
    assert_eq!(models(&fake), [OTHER, FIRST, OTHER]);
    c.quit().await;
}

#[tokio::test]
async fn model_switch_applies_to_the_next_request() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one"), end("two")]));
    let mut c = chat(launch_with_other(&e, fake.clone()));
    c.send("first");
    c.idle().await;
    c.send(&format!("/model {OTHER}"));
    let screen = c.screen();
    assert!(
        screen.contains(&format!("model: anthropic:{OTHER} from the next request.")),
        "{screen}"
    );
    assert!(
        screen.replace("\n  ", " ").contains(
            "It may have nothing cached here, so its first request may re-read the whole \
             conversation."
        ),
        "{screen}"
    );
    let live = c.live_region();
    assert!(
        live.contains(OPUS) && live.contains(&format!("Next lead {SONNET} next request")),
        "{live}"
    );
    // Nothing was sent for the command.
    assert_eq!(fake.requests().len(), 1);
    c.send("second");
    c.idle().await;
    assert_eq!(models(&fake), [FIRST, OTHER]);
    let live = c.live_region();
    assert!(
        live.contains(SONNET) && !live.contains("next request"),
        "{live}"
    );
    let log = e.store.read_log(&c.id).unwrap();
    assert!(log.iter().any(|r| matches!(
        &r.event,
        LogEvent::ModelSwitch {
            profile: Some(profile), fusion: None, estimate_usd: None, confirmed: false, ..
        } if profile == "generic@2/standard"
    )));
    c.quit().await;
}

#[tokio::test]
async fn the_status_line_shows_a_waiting_change_until_its_request() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let mut l = launch_with_other(&e, fake);
    l.deps.prices.models.get_mut(OTHER).unwrap().context_window = Some(500_000);
    let mut c = chat(l);
    c.send(&format!("/model {OTHER}"));
    let line = c.app.status_line();
    assert!(
        line.contains(OPUS) && line.contains(&format!("Next lead {SONNET} next request")),
        "{line}"
    );
    assert_eq!(c.app.status.window, Some(1_000_000));
    c.send("/status");
    let screen = c.screen();
    assert!(
        screen.contains(&format!("Lead           {OPUS}  medium effort"))
            && screen.contains(&format!("Anthropic      the lead  {FIRST}")),
        "{screen}"
    );
    assert!(
        screen.contains(&format!(
            "Next lead      anthropic:{OTHER}  from the next request"
        )),
        "{screen}"
    );
    c.send("hello");
    c.idle().await;
    let line = c.app.status_line();
    assert!(
        line.contains(SONNET) && !line.contains("next request"),
        "{line}"
    );
    assert_eq!(c.app.status.window, Some(500_000));
    c.quit().await;
}

#[tokio::test]
async fn the_status_line_says_next_turn_for_a_waiting_change_of_destination() {
    use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};

    let e = env();
    let fake = Arc::new(FakeProvider::default().with_id(ProviderId::OpenRouter));
    let mut l = launch(&e, fake.clone(), None);
    l.providers.add_fake(fake.clone());
    l.deps.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    l.cfg.model = ModelRef {
        provider: ProviderId::OpenRouter,
        model: "anthropic/claude-opus-5.5".into(),
    };
    let mut c = chat(l);
    for (id, name, when) in [
        ("openrouter:openai/gpt-6-luna", "GPT-6 Luna", "next turn"),
        (
            "openrouter:anthropic/claude-haiku-5.5",
            HAIKU,
            "next request",
        ),
    ] {
        c.send(&format!("/model {id}"));
        if when == "next turn" {
            assert!(c.app.warning.is_some());
            c.app.pause();
            key(&mut c.app, KeyCode::Enter);
            c.draw().unwrap();
        }
        let line = c.app.status_line();
        assert!(
            line.contains(OPUS) && line.contains(&format!("Next lead {name} {when}")),
            "{line}"
        );
        assert!(has(
            &c.committed(),
            &format!("model: {id} from the {when}.")
        ));
        c.send("/status");
        assert!(has(
            &c.committed(),
            &format!("Next lead      {id}  from the {when}")
        ));
    }
    assert!(fake.requests().is_empty());
    c.quit().await;
}

fn waiting_for_luna(e: &Env) -> Chat<TestBackend> {
    let mut l = launch_with_other(e, Arc::default());
    l.deps.prices =
        fusor_provider::pricing::load_price_table(fusor_provider::pricing::BUILTIN_PRICES, None)
            .unwrap();
    l.providers.add_fake(Arc::new(
        FakeProvider::new(vec![end("luna")]).with_id(ProviderId::OpenAi),
    ));
    let mut c = chat(l);
    c.send("/model gpt-6-luna");
    assert!(c.app.warning.is_some());
    c.app.pause();
    key(&mut c.app, KeyCode::Enter);
    assert!(
        c.app
            .status_line()
            .contains("Next lead GPT-6 Luna next turn")
    );
    c
}

#[tokio::test]
async fn status_says_where_code_goes_now_and_from_the_next_turn() {
    let e = env();
    let mut c = waiting_for_luna(&e);
    c.send("/status");
    let before = c.committed();
    assert!(has(
        &before,
        "Next lead      openai:gpt-6-luna  from the next turn · medium effort"
    ));
    assert!(has(&before, "Anthropic      the lead  claude-opus-5-5"));
    assert!(has(
        &before,
        "OpenAI         the lead from the next turn  gpt-6-luna"
    ));
    c.send("next");
    c.idle().await;
    c.send("/status");
    assert!(has(&c.committed(), "OpenAI         the lead  gpt-6-luna"));
    c.quit().await;

    let mut c = chat(launch_with_other(&e, Arc::default()));
    c.send(&format!("/model {OTHER}"));
    c.send("/status");
    assert!(has(
        &c.committed(),
        "Next lead      anthropic:claude-sonnet-5-5  from the next request"
    ));
    assert!(!has(&c.committed(), "the lead from the next turn"));
    c.quit().await;
}

#[tokio::test]
async fn status_names_the_gateway_of_the_pending_and_current_lead() {
    let e = env();
    let mut c = waiting_for_luna(&e);
    c.app.ctl.as_mut().unwrap().roles = Arc::new(crate::tests::TestRoles {
        gateway: Some((ProviderId::OpenAi, "gateway.local:8080")),
        ..Default::default()
    });
    let status = c.report("/status");
    assert!(
        status.contains(
            "Where your code goes Anthropic the lead claude-opus-5-5 \
             OpenAI the lead from the next turn gpt-6-luna · API at gateway.local:8080"
        ),
        "{status}"
    );
    c.send("next");
    c.idle().await;
    let status = c.report("/status");
    assert!(
        status.contains("OpenAI the lead gpt-6-luna · API at gateway.local:8080"),
        "{status}"
    );
    c.quit().await;
}

#[tokio::test]
async fn choosing_the_model_in_use_cancels_a_waiting_change_of_destination() {
    let e = env();
    let mut c = waiting_for_luna(&e);
    c.type_str(&format!("/model {FIRST}"));
    key(&mut c.app, KeyCode::Enter);
    assert!(c.app.ctl.as_ref().unwrap().waiting().is_none());
    assert!(c.app.warning.is_none());
    assert!(texts(&c.app.transcript.take_pending()).contains(&format!(
        "  model: staying on anthropic:{FIRST}; the change to openai:gpt-6-luna is cancelled"
    )));
    c.quit().await;
}

#[tokio::test]
async fn choosing_the_model_in_use_cancels_a_waiting_change() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let mut c = chat(launch_with_other(&e, fake.clone()));
    c.send(&format!("/model {OTHER}"));
    c.send(&format!("/model {FIRST}"));
    let live = c.live_region();
    assert!(live.contains(OPUS) && !live.contains(SONNET), "{live}");
    assert!(!live.contains("next request"), "{live}");
    let screen = c.screen();
    assert!(
        screen.contains(&format!("staying on anthropic:{FIRST}")),
        "{screen}"
    );
    assert!(screen.contains("is cancelled"), "{screen}");
    // Only the change to OTHER warned about the cache.
    assert_eq!(screen.matches("cached here").count(), 1, "{screen}");
    // The session gets the model in use as a request, which it drops as a no-op.
    assert_eq!(
        c.app.ctl.as_ref().unwrap().switch.waiting(),
        Some(anthropic(FIRST))
    );
    c.send(&format!("/model {FIRST}"));
    assert!(
        c.screen()
            .contains(&format!("model: already anthropic:{FIRST}"))
    );
    c.send("hello");
    c.idle().await;
    assert_eq!(models(&fake), [FIRST]);
    let log = e.store.read_log(&c.id).unwrap();
    assert!(
        !log.iter()
            .any(|r| matches!(r.event, LogEvent::ModelSwitch { .. }))
    );
    c.quit().await;
}

#[tokio::test]
async fn choosing_the_original_model_while_the_switch_event_is_queued() {
    choose_original_with_queued_event(false).await;
    choose_original_with_queued_event(true).await;
}

async fn choose_original_with_queued_event(replace: bool) {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one"), end("two")]));
    let mut l = launch_with_other(&e, fake.clone());
    let third = "claude-haiku-5-5";
    let price = l.deps.prices.models[OTHER].clone();
    l.deps.prices.models.insert(third.into(), price);
    let mut c = chat(l);
    c.send(&format!("/model {OTHER}"));
    c.send("first");
    // The session sends ModelSwitched before making the request. Leave it in the channel.
    requests_made(&fake, 1).await;
    assert_eq!(models(&fake), [OTHER]);
    if replace {
        c.send(&format!("/model {third}"));
    }
    c.send(&format!("/model {FIRST}"));
    c.idle().await;
    // The event says the session is on OTHER, and the request to go back still waits.
    let live = c.live_region();
    assert!(
        live.contains(SONNET) && live.contains(&format!("Next lead {OPUS} next request")),
        "{live}"
    );
    c.send("/status");
    let screen = c.screen();
    assert!(
        screen.contains(&format!("model: now anthropic:{OTHER}")),
        "{screen}"
    );
    assert!(
        screen.contains(&format!("Lead           {SONNET}  medium effort"))
            && screen.contains(&format!("Anthropic      the lead  {OTHER}")),
        "{screen}"
    );
    assert!(
        screen.contains(&format!(
            "Next lead      anthropic:{FIRST}  from the next request"
        )),
        "{screen}"
    );
    c.send("second");
    c.idle().await;
    assert_eq!(models(&fake), [OTHER, FIRST]);
    let live = c.live_region();
    assert!(
        live.contains(OPUS) && !live.contains("next request"),
        "{live}"
    );
    c.quit().await;
}

/// The session drops a request for the model it is on without an event.
#[tokio::test]
async fn a_dropped_no_op_does_not_leave_a_change_waiting_on_the_status_line() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        end("one"),
        end("two"),
        end("three"),
    ]));
    let mut c = chat(launch_with_other(&e, fake.clone()));
    c.send(&format!("/model {OTHER}"));
    c.send("first");
    requests_made(&fake, 1).await;
    // Handled before the "now OTHER" event is read.
    c.send(&format!("/model {FIRST}"));
    c.idle().await;
    c.send(&format!("/model {OTHER}"));
    let screen = c.screen();
    assert!(
        screen.contains(&format!("staying on anthropic:{OTHER}")),
        "{screen}"
    );
    let line = c.app.status_line();
    assert!(
        line.contains(SONNET) && !line.contains("next request"),
        "{line}"
    );
    for text in ["second", "third"] {
        c.send(text);
        c.idle().await;
        let line = c.app.status_line();
        assert!(
            line.contains(SONNET) && !line.contains("next request"),
            "{line}"
        );
    }
    assert_eq!(models(&fake), [OTHER, OTHER, OTHER]);
    c.quit().await;
}

/// The session undoes a change and drops the request to go back as a no-op, while the
/// undo's event is still in the channel.
#[tokio::test]
async fn a_choice_made_before_an_undo_is_shown_waits_on_the_status_line() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let mut c = chat(launch_with_other(&e, fake));
    let taken = |c: &Chat<TestBackend>| c.app.ctl.as_ref().unwrap().switch.cancel();
    c.send(&format!("/model {OTHER}"));
    assert!(taken(&c));
    c.on_live(switched(FIRST, OTHER, false));
    // OTHER's first request is in flight.
    c.send(&format!("/model {FIRST}"));
    // OTHER refused it: the session is back on FIRST and has dropped the no-op.
    assert!(taken(&c));
    c.send(&format!("/model {OTHER}"));
    c.on_live(switched(OTHER, FIRST, true));
    let line = c.app.status_line();
    assert!(
        line.contains(OPUS) && line.contains(&format!("Next lead {SONNET} next request")),
        "{line}"
    );
    assert!(taken(&c));
    c.on_live(switched(FIRST, OTHER, false));
    let line = c.app.status_line();
    assert!(
        line.contains(SONNET) && !line.contains(OPUS) && !line.contains("next request"),
        "{line}"
    );
    c.quit().await;
}

/// Each choice replaces the one before, and the session is on a model the screen has yet
/// to show.
#[tokio::test]
async fn choices_made_before_a_change_is_shown_end_on_the_last_one() {
    const THIRD: &str = "claude-haiku-5-5";
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one"), end("two")]));
    let mut l = launch_with_other(&e, fake.clone());
    let price = l.deps.prices.models[OTHER].clone();
    l.deps.prices.models.insert(THIRD.into(), price);
    let mut c = chat(l);
    c.send(&format!("/model {OTHER}"));
    c.send("first");
    requests_made(&fake, 1).await;
    for name in [FIRST, THIRD, FIRST] {
        c.send(&format!("/model {name}"));
    }
    c.idle().await;
    let line = c.app.status_line();
    assert!(
        line.contains(SONNET) && line.contains(&format!("Next lead {OPUS} next request")),
        "{line}"
    );
    c.send("second");
    c.idle().await;
    assert_eq!(models(&fake), [OTHER, FIRST]);
    let line = c.app.status_line();
    assert!(
        line.contains(OPUS) && !line.contains(SONNET) && !line.contains("next request"),
        "{line}"
    );
    c.quit().await;
}

/// A rejected summary's drop is read after its replacement, for the same model, was applied.
#[tokio::test]
async fn a_drop_read_after_its_replacement_was_taken_does_not_hide_the_change() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let mut c = chat(launch_with_other(&e, fake));
    c.send(&format!("/model {OTHER}"));
    c.send(&format!("/model {OTHER}"));
    // The session took the replacement before either event is read.
    assert!(c.app.ctl.as_ref().unwrap().switch.cancel());
    c.on_live(LiveEvent::ModelSwitchDropped {
        to: anthropic(OTHER),
        kept: anthropic(FIRST),
        size: 6_000,
        limit: 5_000,
        why: SwitchDrop::CompactionFailed,
    });
    c.on_live(switched(FIRST, OTHER, false));
    let line = c.app.status_line();
    assert!(
        line.contains(SONNET) && !line.contains(OPUS) && !line.contains("next request"),
        "{line}"
    );
    c.send("/status");
    let screen = c.screen();
    assert!(
        screen.contains(&format!("Lead           {SONNET}  medium effort"))
            && screen.contains(&format!("Anthropic      the lead  {OTHER}")),
        "{screen}"
    );
    c.quit().await;
}

#[tokio::test]
async fn an_older_drop_does_not_clear_a_new_request_for_the_same_model() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let l = launch_with_other(&e, fake.clone());
    let kept = l.cfg.model.clone();
    let mut c = chat(l);
    c.send(&format!("/model {OTHER}"));
    let to = c.app.ctl.as_ref().unwrap().switch.waiting().unwrap();
    // A rejected summary can report the earlier choice after a replacement.
    c.on_live(LiveEvent::ModelSwitchDropped {
        to,
        kept,
        size: 6_000,
        limit: 5_000,
        why: SwitchDrop::CompactionFailed,
    });
    assert!(
        c.app
            .status_line()
            .contains(&format!("Next lead {SONNET} next request"))
    );
    c.send("first");
    c.idle().await;
    assert_eq!(models(&fake), [OTHER]);
    let live = c.live_region();
    assert!(
        live.contains(SONNET) && !live.contains("next request"),
        "{live}"
    );
    c.quit().await;
}

fn large_turn() -> Result<ScriptedTurn, ProviderError> {
    Ok(ScriptedTurn {
        message: Message {
            role: Role::Assistant,
            content: vec![text("large")],
        },
        usage: Usage {
            input: 6_000,
            output: 10,
            ..Usage::default()
        },
        stop: StopReason::EndTurn,
    })
}

#[tokio::test]
async fn at_20000_tokens_only_a_priced_change_needs_confirmation() {
    for size in [19_999, 20_000] {
        let e = env();
        let mut turn = large_turn().unwrap();
        turn.usage.input = size - 21;
        let mut c = chat(launch_with_other(
            &e,
            Arc::new(FakeProvider::new(vec![Ok(turn)])),
        ));
        c.send("first");
        c.idle().await;
        assert_eq!(c.app.ctl.as_ref().unwrap().switch.size(), size);
        c.send("/model claude-unknown-9");
        assert!(c.app.warning.is_none());
        assert_eq!(
            c.app.notice.as_deref(),
            Some(
                "not switched: no price for model `anthropic:claude-unknown-9`: add it to ~/.fusor/prices.json"
            )
        );
        c.send(&format!("/model {FIRST}"));
        assert!(c.app.warning.is_none());
        assert!(has(
            &c.committed(),
            "model: already anthropic:claude-opus-5-5"
        ));
        c.send(&format!("/model {OTHER}"));
        assert_eq!(c.app.warning.is_some(), size == 20_000);
        assert_eq!(
            c.app.ctl.as_ref().unwrap().waiting().is_some(),
            size < 20_000
        );
        key(&mut c.app, KeyCode::Esc);
        c.quit().await;
    }
}

#[tokio::test]
async fn the_model_command_passes_the_new_models_threshold() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        end("one"),
        large_turn(),
        end("SUMMARY TEXT"),
        end("three"),
    ]));
    let mut l = launch_with_other(&e, fake.clone());
    l.cfg.compact_background = false;
    l.compact_at = Arc::new(|m| (m.model == OTHER).then_some(5_000));
    let mut c = chat(l);
    c.send("first");
    c.idle().await;
    c.send(&format!("/model {OTHER}"));
    c.send("second");
    c.idle().await;
    assert_eq!(models(&fake), [FIRST, OTHER]);
    c.send("third");
    c.idle().await;
    let lines = c.committed();
    assert!(has(&lines, "Compacting the conversation…"), "{lines:?}");
    assert!(has(&lines, "Conversation compacted"), "{lines:?}");
    assert!(!has(&lines, "SUMMARY TEXT"), "{lines:?}");
    assert!(has(&lines, "three"), "{lines:?}");
    assert_eq!(models(&fake), [FIRST, OTHER, OTHER, OTHER]);
    c.quit().await;
}

#[tokio::test]
async fn the_model_command_compacts_first_when_the_conversation_does_not_fit() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        large_turn(),
        end("SUMMARY TEXT"),
        end("two"),
    ]));
    let mut l = launch_with_other(&e, fake.clone());
    l.compact_at = Arc::new(|m| (m.model == OTHER).then_some(5_000));
    let mut c = chat(l);
    c.send("first");
    c.idle().await;
    c.send(&format!("/model {OTHER}"));
    c.send("second");
    c.idle().await;
    assert_eq!(models(&fake), [FIRST, FIRST, OTHER]);
    let lines = c.committed();
    assert!(
        has(
            &lines,
            "Compacting the conversation before the model change…"
        ),
        "{lines:?}"
    );
    assert!(has(&lines, "Conversation compacted"), "{lines:?}");
    assert!(!has(&lines, "SUMMARY TEXT"), "{lines:?}");
    assert!(
        has(&lines, &format!("model: now anthropic:{OTHER}")),
        "{lines:?}"
    );
    let live = c.live_region();
    assert!(
        live.contains(SONNET) && !live.contains("next request"),
        "{live}"
    );
    c.quit().await;
}

#[tokio::test]
async fn the_status_line_goes_back_when_a_change_is_dropped() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![
        large_turn(),
        end("SUMMARY TEXT"),
        end("two"),
    ]));
    let mut l = launch_with_other(&e, fake.clone());
    l.deps.prices.models.get_mut(OTHER).unwrap().context_window = Some(5_000);
    l.compact_at = Arc::new(|m| (m.model == OTHER).then_some(50));
    let mut c = chat(l);
    c.send("first");
    c.idle().await;
    c.send(&format!("/model {OTHER}"));
    c.send("second");
    c.idle().await;
    assert!(c.screen().contains("not changed to"), "{}", c.screen());
    assert!(
        c.screen().contains("even after compacting"),
        "{}",
        c.screen()
    );
    let live = c.live_region();
    assert!(
        live.contains(OPUS) && !live.contains("next request"),
        "{live}"
    );
    assert_eq!(models(&fake), [FIRST, FIRST, FIRST]);
    c.send("/status");
    let screen = c.screen();
    assert!(
        screen.contains("Anthropic      the lead  claude-opus-5-5"),
        "{screen}"
    );
    assert!(screen.contains("of 1,000,000 tokens"), "{screen}");
    assert!(!screen.contains("Next lead "), "{screen}");
    c.quit().await;
}

#[tokio::test]
async fn an_undo_says_which_refusal_it_was() {
    for (class, why) in [
        (
            ErrorClass::ContextOverflow,
            "refused the conversation as too long for its window",
        ),
        (ErrorClass::Invalid, "refused the request as invalid"),
        (ErrorClass::Auth, "refused the key"),
        (ErrorClass::CreditsExhausted, "has no credit"),
        (ErrorClass::RetiredModel, "does not offer that model"),
        (ErrorClass::SpendCap, "has reached its spend limit"),
        (ErrorClass::SignInEnded, "ended the sign-in"),
        (ErrorClass::PlanLimit, "has reached the plan's limit"),
    ] {
        let e = env();
        let mut c = chat(launch_with_other(&e, Arc::new(FakeProvider::default())));
        c.on_live(switched(FIRST, OTHER, false));
        assert!(c.app.status_line().contains(SONNET));
        c.on_live(LiveEvent::ModelSwitched {
            from: anthropic(OTHER),
            to: anthropic(FIRST),
            undone: Some(class),
        });
        let note = format!("  model: back to anthropic:{FIRST}. anthropic:{OTHER} {why}.");
        assert!(texts(&c.app.transcript.take_pending()).contains(&note));
        assert!(c.app.status_line().contains(OPUS));
        c.quit().await;
    }
}

#[tokio::test]
async fn the_status_line_goes_back_when_a_change_is_undone() {
    let e = env();
    let overflow = Err(ProviderError {
        class: ErrorClass::ContextOverflow,
        status: None,
        message: "conversation too long".into(),
        usage: None,
    });
    let fake = Arc::new(FakeProvider::new(vec![end("one"), overflow, end("two")]));
    let mut l = launch_with_other(&e, fake.clone());
    l.deps.prices.models.get_mut(OTHER).unwrap().context_window = None;
    let mut c = chat(l);
    c.send("first");
    c.idle().await;
    c.send(&format!("/model {OTHER}"));
    c.send("second");
    c.idle().await;
    assert!(c.screen().contains("back to"), "{}", c.screen());
    assert!(c.live_region().contains(OPUS), "{}", c.screen());
    assert_eq!(models(&fake), ["claude-opus-5-5", OTHER, "claude-opus-5-5"]);
    c.send("/status");
    let screen = c.screen();
    assert!(
        screen.contains("Anthropic      the lead  claude-opus-5-5"),
        "{screen}"
    );
    assert!(screen.contains("of 1,000,000 tokens"), "{screen}");
    c.quit().await;
}

/// A launch on a model with no known window says the same.
#[tokio::test]
async fn a_change_to_a_model_with_no_threshold_says_compaction_is_off() {
    for auto_compact in [true, false] {
        let e = env();
        let fake = Arc::new(FakeProvider::new(vec![end("one")]));
        let mut l = launch_with_other(&e, fake);
        l.auto_compact = auto_compact;
        let mut c = chat(l);
        c.send(&format!("/model {OTHER}"));
        c.send("first");
        c.idle().await;
        let lines = c.committed();
        assert!(
            has(&lines, &format!("model: now anthropic:{OTHER}")),
            "{lines:?}"
        );
        assert_eq!(has(&lines, "Compaction is off"), auto_compact, "{lines:?}");
        c.quit().await;
    }
}

/// A change's event can still be in the channel when a later `/model` names another model.
#[tokio::test]
async fn an_older_change_does_not_replace_a_newer_choice_on_the_status_line() {
    const NEWER: &str = "claude-haiku-5-5";
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let mut l = launch_with_other(&e, fake.clone());
    let price = l.deps.prices.models[OTHER].clone();
    l.deps.prices.models.insert(NEWER.into(), price);
    let mut c = chat(l);
    c.send("first");
    c.idle().await;
    c.send(&format!("/model {NEWER}"));
    assert!(c.live_region().contains(HAIKU), "{}", c.screen());
    c.on_live(switched(FIRST, OTHER, false));
    c.draw().unwrap();
    // The session is on OTHER, whatever was chosen since. The newer choice still waits.
    let live = c.live_region();
    assert!(
        live.contains(SONNET) && live.contains(&format!("Next lead {HAIKU} next request")),
        "{live}"
    );
    let screen = c.screen();
    assert!(
        screen.contains(&format!("model: now anthropic:{OTHER}")),
        "{screen}"
    );
    c.send("/status");
    let screen = c.screen();
    assert!(
        screen.contains(&format!("Lead           {SONNET}  medium effort"))
            && screen.contains(&format!("Anthropic      the lead  {OTHER}")),
        "{screen}"
    );
    assert!(
        screen.contains(&format!(
            "Next lead      anthropic:{NEWER}  from the next request"
        )),
        "{screen}"
    );
    c.quit().await;
}

/// The switched model gets its own cache tier, as launch would give it, from the next
/// request: the tier is per model, not the launch model's.
#[tokio::test]
async fn model_switch_takes_the_new_models_cache_tier() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one"), end("two")]));
    let mut l = launch_with_other(&e, fake.clone());
    l.cache_intent = Arc::new(|m: &fusor_protocol::ModelRef| {
        if m.model == OTHER {
            fusor_protocol::CacheIntent::Short
        } else {
            fusor_protocol::CacheIntent::Long
        }
    });
    let mut c = chat(l);
    c.send("first");
    c.idle().await;
    c.send(&format!("/model {OTHER}"));
    c.send("second");
    c.idle().await;
    let intents: Vec<_> = fake
        .requests()
        .into_iter()
        .map(|r| r.cache_intent)
        .collect();
    assert_eq!(
        intents,
        [
            fusor_protocol::CacheIntent::Long,
            fusor_protocol::CacheIntent::Short
        ]
    );
    c.quit().await;
}

#[tokio::test]
async fn a_sidekick_change_without_a_supervisor_says_why() {
    for (off, why) in [
        (None, "Delegation is off."),
        (
            Some("the lead works alone"),
            "Delegation is off: the lead works alone.",
        ),
    ] {
        let e = env();
        let mut l = launch_with_other(&e, Arc::default());
        l.delegation_off = off.map(Into::into);
        let mut c = chat(l);
        for (typed, start) in [
            ("sidekick luna", "sidekick not changed: "),
            ("opus+luna", "nothing changed: "),
        ] {
            c.send(&format!("/model {typed}"));
            let said =
                format!("{start}This chat started without a sidekick and cannot add one. {why}");
            assert_eq!(c.app.notice, Some(said));
            let ctl = c.app.ctl.as_ref().unwrap();
            assert!(c.app.warning.is_none() && ctl.waiting().is_none());
        }
        // What is in use already is no change, so nothing refuses it.
        c.send("/model sidekick none");
        assert_eq!(c.app.notice, None);
        assert!(has(&c.committed(), "sidekick: already None"));
        c.quit().await;
    }
}

/// A person's own price-table entry can hold a plus. It is a model, not a pair of them.
#[tokio::test]
async fn a_priced_model_id_holding_a_plus_is_switched_to() {
    const PLUS: &str = "claude-own+fast";
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let mut l = launch_with_other(&e, fake.clone());
    let price = l.deps.prices.models[OTHER].clone();
    l.deps.prices.models.insert(PLUS.into(), price);
    let mut c = chat(l);
    // Any other plus joins a lead and a sidekick, which a chat without a supervisor has not.
    c.send("/model anthropic:claude-none+fast");
    let why = "nothing changed: This chat started without a sidekick and cannot add one. \
               Delegation is off.";
    assert_eq!(c.app.notice.as_deref(), Some(why));
    c.send(&format!("/model anthropic:{PLUS}"));
    assert_eq!(c.app.notice, None);
    let waiting = c.app.ctl.as_ref().unwrap().switch.waiting();
    assert_eq!(waiting, Some(anthropic(PLUS)));
    c.send("hello");
    c.idle().await;
    assert_eq!(models(&fake), [PLUS]);
    c.quit().await;
}

#[tokio::test]
async fn unpriced_model_is_refused() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let mut l = launch_with_other(&e, fake.clone());
    let price = l.deps.prices.models[OTHER].clone();
    l.deps
        .prices
        .models
        .insert("openai:gpt-6-luna".into(), price);
    let mut c = chat(l);
    c.send("/model claude-unknown-9");
    let notice = c.app.notice.clone().unwrap_or_default();
    assert!(
        notice.contains("not switched") && notice.contains("claude-unknown-9"),
        "{notice}"
    );
    // Another provider's model with a price is refused when there is no key for it.
    c.send("/model openai:gpt-6-luna");
    let notice = c.app.notice.clone().unwrap_or_default();
    assert_eq!(
        notice,
        "not switched: set OPENAI_API_KEY to an OpenAI API key, or run `fusor setup`"
    );
    c.send("/status");
    let screen = c.screen();
    assert!(
        screen.contains(&format!("Lead           {OPUS}  medium effort"))
            && screen.contains(&format!("Anthropic      the lead  {FIRST}")),
        "{screen}"
    );
    c.send("hi");
    c.idle().await;
    assert_eq!(models(&fake), ["claude-opus-5-5"]);
    c.quit().await;
}

#[tokio::test]
async fn permissions_command_switches_the_leads_mode() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![]));
    let l = launch(&e, fake, None);
    let (overlay, policy) = (l.deps.overlay.clone(), l.deps.policy.clone());
    let mut c = chat(l);
    c.send("/permissions plan");
    assert_eq!(c.committed(), ["› /permissions plan", "", "  mode: plan"]);
    assert_eq!(overlay.apply(&policy, None).mode, PermissionMode::Plan);
    assert!(c.live_region().contains("Plan mode"), "{}", c.screen());
    // The modes that skip asking come only from the command line (Ruling T11).
    c.send("/permissions bypassPermissions");
    assert!(
        c.app
            .notice
            .as_deref()
            .unwrap_or_default()
            .contains("command line"),
        "{:?}",
        c.app.notice
    );
    assert_eq!(overlay.apply(&policy, None).mode, PermissionMode::Plan);
    assert_eq!(c.committed(), ["› /permissions plan", "", "  mode: plan"]);
    c.send("/permissions");
    assert!(c.screen().contains("mode: plan"), "{}", c.screen());
    c.quit().await;
}

#[tokio::test]
async fn a_saved_mode_switch_keeps_an_unrelated_notice() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.send("/frobnicate");
    let notice = c.app.notice.clone().unwrap();
    key(&mut c.app, KeyCode::BackTab);
    assert_eq!(c.app.status.mode, PermissionMode::AcceptEdits);
    assert_eq!(c.app.notice.as_ref(), Some(&notice));
    c.send("/permissions plan");
    assert_eq!(c.app.status.mode, PermissionMode::Plan);
    assert_eq!(c.app.notice.as_ref(), Some(&notice));
    c.quit().await;
}

#[tokio::test]
async fn a_saved_mode_switch_clears_its_own_journal_warnings() {
    for mode in ["acceptEdits", "plan"] {
        let e = env();
        let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
        let journal = e.store.log_path(&c.id).with_file_name("journal.jsonl");
        std::fs::create_dir(&journal).unwrap();
        c.send(&format!("/permissions {mode}"));
        assert!(c.app.notice.as_deref().unwrap().contains("journal"));
        std::fs::remove_dir(journal).unwrap();
        key(&mut c.app, KeyCode::BackTab);
        assert_eq!(c.app.notice, None);
        c.quit().await;
    }
}

#[tokio::test]
async fn a_solo_stricter_switch_applies_when_the_journal_cannot_be_written() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.deps.policy.mode = PermissionMode::AcceptEdits;
    let (overlay, policy) = (l.deps.overlay.clone(), l.deps.policy.clone());
    let mut c = chat(l);
    std::fs::create_dir(e.store.log_path(&c.id).with_file_name("journal.jsonl")).unwrap();
    c.send("/permissions plan");
    assert_eq!(overlay.apply(&policy, None).mode, PermissionMode::Plan);
    assert_eq!(c.app.status.mode, PermissionMode::Plan);
    let notice = c.app.notice.as_deref().unwrap();
    assert!(
        notice.contains("journal") && notice.contains("resume"),
        "{notice}"
    );

    // Compare against the live mode after the switch, even though it was not saved.
    c.send("/permissions default");
    assert_eq!(overlay.apply(&policy, None).mode, PermissionMode::Plan);
    assert_eq!(c.app.status.mode, PermissionMode::Plan);
    assert!(c.app.notice.as_deref().unwrap().contains("Mode unchanged"));
    c.quit().await;
}

#[tokio::test]
async fn an_equally_strict_switch_warns_after_the_supervisor_stops() {
    use crate::panel::tests::{delegating, fixture};

    let fx = fixture();
    let fake = Arc::new(FakeProvider::default());
    let (mut l, sup) = delegating(&fx, fake.clone(), fake, None).await;
    sup.set_mode(PermissionMode::Auto);
    l.deps.policy.mode = sup.mode();
    let mut c = chat(l);
    sup.stop_for_tests("journal failed");
    // Shift+Tab from auto selects default. Both ask the person.
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::BackTab,
        KeyModifiers::SHIFT,
    )));
    assert_eq!(sup.mode(), PermissionMode::Default);
    assert_eq!(c.app.status.mode, PermissionMode::Default);
    let notice = c.app.notice.as_deref().unwrap();
    assert!(
        notice.contains("journal") && notice.contains("resume"),
        "{notice}"
    );
    c.quit().await;
}

#[tokio::test]
async fn a_solo_switch_requires_a_writable_journal() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::default()), None);
    let (overlay, policy) = (l.deps.overlay.clone(), l.deps.policy.clone());
    let mut c = chat(l);
    std::fs::create_dir(e.store.log_path(&c.id).with_file_name("journal.jsonl")).unwrap();
    c.send("/permissions acceptEdits");
    assert_eq!(overlay.apply(&policy, None).mode, PermissionMode::Default);
    assert_eq!(c.app.status.mode, PermissionMode::Default);
    assert!(c.app.notice.as_deref().unwrap().contains("journal"));
    c.quit().await;
}

#[tokio::test]
async fn shift_tab_cycles_default_accept_edits_plan() {
    let e = env();
    let write = ContentBlock::ToolUse {
        id: "w1".into(),
        name: "Write".into(),
        input: json!({"file_path": "a.txt", "content": "hi\n"}),
        extra: serde_json::Map::new(),
    };
    let fake = Arc::new(FakeProvider::new(vec![
        turn(vec![write], StopReason::ToolUse),
        end("done"),
    ]));
    let l = launch(&e, fake, None);
    let (overlay, policy) = (l.deps.overlay.clone(), l.deps.policy.clone());
    let mut c = chat(l);
    let shift_tab = |c: &mut Chat<TestBackend>| {
        c.on_event(Event::Key(KeyEvent::new(
            KeyCode::BackTab,
            KeyModifiers::SHIFT,
        )));
        c.draw().unwrap();
    };
    let mut seen = Vec::new();
    for _ in 0..3 {
        shift_tab(&mut c);
        seen.push(overlay.apply(&policy, None).mode);
    }
    assert_eq!(
        seen,
        [
            PermissionMode::AcceptEdits,
            PermissionMode::Plan,
            PermissionMode::Default
        ]
    );
    shift_tab(&mut c);
    let journal = e.store.read_journal(&c.id).unwrap();
    let switches: Vec<_> = journal
        .iter()
        .filter_map(|r| match &r.entry {
            JournalEntry::ModeChanged { mode } => Some(mode.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(switches, ["acceptEdits", "plan", "default", "acceptEdits"]);
    // A journal with only mode changes has no supervisor or landings.
    assert_eq!(crate::landings::journal_lines(&e.store, &c.id, None), None);
    assert!(
        c.live_region().contains("Accept edits mode"),
        "{}",
        c.screen()
    );
    // The lead's edit in the project is not asked about now.
    c.send("write it");
    c.idle().await;
    assert!(c.app.approvals.is_empty());
    assert_eq!(
        std::fs::read_to_string(e.root.join("a.txt")).unwrap(),
        "hi\n"
    );
    c.quit().await;
}

#[tokio::test]
async fn clear_starts_a_new_session() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let mut c = chat(launch(&e, fake.clone(), None));
    c.send("hi");
    c.idle().await;
    let first: SessionId = c.id;
    c.send("/clear");
    let ended = run_to_end(c).await;
    assert!(ended.cleared);
    assert_eq!(ended.code, 0);
    // The old session ended normally, its history untouched.
    let log = e.store.read_log(&first).unwrap();
    assert!(
        log.iter()
            .any(|r| matches!(r.event, LogEvent::SessionEnded { .. })),
        "{log:?}"
    );
    // The next launch is a new session.
    let fake = Arc::new(FakeProvider::new(vec![end("two")]));
    let mut c = chat(launch(&e, fake.clone(), None));
    assert_ne!(c.id, first);
    c.send("again");
    c.idle().await;
    // Its first request holds nothing of the old conversation.
    let req = &fake.requests()[0];
    assert!(!format!("{:?}", req.messages).contains("hi\""));
    c.quit().await;
}

#[test]
fn a_command_stays_on_one_row_without_finishing_the_leads_answer() {
    let (mut a, mut rx) = app(Status::default());
    a.on_live(LiveEvent::TextDelta("first\nstill".into()));
    type_into(&mut a, "/compact  extra words here");
    key(&mut a, KeyCode::Enter);
    assert_eq!(a.transcript.tail(), "still");
    let rows = a.transcript.take_pending();
    for (cols, command) in [
        (100, "› /compact  extra words here"),
        (18, "› /compact  extra…"),
    ] {
        let lines = crate::render::row_lines(&rows, cols, &a);
        let lines: Vec<_> = lines.iter().map(ToString::to_string).collect();
        assert_eq!(&lines[..4], ["● first", "", command, ""]);
        assert!(lines[4].starts_with("  /compact is"));
    }
    a.on_live(LiveEvent::TextDelta(" typing\n".into()));
    assert_eq!(texts(&a.transcript.take_pending()), ["", "  still typing"]);
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_slash_typo_is_quiet_and_only_the_suggestion_is_blue() {
    use crate::palette::Background::{Dark, Light, Unknown};
    use ratatui::style::{Color, Modifier};

    let (mut a, mut rx) = app(Status::default());
    type_into(&mut a, "/modle now");
    key(&mut a, KeyCode::Enter);
    let expected = "  There is no /modle. Did you mean /model? Nothing was sent.";
    for (width, bg, enabled, rgb) in [
        (100, Dark, true, true),
        (60, Light, true, true),
        (60, Unknown, true, true),
        (60, Light, true, false),
        (60, Dark, false, false),
    ] {
        a.background = bg;
        a.set_colours(enabled, rgb, false);
        let mut term = ratatui::Terminal::new(TestBackend::new(width, 14)).unwrap();
        term.draw(|f| crate::render::render(&a, f)).unwrap();
        let buf = term.backend().buffer();
        let rows = crate::tests::rows(buf);
        let y = rows.iter().position(|s| s == expected).expect("typo row") as u16;
        for (x, ch) in expected.chars().enumerate() {
            let cell = &buf[(x as u16, y)];
            let guess = (35..41).contains(&x);
            let bold = guess || (14..20).contains(&x);
            assert_eq!(cell.modifier.contains(Modifier::BOLD), bold, "{x} {ch}");
            let fg = if guess { a.palette().act.fg } else { None };
            assert_eq!(cell.fg, fg.unwrap_or(Color::Reset), "{x} {ch}");
        }
    }
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_distant_slash_typo_points_to_help_without_guessing() {
    let (mut a, mut rx) = app(Status::default());
    type_into(&mut a, "/xyz");
    key(&mut a, KeyCode::Enter);
    let mut term = ratatui::Terminal::new(TestBackend::new(100, 14)).unwrap();
    term.draw(|f| crate::render::render(&a, f)).unwrap();
    assert!(
        crate::tests::rows(term.backend().buffer())
            .iter()
            .any(|s| s == "  There is no /xyz. Nothing was sent. /help lists the commands.")
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_wide_slash_name_survives_wrapping_in_a_narrow_chat() {
    let (mut a, mut rx) = app(Status::default());
    type_into(&mut a, "/東京 sample");
    key(&mut a, KeyCode::Enter);
    let mut term = ratatui::Terminal::new(TestBackend::new(16, 14)).unwrap();
    term.draw(|f| crate::render::render(&a, f)).unwrap();
    // Drop wrapping indents and the second cell of each wide glyph.
    let screen = crate::tests::rows(term.backend().buffer())
        .join("")
        .replace(' ', "");
    assert!(
        screen.contains("Thereisno/東京.Nothingwassent./helpliststhecommands."),
        "{screen}"
    );
    assert!(!screen.contains("sample"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_slash_typo_checks_the_whole_displayed_sentence_for_secrets() {
    let (mut a, mut rx) = app(Status::default());
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("NAME", "private-word");
    scanner.learn("DRAWN", "control?word");
    scanner.learn("SUGGESTION", "mean /model");
    a.scanner = Some(scanner);
    for (name, label) in [
        ("/private-word", "NAME"),
        ("/control\u{200b}word", "DRAWN"),
        ("/modle", "SUGGESTION"),
    ] {
        super::run(&mut a, name);
        let notice = a.notice.as_deref().unwrap();
        assert!(notice.contains(&format!("[redacted: {label}]")), "{notice}");
        assert!(!notice.contains("private-word") && !notice.contains("control?word"));
        assert!(!notice.contains("mean /model"));
    }
    assert!(rx.try_recv().is_err());
}

#[test]
fn compact_and_sandbox_say_not_available() {
    let (mut a, mut rx) = app(Status::default());
    for (cmd, says) in [
        ("/compact", "compacts by itself"),
        ("/sandbox", "sandbox is not available in this build"),
    ] {
        type_into(&mut a, cmd);
        key(&mut a, KeyCode::Enter);
        let rows = texts(&a.transcript.take_pending());
        let start = usize::from(cmd == "/sandbox");
        assert_eq!(&rows[start..start + 2], [format!("› {cmd}"), String::new()]);
        assert!(rows.iter().any(|r| r.contains("not available")), "{rows:?}");
        assert!(rows.iter().any(|r| r.contains(says)), "{rows:?}");
        assert!(a.editor.is_empty());
    }
    // An unknown command says so and sends nothing.
    type_into(&mut a, "/frobnicate now");
    key(&mut a, KeyCode::Enter);
    let notice = a.notice.clone().unwrap_or_default();
    assert_eq!(
        notice,
        "There is no /frobnicate. Nothing was sent. /help lists the commands."
    );
    assert!(rx.try_recv().is_err());
    assert!(a.transcript.take_pending().is_empty());
    // `/help` lists every command.
    a.editor.take();
    type_into(&mut a, "/help");
    key(&mut a, KeyCode::Enter);
    let rows = texts(&a.transcript.take_pending()).join("\n");
    for c in [
        "/model",
        "/permissions",
        "/cost",
        "/stats",
        "/status",
        "/clear",
        "/quit",
    ] {
        assert!(rows.contains(c), "{c}: {rows}");
    }
    assert!(rx.try_recv().is_err());
}

/// A change of OpenRouter vendor stays inside the provider and still waits for the turn.
#[test]
fn help_says_a_change_is_at_once_only_inside_its_destination() {
    let (mut a, _rx) = app(Status::default());
    type_into(&mut a, "/help");
    key(&mut a, KeyCode::Enter);
    let help = texts(&a.transcript.take_pending()).join(" ");
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        help.contains(
            "switch the lead to NAME: at once inside its destination, from the next turn at another"
        ),
        "{help}"
    );
    assert!(!help.contains("inside its provider"), "{help}");
}

/// A skill cannot take a built-in command's name, so the built-in one always wins.
#[test]
fn every_built_in_name_is_reserved() {
    for (name, _) in super::COMMANDS {
        let name = &name[1..];
        assert!(fusor_agent::extensions::RESERVED.contains(&name), "{name}");
    }
    assert!(fusor_agent::extensions::RESERVED.contains(&"exit"));
}

#[test]
fn slash_popup_completes_a_prefix() {
    let (mut a, _rx) = app(Status::default());
    type_into(&mut a, "/");
    assert!(a.popup().len() > 5, "{:?}", a.popup());
    type_into(&mut a, "pe");
    let shown: Vec<String> = a.popup().iter().map(|(c, _)| (*c).to_owned()).collect();
    assert_eq!(shown, ["/permissions"]);
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.editor.text(), "/permissions ");
    // Past the name, the popup goes.
    assert!(a.popup().is_empty());
    // An ambiguous prefix completes as far as the names agree.
    a.editor.take();
    type_into(&mut a, "/sta");
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.editor.text(), "/stat");
    // The popup is drawn above the editor.
    let mut term = ratatui::Terminal::new(TestBackend::new(80, 8)).unwrap();
    term.draw(|f| crate::render::render(&a, f)).unwrap();
    let screen = format!("{:?}", term.backend().buffer());
    assert!(
        screen.contains("/stats") && screen.contains("/status"),
        "{screen}"
    );
}

#[tokio::test]
async fn key_help_and_completion_are_unchanged() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let old = [
        ("/help", "list the commands"),
        (
            "/model",
            "[name] choose the lead, sidekick and critic on one screen, or switch the lead to \
             NAME: at once inside its destination, from the next turn at another. /model A+B \
             sets the lead and sidekick, /model sidekick [name] and /model critic [name] choose \
             one role, none leaves out a sidekick or critic, and /model save keeps your models for new sessions",
        ),
        (
            "/effort",
            "[low, medium or high] choose one effort for the lead and sidekick in this chat, on \
             the model screen or by name",
        ),
        (
            "/permissions",
            "[mode] show the mode, or switch it: default, acceptEdits or plan (Shift+Tab cycles)",
        ),
        ("/cost", "what the session has spent so far, per model"),
        ("/stats", "this session's usage and cost per model"),
        (
            "/status",
            "models, context, spend, mode and where code goes",
        ),
        ("/land", "list the landings, and why any is held"),
        (
            "/extensions",
            "see your skills and commands, turn them on or off, or look for new ones",
        ),
        ("/clear", "end this session and start a new one"),
        ("/resume", "end this session and pick one to continue"),
        ("/compact", "not available in this build"),
        ("/sandbox", "not available in this build"),
        ("/quit", "end the session (also /exit or Ctrl+D)"),
    ];
    let a = &mut c.app;
    type_into(a, "/");
    assert_eq!(super::popup(a), old);
    let available = old
        .into_iter()
        .filter(|(name, _)| !matches!(*name, "/compact" | "/sandbox"))
        .collect::<Vec<_>>();
    assert_eq!(a.popup(), available);
    a.editor.take();
    for (name, _) in old {
        type_into(a, name);
        key(a, KeyCode::Tab);
        assert_eq!(a.editor.take(), format!("{name} "));
    }
    a.transcript.take_pending();
    type_into(a, "/help");
    key(a, KeyCode::Enter);
    let help = texts(&a.transcript.take_pending());
    let mut expected = vec![
        "› /help".to_owned(),
        String::new(),
        "  commands:".to_owned(),
    ];
    expected.extend(old.map(|(name, what)| format!("    {name:<13} {what}")));
    expected.push(
        "  keys: Enter sends · Ctrl+J new line · Esc interrupts · Ctrl+C interrupts · Shift+Tab switches the mode · \
         Ctrl+O shows tool output"
            .into(),
    );
    assert_eq!(help, expected);
    for name in ["/sidekick", "/login", "/logout"] {
        type_into(a, name);
        assert!(a.popup().is_empty());
        key(a, KeyCode::Tab);
        assert_eq!(a.editor.text(), name);
        key(a, KeyCode::Enter);
        assert_eq!(
            a.notice,
            Some(format!(
                "There is no {name}. Nothing was sent. /help lists the commands."
            ))
        );
    }
    c.quit().await;
}

/// `/land` and `/resume` are commands like the rest: in the popup and in `/help`; `/land`
/// says so without delegation.
#[test]
fn land_is_a_listed_command() {
    let (mut a, _rx) = app(Status::default());
    type_into(&mut a, "/la");
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.editor.text(), "/land ");
    a.editor.take();
    a.transcript.take_pending();
    type_into(&mut a, "/help");
    key(&mut a, KeyCode::Enter);
    let help = texts(&a.transcript.take_pending());
    assert!(help.iter().any(|l| l.starts_with("    /land ")), "{help:?}");
    assert!(
        help.iter().any(|l| l.starts_with("    /resume ")),
        "{help:?}"
    );
    type_into(&mut a, "/res");
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.editor.text(), "/resume ");
    a.editor.take();
    type_into(&mut a, "/land");
    key(&mut a, KeyCode::Enter);
    let said = texts(&a.transcript.take_pending());
    assert_eq!(
        said,
        [
            "",
            "› /land",
            "",
            "  delegation is off: this session has no landings"
        ]
    );
    assert_eq!(a.notice, None);
}

#[tokio::test]
async fn status_shows_the_profile_and_level() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::new(vec![])), None));
    c.send("/status");
    let screen = c.screen();
    assert!(
        screen.contains("Profile        generic@2/standard"),
        "{screen}"
    );
    c.quit().await;
}

#[tokio::test]
async fn status_names_the_critic_even_without_delegation() {
    let e = env();
    let fake = Arc::new(FakeProvider::default());
    for source in [
        "built-in default",
        "--critic-model",
        ".fusor/settings.local.json",
        "session",
    ] {
        let mut l = launch(&e, fake.clone(), None);
        if source != "built-in default" {
            l.critic = crate::CriticChoice::Off(source.into());
        }
        let mut c = chat(l);
        c.send("/status");
        assert!(
            c.committed()
                .iter()
                .any(|l| l.trim() == format!("Critic         None  {source}"))
        );
        assert!(fake.requests().is_empty());
        c.quit().await;
    }
}

#[tokio::test]
async fn status_gives_the_critic_route_source_payer_and_depth() {
    use fusor_protocol::{Access, critic::Depth};

    for (provider, model, access, depth, expected) in [
        (
            ProviderId::OpenAi,
            "gpt-6.3-astra",
            Access::Metered,
            Depth::default(),
            "Critic         GPT-6.3 Astra  high effort · context review\n                 OpenAI API key, set in .fusor/settings.json",
        ),
        (
            ProviderId::OpenAi,
            "gpt-6.3-astra",
            Access::Plan,
            Depth::Diff,
            "Critic         GPT-6.3 Astra  high effort · diff review\n                 OpenAI ChatGPT plan, set in .fusor/settings.json",
        ),
        (
            ProviderId::OpenRouter,
            "openai/gpt-6-luna",
            Access::Metered,
            Depth::Context,
            "Critic         GPT-6 Luna  high effort · context review\n                 OpenAI through OpenRouter API key, set in .fusor/settings.json",
        ),
    ] {
        let e = env();
        let fake = Arc::new(FakeProvider::default());
        let mut l = launch(&e, fake.clone(), None);
        l.providers.openai_label = if access == Access::Plan {
            crate::OpenAiLabel::Plan
        } else {
            crate::OpenAiLabel::Plain
        };
        l.critic = crate::CriticChoice::Active(crate::CriticRole {
            model: ModelRef {
                provider,
                model: model.into(),
            },
            source: ".fusor/settings.json".into(),
            access,
            depth,
        });
        let mut c = crate::tests::chat_sized(l, 110, 30);
        c.send("/status");
        let rows = c.committed();
        assert!(rows.join("\n").contains(expected), "{rows:?}");
        let route = if provider == ProviderId::OpenAi {
            "OpenAI"
        } else {
            "OpenRouter"
        };
        assert!(has(&rows, &format!("{route:<15}the critic  {model}")));
        assert!(fake.requests().is_empty());
        c.quit().await;
    }
}

#[tokio::test]
async fn status_explains_where_scouts_read_and_sidekicks_edit() {
    use crate::panel::tests::{delegating_with, fixture};

    for (width, private) in [(60, true), (100, false)] {
        let fx = fixture();
        let fake = Arc::new(FakeProvider::default());
        let (launch, _) = delegating_with(&fx, fake.clone(), fake, None, None, |deps| {
            if !private {
                deps.user = None;
                deps.harness = None;
            }
        })
        .await;
        let mut c = crate::tests::chat_sized(launch, width, 30);
        let report = c.report("/status");
        assert!(
            report.contains("Delegation On Scouts read this folder as it is."),
            "{report}"
        );
        assert_eq!(
            report.contains("Edits use a private copy."),
            private,
            "{report}"
        );
        c.quit().await;
    }
}

#[tokio::test]
async fn status_says_why_delegation_is_off() {
    for reason in [
        "not a git repository",
        "no commits yet",
        "--no-delegate",
        "unsupported repo",
    ] {
        let e = env();
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        l.delegation_off = Some(reason.into());
        let mut c = chat(l);
        c.send("/status");
        let screen = c.screen();
        assert!(
            screen.contains(&format!("Delegation     Off  {reason}")),
            "{screen}"
        );
        c.quit().await;
    }
}

#[tokio::test]
async fn status_shows_the_profile_of_the_lead_in_use() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("done")]));
    let mut l = launch_with_other(&e, fake);
    l.solo = Arc::new(|lead| format!("{}@2/max", lead.model));
    let mut c = chat(l);
    c.send(&format!("/model {OTHER}"));
    c.send("/status");
    let screen = c.screen();
    assert!(
        screen.contains(&format!("Lead           {OPUS}  medium effort"))
            && screen.contains(&format!("Anthropic      the lead  {FIRST}")),
        "{screen}"
    );
    assert!(
        screen.contains(&format!(
            "Next lead      anthropic:{OTHER}  from the next request"
        )),
        "{screen}"
    );
    // The one that waits does not lead yet.
    let profile = |lead| format!("Profile        {lead}@2/max");
    assert!(screen.contains(&profile(FIRST)), "{screen}");
    assert!(!screen.contains(&profile(OTHER)), "{screen}");
    c.send("hi");
    c.idle().await;
    c.send("/status");
    let screen = c.screen();
    assert!(screen.contains(&profile(OTHER)), "{screen}");
    c.quit().await;
}

#[tokio::test]
async fn the_spend_text_says_metered_once_a_plan_turn_was_seen() {
    use crate::tests::test_cost;
    use rust_decimal::Decimal;
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::default()), None);
    let meter = l.deps.meter.clone();
    let mut c = chat(l);
    meter.mark_plan();
    for amount in ["0.00", "0.42"] {
        meter.charge(amount.parse().unwrap());
        c.app.ctl.as_mut().unwrap().text.cost = match amount {
            "0.00" => |_, _, _, _| Ok(test_cost(Decimal::ZERO, true)),
            _ => |_, _, _, _| Ok(test_cost(Decimal::new(42, 2), true)),
        };
        let spend = format!("${amount} metered");
        assert_eq!(c.app.status.spend(), spend);
        assert!(c.app.status_line().contains(&spend));
        c.app.transcript.take_pending();
        super::run(&mut c.app, "/cost");
        c.app.finish_costs().await;
        let rows = texts(&c.app.transcript.take_pending());
        let mut result = rows.iter().skip_while(|row| row.is_empty());
        assert_eq!(result.next().unwrap(), "› /cost");
        assert_eq!(result.next().unwrap(), "");
        assert_eq!(
            result.next().unwrap(),
            &format!("  {spend} so far in this session")
        );
        super::run(&mut c.app, "/status");
        assert!(
            texts(&c.app.transcript.take_pending())
                .iter()
                .any(|r| r == &format!("  Cost           {spend}"))
        );
    }
    c.quit().await;
}

#[tokio::test]
async fn the_profile_and_level_move_from_cost_to_the_bug_report() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::new(vec![])), None);
    l.solo = Arc::new(|_| "opus-haiku@2/max".into());
    let mut c = chat(l);
    let cost = c.cost_report().await;
    assert!(!cost.contains("opus-haiku@2/max"), "{cost}");
    let status = c.report("/status");
    assert!(status.ends_with("Profile opus-haiku@2/max"), "{status}");
    c.quit().await;
}

#[tokio::test]
async fn status_and_cost_say_where_code_goes_and_what_it_cost() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let mut c = chat(launch(&e, fake, None));
    c.send("hi");
    c.idle().await;
    c.send("/status");
    let screen = c.screen();
    assert!(
        screen.contains("Anthropic      the lead  claude-opus-5-5"),
        "{screen}"
    );
    assert!(
        screen.contains("Sandbox        Off  not in this build"),
        "{screen}"
    );
    c.send("/cost");
    c.app.finish_costs().await;
    c.draw().unwrap();
    let screen = c.screen();
    assert!(
        screen.contains("Lead       Opus 5.5       $0.01"),
        "{screen}"
    );
    // An interrupted answer's request is not counted, and the chat says so.
    assert!(
        screen.contains("An answer that you interrupt is not counted"),
        "{screen}"
    );
    c.send("/stats");
    assert!(c.screen().contains("stats for"), "{}", c.screen());
    c.quit().await;
}

#[test]
fn overload_retry_is_worded_by_its_class() {
    let (mut a, _rx) = app(Status::default());
    a.on_live(LiveEvent::TextDelta("partial\n".into()));
    a.on_live(LiveEvent::Retrying(ErrorClass::Overloaded));
    let rows = texts(&a.transcript.take_pending()).join("\n");
    assert!(
        rows.contains("the provider is overloaded, retrying"),
        "{rows}"
    );
    assert!(!rows.contains("connection dropped"), "{rows}");
    a.on_live(LiveEvent::TextDelta("again\n".into()));
    a.on_live(LiveEvent::Retrying(ErrorClass::Dropped));
    let rows = texts(&a.transcript.take_pending()).join("\n");
    assert!(rows.contains("connection dropped, retrying"), "{rows}");
}

#[test]
fn overwriting_a_file_too_large_to_preview_says_so() {
    let e = env();
    let big = e.root.join("big.txt");
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(fusor_tools::MAX_FILE_BYTES + 1).unwrap();
    let input = json!({"file_path": "big.txt", "content": "small\n"});
    const SAYS: &str = "existing file too large to preview; it will be replaced";
    // The prompt.
    let req = fusor_agent::ApprovalRequest {
        details: Default::default(),
        tool: "Write".into(),
        input: input.clone(),
        reason: "writes a file".into(),
        cwd: e.root.clone(),
        asker: fusor_agent::Asker::Lead,
        class: fusor_protocol::AskClass::Person,
    };
    let rows =
        texts(&crate::diff::for_request(&req, &crate::palette::Palette::default()).rows).join("\n");
    assert!(rows.contains(SAYS), "{rows}");
    assert!(
        !rows.contains("+ small") && !rows.contains("small"),
        "{rows}"
    );
    // The row of a call that was not asked about.
    let (mut a, _rx) = app(Status::default());
    a.on_live(LiveEvent::ToolCall {
        ts: fusor_protocol::Timestamp::now(),
        id: "w1".into(),
        name: "Write".into(),
        input,
        decision: fusor_protocol::Decision::Allow,
        before: None,
        existing: true,
    });
    a.on_live(LiveEvent::ToolResult {
        ts: fusor_protocol::Timestamp::now(),
        id: "w1".into(),
        content: "wrote".into(),
        is_error: false,
    });
    let rows = texts(&a.transcript.take_pending()).join("\n");
    assert!(rows.contains(SAYS), "{rows}");
}

#[tokio::test]
async fn status_says_how_the_folder_is_trusted() {
    for trust in ["this session", "remembered"] {
        let e = env();
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        l.first_run.trust = trust.into();
        let mut c = chat(l);
        c.send("/status");
        let screen = c.screen();
        let lines: Vec<_> = screen.lines().collect();
        let mode = lines
            .iter()
            .position(|s| s.contains("Mode           Default"))
            .unwrap();
        assert!(
            lines[mode + 1].contains(&format!("Trust          {trust}")),
            "{screen}"
        );
        c.quit().await;
    }
}

#[tokio::test]
async fn status_says_the_folders_files_are_not_loaded() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.first_run.trust = "none (this folder's files are not loaded)".into();
    l.delegation_off = Some("this folder's files are not loaded".into());
    let mut c = chat(l);
    c.send("/status");
    let screen = c.screen();
    assert!(
        screen.contains("Trust          none (this folder's files are not loaded)"),
        "{screen}"
    );
    assert!(
        screen.contains("Delegation     Off  this folder's files are not loaded"),
        "{screen}"
    );
    c.quit().await;
}

#[tokio::test]
async fn status_sources_follow_applied_changes_and_automatic_undo() {
    let e = env();
    let mut launch = launch_with_other(&e, Arc::new(FakeProvider::default()));
    launch.first_run.lead_source = Some("--model".into());
    let mut c = chat(launch);
    fn source(c: &Chat<TestBackend>) -> Option<&str> {
        c.app.ctl.as_ref().unwrap().lead_source()
    }
    c.send(&format!("/model {OTHER}"));
    assert_eq!(source(&c), Some("--model"));
    assert!(
        c.report("/status")
            .contains("Anthropic API key, set by --model")
    );
    c.send(&format!("/model {FIRST}"));
    assert_eq!(source(&c), Some("--model"));
    c.on_live(switched(FIRST, OTHER, false));
    assert_eq!(source(&c), Some("session"));
    // An interrupted trial can be replaced before either model answers.
    let third = "claude-haiku-5-5";
    c.on_live(switched(OTHER, third, false));
    c.on_live(switched(third, FIRST, true));
    assert_eq!(source(&c), Some("--model"));
    // An explicit choice to switch back is itself a new setting.
    c.on_live(switched(FIRST, OTHER, false));
    c.on_live(switched(OTHER, FIRST, false));
    assert_eq!(source(&c), Some("session"));
    c.quit().await;
}

#[tokio::test]
async fn status_groups_align_and_survive_a_short_window() {
    for width in [60, 100] {
        let e = env();
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        l.first_run.trust = "this session".into();
        l.first_run.lead_source = Some("~/.fusor/settings.json".into());
        l.first_run.sidekick_source = Some("--no-delegate".into());
        l.delegation_off = Some("--no-delegate".into());
        let mut c = crate::tests::chat_sized(l, width, 14);
        c.app.transcript.aside_note("Done in 4s");
        c.send("/status");
        let screen = c.committed();
        let id = format!("  Session        {}", c.id);
        let mut expected = vec![
            "  Done in 4s",
            "",
            "› /status",
            "",
            "  Models",
            "  Lead           Opus 5.5  medium effort",
            "                 Anthropic API key, set in ~/.fusor/settings.json",
            "  Sidekick       None  --no-delegate",
            "  Critic         None  built-in default",
            "",
            "  This session",
            "  Context        0%  of 1,000,000 tokens",
            "  Cost           $0.00",
            "  Mode           Default",
            "  Trust          this session",
            "  Skills         0 skills and 0 commands on  /extensions",
            "  Sandbox        Off  not in this build",
            "  Auto reviewer  Off  not in this build",
            "",
            "  Where your code goes",
            "  Anthropic      the lead  claude-opus-5-5",
            "",
            "  For a bug report",
            &id,
            "  Profile        generic@2/standard",
        ];
        if width == 60 {
            expected[6] = "                 Anthropic API key, set in";
            expected.insert(7, "                 ~/.fusor/settings.json");
        }
        assert_eq!(screen, expected, "{width}");
        c.quit().await;
    }
}

#[tokio::test]
async fn status_wraps_notes_under_values_and_keeps_reasons_even_on_tiny_screens() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.deps.policy.mode = PermissionMode::Auto;
    l.delegation_off = Some("this project's settings file is not a regular file".into());
    let mut c = chat(l);
    c.app.panel.scouts = 1234;
    c.app.status.window = None;
    c.app.transcript.take_pending();
    super::run(&mut c.app, "/status");
    let pending = c.app.transcript.take_pending();
    let report = |width| {
        crate::render::row_lines(&pending, width, &c.app)
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    let wide = report(100);
    assert_eq!(&wide[..2], ["› /status", ""]);
    assert!(
        has(
            &wide,
            "  Auto reviewer  Off  not in this build. Requests come to you"
        ),
        "{wide:?}"
    );
    assert!(has(&wide, "  Scouts         1,234 active"));
    assert!(has(&wide, "  Context        Window unknown"));
    let narrow = report(60);
    assert!(has(&narrow, "                 regular file"), "{narrow:?}");
    let contents = |lines: &[String]| {
        lines
            .iter()
            .flat_map(|l| l.split_whitespace())
            .collect::<String>()
    };
    for width in 1..=60 {
        let lines = report(width);
        assert!(lines[0].starts_with('›'), "{width}");
        assert_eq!(lines[1], "", "{width}");
        if width >= 9 {
            assert_eq!(lines[0], "› /status");
        }
        assert_eq!(contents(&lines[2..]), contents(&wide[2..]), "{width}");
        assert!(
            lines
                .iter()
                .all(|line| crate::words::width(line) <= usize::from(width)),
            "{width} {lines:?}"
        );
    }
    c.quit().await;
}

#[tokio::test]
async fn status_uses_the_terminal_palette_for_headings_labels_values_and_notes() {
    use crate::palette::Background;
    use ratatui::style::{Modifier, Style};

    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    for (colour, rgb, background) in [
        (true, true, Background::Dark),
        (true, true, Background::Light),
        (true, false, Background::Unknown),
        (false, false, Background::Unknown),
    ] {
        let app = &mut c.app;
        app.colour_enabled = colour;
        app.true_colour = rgb;
        app.background = background;
        let palette = app.palette();
        app.transcript.take_pending();
        super::run(app, "/status");
        let rows = app.transcript.take_pending();
        let lines = crate::render::row_lines(&rows, 60, app);
        let sent = crate::render::row_lines(
            &[Row::new(crate::transcript::Kind::User, "› /status")],
            60,
            app,
        );
        let first = lines.iter().position(|l| l.width() != 0).unwrap();
        assert!(
            lines[first]
                .styled_graphemes(Style::new())
                .eq(sent[0].styled_graphemes(Style::new()))
        );
        assert_eq!(lines[first + 1].width(), 0);
        assert_eq!(lines[first + 2].to_string(), "  Models");
        for (name, col, style) in [
            ("Models", 2, palette.plain.add_modifier(Modifier::BOLD)),
            ("Lead", 2, palette.dim),
            ("Opus 5.5", 17, palette.plain),
            ("medium effort", 27, palette.dim),
            ("Anthropic API key", 17, palette.dim),
            ("Context", 2, palette.dim),
            ("0%", 17, palette.plain),
            ("of 1,000,000 tokens", 21, palette.dim),
            ("generic@2/standard", 17, palette.dim),
        ] {
            let line = lines.iter().find(|l| l.to_string().contains(name)).unwrap();
            assert_eq!(line.to_string().find(name), Some(col));
            for g in line
                .styled_graphemes(ratatui::style::Style::new())
                .skip(col)
                .take(name.len())
            {
                assert_eq!(g.style, style, "{name} in {line:?}");
            }
        }
    }
    c.quit().await;
}

#[tokio::test]
async fn status_groups_large_figures_without_changing_model_ids_or_sources() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.first_run.lead_source = Some("team2026/settings.json".into());
    l.deps.meter.charge("12345.67".parse().unwrap());
    l.deps.meter.mark_plan();
    let mut c = chat(l);
    let status = c.report("/status");
    assert!(status.contains("set in team2026/settings.json"), "{status}");
    assert!(status.contains("Cost $12,345.67 metered"), "{status}");
    c.quit().await;
}

fn draw_menu(a: &mut App, width: u16, height: u16) -> Vec<String> {
    let mut term = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|frame| crate::render::render(a, frame)).unwrap();
    a.frame_drawn();
    crate::tests::rows(term.backend().buffer())
}

#[test]
fn slash_menu_marks_matches_and_checks_the_final_joined_text() {
    let (mut a, _rx) = app(Status::default());
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("JOINED", "mode]  See or switch");
    a.scanner = Some(scanner);
    type_into(&mut a, "/");
    let screen = draw_menu(&mut a, 100, 28).join("\n");
    assert!(
        screen.contains("  Fusor\n❯ /model [name]        Choose the lead, sidekick and critic."),
        "{screen}"
    );
    assert!(screen.contains("[redacted: JOINED]"), "{screen}");
    assert!(!screen.contains("/compact") && !screen.contains("/sandbox"));
    assert!(screen.contains("/quit                End the session.\n\n› /"));
}

#[test]
fn slash_menu_only_takes_the_mark_that_reached_the_screen() {
    let (mut a, _rx) = app(Status::default());
    type_into(&mut a, "/");
    draw_menu(&mut a, 60, 14);
    key(&mut a, KeyCode::Down);
    let queued = std::time::Instant::now();
    key(&mut a, KeyCode::Enter);
    assert_eq!(a.editor.text(), "/");
    let screen = draw_menu(&mut a, 60, 14).join("\n");
    assert!(screen.contains("❯ /effort"), "{screen}");
    a.on_key_at(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE), queued);
    assert_eq!(a.editor.text(), "/");
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.editor.text(), "/effort ");
    a.editor.take();
    type_into(&mut a, "/");
    draw_menu(&mut a, 100, 25);
    key(&mut a, KeyCode::Down);
    draw_menu(&mut a, 4, 14);
    key(&mut a, KeyCode::Enter);
    assert_eq!(a.editor.text(), "/");
    draw_menu(&mut a, 60, 14);
    a.disarm();
    key(&mut a, KeyCode::Enter);
    assert_eq!(a.editor.text(), "/");
    draw_menu(&mut a, 60, 14);
    key(&mut a, KeyCode::Enter);
    assert!(a.editor.is_empty());
    key(&mut a, KeyCode::Up);
    assert_eq!(a.editor.text(), "/effort");
}

#[test]
fn slash_menu_escape_keeps_the_draft_and_gives_history_back() {
    let (mut a, _rx) = app(Status::default());
    type_into(&mut a, "/help");
    key(&mut a, KeyCode::Enter);
    type_into(&mut a, "/sta");
    key(&mut a, KeyCode::Down);
    assert_eq!(a.editor.text(), "/sta");
    key(&mut a, KeyCode::Esc);
    assert_eq!(a.editor.text(), "/sta");
    assert!(!draw_menu(&mut a, 60, 14).join("\n").contains("/stats"));
    key(&mut a, KeyCode::Up);
    assert_eq!(a.editor.text(), "/help");
    key(&mut a, KeyCode::Down);
    assert_eq!(a.editor.text(), "/sta");
    key(&mut a, KeyCode::Char('t'));
    assert!(draw_menu(&mut a, 60, 14).join("\n").contains("/stats"));
    key(&mut a, KeyCode::Enter);
    assert!(a.notice.as_deref().unwrap().contains("There is no /stat."));
}

#[test]
fn slash_menu_packs_by_priority_and_moves_through_every_name() {
    let (mut a, _rx) = app(Status::default());
    type_into(&mut a, "/");
    let screen = draw_menu(&mut a, 60, 17).join("\n");
    assert!(screen.contains("  /help    /stats    /quit"), "{screen}");
    // Even if only one row is missing, the three go together.
    let almost = draw_menu(&mut a, 60, 18).join("\n");
    assert!(almost.contains("  /help    /stats    /quit"), "{almost}");
    for name in ["land", "clear", "model", "effort"] {
        let line = screen
            .lines()
            .find(|r| r.contains(&format!("/{name}")))
            .unwrap();
        assert!(line.ends_with(['.', '…']), "{screen}");
    }
    for (width, height) in [(60, 14), (100, 14), (22, 9), (15, 5)] {
        let (mut a, _rx) = app(Status::default());
        type_into(&mut a, "/");
        let names = [
            "/model",
            "/effort",
            "/permissions",
            "/extensions",
            "/status",
            "/resume",
            "/cost",
            "/land",
            "/clear",
            "/help",
            "/stats",
            "/quit",
        ];
        for (i, name) in names.iter().enumerate() {
            if i > 0 {
                key(&mut a, KeyCode::Down);
            }
            let screen = draw_menu(&mut a, width, height).join("\n");
            assert_eq!(screen.matches('❯').count(), 1, "{screen}");
            assert!(
                screen.contains(&format!("❯ {name}")),
                "{name} at {width}x{height}: {screen}"
            );
            let missing = names.iter().filter(|n| !screen.contains(**n)).count();
            if missing > 0 {
                assert!(screen.contains(&format!("+{missing}")), "{screen}");
            }
        }
        key(&mut a, KeyCode::Up);
        let screen = draw_menu(&mut a, width, height).join("\n");
        assert!(screen.contains("❯ /stats"), "{screen}");
        key(&mut a, KeyCode::Tab);
        assert_eq!(a.editor.text(), "/stats ");
    }
}

#[test]
fn slash_menu_only_actual_moves_override_the_typed_draft() {
    let (mut a, _rx) = app(Status::default());
    type_into(&mut a, "/sta");
    key(&mut a, KeyCode::Up);
    draw_menu(&mut a, 60, 14);
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.editor.text(), "/stat");
    key(&mut a, KeyCode::Down);
    draw_menu(&mut a, 60, 14);
    a.on_paste("us");
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.editor.text(), "/status ");
    a.editor.take();
    type_into(&mut a, "/sta");
    key(&mut a, KeyCode::Down);
    draw_menu(&mut a, 60, 14);
    key(&mut a, KeyCode::Char('t'));
    key(&mut a, KeyCode::Tab);
    assert_eq!(a.editor.text(), "/stat");
}

#[test]
fn slash_menu_never_submits_the_prefix_under_a_moved_mark() {
    for chord in [true, false] {
        let (mut a, _rx) = app(Status::default());
        type_into(&mut a, "/sta");
        key(&mut a, KeyCode::Down);
        draw_menu(&mut a, 100, 14);
        let mut ctrl = |code| a.on_key(KeyEvent::new(code, KeyModifiers::CONTROL));
        if chord {
            ctrl(KeyCode::Char('x'));
            ctrl(KeyCode::Char('s'));
        } else {
            ctrl(KeyCode::Enter);
        }
        key(&mut a, KeyCode::Up);
        assert_eq!(a.editor.text(), "/stats");
    }
}

#[test]
fn slash_menu_keeps_the_count_beside_a_single_visible_choice() {
    let (mut a, _rx) = app(Status::default());
    type_into(&mut a, "/");
    for width in [20, 60, 100] {
        let screen = draw_menu(&mut a, width, 2);
        assert!(
            screen[0].starts_with("❯ /model ") && screen[0].contains("+11"),
            "{screen:?}"
        );
    }
}

#[test]
fn slash_menu_esc_during_work_closes_only_the_menu() {
    let (mut a, _rx) = app(Status::default());
    a.busy = true;
    type_into(&mut a, "/m");
    key(&mut a, KeyCode::Esc);
    assert_eq!(a.editor.text(), "/m");
    assert!(!a.interrupting);
    assert!(!draw_menu(&mut a, 60, 14).join("\n").contains("/model"));
    key(&mut a, KeyCode::Esc);
    assert!(a.interrupting);
}

#[test]
fn slash_menu_keeps_its_mark_on_keys_that_do_not_change_the_draft() {
    let (mut a, _rx) = app(Status::default());
    type_into(&mut a, "/sta");
    key(&mut a, KeyCode::Down);
    draw_menu(&mut a, 60, 14);
    key(&mut a, KeyCode::Delete); // At the end already.
    key(&mut a, KeyCode::Home);
    key(&mut a, KeyCode::Backspace); // Nothing before the cursor.
    assert!(draw_menu(&mut a, 60, 14).join("\n").contains("❯ /stats"));
    key(&mut a, KeyCode::Esc);
    assert!(a.popup().is_empty());
    key(&mut a, KeyCode::Backspace);
    assert!(!draw_menu(&mut a, 60, 14).join("\n").contains("/stats"));
}

#[test]
fn a_draft_that_comes_back_is_drawn_before_a_key_sends_it() {
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    for refused in [false, true] {
        let (mut a, mut rx) = app(Status::default());
        a.busy = true;
        if !refused {
            type_into(&mut a, "follow up");
            key(&mut a, KeyCode::Enter);
        }
        type_into(&mut a, "/");
        key(&mut a, KeyCode::Down);
        key(&mut a, KeyCode::Up);
        assert!(draw_menu(&mut a, 60, 14).join("\n").contains("❯ /model"));
        if refused {
            a.busy = false;
            a.on_live(LiveEvent::Refused {
                texts: vec!["follow up".into()],
                reason: "closed".into(),
                waiting: true,
                more: false,
            });
        } else {
            a.on_live(LiveEvent::Paused(fusor_agent::Pause::Interrupted));
        }
        let queued = std::time::Instant::now();
        for k in [enter, ctrl('x'), ctrl('s')] {
            a.on_key(k);
            assert_eq!(a.editor.text(), "follow up\n/", "{k:?}");
        }
        // A picker covers the draft, so its frames do not show it.
        a.extensions = Some(Default::default());
        a.frame_drawn();
        a.close_overlay();
        a.on_key(enter);
        assert_eq!(a.editor.text(), "follow up\n/");
        let screen = draw_menu(&mut a, 60, 14).join("\n");
        assert!(screen.contains("› follow up"), "{screen}");
        a.on_key_at(enter, queued);
        assert!(rx.try_recv().is_err());
        a.on_key(enter);
        assert_eq!(
            rx.try_recv().unwrap(),
            UserInput::Message("follow up\n/".into())
        );
        assert!(a.editor.is_empty());
    }
}

#[test]
fn the_working_row_names_what_the_keys_do_while_the_menu_is_open() {
    let (mut a, _rx) = app(Status::default());
    a.busy = true;
    type_into(&mut a, "/");
    for (width, expected) in [
        (100, "Working · Esc closes · Ctrl+C stops"),
        (60, "Working · Esc closes · Ctrl+C stops"),
        (30, "Esc closes · Ctrl+C stops"),
        (24, "Working · Esc closes"),
        (14, "Esc closes"),
    ] {
        let row = &a.status_rows(width)[0];
        let state = row.split_once(' ').unwrap().1;
        assert!(state.starts_with(expected), "{width}: {row}");
        assert!(!row.contains("queues"), "{width}: {row}");
    }
    key(&mut a, KeyCode::Down);
    assert!(a.status_rows(60)[0].contains("Esc closes · Ctrl+C stops"));
    key(&mut a, KeyCode::Esc);
    assert!(!a.interrupting);
    assert!(a.status_rows(60)[0].contains("Working · Esc stops · Enter queues"));
    key(&mut a, KeyCode::Char('m'));
    assert!(a.status_rows(60)[0].contains("Esc closes · Ctrl+C stops"));
    a.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(a.interrupting);
    // Nothing matches, so there is no menu to close.
    a.interrupting = false;
    type_into(&mut a, "zz");
    assert!(a.status_rows(60)[0].contains("Esc stops"));
    // Idle, the keys are the menu's own, as in the approved picture.
    a.busy = false;
    a.editor.take();
    type_into(&mut a, "/");
    assert!(a.status_rows(60)[0].starts_with("Ready"));
}
