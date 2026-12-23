//! Plan access in a delegating session, with separate scripted providers for each role.
//!
//! The scripted provider stands on a plan only in a debug build, so this file is
//! empty in a release-mode test run.
#![cfg(debug_assertions)]

mod common;

use std::fs;
use std::sync::Arc;
use std::time::Duration;

use common::sup::*;
use fusor_agent::{CreatedSession, FakeProvider, ScriptedTurn, TurnOutcome};
use fusor_protocol::journal::{
    JournalEntry as J,
    PlanAnswer::{self, *},
    PlanCause::{self, *},
};
use fusor_protocol::task::{TaskId, TaskState};
use fusor_protocol::{ErrorClass, ModelRef, ProviderId, StopReason};
use fusor_provider::ProviderError;
use fusor_supervisor::{PlanStopReport, RunEnd, RunReport, SidekickChange, Supervisor, reconcile};
use serde_json::json;

fn pause(class: ErrorClass) -> Result<ScriptedTurn, ProviderError> {
    Err(ProviderError {
        class,
        status: None,
        message: "scripted pause".into(),
        usage: None,
    })
}

async fn start(h: &H) {
    let step = h.add_step("write done.txt").await;
    let out = h.start(&step, &done_brief()).await;
    assert!(!out.is_error, "{}", out.content);
}

