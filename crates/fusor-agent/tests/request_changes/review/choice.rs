//! Choosing another critic, or none, while a session runs.

use super::*;
use fusor_agent::critic::{CriticRefused, CriticSwitch};
use fusor_agent::{ModelSwitch, SwitchRequest};
use fusor_protocol::Access;

const FABLE: &str = "claude-fable-5-2";
const SOL: &str = "gpt-6.2-sol";

fn paths(e: &Env) -> ConfigPaths {
    let vars = [
        ("HOME".into(), e.base.join("home").display().to_string()),
        (
            "FUSOR_HOME".into(),
            e.base.join("fusor").display().to_string(),
        ),
    ]
    .into();
    ConfigPaths::from_env(&vars, &e.root, &StdFs::new(&vars))
}

fn critic(e: &Env, provider: Arc<dyn fusor_provider::Provider>, model: &str) -> Arc<Client> {
    let ignore = SessionIgnore::load(&e.root, &e.base.join("fusor"), None, None).unwrap();
    Arc::new(Client {
        depth: Depth::default(),
        model: ModelRef {
            provider: provider.id(),
            model: model.into(),
        },
        provider,
        ignore: Arc::new(ignore),
        context_percent: 75,
        limits: Limits::default(),
    })
}

fn sol(replies: Vec<Result<ScriptedTurn, ProviderError>>) -> Arc<FakeProvider> {
    Arc::new(FakeProvider::new(replies).with_id(ProviderId::OpenAi))
}

fn record(client: Option<&Arc<Client>>) -> LogEvent {
    let model = client.map(|c| c.model.clone());
    LogEvent::CriticChanged {
        choice: model
            .as_ref()
            .map_or_else(|| "none".into(), ToString::to_string),
        source: "session".into(),
        model,
        depth: Depth::default(),
        destination: None,
        payer: None,
    }
}

fn choose(switch: &CriticSwitch, client: Option<Arc<Client>>) -> Result<(), CriticRefused> {
    let event = record(client.as_ref());
    switch.set(client, event)
}

fn prices(deps: &mut SessionDeps) {
    for model in [
        format!("anthropic:{FABLE}"),
        format!("openai:{SOL}"),
        FABLE.into(),
    ] {
        deps.prices.models.insert(model, price());
    }
}

fn to(switch: &ModelSwitch, model: &str) {
    let model = ModelRef {
        provider: ProviderId::Anthropic,
        model: model.into(),
    };
    switch
        .request(SwitchRequest::new(model, CacheIntent::Long, None))
        .unwrap();
}

fn sent(fake: &FakeProvider, n: usize) -> String {
    serde_json::to_string(&fake.requests()[n].messages).unwrap()
}

fn count(events: &[LogEvent], wanted: fn(&LogEvent) -> bool) -> usize {
    events.iter().filter(|e| wanted(e)).count()
}

fn next(prompts: &[&str]) -> Messages {
    Messages {
        waits: Mutex::new(prompts.iter().map(|p| vec![LeadEvent::human(*p)]).collect()),
        ..Messages::default()
    }
}

#[tokio::test]
async fn a_critic_chosen_during_a_request_starts_with_the_next_one() {
    let e = review_env();
    let lead = Arc::new(HeldProvider::new(vec![
        command("early"),
        end("first answer"),
        turn(
            vec![tool_use(
                "later",
                "Bash",
                json!({"command":"printf late > second"}),
            )],
            StopReason::ToolUse,
        ),
        end("second answer"),
    ]));
    let fake = sol(vec![end(CLEAN)]);
    let (mut s, _, mut live) = setup_with(&e, vec![], next(&["second goal"]), |d| {
        prices(d);
        d.provider = lead.clone();
        d.session = d
            .session
            .take()
            .map(|s| s.with_snapshots(paths(&e), TrustState::Trusted, false));
    });
    let switch = s.critic_switch();
    let (outcome, ()) = tokio::join!(
        s.run("first goal".into(), CancellationToken::new()),
        async {
            lead.release();
            // The first file is already written, too late for a complete review.
            let request = lead.wait_for(1).await;
            assert!(request.tools.iter().all(|t| t.name != "TaskReview"));
            assert!(!switch.covers_request());
            choose(&switch, Some(critic(&e, fake.clone(), SOL))).unwrap();
            assert!(!switch.covers_request());
            lead.release();
            let request = lead.wait_for(2).await;
            assert!(fake.requests().is_empty());
            assert!(request.tools.iter().any(|t| t.name == "TaskReview"));
            assert!(switch.covers_request());
            lead.release();
            lead.wait_for(3).await;
            lead.release();
        }
    );
    assert_eq!(outcome, completed("second answer"));
    assert_eq!(fake.requests().len(), 1);
    let body = sent(&fake, 0);
    assert!(
        body.contains("second goal") && body.contains("+late"),
        "{body}"
    );
    assert!(!body.contains("first goal") && !body.contains("early"));
    // The default depth records commands, as it does for a critic chosen at launch.
    assert!(
        body.contains("printf late > second") && body.contains("exit 0"),
        "{body}"
    );
    assert!(body.contains("second answer"), "{body}");
    let shown = visible(&drain(&mut live));
    assert!(shown.contains("first answer") && shown.contains("second answer"));
    let log = events(&e.store, s.id());
    assert_eq!(
        count(&log, |ev| matches!(
            ev,
            LogEvent::CriticStarted {
                baseline: Some(_),
                ..
            }
        )),
        1
    );
    assert_eq!(
        count(&log, |ev| matches!(ev, LogEvent::CriticStarted { .. })),
        1
    );
}

