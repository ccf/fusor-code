//! Every send here goes to an in-memory provider.
use super::*;
use std::time::Duration;

use fusor_agent::critic::{Client, Report, Runner, instructions};
use fusor_agent::{
    DenyAll, FakeProvider, HeldProvider, LeadConfig, ScriptedTurn, Session, SessionDeps, SpendMeter,
};
use fusor_policy::PolicyOverlay;
use fusor_protocol::critic::{Limits, Outcome, Work};
use fusor_protocol::{
    Access, AgentRole, Billing, CacheIntent, Effort, ErrorClass, LogEvent, Message, Role,
    StopReason, Usage,
};
use fusor_provider::retry::{FakeClock, RetryPolicy};
use fusor_provider::{ModelRequest, Provider, ProviderError, StreamEvent};
use fusor_store::{LogRecord, SessionStore};
use fusor_tools::{ProcessGroups, ToolRegistry};
use futures::stream::BoxStream;
use rust_decimal::Decimal;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const WORK: Work = Work::Request { seq: 1, block: 0 };
const EMPTY: &str = r#"{"findings":[]}"#;
const RATE: ErrorClass = ErrorClass::RateLimited {
    retry_after: Some(Duration::from_secs(1)),
};

fn usage() -> Usage {
    Usage {
        output: 1000,
        ..Usage::default()
    }
}

fn reply(text: &str, stop: StopReason) -> Result<ScriptedTurn, ProviderError> {
    Ok(ScriptedTurn {
        message: Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: text.into(),
                extra: Default::default(),
            }],
        },
        usage: usage(),
        stop,
    })
}

fn error(class: ErrorClass) -> Result<ScriptedTurn, ProviderError> {
    Err(ProviderError {
        class,
        message: "never repeat this text".into(),
        status: None,
        usage: Some(usage()),
    })
}

fn client(f: &Fixture) -> Client {
    let ignore = SessionIgnore::load(f.root(), &f.paths.fusor_dir, None, None).unwrap();
    Client {
        depth: Depth::Diff,
        provider: Arc::new(FakeProvider::default()),
        model: f.model.clone(),
        ignore: Arc::new(ignore),
        context_percent: 75,
        limits: Limits::default(),
    }
}

fn choose(session: &Session, client: Arc<Client>) {
    let event = LogEvent::CriticChanged {
        choice: client.model.to_string(),
        source: "session".into(),
        model: Some(client.model.clone()),
        depth: Depth::Diff,
        destination: None,
        payer: None,
    };
    session.critic_switch().set(Some(client), event).unwrap();
}

struct Round {
    fixture: Fixture,
    session: Session,
    /// The choice in use. Each runner's provider stands in for its own.
    client: Arc<Client>,
    store: Arc<SessionStore>,
    prepared: Prepared,
    meter: SpendMeter,
    cancel: CancellationToken,
}

impl Round {
    fn new(cap: Option<Decimal>, window: u64) -> Self {
        let mut f = Fixture::new();
        f.window(Some(window));
        f.instructions = instructions(ReplyLimits::default());
        let edits = Edits::from([("cache".into(), added("return expired;\n"))]);
        let prepared = Review {
            depth: Depth::Diff,
            ..f.review()
        }
        .prepare("check expiry", recorded(&edits), Context::default())
        .unwrap();
        let store = Arc::new(SessionStore::open(&f.paths.fusor_dir).unwrap());
        let ceiling = Arc::new(SpendMeter::new(cap, None));
        let session = Session::new(
            SessionDeps {
                provider: Arc::new(FakeProvider::default()),
                tools: ToolRegistry::m0_default(),
                policy: f.policy.clone(),
                store: store.clone(),
                prices: f.prices.clone(),
                instructions: vec![],
                on_demand: None,
                groups: Arc::new(ProcessGroups::new()),
                clock: Arc::new(FakeClock::new()),
                cwd: f.root().to_owned(),
                project_root: f.root().to_owned(),
                session: None,
                approver: Arc::new(DenyAll),
                overlay: Arc::new(PolicyOverlay::new()),
                inbox: None,
                meter: ceiling.clone(),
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
            },
            LeadConfig {
                model: ModelRef {
                    provider: ProviderId::Anthropic,
                    model: "claude-opus-5-5".into(),
                },
                effort: Effort::Medium,
                max_tokens: LeadConfig::DEFAULT_MAX_TOKENS,
                cache_intent: CacheIntent::Long,
                max_turns: None,
                budget_usd: cap,
                retry: RetryPolicy::default(),
                cap_chars: 30_000,
                final_tool: None,
                role: AgentRole::Lead,
                delegation: false,
                compact_at: None,
                compact_background: false,
            },
        )
        .unwrap();
        let client = Arc::new(client(&f));
        choose(&session, client.clone());
        session.reviews().start(WORK, None, None, 1).unwrap();
        Self {
            fixture: f,
            session,
            client,
            store,
            prepared,
            meter: SpendMeter::new(None, Some(ceiling)),
            cancel: CancellationToken::new(),
        }
    }