#[tokio::test]
async fn a_key_pause_closes_nothing_and_its_event_text_is_unchanged() {
    let h = H::new(Opts::default()).await;
    drop(h.lead_session());
    h.router
        .sidekick("t1", vec![pause(ErrorClass::CreditsExhausted)]);
    start(&h).await;
    let events = h.next_events().await.unwrap();
    assert_eq!(
        events[0].text,
        "<fusor_event kind=\"task\" task=\"t1\" state=\"running\" status=\"paused\">\nthe sidekick's provider paused the run (credits_exhausted), an error only a person can fix; the task keeps its state\n</fusor_event>"
    );
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Running));
    assert!(!h.sup.task_rows()[0].on_plan);
    assert_eq!(h.sup.plan_stops(), Default::default());
    assert_eq!(
        h.sup.run_report(),
        RunReport {
            paused: vec![(TaskId(1), ErrorClass::CreditsExhausted)],
            ..RunReport::default()
        }
    );
    let status = h.tool("Delegate", json!({"action":"status"})).await;
    assert_eq!(
        status.content,
        r#"[{"task":"t1","step":"s1","state":"running","attempt":1,"step_spend_usd":"0","elapsed_s":0}]"#
    );
    h.router
        .sidekick("t2", vec![pause(ErrorClass::CreditsExhausted)]);
    start(&h).await;
    h.next_events().await.unwrap();
    let parked = vec![TaskId(1), TaskId(2)];
    assert_eq!(
        h.sup.end_run(RunEnd::Limit).await,
        RunReport {
            parked: parked.clone(),
            paused: parked
                .iter()
                .map(|&id| (id, ErrorClass::CreditsExhausted))
                .collect(),
            ..RunReport::default()
        }
    );
    // Paths, hashes and marker identities vary. Pin the entire sequence and
    // the bytes of the pause itself, taken from a key run.
    let journal = h.journal();
    let tags: Vec<_> = journal
        .iter()
        .map(|e| {
            serde_json::to_value(e).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    let task = "plan snapshot task_claimed task_moved mark_created task_moved task_moved step_spend task_moved";
    assert_eq!(
        tags.join(" "),
        format!("session_init {task} {task} task_moved parked task_moved parked")
    );
    assert_eq!(
        serde_json::to_string(&journal[9]).unwrap(),
        r#"{"type":"task_moved","task":"t1","from":"running","to":"running","event":"ProviderPause","attempt":0,"elapsed":{"secs":0,"nanos":0}}"#
    );
    let h = reopen(h, Opts::default()).await;
    assert!(!h.sup.task_rows()[0].on_plan);
    assert_eq!(
        h.sup.run_report(),
        RunReport {
            parked,
            ..RunReport::default()
        }
    );
    let row = h
        .tool("Delegate", json!({"action":"status", "task":"t1"}))
        .await;
    assert_eq!(
        row.content,
        r#"[{"task":"t1","step":"s1","state":"parked","attempt":1,"step_spend_usd":"0"}]"#
    );
}

// The stop is recorded only for a task on the plan, whatever the class says.
#[tokio::test]
async fn a_metered_sidekick_failing_with_the_plan_limit_class_records_nothing() {
    let h = H::new(Opts::default()).await;
    drop(h.lead_session());
    h.router.sidekick("t1", vec![pause(ErrorClass::PlanLimit)]);
    start(&h).await;
    let events = h.next_events().await.unwrap();
    assert_eq!(
        events[0].text,
        "<fusor_event kind=\"task\" task=\"t1\" state=\"running\" status=\"paused\">\nthe sidekick's provider paused the run (plan_limit), an error only a person can fix; the task keeps its state\n</fusor_event>"
    );
    assert!(!h.sup.task_rows()[0].on_plan);
    assert_eq!(h.sup.plan_stops(), Default::default());
    assert_eq!(
        h.sup.run_report(),
        RunReport {
            paused: vec![(TaskId(1), ErrorClass::PlanLimit)],
            ..RunReport::default()
        }
    );
    assert!(
        !h.journal()
            .iter()
            .any(|e| matches!(e, J::PlanAccessStopped { .. }))
    );
    h.router.sidekick("t2", vec![pause(ErrorClass::PlanLimit)]);
    start(&h).await;
    h.next_events().await.unwrap();
    assert_eq!(h.router.sidekick_requests("t2").len(), 1);
    assert_eq!(h.sup.plan_stops(), Default::default());
    h.sup.end_run(RunEnd::Limit).await;
}

async fn reopen(h: H, mut opts: Opts) -> H {
    let id = *h.lead.id();
    let H {
        repo,
        router,
        approver,
        meter: old,
        sup,
        inbox,
        lead,
        ..
    } = h;
    drop((sup, inbox, lead));
    let report = reconcile::run(&repo.store, &repo.paths(None), &repo.repo, None).await;
    assert!(report.errors.is_empty(), "{report:?}");
    let lead = CreatedSession::reopen(&repo.store, &id).unwrap();
    let journal = repo.store.read_journal(&id).unwrap();
    let (d, nonces, stored, meter, overlay, policy, cancel, clock) =
        deps(&repo, &mut opts, &router, &approver, &lead);
    meter.charge(old.spent());
    let fusorignore = d.fusorignore.clone();
    let (sup, inbox) = Supervisor::resume(d, &journal).await.unwrap();
    H {
        repo,
        router,
        approver,
        lead,
        sup,
        inbox,
        nonces,
        stored,
        meter,
        overlay,
        policy,
        cancel,
        clock,
        fusorignore,
    }
}

fn options(router: &Arc<Router>) -> Opts {
    Opts {
        sidekick_model: Some(ModelRef {
            provider: ProviderId::OpenAi,
            model: LUNA.into(),
        }),
        providers: vec![router.clone()],
        ..Opts::default()
    }
}

async fn stopped() -> (H, Arc<Router>) {
    let router = Router::on_plan();
    router.sidekick("t1", vec![pause(ErrorClass::PlanLimit)]);
    let h = H::new(options(&router)).await;
    start(&h).await;
    assert!(
        h.next_events().await.unwrap()[0]
            .text
            .contains("plan_limit")
    );
    (h, router)
}

fn assert_answer(h: &H, answer: PlanAnswer) {
    let entry = J::PlanAccessAnswer {
        cause: PlanLimit,
        answer,
    };
    assert_eq!(h.journal().last(), Some(&entry));
}

fn key() -> Arc<FakeProvider> {
    Arc::new(
        FakeProvider::new(vec![pause(ErrorClass::CreditsExhausted)]).with_id(ProviderId::OpenAi),
    )
}

const REFUSAL: &str = "ChatGPT plan limit reached: the person's plan allowance, or the limit they set for Fusor. The sidekick cannot run until the person acts. Do the work yourself.";

#[tokio::test]
async fn a_plan_pause_pauses_the_task_and_the_lead_carries_on() {
    for class in [ErrorClass::PlanLimit, ErrorClass::SignInEnded] {
        let cause = PlanCause::of(&class).unwrap();
        let router = Router::on_plan();
        router.sidekick("t1", vec![pause(class.clone())]);
        let h = H::new(options(&router)).await;
        let lead = h.router.lead_script(vec![
            end("waiting for the task"),
            turn(
                vec![
                    tool_use("one", "Delegate", json!({"action":"status"})),
                    tool_use("two", "Read", json!({"file_path":"README.md"})),
                ],
                StopReason::ToolUse,
            ),
            end("finished"),
        ]);
        start(&h).await;
        assert!(matches!(
            h.run_lead("go").await,
            TurnOutcome::Completed { .. }
        ));
        let row = &h.sup.task_rows()[0];
        assert_eq!(row.state, TaskState::Running);
        assert_eq!(row.paused, Some(class));
        assert_eq!(router.sidekick_requests("t1").len(), 1);
        let requests = lead.requests();
        assert_eq!(requests.len(), 3);
        assert!(request_text(&requests[1]).contains("the task keeps its state. New tasks are refused until the person acts: Delegate start, and TaskReview rebrief and split. You may cancel this task and do the work yourself."));
        assert_eq!(h.sup.plan_stops().seq, 1);
        assert_eq!(h.sup.plan_stops().closed, [cause]);
        let stops: Vec<_> = h
            .journal()
            .into_iter()
            .filter(|e| matches!(e, J::PlanAccessStopped { .. }))
            .collect();
        assert_eq!(
            stops,
            [J::PlanAccessStopped {
                cause,
                tasks: vec![TaskId(1)]
            }]
        );
    }
}

async fn cancel_and_write(h: &H) {
    let result = h
        .tool(
            "Delegate",
            json!({"action":"cancel","task":"t1","reason":"doing it here"}),
        )
        .await;
    assert!(!result.is_error, "{}", result.content);
    h.router.lead_script(vec![
        call(
            "write",
            "Write",
            json!({"file_path":"done.txt","content":"finished\n"}),
        ),
        end("done"),
    ]);
    assert!(matches!(
        h.run_lead("go").await,
        TurnOutcome::Completed { .. }
    ));
    assert_eq!(
        fs::read_to_string(h.repo.user.join("done.txt")).unwrap(),
        "finished\n"
    );
}

#[tokio::test]
async fn delegation_to_a_plan_sidekick_is_refused_after_a_plan_pause_and_the_lead_may_do_the_work()
{
    let (h, router) = stopped().await;
    let step = h.add_step("another step").await;
    let before = h.journal();
    let out = h.start(&step, &done_brief()).await;
    assert!(out.is_error);
    assert_eq!(out.content, format!("Delegate start refused: {REFUSAL}"));
    assert_eq!(h.journal(), before);
    cancel_and_write(&h).await;
    assert_eq!(router.sidekick_requests("t1").len(), 1);
}

#[tokio::test]
async fn a_rebrief_a_split_and_a_restart_are_refused_while_delegation_is_closed() {
    let router = Router::on_plan();
    let mut blocked = report("stuck");
    blocked["claimed_status"] = json!("blocked");
    blocked["open_questions"] = json!(["what next?"]);
    router.sidekick("t1", vec![call("report", "Report", blocked)]);
    router.sidekick("t2", vec![pause(ErrorClass::PlanLimit)]);
    let h = H::new(options(&router)).await;
    start(&h).await;
    assert!(h.next_events().await.unwrap()[0].text.contains("blocked"));
    start(&h).await;
    assert!(
        h.next_events().await.unwrap()[0]
            .text
            .contains("plan_limit")
    );
    let rebrief = json!({"task":"t1","action":"rebrief","brief":done_brief()});
    for input in [
        rebrief.clone(),
        json!({"task":"t1","action":"split","briefs":[done_brief(),done_brief()]}),
        json!({"task":"t1","action":"rebrief"}),
    ] {
        if input.get("brief").is_none() && input.get("briefs").is_none() {
            fs::write(h.repo.fusor.join("settings.json"), "{}").unwrap();
            h.inbox.at_safe_point().await;
            assert!(
                h.journal()
                    .iter()
                    .any(|e| matches!(e, J::PolicyRebuilt { .. }))
            );
        }
        let before = h.journal();
        let action = input["action"].as_str().unwrap();
        let out = h.tool("TaskReview", input.clone()).await;
        assert!(out.is_error, "{}", out.content);
        assert_eq!(
            out.content,
            format!("TaskReview {action} refused: {REFUSAL}")
        );
        assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::LeadDecision));
        assert_eq!(h.journal(), before);
        assert_eq!(router.sidekick_requests("t1").len(), 1);
        assert_eq!(router.sidekick_requests("t2").len(), 1);
    }
    h.sup.reopen_plan_delegation(PlanLimit, TryAgain).unwrap();
    router.sidekick("t3", vec![pause(ErrorClass::PlanLimit)]);
    let out = h.tool("TaskReview", rebrief).await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Cancelled));
    h.sup.end_run(RunEnd::Limit).await;
}