#[tokio::test]
async fn steering_after_a_late_choice_does_not_start_a_partial_review() {
    let e = review_env();
    let lead = Arc::new(HeldProvider::new(vec![command("early"), end("answer")]));
    let fake = sol(vec![]);
    let switch = Arc::new(Mutex::new(None::<CriticSwitch>));
    let late = switch.clone();
    let client = critic(&e, fake.clone(), SOL);
    let messages = Messages {
        between: Mutex::new(Some(Box::new(move || {
            choose(late.lock().unwrap().as_ref().unwrap(), Some(client)).unwrap();
            vec![LeadEvent::human("also check the docs")]
        }))),
        ..Messages::default()
    };
    let (mut s, _, _live) = setup_with(&e, vec![], messages, |d| {
        prices(d);
        d.provider = lead.clone();
        d.session = d
            .session
            .take()
            .map(|s| s.with_snapshots(paths(&e), TrustState::Trusted, false));
    });
    *switch.lock().unwrap() = Some(s.critic_switch());
    lead.release();
    lead.release();
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("answer")
    );
    assert!(fake.requests().is_empty());
    let log = events(&e.store, s.id());
    assert_eq!(
        count(&log, |ev| matches!(ev, LogEvent::CriticStarted { .. })),
        0
    );
}

#[tokio::test]
async fn a_review_already_sent_finishes_on_its_critic_and_is_charged_once() {
    for off in [false, true] {
        let e = review_env();
        let first = Arc::new(HeldProvider::new(vec![end(CLEAN)]));
        let second = sol(vec![end(CLEAN)]);
        let (mut s, _, mut live) = setup_with(
            &e,
            vec![command("one"), end("first"), command("two"), end("second")],
            next(&["again"]),
            |d| {
                reviewed(&e, d, first.clone(), 1, 30);
                prices(d);
            },
        );
        let switch = s.critic_switch();
        let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), async {
            first.wait_for(0).await;
            let client = (!off).then(|| critic(&e, second.clone(), SOL));
            choose(&switch, client).unwrap();
            first.release();
        });
        assert_eq!(outcome, completed("second"));
        assert_eq!(first.requests().len(), 1);
        assert_eq!(second.requests().len(), usize::from(!off));
        let log = events(&e.store, s.id());
        let models: Vec<_> = log
            .iter()
            .filter_map(|ev| match ev {
                LogEvent::CriticRequested { request } => Some(request.model.model.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(models, if off { vec![FABLE] } else { vec![FABLE, SOL] });
        let charged = count(&log, |ev| {
            matches!(
                ev,
                LogEvent::CriticFinished {
                    cost_usd: Some(_),
                    ..
                }
            )
        });
        assert_eq!(charged, models.len());
        // Without a critic the next answer streams again, unheld.
        let released = count(&log, |ev| matches!(ev, LogEvent::ReplyReleased { .. }));
        assert_eq!(released, if off { 1 } else { 2 });
        assert!(visible(&drain(&mut live)).ends_with("second"));
    }
}

#[tokio::test]
async fn a_choice_made_while_evidence_is_collected_decides_who_gets_it() {
    for off in [false, true] {
        let e = review_env();
        let first = Arc::new(FakeProvider::default());
        let second = sol(vec![end(CLEAN)]);
        let (mut s, _, mut live) = setup_with(
            &e,
            vec![command("one"), end("answer")],
            Messages::default(),
            |d| {
                reviewed(&e, d, first.clone(), 1, 30);
                prices(d);
            },
        );
        let switch = s.critic_switch();
        let client = (!off).then(|| critic(&e, second.clone(), SOL));
        let pending = Mutex::new(Some(client));
        s.on_proposal(move |_| {
            if let Some(client) = pending.lock().unwrap().take() {
                choose(&switch, client).unwrap();
            }
        });
        assert_eq!(
            s.run("go".into(), CancellationToken::new()).await,
            completed("answer")
        );
        assert!(first.requests().is_empty());
        assert_eq!(second.requests().len(), usize::from(!off));
        assert_eq!(visible(&drain(&mut live)), "progressanswer");
        let skipped = events(&e.store, s.id()).iter().any(|ev| {
            matches!(ev, LogEvent::CriticSkipped { reason, .. } if reason == "The critic was turned off.")
        });
        assert_eq!(skipped, off);
    }
}

#[tokio::test]
async fn another_critic_does_not_buy_another_round() {
    let e = review_env();
    let first = Arc::new(FakeProvider::new(vec![end(FINDING)]));
    let second = sol(vec![]);
    let lead = Arc::new(HeldProvider::new(vec![
        command("bad"),
        end("draft"),
        command("fixed"),
        end("final"),
    ]));
    let (mut s, _, _live) = setup_with(&e, vec![], Messages::default(), |d| {
        d.provider = lead.clone();
        reviewed(&e, d, first.clone(), 1, 30);
        prices(d);
    });
    let switch = s.critic_switch();
    let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), async {
        lead.release();
        lead.release();
        lead.wait_for(2).await;
        choose(&switch, Some(critic(&e, second.clone(), SOL))).unwrap();
        lead.release();
        lead.release();
    });
    assert_eq!(outcome, completed("final"));
    assert_eq!(first.requests().len(), 1);
    assert!(second.requests().is_empty());
}

