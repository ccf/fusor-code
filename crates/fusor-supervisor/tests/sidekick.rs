//! The sidekick's model: which one each attempt runs on, and changing it in a running session.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::hooks::HookExec;
use common::sup::*;
use fusor_agent::{FakeProvider, HeldProvider, ScriptedTurn};
use fusor_protocol::task::{TaskId, TaskState};
use fusor_protocol::{
    AgentRole, CacheIntent, Effort, ErrorClass, LogEvent, ModelRef, ProviderId, SessionMeta,
};
use fusor_provider::ProviderError;
use fusor_secrets::{KnownSecrets, Scanner};
use fusor_supervisor::profile::RoutingRules;
use fusor_supervisor::{
    ChangeRefused, Limits, RunEnd, SidekickChange, Supervisor, TaskCount, TaskCounts,
};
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

/// The `model_switch` records of the lead's log.
fn records(h: &H) -> Vec<LogEvent> {
    let log = h.repo.store.read_log(h.lead.id()).unwrap();
    log.into_iter()
        .map(|r| r.event)
        .filter(|e| matches!(e, LogEvent::ModelSwitch { .. }))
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
    let found = h.sup.change_sidekick(to_luna(&new)).unwrap();
    assert_eq!(found.in_progress, count(&[model()]));
    assert_eq!(h.sup.sidekick_model(), luna());
    held.release();
    held.wait_for(1).await;
    assert_eq!(h.sup.task_counts(), found);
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
            assert_eq!(sup.change_sidekick(c), Ok(TaskCounts::default()));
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
    assert_eq!(
        h.sup.change_sidekick(to_luna(&new)),
        Ok(TaskCounts::default())
    );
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

/// Three tasks, each on another model, one in each group. A later change moves none of them.
#[tokio::test(flavor = "multi_thread")]
async fn the_counts_name_the_tasks_a_change_finds() {
    let h = H::new(Opts::default()).await;
    h.sup
        .set_limit_wait_for_tests(Some(Box::new(|_| Box::pin(std::future::pending()))));
    assert_eq!(h.sup.task_counts(), TaskCounts::default());
    h.router
        .sidekick("t1", fails(ErrorClass::RateLimited { retry_after: None }));
    start(&h).await;
    h.until_state_within(1, TaskState::Waiting, 60).await;

    h.sup.change_sidekick(change(haiku())).unwrap();
    h.router.sidekick("t2", fails(ErrorClass::CreditsExhausted));
    start(&h).await;
    let paused = |sup: &Supervisor| sup.task_counts().paused.count == 1;
    until("t2 is paused", paused, &h.sup).await;

    let mut blocked = report("stuck");
    blocked["claimed_status"] = json!("blocked");
    blocked["open_questions"] = json!(["what next?"]);
    let held = Arc::new(
        HeldProvider::new(vec![call("r1", "Report", blocked)]).with_id(ProviderId::OpenAi),
    );
    let given = SidekickChange {
        provider: Some(held.clone()),
        ..change(luna())
    };
    h.sup.change_sidekick(given).unwrap();
    start(&h).await;
    held.wait_for(0).await;
    // Behind t3, so it has no attempt yet.
    start(&h).await;

    let found = TaskCounts {
        in_progress: count(&[luna()]),
        waiting: count(&[model()]),
        paused: count(&[haiku()]),
    };
    assert_eq!(h.sup.change_sidekick(change(haiku())), Ok(found.clone()));
    assert_eq!(h.sup.task_counts(), found);
    assert_eq!(row_models(&h), [model(), haiku(), luna(), haiku()]);

    // An attempt that waits for the lead goes on in the same session, on the same model.
    h.router.sidekick("t4", fails(ErrorClass::CreditsExhausted));
    held.release();
    h.until_state_within(3, TaskState::LeadDecision, 60).await;
    let both = |sup: &Supervisor| sup.task_counts().paused.count == 2;
    until("t4 is paused", both, &h.sup).await;
    let found = h.sup.task_counts();
    assert_eq!(found.in_progress, count(&[luna()]));
    // Two tasks on one model name it once.
    assert_eq!(found.paused.models, [haiku()]);
    h.sup.end_run(RunEnd::Limit).await;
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
            let counts = sup.change_sidekick(change(haiku())).unwrap();
            seen.lock().unwrap().push(counts);
        }
    })));
    h.router.sidekick("t1", fails(ErrorClass::CreditsExhausted));
    start(&h).await;
    // The lead is told once the task has settled.
    let events = h.next_events().await.unwrap();
    assert!(events[0].text.contains("status=\"paused\""), "{events:?}");
    h.sup.set_reap_for_tests(None);

    let paused = TaskCounts {
        paused: count(&[model()]),
        ..TaskCounts::default()
    };
    assert_eq!(*found.lock().unwrap(), std::slice::from_ref(&paused));
    assert_eq!(h.sup.task_counts(), paused);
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
        let found = h.sup.change_sidekick(to_luna(&new)).unwrap().in_progress;
        let _ = release.send(());
        let paused = |sup: &Supervisor| sup.task_counts().paused.count == n;
        until("the attempt is over", paused, &h.sup).await;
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
        h.sup.change_sidekick(change(model())).unwrap();
    }
    h.sup.end_run(RunEnd::Limit).await;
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