// The first lead turn ends, then its inbox delivers any queued events.
async fn lead_after_answer(h: &H, opens: bool) {
    let lead = h.router.lead_script(vec![end("done"), end("acknowledged")]);
    assert!(matches!(
        h.run_lead("go").await,
        TurnOutcome::Completed { .. }
    ));
    let requests = lead.requests();
    assert_eq!(requests.len(), if opens { 2 } else { 1 });
    if opens {
        assert!(
            request_text(&requests[1]).contains("the person acted: new tasks are accepted again")
        );
    }
}

#[tokio::test]
async fn reopening_plan_access_keeps_delegation_off_until_the_policy_passes() {
    let router = Router::on_plan();
    router.sidekick("t1", vec![pause(ErrorClass::PlanLimit)]);
    let repo = Repo::new();
    let mut opts = options(&router);
    let base = repo.policy(opts.attended, &opts.allow);
    let path = repo.fusor.join("settings.json");
    opts.reload_policy = Some(Arc::new(move || {
        if path.exists() {
            return Err("invalid settings".into());
        }
        Ok(base.clone())
    }));
    let h = H::try_new(repo, opts).await.unwrap();
    start(&h).await;
    h.next_events().await.unwrap();
    assert_eq!(h.sup.plan_stops().closed, [PlanLimit]);
    let path = h.repo.fusor.join("settings.json");
    fs::write(&path, "not json").unwrap();
    h.inbox.at_safe_point().await;
    h.sup.reopen_plan_delegation(PlanLimit, TryAgain).unwrap();
    assert!(h.sup.plan_stops().closed.is_empty());
    assert!(!h.sup.accepting_tasks());
    fs::remove_file(path).unwrap();
    h.inbox.at_safe_point().await;
    assert!(h.sup.accepting_tasks());
}

#[tokio::test]
async fn after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again() {
    let (h, router) = stopped().await;
    assert!(!h.sup.accepting_tasks());
    assert_eq!(h.sup.task_rows()[0].usage, None);
    h.sup.reopen_plan_delegation(PlanLimit, TryAgain).unwrap();
    assert!(h.sup.accepting_tasks());
    assert_answer(&h, TryAgain);
    lead_after_answer(&h, true).await;
    router.sidekick("t2", vec![pause(ErrorClass::PlanLimit)]);
    start(&h).await;
    h.next_events().await.unwrap();
    let view = h.sup.plan_stops();
    assert_eq!(view.seq, 2);
    assert_eq!(view.closed, [PlanLimit]);
    assert!(!h.sup.accepting_tasks());
    assert_eq!(h.sup.task_rows()[0].paused, Some(ErrorClass::PlanLimit));
    assert_eq!(router.sidekick_requests("t1").len(), 1);
}