#[tokio::test]
async fn turning_the_critic_off_while_the_lead_checks_shows_only_the_new_answer() {
    let e = review_env();
    let first = Arc::new(FakeProvider::new(vec![end(FINDING)]));
    let lead = Arc::new(HeldProvider::new(vec![
        command("bad"),
        end("HIDDEN_DRAFT"),
        end("final"),
    ]));
    let (mut s, _, mut live) = setup_with(&e, vec![], Messages::default(), |d| {
        d.provider = lead.clone();
        reviewed(&e, d, first.clone(), 1, 30);
    });
    let switch = s.critic_switch();
    let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), async {
        lead.release();
        lead.release();
        lead.wait_for(2).await;
        choose(&switch, None).unwrap();
        lead.release();
    });
    assert_eq!(outcome, completed("final"));
    assert_eq!(visible(&drain(&mut live)), "progressfinal");
}

#[tokio::test]
async fn a_lead_change_to_the_critics_model_turns_the_critic_off_and_says_so() {
    let e = review_env();
    let fake = Arc::new(FakeProvider::default());
    let (mut s, lead, mut live) = setup_with(
        &e,
        vec![command("saved"), end("answer")],
        Messages::default(),
        |d| reviewed(&e, d, fake.clone(), 1, 30),
    );
    let switch = s.critic_switch();
    to(&s.model_switch(), FABLE);
    // Waiting alone changes nothing.
    assert!(switch.model().is_some());
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("answer")
    );
    assert_eq!(lead.requests()[1].model, FABLE);
    assert!(fake.requests().is_empty());
    assert_eq!(switch.model(), None);
    let shown = drain(&mut live);
    let switched = shown
        .iter()
        .position(|ev| matches!(ev, LiveEvent::ModelSwitched { .. }))
        .unwrap();
    assert!(matches!(
        &shown[switched + 1],
        LiveEvent::CriticCleared { critic, lead } if critic == lead && lead.model == FABLE
    ));
    let log = events(&e.store, s.id());
    assert!(matches!(
        log.iter().rfind(|ev| matches!(ev, LogEvent::CriticChanged { .. })),
        Some(LogEvent::CriticChanged { choice, model: None, .. }) if choice == "none"
    ));
    // The lead in use decides, even if a screen still shows another.
    assert!(matches!(
        choose(&switch, Some(critic(&e, fake, FABLE))),
        Err(CriticRefused::IsLead)
    ));
    assert_eq!(switch.model(), None);
    assert_eq!(events(&e.store, s.id()).len(), log.len());
}