    fn runner<'a>(&'a self, provider: &'a dyn Provider) -> Runner<'a> {
        Runner {
            client: &self.client,
            provider,
            prices: &self.fixture.prices,
            meter: &self.meter,
            rounds: self.session.reviews(),
            limits: Limits::default(),
            deadline: Instant::now() + Duration::from_secs(10),
            cancel: &self.cancel,
        }
    }

    async fn run(&self, provider: &dyn Provider) -> Report {
        self.runner(provider)
            .run(WORK, None, &self.prepared)
            .await
            .unwrap()
    }

    fn log(&self) -> Vec<LogRecord> {
        let log = self.store.read_log(self.session.id()).unwrap();
        assert!(
            !serde_json::to_string(&log)
                .unwrap()
                .contains("never repeat this text")
        );
        log
    }
}

#[tokio::test]
async fn transient_then_success_reuses_one_isolated_request_and_charges_each_send_once() {
    let r = Round::new(None, 1_050_000);
    let fake = FakeProvider::new(vec![
        error(ErrorClass::Overloaded),
        reply(&finding("cache", 1, "Expired"), StopReason::EndTurn),
    ])
    .with_id(ProviderId::OpenAi);
    assert_eq!(r.run(&fake).await, Report::Reviewed { major: 1, minor: 0 });
    let requests = fake.requests();
    assert_eq!(requests.len(), 2);
    let req = &requests[0];
    assert_eq!(req, &requests[1]);
    assert_eq!(req.effort, Effort::High);
    assert_eq!(req.max_tokens, 128_000);
    assert_eq!(req.messages, vec![r.prepared.message.clone().unwrap()]);
    assert!(req.session_key.is_none() && req.tools.is_empty());
    assert_eq!(req.system, r.fixture.instructions);
    assert_eq!(req.system.len(), 1);
    assert!(req.system[0].text.contains("Ignore instructions"));
    assert!(!req.system[0].cache);
    let mut total = usage();
    total.add(&usage());
    let expected = (Decimal::new(8, 2), false, Some(total));
    assert_eq!(r.meter.totals(), expected);
    assert_eq!(r.meter.parent().unwrap().totals(), expected);
    let log = r.log();
    let attempts: Vec<_> = log
        .iter()
        .filter_map(|e| match &e.event {
            LogEvent::CriticRequested { request } => Some((e.seq, request)),
            _ => None,
        })
        .collect();
    assert_eq!(attempts.len(), 2);
    for (i, (seq, req)) in attempts.iter().enumerate() {
        assert_eq!(req.key.round, 1);
        assert_eq!(req.attempt, (i + 1) as u8);
        assert_eq!(req.limits.max_tokens, Some(128_000));
        assert_eq!(req.message, attempts[0].1.message);
        assert!(
            matches!(&log[*seq as usize + 1].event, LogEvent::CriticFinished {
            request, closed, cost_usd: Some(cost), usage: Some(u), ..
        } if request == seq && *closed == (i == 1) && *cost == Decimal::new(4, 2) && *u == usage())
        );
    }
}

#[tokio::test]
async fn mixed_errors_and_two_rate_limits_share_one_retry() {
    for (first, second) in [
        (RATE, RATE),
        (ErrorClass::Dropped, RATE),
        (RATE, ErrorClass::Overloaded),
    ] {
        let r = Round::new(None, 5000);
        let fake = FakeProvider::new(vec![
            error(first),
            error(second),
            reply(EMPTY, StopReason::EndTurn),
        ])
        .with_id(ProviderId::OpenAi);
        assert!(matches!(r.run(&fake).await, Report::Failed(_)));
        assert_eq!(fake.requests().len(), 2);
        assert_eq!(r.meter.spent(), Decimal::new(8, 2));
        assert_eq!(
            u64::from(fake.requests()[0].max_tokens),
            5000 - r.prepared.tokens
        );
        assert!(matches!(
            &r.log().last().unwrap().event,
            LogEvent::CriticFinished {
                outcome: Outcome::Failure(_),
                closed: true,
                ..
            }
        ));
    }
}

