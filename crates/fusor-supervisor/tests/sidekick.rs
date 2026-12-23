//! The sidekick's model: which one each attempt runs on, and changing it in a running session.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::hooks::HookExec;
use common::sup::*;
use fusor_agent::{FakeProvider, HeldProvider, ScriptedTurn};
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::task::{TaskId, TaskState};
use fusor_protocol::{
    AgentRole, CacheIntent, Effort, ErrorClass, LogEvent, ModelRef, ProviderId, SessionMeta,
};
use fusor_provider::ProviderError;
use fusor_secrets::{KnownSecrets, Scanner};
use fusor_supervisor::profile::RoutingRules;
use fusor_supervisor::{
    ChangeRefused, Changed, Held, Limits, RunEnd, SidekickChange, Supervisor, TaskCount, TaskCounts,
};
use rust_decimal::Decimal;
use serde_json::json;

type Script = Vec<Result<ScriptedTurn, ProviderError>>;

/// Reports Done with nothing written, so the gates fail, then does the work.
fn fails_then_writes() -> Script {
    let mut script = vec![call("r0", "Report", report("first try"))];
    script.extend(writes_done("second try"));
    script
}

async fn start(h: &H) {
    let step = h.add_step("write done.txt").await;
    let out = h.start(&step, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
}

/// Each child session's meta, in the order the sessions started.
fn attempts(h: &H) -> Vec<SessionMeta> {
    let store = &h.repo.store;
    let children = store.children(h.lead.id()).unwrap();
    assert!(children.unreadable.is_empty());
    children
        .ids
        .iter()
        .map(|id| store.meta(id).unwrap())
        .collect()
}

fn row_models(h: &H) -> Vec<ModelRef> {
    h.sup.task_rows().into_iter().map(|r| r.model).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_attempt_runs_on_the_launch_sidekick() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", fails_then_writes());
    h.router.sidekick("t2", writes_done("done"));
    let seen: Arc<Mutex<Vec<ModelRef>>> = Arc::default();
    for (task, request) in [("t1", 1), ("t1", 2), ("t2", 1)] {
        let (sup, seen) = (h.sup.clone(), seen.clone());
        h.router.before(task, request, move || {
            seen.lock()
                .unwrap()
                .extend(sup.task_rows().into_iter().map(|r| r.model));
        });
    }
    start(&h).await;
    h.until_state_within(1, TaskState::Review, 60).await;
    start(&h).await;
    h.until_state_within(2, TaskState::Review, 60).await;

    let attempts = attempts(&h);
    let ran: Vec<_> = attempts
        .iter()
        .map(|m| (m.parent.as_ref().unwrap().task, m.model.clone()))
        .collect();
    let (t1, t2) = (TaskId(1), TaskId(2));
    assert_eq!(ran, [(t1, model()), (t1, model()), (t2, model())]);
    for (task, sent) in [("t1", 3), ("t2", 2)] {
        let requests = h.router.sidekick_requests(task);
        assert_eq!(requests.len(), sent);
        assert!(requests.iter().all(|r| r.model == MODEL));
    }
    // One row, twice, while t1 ran, then two while t2 did.
    assert_eq!(*seen.lock().unwrap(), vec![model(); 4]);
    assert_eq!(row_models(&h), [model(), model()]);
}

// ---- a change ----

fn haiku() -> ModelRef {
    ModelRef {
        provider: ProviderId::Anthropic,
        model: HAIKU.into(),
    }
}

fn luna() -> ModelRef {
    ModelRef {
        provider: ProviderId::OpenAi,
        model: LUNA.into(),
    }
}

/// A confirmed change to `model` at the launch's effort, with no client.
fn change(model: ModelRef) -> SidekickChange {
    SidekickChange {
        cache_intent: fusor_provider::cache::default_intent(&model),
        model,
        lead: common::sup::model(),
        provider: None,
        effort: Effort::Medium,
        fusion: None,
        profile: None,
        confirmed: true,
    }
}

/// A confirmed change to Luna, whose requests `provider` answers.
fn to_luna(provider: &Arc<FakeProvider>) -> SidekickChange {
    SidekickChange {
        provider: Some(provider.clone()),
        ..change(luna())
    }
}

fn openai(script: Script) -> Arc<FakeProvider> {
    Arc::new(FakeProvider::new(script).with_id(ProviderId::OpenAi))
}

fn count(models: &[ModelRef]) -> TaskCount {
    TaskCount {
        count: models.len() as u32,
        models: models.to_vec(),
    }
}

fn ran_on(h: &H) -> Vec<ModelRef> {
    attempts(h).into_iter().map(|m| m.model).collect()
}

/// The records in the lead's log of a change of the sidekick, None included.
fn records(h: &H) -> Vec<LogEvent> {
    let log = h.repo.store.read_log(h.lead.id()).unwrap();
    log.into_iter()
        .map(|r| r.event)
        .filter(|e| {
            matches!(
                e,
                LogEvent::ModelSwitch { .. } | LogEvent::RoleDisabled { .. }
            )
        })
        .collect()
}

/// Asserts that a refused change left the sidekick, the log and the lead's inbox alone.
async fn unchanged(h: &H) {
    assert_eq!(h.sup.sidekick_model(), model());
    assert_eq!(h.sup.sidekick_effort(), Effort::Medium);
    assert_eq!(records(h), []);
    assert!(h.inbox.at_safe_point().await.events.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_running_attempt_finishes_on_the_model_it_started_with() {
    let held = Arc::new(HeldProvider::new(writes_done("done")));
    let h = H::new(Opts {
        // Answers Anthropic in place of the router.
        providers: vec![held.clone()],
        ..Opts::default()
    })
    .await;
    start(&h).await;
    held.wait_for(0).await;
    let new = openai(vec![]);
    let found = h.sup.change_sidekick(to_luna(&new)).unwrap().tasks;
    assert_eq!(found.in_progress, count(&[model()]));
    assert_eq!(h.sup.sidekick_model(), luna());
    held.release();
    held.wait_for(1).await;
    assert_eq!(h.sup.task_counts(&luna()), found);
    held.release();
    h.until_state_within(1, TaskState::Review, 60).await;
    assert_eq!(held.requests().len(), 2);
    assert!(held.requests().iter().all(|r| r.model == MODEL));
    assert!(new.requests().is_empty());
    assert_eq!(ran_on(&h), [model()]);
    assert_eq!(row_models(&h), [model()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retry_after_a_switch_uses_the_new_sidekick() {
    let exec = Arc::new(HookExec::default());
    let h = H::new(Opts {
        exec: Some(exec.clone()),
        ..Opts::default()
    })
    .await;
    h.router
        .sidekick("t1", vec![call("r0", "Report", report("first try"))]);
    let new = openai(patches_done("second try"));
    let mut once = Some(SidekickChange {
        effort: Effort::High,
        ..to_luna(&new)
    });
    let sup = Arc::downgrade(&h.sup);
    // The first command is the first attempt's gates.
    *exec.on_run.lock().unwrap() = Some(Box::new(move |_| {
        if let (Some(sup), Some(c)) = (sup.upgrade(), once.take()) {
            // The attempt is over, so no task is in progress.
            assert_eq!(sup.change_sidekick(c), Ok(Changed::default()));
        }
    }));
    start(&h).await;
    h.until_state_within(1, TaskState::Review, 60).await;

    let ran = attempts(&h);
    let of = |m: &SessionMeta| (m.model.clone(), m.effort, m.cache_intent);
    assert_eq!(
        ran.iter().map(of).collect::<Vec<_>>(),
        [
            (model(), Effort::Medium, CacheIntent::Long),
            (luna(), Effort::High, CacheIntent::Short)
        ]
    );
    assert_eq!(ran[1].parent.as_ref().unwrap().attempt, 2);
    assert_eq!(h.router.sidekick_requests("t1").len(), 1);
    assert_eq!(new.requests().len(), 2);
    for r in new.requests() {
        assert_eq!((r.model.as_str(), r.effort), (LUNA, Effort::High));
        // The tools are the new model's too.
        assert!(r.tools.iter().any(|t| t.name == "apply_patch"));
    }
    assert_eq!(row_models(&h), [luna()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_started_after_a_switch_uses_the_new_sidekick() {
    let h = H::new(Opts::default()).await;
    let new = openai(patches_done("done"));
    assert_eq!(h.sup.change_sidekick(to_luna(&new)), Ok(Changed::default()));
    start(&h).await;
    h.until_state_within(1, TaskState::Review, 60).await;
    assert_eq!(ran_on(&h), [luna()]);
    assert_eq!(new.requests().len(), 2);
    assert!(h.router.sidekick_requests("t1").is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unconfirmed_change_to_a_new_destination_is_refused() {
    let h = H::new(Opts::default()).await;
    let new = openai(patches_done("done"));
    let unconfirmed = SidekickChange {
        confirmed: false,
        ..to_luna(&new)
    };
    assert_eq!(
        h.sup.change_sidekick(unconfirmed),
        Err(ChangeRefused::Unconfirmed)
    );
    unchanged(&h).await;
    h.router.sidekick("t1", writes_done("done"));
    start(&h).await;
    h.until_state_within(1, TaskState::Review, 60).await;
    assert!(new.requests().is_empty());

    // Inside the destination nothing new is sent anywhere, so no answer is needed.
    let inside = SidekickChange {
        confirmed: false,
        ..change(haiku())
    };
    h.sup.change_sidekick(inside).unwrap();
    h.router.sidekick("t2", writes_done("done"));
    start(&h).await;
    h.until_state_within(2, TaskState::Review, 60).await;
    h.sup.change_sidekick(to_luna(&new)).unwrap();
    start(&h).await;
    h.until_state_within(3, TaskState::Review, 60).await;
    assert_eq!(ran_on(&h), [model(), haiku(), luna()]);
}

#[tokio::test]
async fn a_change_needs_a_client_for_its_provider() {
    let h = H::new(Opts::default()).await;
    assert_eq!(
        h.sup.change_sidekick(change(luna())),
        Err(ChangeRefused::NoClient(ProviderId::OpenAi))
    );
    let wrong = Arc::new(FakeProvider::default());
    let given = SidekickChange {
        provider: Some(wrong.clone()),
        ..change(luna())
    };
    assert_eq!(
        h.sup.change_sidekick(given),
        Err(ChangeRefused::WrongClient(ProviderId::OpenAi))
    );
    assert_eq!(Arc::strong_count(&wrong), 1);
    unchanged(&h).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_given_client_never_replaces_one_the_supervisor_holds() {
    let h = H::new(Opts::default()).await;
    let given = Arc::new(FakeProvider::default());
    h.sup
        .change_sidekick(SidekickChange {
            provider: Some(given.clone()),
            ..change(haiku())
        })
        .unwrap();
    assert_eq!(Arc::strong_count(&given), 1);
    h.router.sidekick("t1", writes_done("done"));
    start(&h).await;
    h.until_state_within(1, TaskState::Review, 60).await;
    let requests = h.router.sidekick_requests("t1");
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|r| r.model == HAIKU));
    assert!(given.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_given_with_a_change_is_scanned() {
    let value = "made-up-value-0123456789";
    let env = [("MY_SECRET_TOKEN".to_owned(), value.to_owned())].into();
    let h = H::new(Opts {
        scanner: Some(Arc::new(Scanner::new(KnownSecrets::from_env(&env, &[])))),
        ..Opts::default()
    })
    .await;
    let new = openai(patches_done("never"));
    h.sup.change_sidekick(to_luna(&new)).unwrap();
    let step = h.add_step("deploy").await;
    let mut brief = done_brief();
    brief.goal = format!("deploy with {value}");
    let out = h.start(&step, &brief).await;
    assert!(!out.is_error, "{}", out.content);
    let events = h.next_events().await.unwrap();
    assert!(events[0].text.contains("status=\"failed\""), "{events:?}");
    // It reached the attempts, and none of them was sent.
    assert!(!attempts(&h).is_empty());
    assert!(ran_on(&h).iter().all(|m| *m == luna()));
    assert!(new.requests().is_empty());
}

#[tokio::test]
async fn an_unpriced_sidekick_is_refused() {
    let h = H::new(Opts::default()).await;
    let unpriced = ModelRef {
        provider: ProviderId::Anthropic,
        model: "no-price".into(),
    };
    let refused = h.sup.change_sidekick(change(unpriced.clone())).unwrap_err();
    assert_eq!(refused, ChangeRefused::NoPrice(unpriced));
    assert_eq!(refused.to_string(), "no price for anthropic:no-price");
    unchanged(&h).await;
}

#[tokio::test]
async fn nothing_changes_once_the_supervisor_has_stopped() {
    let h = H::new(Opts::default()).await;
    h.sup.stop_for_tests("test");
    let new = openai(vec![]);
    let refused = h.sup.change_sidekick(to_luna(&new)).unwrap_err();
    assert!(
        matches!(&refused, ChangeRefused::Stopped(why) if why.contains("the supervisor stopped (test)")),
        "{refused:?}"
    );
    assert_eq!(h.sup.sidekick_model(), model());
    assert_eq!(records(&h), []);
    assert_eq!(Arc::strong_count(&new), 1);

    // Nor once the run is ending.
    let h = H::new(Opts::default()).await;
    h.sup.end_run(RunEnd::Quit).await;
    assert_eq!(
        h.sup.change_sidekick(to_luna(&new)),
        Err(ChangeRefused::Ending)
    );
    unchanged(&h).await;
}

// ---- the record ----

#[tokio::test]
async fn a_switch_writes_one_sidekick_record_in_the_leads_log() {
    let h = H::new(Opts::default()).await;
    drop(h.lead_session());
    let before = h.journal();
    let new = openai(vec![]);
    let given = SidekickChange {
        profile: Some("generic@2/standard".into()),
        ..to_luna(&new)
    };
    h.sup.change_sidekick(given.clone()).unwrap();
    let written = LogEvent::ModelSwitch {
        role: AgentRole::Sidekick,
        from: Some(model()),
        to: luna(),
        fusion: None,
        profile: Some("generic@2/standard".into()),
        prompt_tokens: 0,
        estimate_usd: None,
        confirmed: true,
    };
    assert_eq!(records(&h), std::slice::from_ref(&written));
    // The model in use is no change, and a refusal is none either.
    h.sup.change_sidekick(given).unwrap();
    let back = SidekickChange {
        confirmed: false,
        ..change(model())
    };
    h.sup.change_sidekick(back).unwrap_err();
    assert_eq!(records(&h), [written]);
    assert_eq!(h.journal(), before);
}

#[tokio::test]
async fn a_change_whose_record_cannot_be_written_changes_nothing() {
    let h = H::new(Opts::default()).await;
    drop(h.lead_session());
    // A torn byte makes the store open the log again, and it is read-only now.
    let path = h.repo.store.log_path(h.lead.id());
    let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut f, b"x").unwrap();
    drop(f);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let new = openai(vec![]);
    let refused = h.sup.change_sidekick(to_luna(&new));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        matches!(refused, Err(ChangeRefused::Record(_))),
        "{refused:?}"
    );
    unchanged(&h).await;
    // The client was not kept, and the supervisor goes on.
    assert_eq!(Arc::strong_count(&new), 1);
    assert_eq!(
        h.sup.change_sidekick(change(luna())),
        Err(ChangeRefused::NoClient(ProviderId::OpenAi))
    );
    h.sup.change_sidekick(to_luna(&new)).unwrap();
    assert_eq!(records(&h).len(), 1);
}

// ---- what a change finds ----

fn fails(class: ErrorClass) -> Script {
    vec![Err(ProviderError {
        class,
        status: None,
        message: "scripted".into(),
        usage: None,
    })]
}

async fn until(what: &str, ready: impl Fn(&Supervisor) -> bool, sup: &Supervisor) {
    tokio::time::timeout(Duration::from_secs(60), async {
        while !ready(sup) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting until {what}"));
}

/// Rate-limit waits last until the change or the end of the run.
fn waits_never_end(h: &H) {
    h.sup
        .set_limit_wait_for_tests(Some(Box::new(|_| Box::pin(std::future::pending()))));
}

fn limited() -> Script {
    fails(ErrorClass::RateLimited { retry_after: None })
}

/// Starts the next task, `n`, whose provider pauses it for `class`, and waits until the lead
/// has been told and the task's driver is gone.
async fn start_paused(h: &H, n: u32, class: ErrorClass, then: Script) {
    let mut script = fails(class);
    script.extend(then);
    h.router.sidekick(&format!("t{n}"), script);
    start(h).await;
    let events = h.next_events().await.unwrap();
    assert!(events[0].text.contains("status=\"paused\""), "{events:?}");
    let idle = |sup: &Supervisor| !sup.task_holds_slot(TaskId(n));
    until("the paused task lets go of the slot", idle, &h.sup).await;
}

async fn start_waiting(h: &H, n: u32, script: Script) {
    h.router.sidekick(&format!("t{n}"), script);
    start(h).await;
    h.until_state_within(n, TaskState::Waiting, 60).await;
}

fn held(restarts: &[ModelRef], stays: &[ModelRef]) -> Held {
    Held {
        restarts: count(restarts),
        stays: count(stays),
    }
}

fn paused(sup: &Supervisor) -> u32 {
    let paused = sup.task_counts(&sup.sidekick_model()).paused;
    assert_eq!(paused.restarts.count, 0);
    paused.stays.count
}

/// Every move of the journal: the task, where it went, on what, and the attempts used.
fn moves(h: &H) -> Vec<(TaskId, TaskState, String, u8)> {
    let entries = h.journal().into_iter();
    entries
        .filter_map(|e| match e {
            JournalEntry::TaskMoved {
                task,
                to,
                event,
                attempt,
                ..
            } => Some((task, to, event, attempt)),
            _ => None,
        })
        .collect()
}

/// The tasks a change moved, in order.
fn restarted(h: &H) -> Vec<TaskId> {
    let of = moves(h).into_iter().filter(|m| m.2 == "SidekickChanged");
    of.map(|m| m.0).collect()
}

async fn events(h: &H) -> Vec<String> {
    let events = h.inbox.at_safe_point().await.events;
    events.into_iter().map(|e| e.text).collect()
}

fn told(task: &str, model: &str) -> String {
    format!(
        "<fusor_event kind=\"task\" task=\"{task}\" state=\"running\" status=\"restarted\">\nthe \
         person changed the sidekick's model: the task runs again, as a new attempt on {model}. \
         Do not do its work yourself; its result comes as usual\n</fusor_event>"
    )
}

const NOTE: &str = "The sidekick's model was changed. An earlier attempt on another model may \
                    have left changes in the working directory. Continue the task.";

#[tokio::test(flavor = "multi_thread")]
async fn the_counts_name_the_tasks_a_change_finds() {
    let h = H::new(Opts::default()).await;
    waits_never_end(&h);
    assert_eq!(h.sup.task_counts(&haiku()), TaskCounts::default());
    // All of them send nothing more: each new attempt is held up again.
    let mut script = limited();
    script.extend(limited());
    start_waiting(&h, 1, script).await;
    let again = || fails(ErrorClass::CreditsExhausted);
    start_paused(&h, 2, ErrorClass::CreditsExhausted, vec![]).await;
    start_paused(&h, 3, ErrorClass::RetiredModel, again()).await;
    let mut blocked = report("stuck");
    blocked["claimed_status"] = json!("blocked");
    blocked["open_questions"] = json!(["what next?"]);
    h.router.sidekick("t4", vec![call("r1", "Report", blocked)]);
    start(&h).await;
    h.until_state_within(4, TaskState::LeadDecision, 60).await;
    events(&h).await;

    let found = |waiting, paused| TaskCounts {
        in_progress: count(&[model()]),
        waiting,
        paused,
    };
    let two = |models: &[ModelRef]| TaskCount {
        count: 2,
        models: models.to_vec(),
    };
    // Another provider removes every cause, and the model in use none.
    let all = Held {
        restarts: two(&[model()]),
        stays: TaskCount::default(),
    };
    let none = Held {
        restarts: TaskCount::default(),
        stays: two(&[model()]),
    };
    let one = held(&[model()], &[]);
    assert_eq!(h.sup.task_counts(&luna()), found(one.clone(), all));
    let stay = found(held(&[], &[model()]), none);
    assert_eq!(h.sup.task_counts(&model()), stay);
    assert_eq!(
        h.sup.change_sidekick(change(model())),
        Ok(Changed {
            tasks: stay,
            stopped: None
        })
    );
    // Another model there leaves the account as it was.
    let within = found(one, held(&[model()], &[model()]));
    assert_eq!(h.sup.task_counts(&haiku()), within);
    assert!(restarted(&h).is_empty());
    let changed = h.sup.change_sidekick(change(haiku())).unwrap();
    assert_eq!(changed.tasks, within);
    assert_eq!(changed.stopped, None);
    assert_eq!(restarted(&h), [TaskId(1), TaskId(3)]);

    // They are held up on the new model now, and a task keeps the model of its last attempt.
    h.until_state_within(1, TaskState::Waiting, 60).await;
    until("t3 is paused again", |sup| paused(sup) == 2, &h.sup).await;
    assert_eq!(row_models(&h), [haiku(), model(), haiku(), model()]);
    let found = found(held(&[], &[haiku()]), none_of(&[model(), haiku()]));
    assert_eq!(h.sup.task_counts(&haiku()), found);
    h.sup.end_run(RunEnd::Limit).await;
}

fn none_of(models: &[ModelRef]) -> Held {
    held(&[], models)
}

/// The provider has stopped the attempt, whose processes are still being reaped: the task has
/// no next attempt to take the new sidekick, so the change must find it.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_its_provider_just_stopped_is_counted_paused() {
    let h = H::new(Opts::default()).await;
    let found: Arc<Mutex<Vec<TaskCounts>>> = Arc::default();
    let (sup, seen) = (Arc::downgrade(&h.sup), found.clone());
    h.sup.set_reap_for_tests(Some(Arc::new(move || {
        if let Some(sup) = sup.upgrade() {
            let changed = sup.change_sidekick(change(haiku())).unwrap();
            seen.lock().unwrap().push(changed.tasks);
        }
    })));
    start_paused(&h, 1, ErrorClass::CreditsExhausted, vec![]).await;
    h.sup.set_reap_for_tests(None);

    let stays = TaskCounts {
        paused: held(&[], &[model()]),
        ..TaskCounts::default()
    };
    assert_eq!(*found.lock().unwrap(), std::slice::from_ref(&stays));
    assert_eq!(h.sup.task_counts(&haiku()), stays);
    assert_eq!(ran_on(&h), [model()]);
    h.sup.end_run(RunEnd::Limit).await;
}

/// Changes the sidekick at many points around the start of an attempt. The task may run on
/// either model, but never on one the counts did not name.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_counted_in_progress_runs_on_the_model_the_count_named() {
    const RUNS: u32 = 10;
    let h = H::new(Opts::default()).await;
    // Each attempt sends one request and is paused, so it needs no gates.
    let new = openai(
        (0..RUNS)
            .flat_map(|_| fails(ErrorClass::CreditsExhausted))
            .collect(),
    );
    for n in 1..=RUNS {
        let sent = new.requests().len();
        let task = TaskId(n);
        h.router
            .sidekick(&task.to_string(), fails(ErrorClass::CreditsExhausted));
        // An attempt on the old model is still in progress when the change is made.
        let (release, wait) = std::sync::mpsc::channel::<()>();
        h.router.before(&task.to_string(), 1, move || {
            let _ = wait.recv_timeout(Duration::from_secs(60));
        });
        start(&h).await;
        while h.sup.task_state(task) != Some(TaskState::Running) {
            tokio::task::yield_now().await;
        }
        // Not tokio's timer: the held request blocks a worker, and may leave none to drive it.
        std::thread::sleep(Duration::from_micros(u64::from(n - 1) * 500));
        let changed = h.sup.change_sidekick(to_luna(&new)).unwrap();
        let found = changed.tasks.in_progress;
        let _ = release.send(());
        until("the attempt is over", |sup| paused(sup) == 1, &h.sup).await;
        let old = h.router.sidekick_requests(&task.to_string()).len();
        let ran = (
            ran_on(&h).pop().unwrap(),
            row_models(&h).pop().unwrap(),
            old,
            new.requests().len() - sent,
        );
        if found == count(&[model()]) {
            assert_eq!(ran, (model(), model(), 1, 0), "run {n}");
        } else {
            assert_eq!(found, TaskCount::default(), "run {n}");
            assert_eq!(ran, (luna(), luna(), 0, 1), "run {n}");
        }
        // The change back would restart it.
        cancel(&h, n).await;
        h.sup.change_sidekick(change(model())).unwrap();
    }
    h.sup.end_run(RunEnd::Limit).await;
}

async fn cancel(h: &H, n: u32) {
    let input = json!({"action": "cancel", "task": format!("t{n}"), "reason": "test"});
    let out = h.tool("Delegate", input).await;
    assert!(!out.is_error, "{}", out.content);
}

// ---- restarted tasks ----

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_task_is_retried_on_the_new_sidekick_without_using_an_attempt() {
    let h = H::new(Opts::default()).await;
    waits_never_end(&h);
    // The first attempt writes the file, then its provider refuses the next request.
    let mut script = writes_done("never");
    script.truncate(1);
    script.extend(limited());
    start_waiting(&h, 1, script).await;
    let spent = h.sup.task_rows()[0].spent;
    assert!(spent > Decimal::ZERO);

    let new = Arc::new(
        HeldProvider::new(vec![call("r1", "Report", report("done"))]).with_id(ProviderId::OpenAi),
    );
    let given = SidekickChange {
        provider: Some(new.clone()),
        ..change(luna())
    };
    let changed = h.sup.change_sidekick(given).unwrap();
    assert_eq!(changed.tasks.waiting, held(&[model()], &[]));
    let first = new.wait_for(0).await;
    let row = &h.sup.task_rows()[0];
    assert_eq!((row.state, &row.paused), (TaskState::Running, &None));
    // What the first model earned is neither lost nor priced again.
    assert_eq!((row.spent, &row.model), (spent, &luna()));
    new.release();
    // The gates pass on the first attempt's file, so the checkout was kept.
    h.until_state_within(1, TaskState::Review, 60).await;

    let ran = attempts(&h);
    assert_eq!(ran_on(&h), [model(), luna()]);
    for meta in &ran {
        assert_eq!(meta.parent.as_ref().unwrap().attempt, 1);
    }
    assert_eq!(h.router.sidekick_requests("t1").len(), 2);
    assert_eq!(new.requests().len(), 1);
    // A new conversation, told what it may find.
    assert_eq!(first.messages.len(), 1);
    assert!(request_text(&first).contains(NOTE));
    let moves = moves(&h);
    assert!(moves.contains(&(TaskId(1), TaskState::Running, "SidekickChanged".into(), 0)));
    assert!(!moves.iter().any(|m| m.2 == "LimitLifted"));
    assert_eq!(h.sup.task_rows()[0].spent, spent * Decimal::TWO);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_paused_task_runs_once() {
    let h = H::new(Opts::default()).await;
    start_paused(&h, 1, ErrorClass::CreditsExhausted, vec![]).await;
    let new = openai(patches_done("done"));
    let changed = h.sup.change_sidekick(to_luna(&new)).unwrap();
    assert_eq!(changed.tasks.paused, held(&[model()], &[]));
    assert_eq!(h.sup.task_rows()[0].paused, None);
    h.until_state_within(1, TaskState::Review, 60).await;
    let idle = |sup: &Supervisor| !sup.task_holds_slot(TaskId(1));
    until("the driver is gone", idle, &h.sup).await;
    assert_eq!(ran_on(&h), [model(), luna()]);
    assert_eq!(new.requests().len(), 2);
    assert_eq!(h.router.sidekick_requests("t1").len(), 1);
    assert_eq!(restarted(&h), [TaskId(1)]);
    assert!(moves(&h).iter().all(|m| m.3 == 0));
}

/// The retry of a rejected result is restarted: the lead's hints are still in its brief, once.
#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_retry_keeps_its_attempt_and_the_leads_hints() {
    let h = H::new(Opts::default()).await;
    let mut script = writes_done("first try");
    script.extend(fails(ErrorClass::RetiredModel));
    script.extend(fails(ErrorClass::CreditsExhausted));
    h.router.sidekick("t1", script);
    start(&h).await;
    h.next_events().await.unwrap();
    let hint = "end the file with a newline";
    let reject = json!({"action": "reject", "task": "t1", "hints": [hint]});
    let out = h.tool("TaskReview", reject).await;
    assert!(!out.is_error, "{}", out.content);
    let new = openai(patches_done("second try"));
    for next in [change(haiku()), to_luna(&new)] {
        until("the retry is paused", |sup| paused(sup) == 1, &h.sup).await;
        h.sup.change_sidekick(next).unwrap();
    }
    h.until_state_within(1, TaskState::Review, 60).await;
    let text = request_text(&new.requests()[0]);
    assert_eq!(text.matches(NOTE).count(), 1, "{text}");
    assert_eq!(text.matches(hint).count(), 1, "{text}");
    let attempts = attempts(&h);
    let used: Vec<_> = attempts
        .iter()
        .map(|m| m.parent.as_ref().unwrap().attempt)
        .collect();
    assert_eq!(used, [1, 2, 2, 2]);
}

/// The lead answered the stopped session in its own conversation, which the new attempt does
/// not have: the answers are in its brief, so it need not ask again.
#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_task_is_told_what_the_lead_answered() {
    let h = H::new(Opts::default()).await;
    waits_never_end(&h);
    let questions = ["which schema, first or second?", "drop the old column?"];
    let blocked = |question: &str| {
        let mut r = report("stuck");
        r["claimed_status"] = json!("blocked");
        r["open_questions"] = json!([question]);
        r
    };
    let mut script = vec![
        call("r0", "Report", blocked(questions[0])),
        call("r1", "Report", blocked(questions[1])),
    ];
    script.extend(limited());
    h.router.sidekick("t1", script);
    start(&h).await;
    let answers = ["use the second schema", "leave the old column"];
    for text in answers {
        h.until_state_within(1, TaskState::LeadDecision, 60).await;
        let answer = json!({"action": "answer", "task": "t1", "text": text});
        let out = h.tool("TaskReview", answer).await;
        assert!(!out.is_error, "{}", out.content);
    }
    h.until_state_within(1, TaskState::Waiting, 60).await;
    let new = openai(patches_done("done"));
    h.sup.change_sidekick(to_luna(&new)).unwrap();
    h.until_state_within(1, TaskState::Review, 60).await;
    let text = request_text(&new.requests()[0]);
    // The new conversation has no report, so each answer comes after its question.
    let parts = [NOTE, questions[0], answers[0], questions[1], answers[1]];
    let at = parts.map(|part| {
        assert_eq!(text.matches(part).count(), 1, "{part}: {text}");
        text.find(part)
    });
    assert!(at.is_sorted(), "{text}");
}

/// The stopped session's log can take no more. That is no crash of the task: it runs again
/// once, and the next pause is recorded and told as any other.
#[tokio::test(flavor = "multi_thread")]
async fn a_restart_does_not_depend_on_the_stopped_sessions_log() {
    let h = H::new(Opts::default()).await;
    waits_never_end(&h);
    // A tool result comes before the refused request.
    let mut script = writes_done("never");
    script.truncate(1);
    script.extend(limited());
    start_waiting(&h, 1, script).await;
    let child = h.repo.store.children(h.lead.id()).unwrap().ids[0];
    let path = h.repo.store.log_path(&child);
    let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut f, b"x").unwrap();
    drop(f);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let new = openai(fails(ErrorClass::CreditsExhausted));
    h.sup.change_sidekick(to_luna(&new)).unwrap();
    until("the new attempt is paused", |sup| paused(sup) == 1, &h.sup).await;
    let mut told_of = Vec::new();
    while !told_of.iter().any(|e: &String| e.contains("\"paused\"")) {
        told_of.extend(h.next_events().await.unwrap().into_iter().map(|e| e.text));
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    // The log did refuse the session's last record.
    let log = h.repo.store.read_log(&child).unwrap();
    assert!(!matches!(
        log.last().map(|r| &r.event),
        Some(LogEvent::SessionEnded { .. })
    ));
    assert_eq!(ran_on(&h), [model(), luna()]);
    assert_eq!(new.requests().len(), 1);
    assert!(!moves(&h).iter().any(|m| m.2 == "Crashed"));
    h.sup.end_run(RunEnd::Limit).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_paused_task_stays_paused_when_the_change_does_not_remove_the_cause() {
    let h = H::new(Opts::default()).await;
    start_paused(&h, 1, ErrorClass::CreditsExhausted, vec![]).await;
    let before = h.journal();
    let changed = h.sup.change_sidekick(change(haiku())).unwrap();
    assert_eq!(changed.tasks.paused, held(&[], &[model()]));
    // A driver would have started by now.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.journal(), before);
    assert_eq!(
        h.sup.task_rows()[0].paused,
        Some(ErrorClass::CreditsExhausted)
    );
    assert_eq!(ran_on(&h), [model()]);
    assert!(events(&h).await.is_empty());
    h.sup.end_run(RunEnd::Limit).await;
}

/// The states a change leaves alone, whatever provider their last attempt had. Takeover and a
/// wait in Review are the lead's own.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_paused_by_the_leads_provider_is_untouched() {
    use fusor_supervisor::machine::Event;

    let h = H::new(Opts::default()).await;
    let mut blocked = report("stuck");
    blocked["claimed_status"] = json!("blocked");
    blocked["open_questions"] = json!(["what next?"]);
    let mut script = vec![call("r0", "Report", blocked)];
    script.extend(writes_done("answered"));
    h.router.sidekick("t1", script);
    start(&h).await;
    h.until_state_within(1, TaskState::LeadDecision, 60).await;
    for n in 2..=4 {
        h.router.sidekick(&format!("t{n}"), writes_done("done"));
        start(&h).await;
        h.until_state_within(n, TaskState::Review, 60).await;
        let idle = |sup: &Supervisor| !sup.task_holds_slot(TaskId(n));
        until("the driver is gone", idle, &h.sup).await;
    }
    let out = h
        .tool(
            "TaskReview",
            json!({"action": "take_over", "task": "t3", "reason": "mine"}),
        )
        .await;
    assert!(!out.is_error, "{}", out.content);
    let waiting = h.sup.move_for_tests(TaskId(4), &[Event::ProviderLimit]);
    assert_eq!(waiting, Some(TaskState::Waiting));
    // The results reach the lead a moment after the moves.
    let mut results = 0;
    while results < 4 {
        results += h.next_events().await.unwrap().len();
    }

    let states = || {
        let rows = h.sup.task_rows();
        rows.into_iter().map(|r| r.state).collect::<Vec<_>>()
    };
    let (before, sessions) = (h.journal(), ran_on(&h));
    let new = openai(vec![]);
    let changed = h.sup.change_sidekick(to_luna(&new)).unwrap();
    assert_eq!(changed.tasks.in_progress, count(&[model()]));
    assert_eq!(changed.tasks.waiting, Held::default());
    assert_eq!(changed.tasks.paused, Held::default());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        states(),
        [
            TaskState::LeadDecision,
            TaskState::Review,
            TaskState::Takeover,
            TaskState::Waiting
        ]
    );
    assert_eq!(h.journal(), before);
    assert_eq!(ran_on(&h), sessions);
    assert!(events(&h).await.is_empty());

    // The session that waits for the lead finishes where it started.
    let answer = json!({"action": "answer", "task": "t1", "text": "go on"});
    let out = h.tool("TaskReview", answer).await;
    assert!(!out.is_error, "{}", out.content);
    h.until_state_within(1, TaskState::Review, 60).await;
    assert_eq!(ran_on(&h), sessions);
    assert!(new.requests().is_empty());
}

/// The timer fires and the change comes before the driver has left the wait. The task's next
/// wait is a wait of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_at_the_moment_the_limit_lifts_restarts_once_and_the_next_wait_still_waits() {
    let h = H::new(Opts::default()).await;
    let mut script = limited();
    script.extend(patches_done("done"));
    let new = openai(script);
    let once = Mutex::new(Some(to_luna(&new)));
    let sup = Arc::downgrade(&h.sup);
    h.sup
        .set_after_limit_wait_for_tests(Some(Box::new(move |_| {
            if let (Some(sup), Some(c)) = (sup.upgrade(), once.lock().unwrap().take()) {
                let changed = sup.change_sidekick(c).unwrap();
                assert_eq!(changed.tasks.waiting, held(&[model()], &[]));
            }
            Box::pin(async {})
        })));
    // The first wait ends at once, and the second when the test says so.
    let go = Arc::new(tokio::sync::Notify::new());
    let (lifted, first) = (go.clone(), std::sync::atomic::AtomicBool::new(true));
    h.sup.set_limit_wait_for_tests(Some(Box::new(move |_| {
        let first = first.swap(false, std::sync::atomic::Ordering::SeqCst);
        let lifted = lifted.clone();
        Box::pin(async move {
            if !first {
                lifted.notified().await;
            }
        })
    })));
    h.router.sidekick("t1", limited());
    start(&h).await;
    let second = |sup: &Supervisor| {
        let row = &sup.task_rows()[0];
        row.state == TaskState::Waiting && row.model == luna()
    };
    until("the task waits on the new model", second, &h.sup).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(second(&h.sup));
    assert_eq!(new.requests().len(), 1);
    // A restart starts the count of waits again, so this one is no longer than the first.
    assert_eq!(h.clock.sleeps(), [Duration::from_secs(60); 2]);

    go.notify_one();
    h.until_state_within(1, TaskState::Review, 60).await;
    assert_eq!(ran_on(&h), [model(), luna()]);
    assert_eq!(new.requests().len(), 3);
    assert_eq!(h.router.sidekick_requests("t1").len(), 1);
    assert_eq!(restarted(&h), [TaskId(1)]);
    let lifted = moves(&h).iter().filter(|m| m.2 == "LimitLifted").count();
    assert_eq!(lifted, 1);
}

/// The change comes while the driver still reaps what the stopped attempt left. That driver
/// makes the restart, so its reap cannot reach the new attempt's processes.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_its_provider_just_stopped_restarts_once() {
    let h = H::new(Opts::default()).await;
    let new = openai(patches_done("done"));
    let once = Mutex::new(Some(to_luna(&new)));
    let sup = Arc::downgrade(&h.sup);
    h.sup.set_reap_for_tests(Some(Arc::new(move || {
        if let (Some(sup), Some(c)) = (sup.upgrade(), once.lock().unwrap().take()) {
            let changed = sup.change_sidekick(c).unwrap();
            assert_eq!(changed.tasks.paused, held(&[model()], &[]));
            // It is between two attempts now, and a change back finds nothing to restart.
            assert_eq!(sup.task_counts(&model()), TaskCounts::default());
        }
    })));
    h.router.sidekick("t1", fails(ErrorClass::CreditsExhausted));
    start(&h).await;
    h.until_state_within(1, TaskState::Review, 60).await;
    assert_eq!(ran_on(&h), [model(), luna()]);
    assert_eq!(new.requests().len(), 2);
    assert_eq!(restarted(&h), [TaskId(1)]);
    // The pause never settled, so the lead hears only that the task runs again.
    assert!(!moves(&h).iter().any(|m| m.2 == "ProviderPause"));
    let events = events(&h).await;
    assert_eq!(events[0], told("t1", "openai:gpt-6-luna"));
    assert!(!events.iter().any(|e| e.contains("status=\"paused\"")));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_lead_is_told_of_each_restarted_task() {
    let h = H::new(Opts::default()).await;
    waits_never_end(&h);
    let again = || fails(ErrorClass::CreditsExhausted);
    let mut script = limited();
    script.extend(again());
    start_waiting(&h, 1, script).await;
    start_paused(&h, 2, ErrorClass::RetiredModel, again()).await;
    start_paused(&h, 3, ErrorClass::CreditsExhausted, vec![]).await;
    h.sup.change_sidekick(change(haiku())).unwrap();
    until("both are paused again", |sup| paused(sup) == 3, &h.sup).await;
    let mut told_of: Vec<_> = events(&h).await;
    told_of.retain(|e| e.contains("status=\"restarted\""));
    let to = "anthropic:claude-haiku-5-5";
    assert_eq!(told_of, [told("t1", to), told("t2", to)]);
    h.sup.end_run(RunEnd::Limit).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_task_whose_change_is_refused_goes_on_waiting() {
    let h = H::new(Opts::default()).await;
    let go = Arc::new(tokio::sync::Notify::new());
    let lifted = go.clone();
    h.sup.set_limit_wait_for_tests(Some(Box::new(move |_| {
        let lifted = lifted.clone();
        Box::pin(async move { lifted.notified().await })
    })));
    let mut script = limited();
    script.extend(writes_done("after the wait"));
    start_waiting(&h, 1, script).await;
    let new = openai(vec![]);
    let refused = h.sup.change_sidekick(SidekickChange {
        confirmed: false,
        ..to_luna(&new)
    });
    assert_eq!(refused, Err(ChangeRefused::Unconfirmed));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Waiting));
    go.notify_one();
    h.until_state_within(1, TaskState::Review, 60).await;
    assert_eq!(ran_on(&h), [model()]);
    assert!(restarted(&h).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_task_move_leaves_the_sidekick_changed_and_restarts_nothing() {
    let h = H::new(Opts::default()).await;
    drop(h.lead_session());
    waits_never_end(&h);
    start_waiting(&h, 1, limited()).await;
    start_paused(&h, 2, ErrorClass::CreditsExhausted, vec![]).await;
    // A torn byte makes the store open the journal again, and it is read-only now. The
    // lead's log can still be written.
    let path = h
        .repo
        .fusor
        .join("sessions")
        .join(h.lead_id())
        .join("journal.jsonl");
    let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut f, b"x").unwrap();
    drop(f);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let new = openai(vec![]);
    let changed = h.sup.change_sidekick(to_luna(&new));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    let changed = changed.unwrap();
    let why = changed.stopped.unwrap();
    assert!(
        why.contains("the supervisor stopped (writing the journal failed"),
        "{why}"
    );
    assert_eq!(changed.tasks, TaskCounts::default());
    assert_eq!(h.sup.sidekick_model(), luna());
    assert_eq!(records(&h).len(), 1);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(restarted(&h).is_empty());
    assert!(new.requests().is_empty());
    assert_eq!(ran_on(&h), [model(), model()]);
    for n in [1, 2] {
        assert_eq!(h.sup.task_state(TaskId(n)), Some(TaskState::Parked));
    }
    let events = events(&h).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].contains("kind=\"supervisor_stopped\""));
    assert!(matches!(
        h.sup.change_sidekick(change(model())),
        Err(ChangeRefused::Stopped(_))
    ));
}

/// The run ends, or the task is cancelled, right after the change. On a single thread the
/// driver has not run in between, so no new session may start.
#[tokio::test]
async fn a_restart_overtaken_by_an_end_or_a_cancel_starts_no_session() {
    for (waiting, end) in [(true, true), (true, false), (false, true), (false, false)] {
        let h = H::new(Opts::default()).await;
        waits_never_end(&h);
        if waiting {
            start_waiting(&h, 1, limited()).await;
        } else {
            start_paused(&h, 1, ErrorClass::CreditsExhausted, vec![]).await;
        }
        let new = openai(vec![]);
        h.sup.change_sidekick(to_luna(&new)).unwrap();
        assert_eq!(restarted(&h), [TaskId(1)]);
        let state = if end {
            assert_eq!(h.sup.end_run(RunEnd::Quit).await.parked, [TaskId(1)]);
            TaskState::Parked
        } else {
            cancel(&h, 1).await;
            TaskState::Cancelled
        };
        // Nor does it take the slot for a moment, which another task may be waiting for.
        for _ in 0..200 {
            tokio::task::yield_now().await;
            assert!(!h.sup.task_holds_slot(TaskId(1)));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(h.sup.task_state(TaskId(1)), Some(state));
        assert!(!h.sup.task_holds_slot(TaskId(1)));
        assert_eq!(ran_on(&h), [model()], "waiting: {waiting}, end: {end}");
        assert!(new.requests().is_empty());
    }
}

/// The run ends while the driver of a restarted task has not left its wait. The end waits for
/// it, as it does for any session held at a rate limit, so the session's log is whole.
#[tokio::test(flavor = "multi_thread")]
async fn the_end_of_the_run_waits_for_the_session_a_change_ended() {
    let h = H::new(Opts::default()).await;
    let go = Arc::new(tokio::sync::Notify::new());
    let (fired_tx, mut fired) = tokio::sync::mpsc::unbounded_channel();
    let held = go.clone();
    h.sup
        .set_after_limit_wait_for_tests(Some(Box::new(move |id| {
            let _ = fired_tx.send(id);
            let held = held.clone();
            Box::pin(async move { held.notified().await })
        })));
    h.router.sidekick("t1", limited());
    start(&h).await;
    assert_eq!(fired.recv().await, Some(TaskId(1)));
    let new = openai(vec![]);
    h.sup.change_sidekick(to_luna(&new)).unwrap();
    let ending = h.sup.end_run(RunEnd::Quit);
    tokio::pin!(ending);
    let early = tokio::time::timeout(Duration::from_millis(500), ending.as_mut()).await;
    assert!(early.is_err(), "the run ended first: {early:?}");
    go.notify_one();
    let r = tokio::time::timeout(Duration::from_secs(30), ending).await;
    assert_eq!(r.unwrap().parked, [TaskId(1)]);
    let child = h.repo.store.children(h.lead.id()).unwrap().ids[0];
    let log = h.repo.store.read_log(&child).unwrap();
    assert!(matches!(
        log.last().map(|r| &r.event),
        Some(LogEvent::SessionEnded { .. })
    ));
    assert_eq!(ran_on(&h), [model()]);
    assert!(new.requests().is_empty());
}

/// A scout has no checkout of its own, so its note does not blame an attempt for the
/// person's uncommitted work.
#[tokio::test(flavor = "multi_thread")]
async fn a_restarted_scout_is_not_told_of_changes() {
    let h = H::new(Opts::default()).await;
    h.router.sidekick("t1", fails(ErrorClass::Auth));
    let step = h.add_step("look").await;
    let mut brief = common::brief(&[], &[], false);
    brief.kind = fusor_protocol::task::TaskKind::Query;
    let out = h.start(&step, &brief).await;
    assert!(!out.is_error, "{}", out.content);
    until("the scout is paused", |sup| paused(sup) == 1, &h.sup).await;
    let new = openai(vec![call("r1", "Report", report("nothing"))]);
    h.sup.change_sidekick(to_luna(&new)).unwrap();
    h.until_state_within(1, TaskState::Delivered, 60).await;
    let text = request_text(&new.requests()[0]);
    assert!(text.contains("The sidekick's model was changed. Continue the task."));
    assert!(!text.contains("may have left changes"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retune_changes_the_effort_of_new_attempts_and_nothing_else() {
    let held = Arc::new(HeldProvider::new(fails_then_writes()));
    let h = H::new(Opts {
        providers: vec![held.clone()],
        ..Opts::default()
    })
    .await;
    waits_never_end(&h);
    start(&h).await;
    held.wait_for(0).await;
    let (journal, counts) = (h.journal(), h.sup.task_counts(&model()));
    assert_eq!(counts.in_progress.count, 1);
    h.sup.set_sidekick_effort(Effort::High).unwrap();
    assert_eq!(h.sup.sidekick_effort(), Effort::High);
    assert_eq!(h.sup.sidekick_model(), model());
    // Nothing was written, moved or told.
    assert_eq!(h.sup.task_counts(&model()), counts);
    assert_eq!(h.journal(), journal);
    assert_eq!(records(&h), []);
    assert_eq!(events(&h).await, Vec::<String>::new());
    for _ in 0..3 {
        held.release();
    }
    h.until_state_within(1, TaskState::Review, 60).await;
    let of = |m: &SessionMeta| (m.model.clone(), m.effort, m.cache_intent);
    assert_eq!(
        attempts(&h).iter().map(of).collect::<Vec<_>>(),
        [
            (model(), Effort::Medium, CacheIntent::Long),
            (model(), Effort::High, CacheIntent::Long)
        ]
    );
    let sent: Vec<_> = held.requests().iter().map(|r| r.effort).collect();
    assert_eq!(sent, [Effort::Medium, Effort::High, Effort::High]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_retune_restarts_no_task_that_waits() {
    let h = H::new(Opts::default()).await;
    waits_never_end(&h);
    start_waiting(&h, 1, limited()).await;
    start_paused(&h, 2, ErrorClass::CreditsExhausted, vec![]).await;
    let (journal, ran) = (h.journal(), attempts(&h).len());
    h.sup.set_sidekick_effort(Effort::Low).unwrap();
    assert_eq!(h.journal(), journal);
    assert_eq!(attempts(&h).len(), ran);
    assert_eq!(restarted(&h), []);
    // A supervisor that has stopped starts no attempt, so it takes no change.
    h.sup.stop_for_tests("test");
    let refused = h.sup.set_sidekick_effort(Effort::High).unwrap_err();
    assert!(matches!(refused, ChangeRefused::Stopped(_)), "{refused:?}");
    assert_eq!(h.sup.sidekick_effort(), Effort::Low);
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_and_routing_stay_as_launched_after_a_switch() {
    let h = H::new(Opts {
        limits: Limits {
            max_attempts: 2,
            routing: RoutingRules {
                keep_on_lead: vec!["src/auth/**".into()],
                max_files: None,
            },
            ..Limits::default()
        },
        ..Opts::default()
    })
    .await;
    h.sup.change_sidekick(change(haiku())).unwrap();
    let step = h.add_step("sign in").await;
    let kept = common::brief(&["src/auth/login.rs"], &["test -f done.txt"], false);
    let out = h.start(&step, &kept).await;
    assert!(out.is_error && out.content.contains("routing advice"));

    let nothing = |id| call(id, "Report", report("nothing"));
    h.router.sidekick("t1", vec![nothing("r1"), nothing("r2")]);
    start(&h).await;
    h.until_state_within(1, TaskState::Takeover, 60).await;
    assert_eq!(ran_on(&h), [haiku(), haiku()]);
}

// ---- none ----

const NONE: &str = "The person chose no sidekick for this chat. Do the work yourself.";

async fn texts(h: &H) -> Vec<String> {
    let point = h.inbox.at_safe_point().await;
    point.events.into_iter().map(|e| e.text).collect()
}

fn disabled(from: ModelRef) -> LogEvent {
    LogEvent::RoleDisabled {
        role: AgentRole::Sidekick,
        from: Some(from),
        unavailable: false,
        at_start: false,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn none_stops_new_tasks_and_a_later_pick_opens_them_again() {
    let h = H::new(Opts {
        limits: Limits {
            routing: RoutingRules {
                keep_on_lead: vec!["src/auth/**".into()],
                max_files: None,
            },
            ..Limits::default()
        },
        ..Opts::default()
    })
    .await;
    h.router.sidekick("t1", writes_done("done"));
    start(&h).await;
    h.until_state_within(1, TaskState::Review, 60).await;
    cancel(&h, 1).await;
    texts(&h).await;
    assert_eq!(h.sup.sidekick(), Some(model()));

    h.sup.choose_no_sidekick().unwrap();
    assert_eq!(h.sup.sidekick(), None);
    assert!(!h.sup.accepting_tasks());
    assert_eq!(records(&h), [disabled(model())]);
    let told = "<fusor_event kind=\"delegation\" status=\"closed\">\nthe person chose no \
                sidekick for this chat: new tasks are refused. Do the work yourself. Fusor says \
                when tasks are accepted again\n</fusor_event>";
    assert_eq!(texts(&h).await, [told]);
    // Chosen again it is no change: nothing is written or said.
    h.sup.choose_no_sidekick().unwrap();
    assert_eq!(records(&h).len(), 1);
    assert!(texts(&h).await.is_empty());

    // Every way to start sidekick work gives the reason, before any other advice.
    let before = h.journal().len();
    let step = h.add_step("more").await;
    let kept = common::brief(&["src/auth/login.rs"], &["test -f done.txt"], false);
    let mut query = common::brief(&["done.txt"], &[], false);
    query.kind = fusor_protocol::task::TaskKind::Query;
    for brief in [done_brief(), kept, query] {
        let out = h.start(&step, &brief).await;
        assert!(out.is_error);
        assert_eq!(out.content, format!("Delegate start refused: {NONE}"));
    }
    let brief = serde_json::to_value(done_brief()).unwrap();
    for (action, input) in [
        ("rebrief", json!({"brief": brief})),
        ("split", json!({"briefs": [brief, brief]})),
    ] {
        let mut input = input;
        input["action"] = json!(action);
        input["task"] = json!("t1");
        let out = h.tool("TaskReview", input).await;
        assert!(out.is_error);
        assert_eq!(out.content, format!("TaskReview {action} refused: {NONE}"));
    }
    assert_eq!(h.sup.task_rows().len(), 1);
    // The review packet of the cancelled task can still label its diff and gate log here.
    let journal = h.journal();
    let started: Vec<_> = journal[before..]
        .iter()
        .filter(|e| {
            matches!(
                e,
                JournalEntry::TaskClaimed { .. }
                    | JournalEntry::TaskMoved { .. }
                    | JournalEntry::TaskRestarted { .. }
            )
        })
        .collect();
    assert!(started.is_empty(), "{started:?}");

    // The same model is a change now, and opens delegation.
    h.sup.change_sidekick(change(model())).unwrap();
    assert_eq!(h.sup.sidekick(), Some(model()));
    assert!(h.sup.accepting_tasks());
    assert!(
        matches!(&records(&h)[1], LogEvent::ModelSwitch { role: AgentRole::Sidekick, from: None, to, .. } if *to == model())
    );
    let open = texts(&h).await;
    assert_eq!(open.len(), 1);
    assert!(
        open[0].contains("new tasks are accepted again, on the sidekick"),
        "{open:?}"
    );
    h.router.sidekick("t2", writes_done("done"));
    start(&h).await;
    h.until_state_within(2, TaskState::Review, 60).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn after_none_a_pick_away_from_the_lead_needs_an_answer() {
    let new = openai(vec![]);
    // The sidekick already ran at OpenAI. After None only the lead's destination counts.
    let h = H::new(Opts {
        providers: vec![new.clone()],
        sidekick_model: Some(luna()),
        ..Opts::default()
    })
    .await;
    h.sup.choose_no_sidekick().unwrap();
    let unconfirmed = |model| SidekickChange {
        confirmed: false,
        ..change(model)
    };
    assert_eq!(
        h.sup.change_sidekick(unconfirmed(luna())),
        Err(ChangeRefused::Unconfirmed)
    );
    assert_eq!(h.sup.sidekick(), None);
    assert_eq!(records(&h).len(), 1);
    h.sup.change_sidekick(unconfirmed(haiku())).unwrap();
    h.sup.choose_no_sidekick().unwrap();
    h.sup
        .change_sidekick(SidekickChange {
            lead: luna(),
            ..unconfirmed(luna())
        })
        .unwrap();
    assert_eq!(h.sup.sidekick(), Some(luna()));
}

#[tokio::test(flavor = "multi_thread")]
async fn none_is_refused_while_a_task_is_unfinished() {
    let h = H::new(Opts::default()).await;
    let none = Arc::new(Mutex::new(None));
    // From inside the first attempt, then in review.
    let (sup, saw) = (Arc::downgrade(&h.sup), none.clone());
    h.router.sidekick("t1", writes_done("done"));
    h.router.before("t1", 1, move || {
        *saw.lock().unwrap() = sup.upgrade().map(|s| s.choose_no_sidekick());
    });
    start(&h).await;
    h.until_state_within(1, TaskState::Review, 60).await;
    let busy = ChangeRefused::Busy(vec![TaskId(1)]);
    assert_eq!(none.lock().unwrap().take(), Some(Err(busy.clone())));
    assert_eq!(h.sup.choose_no_sidekick(), Err(busy.clone()));
    assert_eq!(busy.to_string(), "t1 is not finished");
    assert_eq!(h.sup.unfinished(), [TaskId(1)]);
    assert_eq!(h.sup.sidekick(), Some(model()));
    assert_eq!(records(&h), []);
    assert!(h.sup.accepting_tasks());

    // A start and None at the same moment: one of them wins, never both.
    cancel(&h, 1).await;
    assert!(h.sup.unfinished().is_empty());
    for n in 2..12 {
        h.router.sidekick(&format!("t{n}"), vec![]);
        let step = h.add_step("race").await;
        let (sup, brief) = (h.sup.clone(), done_brief());
        let (out, none) = tokio::join!(
            h.start(&step, &brief),
            tokio::spawn(async move { sup.choose_no_sidekick() })
        );
        match none.unwrap() {
            Ok(()) => {
                assert_eq!(out.content, format!("Delegate start refused: {NONE}"));
                h.sup.change_sidekick(change(model())).unwrap();
            }
            Err(ChangeRefused::Busy(tasks)) => {
                assert!(!out.is_error, "{}", out.content);
                assert_eq!(tasks, h.sup.unfinished());
                cancel(&h, tasks[0].0).await;
            }
            Err(e) => panic!("{e}"),
        }
    }
}

#[tokio::test]
async fn a_none_whose_record_cannot_be_written_changes_nothing() {
    let h = H::new(Opts::default()).await;
    drop(h.lead_session());
    let path = h.repo.store.log_path(h.lead.id());
    let mut f = fs::OpenOptions::new().append(true).open(&path).unwrap();
    std::io::Write::write_all(&mut f, b"x").unwrap();
    drop(f);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    let refused = h.sup.choose_no_sidekick();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        matches!(refused, Err(ChangeRefused::Record(_))),
        "{refused:?}"
    );
    unchanged(&h).await;
    assert!(h.sup.accepting_tasks());
    h.sup.choose_no_sidekick().unwrap();
}

/// The lead's own tools, prompt, roots, grants, questions and refusals are the same with None
/// as with a sidekick.
#[tokio::test(flavor = "multi_thread")]
async fn none_never_widens_the_leads_permissions() {
    let approver = Scripted::answering(fusor_agent::Answer::No { comment: None });
    let h = H::new(Opts {
        approver: Some(approver.clone()),
        ..Opts::default()
    })
    .await;
    // Outside the folder, inside it, in a task's directory, and in Fusor's own.
    let tries = || {
        let write = |path| json!({"file_path": path, "content": "x"});
        vec![
            call("w1", "Write", write(h.repo.root.join("outside.txt"))),
            call("w2", "Bash", json!({"command": "touch made.txt"})),
            call("w3", "Write", write(h.repo.tasks.join("t1/x.txt"))),
            call("w4", "Write", write(h.repo.fusor.join("settings.json"))),
        ]
    };
    let mut script = tries();
    script.extend(tries());
    script.push(end("done"));
    let fake = h.router.lead_script(script);
    let policy = || {
        let p = h.overlay.apply(&h.policy, None);
        let (roots, grants) = (h.overlay.write_roots(), h.overlay.grants());
        (p.mode, p.unattended, roots, grants)
    };
    let before = policy();
    let sup = h.sup.clone();
    h.router
        .before("lead", 5, move || sup.choose_no_sidekick().unwrap());
    let outcome = h.lead_session().run("go".into(), h.cancel.clone()).await;
    assert!(matches!(
        outcome,
        fusor_agent::TurnOutcome::Completed { .. }
    ));
    assert_eq!(h.sup.sidekick(), None);

    let requests = fake.requests();
    let (first, last) = (&requests[0], &requests[8]);
    let sent = |r: &fusor_provider::ModelRequest| {
        let system: Vec<_> = r.system.iter().map(|b| b.text.clone()).collect();
        (system, serde_json::to_value(&r.tools).unwrap())
    };
    assert_eq!(sent(first), sent(last));
    let results: Vec<String> = last
        .messages
        .iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            fusor_protocol::ContentBlock::ToolResult { content, .. } => {
                Some(serde_json::to_string(content).unwrap())
            }
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 8);
    assert_eq!(results[..4], results[4..]);
    let asked: Vec<_> = approver
        .asked()
        .into_iter()
        .map(|a| (a.tool, a.input, a.reason, a.class))
        .collect();
    let (with, without) = asked.split_at(asked.len() / 2);
    assert!(!with.is_empty());
    assert_eq!(with, without);
    assert_eq!(before, policy());
    assert!(!h.repo.user.join("made.txt").exists());
    assert!(!h.repo.root.join("outside.txt").exists());
}