#[tokio::test]
async fn an_undo_back_to_the_critics_model_turns_the_critic_off() {
    let e = review_env();
    let lead = Arc::new(HeldProvider::indexed(
        vec![
            command("one"),
            err(ErrorClass::ContextOverflow, None),
            end("answer"),
        ],
        vec![],
    ));
    let fake = Arc::new(FakeProvider::default());
    let (mut s, _, mut live) = setup_with(&e, vec![], Messages::default(), |d| {
        d.provider = lead.clone();
        reviewed(&e, d, sol(vec![]), 1, 30);
        prices(d);
    });
    let original = cfg().model.model;
    let switch = s.critic_switch();
    let models = s.model_switch();
    let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), async {
        lead.wait_for(0).await;
        to(&models, FABLE);
        lead.release_at(0);
        // The original lead is free to review until its replacement fails.
        lead.wait_for(1).await;
        choose(&switch, Some(critic(&e, fake.clone(), &original))).unwrap();
        lead.release_at(1);
        lead.wait_for(2).await;
        lead.release_at(2);
    });
    assert_eq!(outcome, completed("answer"));
    assert_eq!(lead.requests()[2].model, original);
    assert!(fake.requests().is_empty());
    assert_eq!(switch.model(), None);
    assert!(drain(&mut live).iter().any(|ev| matches!(
        ev,
        LiveEvent::CriticCleared { critic, .. } if critic.model == original
    )));
}

#[tokio::test]
async fn a_new_choice_starts_reviews_again_after_a_plan_stop() {
    let e = review_env();
    let stopped = Arc::new(FakeProvider::new(vec![err(ErrorClass::PlanLimit, None)]).on_plan());
    let fake = Arc::new(FakeProvider::new(vec![end(CLEAN)]));
    let lead = Arc::new(HeldProvider::new(vec![
        command("one"),
        end("first"),
        command("two"),
        end("second"),
        command("three"),
        end("third"),
    ]));
    let (mut s, _, _live) = setup_with(&e, vec![], next(&["two", "three"]), |d| {
        d.provider = lead.clone();
        reviewed(&e, d, stopped.clone(), 1, 30);
        prices(d);
    });
    let switch = s.critic_switch();
    let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), async {
        lead.release();
        lead.release();
        lead.wait_for(2).await;
        assert_eq!(switch.stopped(), Some("plan limit reached"));
        choose(&switch, Some(critic(&e, fake.clone(), FABLE))).unwrap();
        assert_eq!(switch.stopped(), None);
        for _ in 0..4 {
            lead.release();
        }
    });
    assert_eq!(outcome, completed("third"));
    assert_eq!(stopped.requests().len(), 1);
    // The second request had begun without a critic.
    assert_eq!(fake.requests().len(), 1);
    assert!(sent(&fake, 0).contains("+three"));
    let tools = &lead.requests()[4].tools;
    assert_eq!(tools.iter().filter(|t| t.name == "TaskReview").count(), 1);
}

#[tokio::test]
async fn a_former_critic_that_stops_leaves_the_new_one_on() {
    for (class, reason) in [
        (ErrorClass::PlanLimit, "plan limit reached"),
        (ErrorClass::SignInEnded, "sign-in ended"),
    ] {
        let e = review_env();
        let first = Arc::new(HeldProvider::indexed(vec![err(class, None)], vec![]).on_plan());
        let second = sol(vec![end(CLEAN)]);
        let (mut s, lead, mut live) = setup_with(
            &e,
            vec![command("one"), end("first"), command("two"), end("second")],
            next(&["again"]),
            |d| {
                reviewed(&e, d, first.clone(), 1, 30);
                prices(d);
            },
        );
        let switch = s.critic_switch();
        let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), async {
            first.wait_for(0).await;
            choose(&switch, Some(critic(&e, second.clone(), SOL))).unwrap();
            let sent: Vec<_> = switch.in_flight().into_iter().map(|m| m.model).collect();
            assert_eq!(sent, [FABLE]);
            first.release_at(0);
        });
        assert_eq!(outcome, completed("second"));
        assert_eq!(switch.stopped(), None);
        assert!(switch.in_flight().is_empty());
        assert_eq!(first.requests().len(), 1);
        let reviews = second.requests();
        assert_eq!(reviews.len(), 1);
        let notices: Vec<_> = drain(&mut live)
            .into_iter()
            .filter_map(|ev| match ev {
                LiveEvent::CriticNotice(line) => Some(line),
                _ => None,
            })
            .collect();
        assert!(notices[0].contains(&format!("Critic review failed ({reason})")));
        assert!(!notices.iter().any(|n| n.contains("Critic off")));
        // The choice moves no effort.
        assert_eq!(reviews[0].effort, Effort::High);
        assert!(lead.requests().iter().all(|r| r.effort == cfg().effort));
    }
}