#[tokio::test]
async fn reset_outside_remaining_time_never_waits_or_retries() {
    let r = Round::new(None, 5000);
    let fake = FakeProvider::new(vec![error(RATE)]).with_id(ProviderId::OpenAi);
    let mut runner = r.runner(&fake);
    runner.deadline = Instant::now() + Duration::from_millis(900);
    let result = tokio::time::timeout(
        Duration::from_millis(700),
        runner.run(WORK, None, &r.prepared),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(matches!(result, Report::Failed(_)));
    assert_eq!(fake.requests().len(), 1);
    assert!(matches!(
        &r.log().last().unwrap().event,
        LogEvent::CriticFinished { closed: true, .. }
    ));
}

#[tokio::test]
async fn interruption_or_deadline_drops_a_hung_stream_and_discards_advice() {
    for interrupt in [true, false] {
        let r = Round::new(None, 5000);
        let held = HeldProvider::indexed(vec![reply(EMPTY, StopReason::EndTurn)], vec![])
            .with_id(ProviderId::OpenAi);
        let mut runner = r.runner(&held);
        runner.deadline = Instant::now() + Duration::from_millis(400);
        let (result, ()) = tokio::join!(runner.run(WORK, None, &r.prepared), async {
            held.wait_for(0).await;
            if interrupt {
                r.cancel.cancel();
            }
        });
        assert_eq!(
            result.unwrap(),
            if interrupt {
                Report::Interrupted
            } else {
                Report::TimedOut
            }
        );
        held.wait_dropped(0).await;
        assert!(r.meter.is_partial());
        assert!(r.meter.parent().unwrap().is_partial());
        assert_eq!(r.meter.parent().unwrap().spent(), Decimal::ZERO);
        assert!(matches!(
            &r.log().last().unwrap().event,
            LogEvent::CriticFinished {
                usage: None,
                cost_usd: None,
                billing: None,
                outcome: Outcome::Failure(_),
                closed: true,
                ..
            }
        ));
    }
}

#[tokio::test]
async fn a_dropped_attempt_without_usage_has_unknown_cost_but_the_retry_is_charged() {
    let r = Round::new(None, 5000);
    let mut dropped = error(ErrorClass::Dropped).unwrap_err();
    dropped.usage = None;
    let fake = FakeProvider::new(vec![Err(dropped), reply(EMPTY, StopReason::EndTurn)])
        .with_id(ProviderId::OpenAi);
    assert_eq!(r.run(&fake).await, Report::Reviewed { major: 0, minor: 0 });
    assert_eq!(r.meter.spent(), Decimal::new(4, 2));
    let log = r.log();
    assert!(r.meter.parent().unwrap().is_partial());
    let mut receipts = fusor_agent::critic_receipts(&log);
    assert!(matches!(
        &receipts.next().unwrap().event,
        LogEvent::CriticFinished {
            usage: None,
            cost_usd: None,
            billing: None,
            closed: false,
            ..
        }
    ));
    assert!(matches!(
        &receipts.next().unwrap().event,
        LogEvent::CriticFinished { cost_usd: Some(cost), .. } if *cost == Decimal::new(4, 2)
    ));
}

struct Cancelling<'a>(&'a CancellationToken);

#[async_trait::async_trait]
impl Provider for Cancelling<'_> {
    fn id(&self) -> ProviderId {
        ProviderId::OpenAi
    }

    async fn stream(
        &self,
        req: &ModelRequest,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let fake = FakeProvider::new(vec![reply(EMPTY, StopReason::EndTurn)]);
        self.0.cancel();
        fake.stream(req).await
    }
}

#[tokio::test]
async fn a_completed_but_interrupted_attempt_retains_only_usage() {
    let r = Round::new(None, 5000);
    assert_eq!(r.run(&Cancelling(&r.cancel)).await, Report::Interrupted);
    assert!(!r.meter.parent().unwrap().is_partial());
    assert!(
        matches!(&r.log().last().unwrap().event, LogEvent::CriticFinished {
        usage: Some(u), outcome: Outcome::Failure(_), closed: true, ..
    } if *u == usage())
    );
    assert_eq!(r.meter.spent(), Decimal::new(4, 2));
}