// Keep the single sidekick slot occupied until the test releases the request.
fn hold(
    router: &Router,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    std::sync::mpsc::Sender<()>,
) {
    let (sent, entered) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    router.before("t1", 1, move || {
        sent.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(60)).unwrap();
    });
    (entered, release)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_limit_answer_does_not_open_delegation_that_an_ended_sign_in_closed() {
    for first in [ErrorClass::SignInEnded, ErrorClass::PlanLimit] {
        let router = Router::on_plan();
        let second = if first == ErrorClass::PlanLimit {
            ErrorClass::SignInEnded
        } else {
            ErrorClass::PlanLimit
        };
        let causes = [
            PlanCause::of(&first).unwrap(),
            PlanCause::of(&second).unwrap(),
        ];
        router.sidekick("t1", vec![pause(first)]);
        router.sidekick("t2", vec![pause(second)]);
        let (entered, release) = hold(&router);
        let h = H::new(options(&router)).await;
        start(&h).await;
        tokio::time::timeout(Duration::from_secs(60), entered)
            .await
            .unwrap()
            .unwrap();
        start(&h).await;
        release.send(()).unwrap();
        while h.sup.plan_stops().seq < 2 {
            h.next_events().await.unwrap();
        }
        h.inbox.at_safe_point().await;
        assert_eq!(h.sup.plan_stops().closed, causes);
        assert_eq!(
            h.sup.run_report().plan_access,
            Some(PlanStopReport {
                cause: causes[0],
                tasks: vec![(TaskId(1), causes[0]), (TaskId(2), causes[1])],
            })
        );
        assert_eq!(router.sidekick_requests("t1").len(), 1);
        assert_eq!(router.sidekick_requests("t2").len(), 1);
        h.sup.reopen_plan_delegation(PlanLimit, TryAgain).unwrap();
        assert_answer(&h, TryAgain);
        assert_eq!(h.sup.plan_stops().closed, [SignInEnded]);
        lead_after_answer(&h, false).await;
        let step = h.add_step("one more").await;
        let out = h.start(&step, &done_brief()).await;
        assert!(
            out.is_error
                && out
                    .content
                    .starts_with("Delegate start refused: ChatGPT sign-in ended."),
            "{}",
            out.content
        );
    }
}

#[tokio::test]
async fn a_reopen_of_delegation_that_was_never_closed_tells_the_lead_nothing() {
    for answer in [TryAgain, UseKey] {
        let router = Router::on_plan();
        let h = H::new(options(&router)).await;
        h.sup.record_lead_plan_stop(PlanLimit).unwrap();
        assert_eq!(
            h.journal().last(),
            Some(&J::PlanAccessStopped {
                cause: PlanLimit,
                tasks: vec![]
            })
        );
        h.sup.record_plan_answer(PlanLimit, NotNow).unwrap();
        assert_answer(&h, NotNow);
        if answer == UseKey {
            h.sup.use_openai_key(PlanLimit, key()).unwrap();
        } else {
            h.sup.reopen_plan_delegation(PlanLimit, answer).unwrap();
        }
        assert_answer(&h, answer);
        assert_eq!(h.sup.plan_stops().seq, 0);
        lead_after_answer(&h, false).await;
    }
}