#[tokio::test]
async fn moving_to_a_key_changes_the_next_review_and_not_the_one_sent() {
    let e = review_env();
    let plan = Arc::new(HeldProvider::new(vec![end(CLEAN)]).on_plan());
    let key = Arc::new(FakeProvider::new(vec![end(CLEAN)]));
    let (mut s, _, _live) = setup_with(
        &e,
        vec![command("one"), end("first"), command("two"), end("second")],
        next(&["again"]),
        |d| reviewed(&e, d, plan.clone(), 1, 30),
    );
    let switch = s.critic_switch();
    let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), async {
        plan.wait_for(0).await;
        assert_eq!(switch.access(), Some(Access::Plan));
        let event = record(Some(&critic(&e, key.clone(), FABLE)));
        assert!(switch.use_key(key.clone(), event.clone()).unwrap());
        assert_eq!(switch.access(), Some(Access::Metered));
        // Already there, and never another provider's critic.
        assert!(!switch.use_key(key.clone(), event.clone()).unwrap());
        assert!(!switch.use_key(sol(vec![]), event).unwrap());
        plan.release();
    });
    assert_eq!(outcome, completed("second"));
    assert_eq!((plan.requests().len(), key.requests().len()), (1, 1));
    let payers: Vec<_> = events(&e.store, s.id())
        .iter()
        .filter_map(|ev| match ev {
            LogEvent::CriticRequested { request } => Some(request.access),
            _ => None,
        })
        .collect();
    assert_eq!(payers, [Access::Plan, Access::Metered]);
}

#[tokio::test]
async fn a_second_round_after_a_switch_goes_to_the_new_critic_and_is_the_last() {
    let e = review_env();
    let first = Arc::new(FakeProvider::new(vec![end(FINDING)]));
    let second = sol(vec![end(FINDING)]);
    let lead = Arc::new(HeldProvider::new(vec![
        command("bad"),
        end("draft"),
        command("better"),
        action(json!({"action":"fixed","findings":[1]})),
        end("draft two"),
        command("best"),
        action(json!({"action":"fixed","findings":[1]})),
        end("final"),
    ]));
    let (mut s, _, _live) = setup_with(&e, vec![], Messages::default(), |d| {
        d.provider = lead.clone();
        reviewed(&e, d, first.clone(), 2, 30);
        prices(d);
    });
    let switch = s.critic_switch();
    let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), async {
        lead.release();
        lead.release();
        lead.wait_for(2).await;
        choose(&switch, Some(critic(&e, second.clone(), SOL))).unwrap();
        for _ in 0..6 {
            lead.release();
        }
    });
    assert_eq!(outcome, completed("final"));
    assert_eq!((first.requests().len(), second.requests().len()), (1, 1));
    assert!(sent(&second, 0).contains("+better"));
    let rounds: Vec<_> = events(&e.store, s.id())
        .iter()
        .filter_map(|ev| match ev {
            LogEvent::CriticRequested { request } => {
                Some((request.key.round, request.model.model.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(rounds, [(1, FABLE.to_owned()), (2, SOL.to_owned())]);
}

#[tokio::test]
async fn a_stopped_critic_reviews_again_on_the_key() {
    let e = review_env();
    let plan = Arc::new(FakeProvider::new(vec![err(ErrorClass::PlanLimit, None)]).on_plan());
    let key = Arc::new(FakeProvider::new(vec![end(CLEAN)]));
    let lead = Arc::new(HeldProvider::new(vec![
        command("one"),
        end("first"),
        end("second"),
        command("three"),
        end("third"),
    ]));
    let (mut s, _, _live) = setup_with(&e, vec![], next(&["two", "three"]), |d| {
        d.provider = lead.clone();
        reviewed(&e, d, plan.clone(), 1, 30);
    });
    let switch = s.critic_switch();
    let (outcome, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), async {
        lead.release();
        lead.release();
        lead.wait_for(2).await;
        assert_eq!(switch.stopped(), Some("plan limit reached"));
        let event = record(Some(&critic(&e, key.clone(), FABLE)));
        assert!(switch.use_key(key.clone(), event).unwrap());
        assert_eq!(switch.stopped(), None);
        for _ in 0..3 {
            lead.release();
        }
    });
    assert_eq!(outcome, completed("third"));
    assert_eq!((plan.requests().len(), key.requests().len()), (1, 1));
    assert!(sent(&key, 0).contains("+three"));
}