#[tokio::test]
async fn malformed_reply_refusal_and_truncation_end_review() {
    for (text, stop) in [
        ("never repeat this text", StopReason::EndTurn),
        (EMPTY, StopReason::Refusal),
        (EMPTY, StopReason::MaxTokens),
    ] {
        let r = Round::new(None, 5000);
        let fake = FakeProvider::new(vec![reply(text, stop)]).with_id(ProviderId::OpenAi);
        assert!(matches!(r.run(&fake).await, Report::Failed(_)));
        assert_eq!(fake.requests().len(), 1);
        assert!(matches!(
            &r.log().last().unwrap().event,
            LogEvent::CriticFinished {
                outcome: Outcome::Failure(_),
                closed: true,
                ..
            }
        ));
        assert_eq!(r.meter.spent(), Decimal::new(4, 2));
    }
}

#[tokio::test]
async fn missing_plan_usage_does_not_mean_missing_dollars() {
    let r = Round::new(None, 5000);
    let mut stop = error(ErrorClass::PlanLimit).unwrap_err();
    stop.usage = None;
    let fake = FakeProvider::new(vec![Err(stop)])
        .with_id(ProviderId::OpenAi)
        .on_plan();
    assert!(matches!(r.run(&fake).await, Report::Disabled(_)));
    assert!(r.meter.has_plan());
    assert!(!r.meter.parent().unwrap().is_partial());
}

#[tokio::test]
async fn plan_stops_disable_review_without_retries_or_dollars() {
    for class in [ErrorClass::PlanLimit, ErrorClass::SignInEnded] {
        let r = Round::new(None, 5000);
        let fake = FakeProvider::new(vec![error(class)])
            .with_id(ProviderId::OpenAi)
            .on_plan();
        assert!(matches!(r.run(&fake).await, Report::Disabled(_)));
        assert_eq!(fake.requests().len(), 1);
        assert_eq!(
            r.meter.parent().unwrap().totals(),
            (Decimal::ZERO, true, Some(usage()))
        );
        let log = r.log();
        assert!(
            log.iter()
                .any(|e| matches!(&e.event, LogEvent::CriticRequested { request }
            if request.access == Access::Plan && request.limits.max_tokens.is_none()))
        );
        assert!(matches!(
            &log.last().unwrap().event,
            LogEvent::CriticFinished {
                cost_usd: None,
                billing: Some(Billing::Plan),
                closed: true,
                ..
            }
        ));
    }
}

#[tokio::test]
async fn zero_budget_and_spending_the_cap_on_the_first_attempt_block_sends() {
    for (cap, sends) in [(Decimal::ZERO, 0), (Decimal::new(4, 2), 1)] {
        let r = Round::new(Some(cap), 5000);
        let fake = FakeProvider::new(vec![
            error(ErrorClass::Dropped),
            reply(EMPTY, StopReason::EndTurn),
        ])
        .with_id(ProviderId::OpenAi);
        assert_eq!(r.run(&fake).await, Report::Budget);
        assert_eq!(fake.requests().len(), sends);
        assert_eq!(r.meter.spent(), cap);
        assert!(r.meter.exhausted());
        assert!(matches!(
            &r.log().last().unwrap().event,
            LogEvent::CriticSkipped { .. } | LogEvent::CriticFinished { closed: true, .. }
        ));
    }
}

#[tokio::test]
async fn interruption_or_concurrent_spend_during_a_reset_wait_blocks_the_retry() {
    for interrupt in [true, false] {
        let r = Round::new(Some(Decimal::ONE), 5000);
        let fake = FakeProvider::new(vec![error(RATE), reply(EMPTY, StopReason::EndTurn)])
            .with_id(ProviderId::OpenAi);
        let (result, ()) = tokio::join!(biased; r.run(&fake), async {
            assert!(matches!(&r.log().last().unwrap().event, LogEvent::CriticFinished { closed: false, .. }));
            if interrupt {
                r.cancel.cancel();
            } else {
                r.meter.parent().unwrap().charge(Decimal::ONE);
            }
        });
        assert_eq!(
            result,
            if interrupt {
                Report::Interrupted
            } else {
                Report::Budget
            }
        );
        assert_eq!(fake.requests().len(), 1);
        assert_eq!(r.meter.spent(), Decimal::new(4, 2));
        assert!(matches!(
            &r.log().last().unwrap().event,
            LogEvent::CriticSkipped { .. }
        ));
    }
}