#[tokio::test]
async fn the_key_choice_ends_with_the_session_and_is_not_replayed_on_resume_or_clear() {
    let (h, _) = stopped().await;
    drop(h.lead_session());
    let provider = key();
    h.sup.use_openai_key(PlanLimit, provider.clone()).unwrap();
    assert_answer(&h, UseKey);
    assert!(h.next_events().await.unwrap()[0].text.contains("on the person's API key. A paused task stays paused; cancel it and delegate again to redo its work."));
    assert!(h.sup.plan_stops().on_key);
    h.sup.end_run(RunEnd::Quit).await;
    let fresh = Router::on_plan();
    fresh.sidekick("t1", vec![pause(ErrorClass::CreditsExhausted)]);
    let h = reopen(h, options(&fresh)).await;
    h.next_events().await.unwrap();
    assert_eq!(h.sup.plan_stops(), Default::default());
    assert_eq!(fresh.sidekick_requests("t1").len(), 1);
    assert!(provider.requests().is_empty());
    assert!(!h.repo.fusor.join("settings.json").exists());
    assert!(!h.repo.user.join(".fusor/settings.json").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_running_at_the_answer_keeps_its_marking_and_a_plan_lead_moved_to_the_key_is_priced()
 {
    let router = Router::on_plan();
    let (entered, release) = hold(&router);
    router.sidekick(
        "t1",
        vec![
            call("read", "Read", json!({"file_path":"README.md"})),
            pause(ErrorClass::PlanLimit),
        ],
    );
    let h = H::new(options(&router)).await;
    start(&h).await;
    tokio::time::timeout(Duration::from_secs(60), entered)
        .await
        .unwrap()
        .unwrap();
    let provider = key();
    h.sup.use_openai_key(PlanLimit, provider.clone()).unwrap();
    release.send(()).unwrap();
    let event = &h.next_events().await.unwrap()[0].text;
    assert!(event.contains("plan_limit") && !event.contains("New tasks are refused"));
    assert_eq!(router.sidekick_requests("t1").len(), 2);
    assert!(provider.requests().is_empty());
    assert!(h.sup.plan_stops().closed.is_empty());
    start(&h).await;
    assert!(
        h.next_events().await.unwrap()[0]
            .text
            .contains("credits_exhausted")
    );
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(h.sup.run_report().plan_paused, [TaskId(1)]);
    assert_eq!(router.sidekick_requests("t1").len(), 2);
}

#[tokio::test]
async fn use_openai_key_refuses_what_is_not_a_metered_openai_provider() {
    let (h, router) = stopped().await;
    let before = h.journal();
    assert!(
        h.sup
            .use_openai_key(PlanLimit, Arc::new(FakeProvider::default()))
            .is_err()
    );
    assert!(h.sup.use_openai_key(PlanLimit, Router::on_plan()).is_err());
    assert_eq!(h.journal(), before);
    h.sup.reopen_plan_delegation(PlanLimit, TryAgain).unwrap();
    h.next_events().await.unwrap();
    router.sidekick("t2", vec![pause(ErrorClass::PlanLimit)]);
    start(&h).await;
    h.next_events().await.unwrap();
    assert_eq!(router.sidekick_requests("t2").len(), 1);

    let mut opts = options(&router);
    opts.sidekick_model.as_mut().unwrap().model = "no-price".into();
    let h = H::new(opts).await;
    let before = h.journal();
    assert!(h.sup.use_openai_key(PlanLimit, key()).is_err());
    assert_eq!(h.journal(), before);
}

#[tokio::test]
async fn use_openai_key_refuses_a_run_whose_openai_is_already_metered() {
    let metered: Arc<dyn fusor_provider::Provider> =
        Arc::new(FakeProvider::default().with_id(ProviderId::OpenAi));
    let mut opts = options(&Router::new(vec![]));
    opts.providers = vec![metered];
    let h = H::new(opts).await;
    let before = h.journal();
    let provider = key();
    let refused = h.sup.use_openai_key(PlanLimit, provider.clone());
    assert_eq!(
        refused.unwrap_err(),
        "OpenAI requests already use an API key"
    );
    assert_eq!(h.journal(), before);
    assert_eq!(Arc::strong_count(&provider), 1);
    assert!(!h.sup.plan_stops().on_key);
}

// A plan lead whose sidekicks are elsewhere: the supervisor's map has no OpenAI entry.
#[tokio::test]
async fn use_openai_key_accepts_a_run_with_no_openai_entry() {
    let h = H::new(Opts::default()).await;
    let provider = key();
    h.sup.use_openai_key(PlanLimit, provider.clone()).unwrap();
    assert_answer(&h, UseKey);
    assert!(h.sup.plan_stops().on_key);
    assert_eq!(Arc::strong_count(&provider), 2);
}

#[tokio::test]
async fn reopen_plan_delegation_refuses_the_answers_other_methods_own() {
    let (h, _) = stopped().await;
    let before = h.journal();
    let stops = h.sup.plan_stops();
    for answer in [NotNow, UseKey] {
        assert!(h.sup.reopen_plan_delegation(PlanLimit, answer).is_err());
        assert_eq!(h.journal(), before);
        assert_eq!(h.sup.plan_stops(), stops);
    }
    lead_after_answer(&h, false).await;
}

#[tokio::test]
async fn a_failed_answer_write_leaves_plan_delegation_closed() {
    use std::os::unix::fs::PermissionsExt;
    for answer in [TryAgain, UseKey] {
        let (h, _) = stopped().await;
        let before = h.sup.plan_stops();
        // Force a reopen of the append handle, as in journal_write_failure_stops_side_effects.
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
        let provider = key();
        let result = if answer == TryAgain {
            h.sup.reopen_plan_delegation(PlanLimit, answer)
        } else {
            h.sup.use_openai_key(PlanLimit, provider.clone())
        };
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(result.unwrap_err().contains("supervisor stopped"));
        assert_eq!(h.sup.plan_stops(), before);
        // The provider map must not have retained a wrapper around the new client.
        assert_eq!(Arc::strong_count(&provider), 1);
        assert!(
            !h.journal()
                .iter()
                .any(|e| matches!(e, J::PlanAccessAnswer { .. }))
        );
    }
}

/// A confirmed change of the sidekick to `name` at `provider`, whose client the supervisor has.
fn change_to(provider: ProviderId, name: &str) -> SidekickChange {
    SidekickChange {
        model: ModelRef {
            provider,
            model: name.into(),
        },
        lead: model(),
        provider: None,
        effort: fusor_protocol::Effort::Medium,
        cache_intent: fusor_protocol::CacheIntent::Long,
        fusion: None,
        profile: None,
        confirmed: true,
    }
}

#[tokio::test]
async fn a_change_that_lifts_the_plan_refusal_tells_the_lead_delegation_is_open() {
    let (h, _) = stopped().await;
    h.router
        .sidekick("t1", vec![pause(ErrorClass::CreditsExhausted)]);
    let events = async || h.inbox.at_safe_point().await.events;
    assert!(!h.sup.accepting_tasks());
    let change = |provider, name| h.sup.change_sidekick(change_to(provider, name)).unwrap();
    change(ProviderId::Anthropic, HAIKU);
    let open = events().await;
    assert_eq!(open.len(), 2);
    assert_eq!(
        open[0].text,
        "<fusor_event kind=\"delegation\" status=\"open\">\nthe person acted: new tasks are accepted again, on the sidekick anthropic:claude-haiku-5-5.\n</fusor_event>"
    );
    // The task the plan stopped runs again there.
    assert!(
        open[1]
            .text
            .contains("task=\"t1\" state=\"running\" status=\"restarted\"")
    );
    let events_of_t1 = h.next_events().await.unwrap();
    assert!(events_of_t1[0].text.contains("credits_exhausted"));
    assert!(h.sup.accepting_tasks());
    h.router
        .sidekick("t2", vec![pause(ErrorClass::CreditsExhausted)]);
    start(&h).await;
    h.next_events().await.unwrap();
    assert_eq!(h.router.sidekick_requests("t2").len(), 1);
    // The cause still stands for the plan.
    assert_eq!(h.sup.plan_stops().closed, [PlanLimit]);

    // Between two metered models nothing opens, and back on the plan nothing is said.
    for task in ["t1", "t2"] {
        let cancel = json!({"action":"cancel","task":task,"reason":"test"});
        assert!(!h.tool("Delegate", cancel).await.is_error);
    }
    change(ProviderId::Anthropic, MODEL);
    change(ProviderId::OpenAi, LUNA);
    assert!(events().await.is_empty());
    assert!(!h.sup.accepting_tasks());
    let step = h.add_step("one more").await;
    let out = h.start(&step, &done_brief()).await;
    assert_eq!(out.content, format!("Delegate start refused: {REFUSAL}"));
}

/// The plan stop and None close delegation apart: opening one leaves the other closed, and
/// each refusal gives its own reason.
#[tokio::test]
async fn none_and_a_plan_stop_open_separately() {
    const NONE: &str = "The person chose no sidekick for this chat. Do the work yourself.";
    for answer in [TryAgain, UseKey] {
        let (h, _) = stopped().await;
        let cancel = json!({"action":"cancel","task":"t1","reason":"test"});
        assert!(!h.tool("Delegate", cancel).await.is_error);
        let events = async || -> Vec<String> {
            let point = h.inbox.at_safe_point().await;
            point.events.into_iter().map(|e| e.text).collect()
        };
        events().await;
        let refused = async || {
            let step = h.add_step("one more").await;
            let out = h.start(&step, &done_brief()).await;
            assert!(out.is_error);
            out.content
        };
        assert_eq!(
            refused().await,
            format!("Delegate start refused: {REFUSAL}")
        );

        // None is said while it is in force, and it outlasts the answer to the plan stop.
        h.sup.choose_no_sidekick().unwrap();
        assert_eq!(events().await.len(), 1);
        assert_eq!(refused().await, format!("Delegate start refused: {NONE}"));
        if answer == UseKey {
            h.sup.use_openai_key(PlanLimit, key()).unwrap();
        } else {
            h.sup.reopen_plan_delegation(PlanLimit, answer).unwrap();
        }
        assert_eq!(events().await, Vec::<String>::new());
        assert!(!h.sup.accepting_tasks());
        assert_eq!(refused().await, format!("Delegate start refused: {NONE}"));
        let luna = || change_to(ProviderId::OpenAi, LUNA);
        h.sup.change_sidekick(luna()).unwrap();
        assert!(h.sup.accepting_tasks());
        assert_eq!(events().await.len(), 1);
    }

    // A pick lifts None alone: the plan stop is then the reason, until its own answer.
    let (h, _) = stopped().await;
    let cancel = json!({"action":"cancel","task":"t1","reason":"test"});
    assert!(!h.tool("Delegate", cancel).await.is_error);
    h.sup.choose_no_sidekick().unwrap();
    h.inbox.at_safe_point().await;
    h.sup
        .change_sidekick(change_to(ProviderId::OpenAi, LUNA))
        .unwrap();
    assert!(h.inbox.at_safe_point().await.events.is_empty());
    assert!(!h.sup.accepting_tasks());
    let step = h.add_step("one more").await;
    let out = h.start(&step, &done_brief()).await;
    assert_eq!(out.content, format!("Delegate start refused: {REFUSAL}"));
    h.sup.reopen_plan_delegation(PlanLimit, TryAgain).unwrap();
    assert!(h.sup.accepting_tasks());
    assert_eq!(h.inbox.at_safe_point().await.events.len(), 1);
}

/// Delegation that a change of the sidekick opened is not announced again by the answer to
/// the plan stop, whose key the sidekick would not use.
#[tokio::test]
async fn an_answer_says_nothing_when_a_change_already_opened_delegation() {
    for answer in [TryAgain, UseKey] {
        let (h, _) = stopped().await;
        h.router.sidekick("t1", writes_done("done"));
        h.sup
            .change_sidekick(change_to(ProviderId::Anthropic, HAIKU))
            .unwrap();
        // The opening, and the task that runs again.
        assert_eq!(h.inbox.at_safe_point().await.events.len(), 2);
        h.until_state_within(1, TaskState::Review, 60).await;
        h.next_events().await.unwrap();
        if answer == UseKey {
            h.sup.use_openai_key(PlanLimit, key()).unwrap();
        } else {
            h.sup.reopen_plan_delegation(PlanLimit, answer).unwrap();
        }
        assert_answer(&h, answer);
        assert!(h.sup.plan_stops().closed.is_empty());
        assert!(h.inbox.at_safe_point().await.events.is_empty());
    }
}

/// An attempt still on the plan stops there after the sidekick moved off it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_plan_stop_after_a_change_does_not_say_new_tasks_are_refused() {
    let router = Router::on_plan();
    router.sidekick("t1", vec![pause(ErrorClass::PlanLimit)]);
    let (entered, release) = hold(&router);
    let h = H::new(options(&router)).await;
    start(&h).await;
    tokio::time::timeout(Duration::from_secs(60), entered)
        .await
        .unwrap()
        .unwrap();
    h.sup
        .change_sidekick(change_to(ProviderId::Anthropic, HAIKU))
        .unwrap();
    release.send(()).unwrap();
    let events = h.next_events().await.unwrap();
    assert!(events[0].text.contains("plan_limit"), "{events:?}");
    assert!(!events[0].text.contains("New tasks are refused"));
    assert_eq!(h.sup.plan_stops().closed, [PlanLimit]);
    assert!(h.sup.accepting_tasks());
}

/// The change comes before the stop of the plan is recorded. The task runs again, and the plan
/// is still known to have stopped.
#[tokio::test(flavor = "multi_thread")]
async fn a_plan_stop_is_recorded_though_a_change_has_restarted_its_task() {
    let router = Router::on_plan();
    router.sidekick("t1", vec![pause(ErrorClass::PlanLimit)]);
    let h = H::new(options(&router)).await;
    h.router.sidekick("t1", writes_done("done"));
    let sup = Arc::downgrade(&h.sup);
    let once = std::sync::Once::new();
    h.sup.set_reap_for_tests(Some(Arc::new(move || {
        once.call_once(|| {
            let to = change_to(ProviderId::Anthropic, HAIKU);
            sup.upgrade().unwrap().change_sidekick(to).unwrap();
        });
    })));
    start(&h).await;
    h.until_state_within(1, TaskState::Review, 60).await;
    assert_eq!(h.sup.plan_stops().closed, [PlanLimit]);
    assert!(h.sup.accepting_tasks());
    assert!(h.journal().iter().any(|e| matches!(
        e,
        J::PlanAccessStopped {
            cause: PlanLimit,
            ..
        }
    )));
    let events = h.next_events().await.unwrap();
    assert!(
        events[0].text.contains("status=\"restarted\""),
        "{events:?}"
    );
}

/// A plan that has stopped refuses new tasks, so a change to it moves none there: a wait that
/// would end by itself must not become a pause.
#[tokio::test(flavor = "multi_thread")]
async fn a_change_to_a_plan_that_has_stopped_restarts_nothing() {
    let (h, on_plan) = stopped().await;
    h.sup
        .set_limit_wait_for_tests(Some(Box::new(|_| Box::pin(std::future::pending()))));
    let limited = pause(ErrorClass::RateLimited { retry_after: None });
    h.router.sidekick("t1", vec![limited]);
    let change = |provider, name| h.sup.change_sidekick(change_to(provider, name)).unwrap();
    change(ProviderId::Anthropic, HAIKU);
    h.until_state_within(1, TaskState::Waiting, 60).await;
    h.router
        .sidekick("t2", vec![pause(ErrorClass::CreditsExhausted)]);
    start(&h).await;
    let mut told = String::new();
    while !told.contains("credits_exhausted") {
        told = h.next_events().await.unwrap().pop().unwrap().text;
    }

    let luna = change_to(ProviderId::OpenAi, LUNA).model;
    let found = |sup: &fusor_supervisor::Supervisor| {
        let c = sup.task_counts(&luna);
        [c.waiting, c.paused].map(|held| (held.restarts.count, held.stays.count))
    };
    assert_eq!(found(&h.sup), [(0, 1); 2]);
    let before = h.journal();
    let changed = change(ProviderId::OpenAi, LUNA);
    assert_eq!(changed.tasks.waiting.stays.count, 1);
    assert_eq!(changed.tasks.paused.stays.count, 1);
    // A driver would have started by now.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(h.journal(), before);
    assert_eq!(h.sup.task_state(TaskId(1)), Some(TaskState::Waiting));
    // The one request is the one the plan refused.
    assert_eq!(on_plan.sidekick_requests("t1").len(), 1);

    // Once the person has answered the stop, the same change restarts both.
    change(ProviderId::Anthropic, HAIKU);
    h.sup.reopen_plan_delegation(PlanLimit, TryAgain).unwrap();
    assert_eq!(found(&h.sup), [(1, 0); 2]);
    h.sup.end_run(fusor_supervisor::RunEnd::Limit).await;
}

async fn unattended() -> H {
    let router = Router::on_plan();
    router.sidekick("t1", vec![pause(ErrorClass::PlanLimit)]);
    let mut opts = options(&router);
    opts.attended = false;
    opts.allow.push("Write".into());
    let h = H::new(opts).await;
    start(&h).await;
    assert!(
        h.next_events().await.unwrap()[0]
            .text
            .contains("plan_limit")
    );
    h
}

#[tokio::test]
async fn an_unattended_run_asks_nothing_says_it_once_and_exits_7_with_a_paused_task() {
    let h = unattended().await;
    h.router.lead_script(vec![end("done")]);
    assert!(matches!(
        h.run_lead("go").await,
        TurnOutcome::Completed { .. }
    ));
    let r = h.sup.end_run(RunEnd::Done).await;
    assert!(r.needs_you());
    assert_eq!(r.paused, [(TaskId(1), ErrorClass::PlanLimit)]);
    assert_eq!(r.plan_paused, [TaskId(1)]);
    assert_eq!(
        r.plan_access,
        Some(PlanStopReport {
            cause: PlanLimit,
            tasks: vec![(TaskId(1), PlanLimit)]
        })
    );
    let offline = RunReport::from_journal(&h.journal(), &[]);
    assert!(offline.plan_access.is_none() && offline.plan_paused.is_empty());
    assert!(h.approver.asked().is_empty());
    assert_eq!(h.sup.plan_stops().stops, [(TaskId(1), PlanLimit)]);
}

#[tokio::test]
async fn a_cancelled_paused_task_still_shows_in_plan_access_and_the_exit_is_the_leads() {
    let h = unattended().await;
    cancel_and_write(&h).await;
    let r = h.sup.end_run(RunEnd::Done).await;
    assert!(!r.needs_you());
    assert!(r.parked.is_empty() && r.paused.is_empty());
    assert!(r.plan_paused.is_empty());
    assert_eq!(r.plan_access.unwrap().tasks, [(TaskId(1), PlanLimit)]);
    assert!(h.approver.asked().is_empty());
    assert_eq!(h.sup.plan_stops().stops, [(TaskId(1), PlanLimit)]);
}

#[tokio::test]
async fn a_restored_plan_step_keeps_its_mark() {
    use fusor_protocol::{Billing, BlobRef, CacheIntent, CacheTier, Effort, LogEvent, RequestMeta};
    use rust_decimal::Decimal;

    let (h, _) = stopped().await;
    drop(h.lead_session());
    h.sup.end_run(RunEnd::Quit).await;
    let store = &h.repo.store;
    let first = store.children(h.lead.id()).unwrap().ids[0];
    let meta = store.meta(&first).unwrap();
    let child = CreatedSession::child(store, h.lead.lock(), meta.clone()).unwrap();
    let reply = end("done").unwrap();
    let paid = Decimal::new(25, 2);
    // Only this child's metered turn contributes. The step checkpoint is zero.
    for (billing, cost_usd) in [(Some(Billing::Plan), Decimal::new(999, 2)), (None, paid)] {
        let event = LogEvent::ModelTurn {
            draft: None,
            model: LUNA.into(),
            request: RequestMeta {
                effort: Effort::Medium,
                cache_intent: CacheIntent::Long,
                cache_tier: CacheTier::Auto,
                max_tokens: billing.is_none().then_some(4096),
                prefix: BlobRef {
                    sha256: "00ff".into(),
                    len: 42,
                },
                message_count: 1,
            },
            message: reply.message.clone(),
            usage: reply.usage,
            cost_usd,
            stop: StopReason::EndTurn,
            duration_ms: 1,
            billing,
            compaction: None,
        };
        store.append(child.lock(), &event).unwrap();
    }
    let attempt = LogEvent::ProviderError {
        class: ErrorClass::Overloaded,
        attempt: 1,
        model: Some(meta.model),
        usage: Some(reply.usage),
        message: None,
        billing: Some(Billing::Plan),
        compaction: None,
    };
    store.append(child.lock(), &attempt).unwrap();
    drop(child);
    h.meter.charge(paid);
    let fresh = Router::on_plan();
    fresh.sidekick("t1", vec![pause(ErrorClass::CreditsExhausted)]);
    let h = reopen(h, options(&fresh)).await;
    h.next_events().await.unwrap();
    assert_eq!(fresh.sidekick_requests("t1").len(), 1);
    assert_eq!(h.sup.task_share_spent(TaskId(1)), paid);
    let row = &h.sup.task_rows()[0];
    assert_eq!(row.spent, paid);
    assert!(row.on_plan);
    // Both plan records (including the failure) and the metered turn count.
    let usage = row.usage.unwrap();
    assert_eq!((usage.input, usage.output), (300, 30));
    assert_eq!(h.sup.run_report().plan_paused, [TaskId(1)]);
    let out = h.tool("Delegate", json!({"action":"status"})).await;
    let rows: serde_json::Value = serde_json::from_str(&out.content).unwrap();
    assert_eq!(rows[0]["on_plan"], true);
    assert_eq!(rows[0]["step_spend_usd"], "0.25");
}

#[tokio::test]
async fn reopening_shared_plan_access_does_not_revive_a_summary() {
    use fusor_agent::{HeldProvider, LiveEvent, Session};
    use fusor_protocol::{CompactionDisposition, LogEvent};
    use tokio_util::sync::CancellationToken;

    for ready in [false, true] {
        let router = Router::on_plan();
        router.sidekick("t1", vec![pause(ErrorClass::PlanLimit)]);
        let h = H::new(options(&router)).await;
        let mut first = call("a", "Read", json!({"file_path":"README.md"})).unwrap();
        first.usage.input = 92_000;
        let held = Arc::new(
            HeldProvider::indexed(
                vec![Ok(first), end("waiting"), end("done")],
                vec![end("obsolete")],
            )
            .with_id(ProviderId::OpenAi)
            .on_plan(),
        );
        let mut deps = h.lead_deps(None);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        deps.live = Some(tx);
        deps.provider = held.clone();
        deps.compactor = Some(h.sup.compactor());
        let mut cfg = lead_cfg();
        cfg.model = ModelRef {
            provider: ProviderId::OpenAi,
            model: LUNA.into(),
        };
        cfg.compact_at = Some(100_000);
        let mut lead = Session::new(deps, cfg).unwrap();
        let control = async {
            held.wait_for(0).await;
            held.release_at(0);
            let first = held.wait_for(1).await;
            held.wait_for(2).await;
            let summary = if request_text(&first).contains(fusor_agent::COMPACT_INSTRUCTION) {
                1
            } else {
                2
            };
            if ready {
                held.release_at(summary);
                while rx.recv().await.unwrap() != LiveEvent::SpendChanged {}
            }
            start(&h).await;
            assert!(
                h.next_events().await.unwrap()[0]
                    .text
                    .contains("plan_limit")
            );
            assert_eq!(h.sup.compactor().plan_epoch(), None);
            h.sup.reopen_plan_delegation(PlanLimit, TryAgain).unwrap();
            assert_eq!(h.sup.compactor().plan_epoch(), Some(1));
            if !ready {
                held.release_at(summary);
                while rx.recv().await.unwrap() != LiveEvent::SpendChanged {}
            }
            held.release_at(3 - summary);
            let next = held.wait_for(3).await;
            assert_eq!(next.messages[0], first.messages[0]);
            held.release_at(3);
        };
        let (out, ()) = tokio::time::timeout(Duration::from_secs(60), async {
            tokio::join!(lead.run("go".into(), CancellationToken::new()), control)
        })
        .await
        .unwrap();
        assert!(matches!(out, TurnOutcome::Completed { .. }));
        let log = h.repo.store.read_log(lead.id()).unwrap();
        assert!(log.iter().any(|r| matches!(
            r.event,
            LogEvent::CompactionClosed {
                disposition: CompactionDisposition::Discarded,
                ..
            }
        )));
        assert!(
            !log.iter()
                .any(|r| matches!(r.event, LogEvent::HistoryReplaced { .. }))
        );
        h.sup.end_run(RunEnd::Quit).await;
    }
}