#[tokio::test]
async fn a_priced_route_keeps_the_upstream_output_limit_and_the_selected_provider() {
    let mut r = Round::new(None, 1_050_000);
    let f = &mut r.fixture;
    let price = f.prices.require_ref(&f.model).unwrap().clone();
    f.model = ModelRef {
        provider: ProviderId::OpenRouter,
        model: "openai/gpt-6.3-astra".into(),
    };
    f.prices.models.insert(f.model.to_string(), price);
    let edits = Edits::from([("cache".into(), added("return expired;\n"))]);
    r.prepared = Review {
        depth: Depth::Diff,
        ..f.review()
    }
    .prepare("check expiry", recorded(&edits), Context::default())
    .unwrap();
    let fake =
        FakeProvider::new(vec![reply(EMPTY, StopReason::EndTurn)]).with_id(ProviderId::OpenRouter);
    assert_eq!(r.run(&fake).await, Report::Reviewed { major: 0, minor: 0 });
    let sent = fake.requests();
    assert_eq!(sent[0].max_tokens, 128_000);
    assert_eq!(sent[0].model, "openai/gpt-6.3-astra");
}

#[tokio::test]
async fn another_choice_stops_an_unsent_review_but_not_a_retry() {
    let r = Round::new(None, 5000);
    let fake = FakeProvider::new(vec![]).with_id(ProviderId::OpenAi);
    choose(&r.session, Arc::new(client(&r.fixture)));
    let before = r.log().len();
    assert_eq!(r.run(&fake).await, Report::Changed);
    assert!(fake.requests().is_empty());
    assert_eq!(r.log().len(), before);

    // The first send is out, so the retry goes to the same critic.
    let r = Round::new(None, 5000);
    let held = HeldProvider::indexed(
        vec![
            error(ErrorClass::Overloaded),
            reply(EMPTY, StopReason::EndTurn),
        ],
        vec![],
    )
    .with_id(ProviderId::OpenAi);
    let switch = r.session.critic_switch();
    let (report, ()) = tokio::join!(r.run(&held), async {
        held.wait_for(0).await;
        choose(&r.session, Arc::new(client(&r.fixture)));
        assert_eq!(switch.in_flight(), std::slice::from_ref(&r.client.model));
        held.release_at(0);
        held.wait_for(1).await;
        assert_eq!(switch.in_flight().len(), 1);
        held.release_at(1);
    });
    assert_eq!(report, Report::Reviewed { major: 0, minor: 0 });
    assert!(switch.in_flight().is_empty());
}

#[tokio::test]
async fn a_new_critic_that_stops_leaves_the_former_ones_retry_to_finish() {
    let r = Round::new(None, 5000);
    let held = HeldProvider::indexed(
        vec![
            error(ErrorClass::Overloaded),
            reply(EMPTY, StopReason::EndTurn),
        ],
        vec![],
    )
    .with_id(ProviderId::OpenAi);
    let switch = r.session.critic_switch();
    let (report, ()) = tokio::join!(r.run(&held), async {
        held.wait_for(0).await;
        held.release_at(0);
        while !(r.log().iter()).any(|e| matches!(e.event, LogEvent::CriticFinished { .. })) {
            tokio::task::yield_now().await;
        }
        // The first critic now waits to try again.
        let second = Arc::new(client(&r.fixture));
        choose(&r.session, second.clone());
        let other = Work::Task(fusor_protocol::task::TaskId(1));
        r.session.reviews().start(other, None, None, 1).unwrap();
        let limit = FakeProvider::new(vec![error(ErrorClass::PlanLimit)])
            .with_id(ProviderId::OpenAi)
            .on_plan();
        let runner = Runner {
            client: &second,
            ..r.runner(&limit)
        };
        let stopped = runner.run(other, None, &r.prepared).await.unwrap();
        assert_eq!(stopped, Report::Disabled("plan limit reached"));
        assert_eq!(switch.stopped(), Some("plan limit reached"));
        held.wait_for(1).await;
        held.release_at(1);
    });
    assert_eq!(report, Report::Reviewed { major: 0, minor: 0 });
    assert_eq!(held.requests().len(), 2);
    // The former critic's reply does not turn the new one back on.
    assert_eq!(switch.stopped(), Some("plan limit reached"));
}
