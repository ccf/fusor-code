//! Adversarial request ordering at the lead's boundaries.

use super::*;
use CompactionDisposition::{Cancelled, Discarded, Failed, Rejected};
use CompactionReason::{Overflow, Requested, Threshold};
use fusor_protocol::{Access, Billing};

fn first() -> Reply {
    turn(vec![text("one")], StopReason::EndTurn, usage(BG_START, 10))
}

fn good() -> Reply {
    summary("short", BG_START, 9)
}

fn billed_error(class: ErrorClass) -> Reply {
    Err(ProviderError {
        usage: Some(usage(BG_START, 9)),
        ..err(class).unwrap_err()
    })
}

fn assert_tail(retry: &ModelRequest, refused: &ModelRequest) {
    assert_eq!(
        texts(&retry.messages[0])[0],
        "<fusor_summary>\nshort\n</fusor_summary>"
    );
    assert_eq!(retry.messages[1..], refused.messages[1..]);
    assert_eq!(retry.origins[1..], refused.origins[1..]);
}

#[tokio::test]
async fn overflow_joins_before_retry() {
    use ErrorClass::ContextOverflow;
    let failed = TurnOutcome::Failed {
        class: ContextOverflow,
    };
    for (ready, interrupt, second) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let e = env();
        let mut script = vec![first(), err(ContextOverflow)];
        if interrupt {
            script.push(err(ContextOverflow));
        }
        script.push(if second {
            err(ContextOverflow)
        } else {
            end("done")
        });
        let (mut s, mut d) = Driver::new(&e, script, vec![good()], false);
        let out = d
            .run(&mut s, async |d| {
                d.idle().await;
                d.chat.send("next");
                d.held.wait_for(2).await;
                if ready {
                    d.ready().await;
                }
                let mut refused = d.release(2).await;
                if !ready {
                    d.joining(Overflow).await;
                    if interrupt {
                        d.interrupt.fire();
                        d.chat.wait(Pause::Interrupted).await;
                        assert!(replaced(&d.log()).is_empty());
                        d.chat.send("continue");
                        refused = d.release(3).await;
                        d.joining(Overflow).await;
                    }
                    d.held.release_at(1);
                }
                let retry = d.release(3 + usize::from(interrupt)).await;
                assert_tail(&retry, &refused);
                if !second {
                    d.chat.wait(Pause::EndTurn).await;
                    d.chat.quit();
                }
            })
            .await;
        assert_eq!(
            out,
            if second {
                failed.clone()
            } else {
                completed("done")
            }
        );
        let log = d.log();
        assert_eq!(started(&log), [(Threshold, 1)]);
        assert_eq!(replaced(&log).len(), 1);
        assert!(log.iter().any(
            |ev| matches!(ev, LogEvent::HistoryReplaced { join_reason, waited_ms, .. }
            if *join_reason == (!ready).then_some(Overflow) && *waited_ms == (!ready).then_some(0))
        ));
    }

    // No job. A first jump to overflow takes the serial path.
    let e = env();
    let (mut s, fake) = session(
        &e,
        vec![
            read("r", "f.txt", 100),
            err(ContextOverflow),
            good(),
            end("done"),
        ],
        Opts {
            compact_at: Some(BG_AT),
            ..Opts::default()
        },
    );
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    assert_eq!(started(&events(&e.store, s.id())), [(Overflow, 1)]);
    assert_tail(&fake.requests()[3], &fake.requests()[1]);

    // The job predates both pauses. Even with its earlier cut available, a
    // last_ok inside the assistant run forbids recovery after the second.
    for pauses in [1, 2] {
        let e = env();
        let mut script = vec![
            first(),
            turn(
                vec![tool_use("r", "Read", json!({"file_path": "f.txt"}))],
                StopReason::PauseTurn,
                usage(100, 5),
            ),
        ];
        if pauses == 2 {
            script.push(turn(
                vec![text("still thinking")],
                StopReason::PauseTurn,
                usage(100, 5),
            ));
        }
        script.extend([err(ContextOverflow), end("done")]);
        let (mut s, mut d) = Driver::new(&e, script, vec![good()], false);
        let out = d
            .run(&mut s, async |d| {
                d.idle().await;
                d.chat.send("next");
                for i in 2..2 + pauses {
                    d.release(i).await;
                }
                let refused = d.release(2 + pauses).await;
                assert_eq!(refused.messages.len(), 3 + pauses);
                if pauses == 1 {
                    d.joining(Overflow).await;
                    d.held.release_at(1);
                    assert_tail(&d.release(4).await, &refused);
                    d.chat.wait(Pause::EndTurn).await;
                    d.chat.quit();
                }
            })
            .await;
        assert_eq!(
            out,
            if pauses == 1 {
                completed("done")
            } else {
                failed.clone()
            }
        );
        assert_eq!(replaced(&d.log()).len(), usize::from(pauses == 1));
        assert!(
            !d.log()
                .iter()
                .any(|e| matches!(e, LogEvent::ToolResult { .. }))
        );
    }

    // A trial refusal undoes the switch, even with the old summary in flight.
    let e = env();
    let (mut s, mut d) = Driver::new(
        &e,
        vec![first(), err(ContextOverflow), end("done")],
        vec![good()],
        false,
    );
    let switch = s.model_switch();
    let out = d
        .run(&mut s, async |d| {
            d.idle().await;
            switch.request(change(OTHER, None)).unwrap();
            d.chat.send("next");
            let refused = d.release(2).await;
            let retry = d.held.wait_for(3).await;
            assert_eq!(refused.model, OTHER);
            assert_eq!(retry.model, MODEL);
            assert_eq!(refused.messages, retry.messages);
            d.ready().await;
            d.held.release_at(3);
            d.chat.wait(Pause::EndTurn).await;
            d.chat.quit();
        })
        .await;
    assert_eq!(out, completed("done"));
    assert_eq!(switches(&d.log()), [(MODEL, OTHER), (OTHER, MODEL)]);
    assert_eq!(closed(&d.log()), [Discarded]);
    assert!(replaced(&d.log()).is_empty());
}

fn compaction_notice(event: &LiveEvent) -> bool {
    matches!(
        event,
        LiveEvent::CompactionStarted { .. }
            | LiveEvent::CompactionDone { .. }
            | LiveEvent::CompactionInstalled(_)
    )
}

// Driver::joining consumed the first wait notice. A serial fallback
// continues that same wait, ending it with one outcome.
fn assert_wait_ended(d: &mut Driver<'_>, accepted: bool) {
    let notices: Vec<_> = live_events(&mut d.live)
        .into_iter()
        .filter(compaction_notice)
        .collect();
    assert_eq!(notices, [LiveEvent::CompactionDone { accepted }]);
}

// After the start seen by Driver::joining, close the original wait exactly
// once before announcing the new choice. No second wait opens.
fn assert_wait_closed_before_switch(d: &mut Driver<'_>, from: &str, to: &str) {
    let notices: Vec<_> = live_events(&mut d.live)
        .into_iter()
        .filter(|event| {
            compaction_notice(event) || matches!(event, LiveEvent::ModelSwitched { .. })
        })
        .collect();
    assert_eq!(
        notices,
        [
            LiveEvent::CompactionDone { accepted: false },
            LiveEvent::ModelSwitched {
                from: model(from),
                to: model(to),
                undone: None
            },
        ]
    );
}

#[tokio::test]
async fn switch_invalidates_old_work() {
    // The next provider answers even while the old stream runs. Its own
    // required summary must wait for the old one to end.
    for (ready, error) in [(false, false), (false, true), (true, false)] {
        let e = env();
        let old_reply = if error {
            billed_error(ErrorClass::Invalid)
        } else {
            good()
        };
        let (mut s, mut d) = Driver::new(&e, vec![first()], vec![old_reply], false);
        let switch = s.model_switch();
        let new = Arc::new(
            HeldProvider::indexed(
                vec![summary("two", BG_AT, 5), end("three")],
                vec![summary("new", BG_AT, 10)],
            )
            .with_id(ProviderId::OpenAi),
        );
        let out = d
            .run(&mut s, async |d| {
                d.idle().await;
                if ready {
                    d.ready().await;
                }
                switch
                    .request(SwitchRequest {
                        confirmed: true,
                        provider: Some(new.clone()),
                        ..SwitchRequest::new(openai(), CacheIntent::Short, Some(BG_AT))
                    })
                    .unwrap();
                d.chat.send("next");
                let req = new.wait_for(0).await;
                assert_eq!(req.model, GPT);
                assert_eq!(req.messages[0], d.held.requests()[0].messages[0]);
                new.release_at(0);
                d.chat.wait(Pause::EndTurn).await;
                d.chat.send("again");
                if !ready {
                    d.joining(Threshold).await;
                    assert_eq!(new.requests().len(), 1);
                    assert!(closed(&d.log()).is_empty());
                    d.held.release_at(1);
                }
                let serial = new.wait_for(1).await;
                assert_eq!(serial.messages.len(), 6);
                assert_eq!(serial.messages.last(), Some(&instruction()));
                assert_eq!(closed(&d.log()), [Discarded]);
                new.release_at(1);
                assert_eq!(new.wait_for(2).await.messages.len(), 1);
                new.release_at(2);
                d.chat.wait(Pause::EndTurn).await;
                d.chat.quit();
            })
            .await;
        assert_eq!(out, completed("three"));
        if !ready {
            assert_wait_ended(&mut d, true);
        }
        let log = d.log();
        assert_eq!(started(&log), [(Threshold, 1), (Threshold, 5)]);
        assert!(log.iter().any(
            |ev| matches!(ev, LogEvent::CompactionClosed {join_reason, waited_ms, ..}
            if *join_reason == (!ready).then_some(Threshold) && *waited_ms == (!ready).then_some(0))
        ));
        let mut sent = new.requests();
        let [initial, private] = d.held.requests().try_into().unwrap();
        sent.insert(0, initial);
        if !error {
            sent.insert(if ready { 1 } else { 2 }, private);
        }
        assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), sent);
        let cost = |name: &str, u| turn_cost(&prices().models[name], &u);
        let old = cost(MODEL, usage(BG_START, 10)) + cost(MODEL, usage(BG_START, 9));
        let new_cost = cost(OTHER, usage(BG_AT, 5))
            + cost(OTHER, usage(BG_AT, 10))
            + cost(OTHER, usage(100, 10));
        assert_eq!(s.spend_usd(), old + new_cost);
        assert_eq!(d.meter.spent(), old + new_cost);
        assert_eq!(resume(&e, s, Arc::default()).spend_usd(), old + new_cost);
    }
    requested_changes().await;
    plan_changes().await;
}

async fn requested_changes() {
    #[derive(PartialEq, Debug, Clone, Copy)]
    enum Choice {
        Fits,
        Fallback,
        FailedFallback,
        FailedFallbackAtThreshold,
        Cancel,
        Replace,
        Error,
    }
    use Choice::*;
    for choice in [
        Fits,
        Fallback,
        FailedFallback,
        FailedFallbackAtThreshold,
        Cancel,
        Replace,
        Error,
    ] {
        let e = env();
        let joined = if choice == Error {
            err(ErrorClass::Dropped)
        } else {
            good()
        };
        let fallback = match choice {
            FailedFallback => end(""),
            FailedFallbackAtThreshold => billed_error(ErrorClass::Invalid),
            _ => summary("full", BG_AT, 7),
        };
        let opening = if choice == FailedFallbackAtThreshold {
            summary("one", BG_AT, 10)
        } else {
            first()
        };
        let (mut s, mut d) = Driver::new(
            &e,
            vec![opening, end("done")],
            vec![joined, fallback],
            false,
        );
        let switch = s.model_switch();
        let full = matches!(
            choice,
            Fallback | FailedFallback | FailedFallbackAtThreshold
        );
        let out = d
            .run(&mut s, async |d| {
                d.idle().await;
                let req = &d.held.requests()[0];
                let candidate = [
                    Message {
                        role: Role::User,
                        content: vec![
                            text("<fusor_summary>\nshort\n</fusor_summary>"),
                            text("Continue from here."),
                        ],
                    },
                    first().unwrap().message,
                    Message {
                        role: Role::User,
                        content: vec![text("next")],
                    },
                ];
                // Exactly the destination threshold does not fit. One extra
                // token of room is enough for this same candidate.
                let size = size::tokens(prefix_bytes(req).len() + size::message_bytes(&candidate));
                switch
                    .request(SwitchRequest {
                        compact_always: true,
                        ..change(OTHER, Some(size + u64::from(choice == Fits)))
                    })
                    .unwrap();
                d.chat.send("next");
                d.joining(Requested).await;
                match choice {
                    Cancel => assert!(switch.cancel()),
                    Replace => switch.request(change(NO_WINDOW, None)).unwrap(),
                    _ => {}
                }
                d.held.release_at(1);
                if full {
                    let serial = d.release(2).await;
                    assert_eq!(serial.model, MODEL);
                    assert_eq!(
                        serial.messages,
                        [
                            req.messages[0].clone(),
                            candidate[1].clone(),
                            candidate[2].clone(),
                            instruction()
                        ]
                    );
                }
                let next = d.release(2 + usize::from(full)).await;
                match choice {
                    // With the choice withdrawn, the old lead can still
                    // install this ready candidate under its ordinary limit.
                    Fits | Cancel => assert_eq!(next.messages, candidate),
                    Fallback => assert_eq!(next.messages.len(), 1),
                    FailedFallbackAtThreshold => {
                        // The compatible job missed the destination limit.
                        // Its one fallback used this boundary's attempt.
                        assert_eq!(started(&d.log()), [(Threshold, 1), (Requested, 3)]);
                        assert_eq!(next.messages, d.held.requests()[2].messages[..3]);
                    }
                    FailedFallback | Error | Replace => {
                        assert_eq!(next.messages[0], req.messages[0])
                    }
                }
                let expected = match choice {
                    Fits | Fallback => OTHER,
                    Replace => NO_WINDOW,
                    _ => MODEL,
                };
                assert_eq!(next.model, expected, "{choice:?}");
                d.chat.wait(Pause::EndTurn).await;
                d.chat.quit();
            })
            .await;
        assert_eq!(out, completed("done"));
        let log = d.log();
        assert_eq!(started(&log).len(), 1 + usize::from(full));
        assert!(log.iter().any(|event| matches!(
            event,
            LogEvent::HistoryReplaced {
                join_reason: Some(Requested),
                waited_ms: Some(0),
                ..
            } | LogEvent::CompactionClosed {
                join_reason: Some(Requested),
                waited_ms: Some(0),
                ..
            }
        )));
        if choice == Cancel {
            // Reconsideration can still install the same job on the old
            // lead. That must be the only ending of the waiting notice.
            let notices: Vec<_> = live_events(&mut d.live)
                .into_iter()
                .filter(compaction_notice)
                .collect();
            assert!(
                matches!(notices.as_slice(), [LiveEvent::CompactionInstalled(_)]),
                "{notices:?}"
            );
        }
        if choice == Replace {
            assert_eq!(closed(&log), [Discarded]);
            assert_wait_closed_before_switch(&mut d, MODEL, NO_WINDOW);
        }
        if full {
            assert_wait_ended(&mut d, choice == Fallback);
            assert_eq!(started(&log)[1], (Requested, 3));
            assert_eq!(
                closed(&log),
                match choice {
                    Fallback => vec![Discarded],
                    FailedFallbackAtThreshold => vec![Discarded, Failed],
                    _ => vec![Discarded, Rejected],
                }
            );
        }
        assert_eq!(switch.waiting(), None);
        assert_eq!(s.spend_usd(), d.meter.spent());
    }
}

async fn plan_changes() {
    use ErrorClass::{PlanLimit, SignInEnded};
    // A confirmed key can arrive independently of a foreground refusal
    // (for example while a sidekick is out of allowance).
    for ready in [false, true] {
        let e = env();
        let key = openai_fake(end("done"));
        let (mut s, mut d) = Driver::new(&e, vec![first()], vec![good()], true);
        let access = s.access_switch();
        let out = d
            .run(&mut s, async |d| {
                d.idle().await;
                if ready {
                    d.ready().await;
                }
                access.to_key(key.clone());
                d.chat.send("next");
                d.chat.wait(Pause::EndTurn).await;
                assert!(!access.on_plan());
                assert_eq!(
                    key.requests()[0].messages[0],
                    d.held.requests()[0].messages[0]
                );
                if !ready {
                    d.ready().await;
                }
                d.chat.quit();
            })
            .await;
        assert_eq!(out, completed("done"));
        assert_eq!(closed(&d.log()), [Discarded]);
        assert_eq!(
            s.spend_usd(),
            turn_cost(&prices().models[OTHER], &usage(100, 10))
        );
    }
    for class in [PlanLimit, SignInEnded] {
        for ready in [false, true] {
            let e = env();
            let key = openai_fake(end("done"));
            let (mut s, mut d) = Driver::new(
                &e,
                vec![first(), err(class.clone()), end("done")],
                vec![if class == PlanLimit && !ready {
                    billed_error(PlanLimit)
                } else {
                    good()
                }],
                true,
            );
            let access = s.access_switch();
            let out = d
                .run(&mut s, async |d| {
                    d.idle().await;
                    assert!(access.on_plan());
                    d.chat.send("next");
                    d.held.wait_for(2).await;
                    if ready {
                        d.ready().await;
                    }
                    d.held.release_at(2);
                    d.chat.wait(Pause::PlanStopped(class.clone())).await;
                    if class == PlanLimit {
                        access.to_key(key.clone());
                    }
                    d.chat.messages.send(Some(vec![])).unwrap();
                    if class == SignInEnded {
                        let retry = d.release(3).await;
                        assert_eq!(retry, d.held.requests()[2]);
                    }
                    d.chat.wait(Pause::EndTurn).await;
                    assert_eq!(access.on_plan(), class != PlanLimit);
                    if !ready {
                        d.held.release_at(1);
                        wait_log(&e, &d.id, |ev| {
                            matches!(ev, LogEvent::CompactionClosed { .. })
                        })
                        .await;
                    }
                    d.chat.quit();
                })
                .await;
            assert_eq!(out, completed("done"));
            assert_eq!(key.requests().len(), usize::from(class == PlanLimit));
            assert_eq!(closed(&d.log()), [Discarded]);
            assert_eq!(d.meter.totals().2, Some(usage(BG_START * 2 + 100, 29)));
            assert_eq!(
                s.spend_usd(),
                if class == PlanLimit {
                    turn_cost(&prices().models[OTHER], &usage(100, 10))
                } else {
                    Decimal::ZERO
                }
            );
            assert!(d.log().iter().any(|ev| matches!(
                ev,
                LogEvent::ProviderError {
                    billing: Some(Billing::Plan),
                    compaction: Some(_),
                    ..
                } | LogEvent::ModelTurn {
                    billing: Some(Billing::Plan),
                    compaction: Some(_),
                    ..
                }
            )));
        }
        for reason in [Threshold, Requested, Overflow] {
            joined_plan_refusal(reason, class.clone()).await;
        }
        // A speculative refusal alone never pauses or resends the lead.
        let e = env();
        let (mut s, mut d) = Driver::new(
            &e,
            vec![first(), end("done")],
            vec![err(class.clone())],
            true,
        );
        let out = d
            .run(&mut s, async |d| {
                d.idle().await;
                d.chat.send("next");
                d.held.wait_for(2).await;
                d.held.release_at(1);
                wait_log(&e, &d.id, |ev| {
                    matches!(
                        ev,
                        LogEvent::ProviderError {
                            compaction: Some(_),
                            ..
                        }
                    )
                })
                .await;
                d.held.release_at(2);
                d.chat.wait(Pause::EndTurn).await;
                d.chat.quit();
            })
            .await;
        assert_eq!(out, completed("done"));
        assert_eq!(d.held.requests().len(), 3);
        assert_eq!(
            d.meter.totals(),
            (Decimal::ZERO, true, Some(usage(BG_START + 100, 20)))
        );
        assert!(replaced(&d.log()).is_empty());
    }
}

// A required join uses the failure policy of the caller. Only overflow
// pauses, and a requested failure at T cannot authorize a second summary.
async fn joined_plan_refusal(reason: CompactionReason, class: ErrorClass) {
    let e = env();
    let mut ordinary = vec![summary("one", BG_AT, 10)];
    if reason == Overflow {
        ordinary = vec![first(), err(ErrorClass::ContextOverflow)];
    }
    ordinary.push(end("done"));
    let (mut s, mut d) = Driver::new(&e, ordinary, vec![err(class.clone())], true);
    let switch = s.model_switch();
    let out = d
        .run(&mut s, async |d| {
            d.idle().await;
            if reason == Requested {
                switch
                    .request(SwitchRequest {
                        compact_always: true,
                        confirmed: true,
                        provider: Some(Arc::new(FakeProvider::default())),
                        ..change(OTHER, None)
                    })
                    .unwrap();
            }
            d.chat.send("next");
            if reason == Overflow {
                d.release(2).await;
            }
            d.joining(reason).await;
            d.held.release_at(1);
            if reason == Overflow {
                d.chat.wait(Pause::PlanStopped(class)).await;
                d.chat.messages.send(Some(vec![])).unwrap();
            }
            let i = 2 + usize::from(reason == Overflow);
            let next = d.held.wait_for(i).await;
            assert_eq!(
                next.messages.last().unwrap().content,
                [text("next")],
                "{reason:?}"
            );
            if reason == Overflow {
                assert_eq!(next, d.held.requests()[2]);
            }
            d.held.release_at(i);
            d.chat.wait(Pause::EndTurn).await;
            d.chat.quit();
        })
        .await;
    assert_eq!(out, completed("done"));
    assert_eq!(switch.waiting(), None);
    let log = d.log();
    assert_eq!(started(&log), [(Threshold, 1)]);
    assert_eq!(closed(&log), [Failed]);
    assert!(switches(&log).is_empty());
}

#[tokio::test]
async fn one_request_fits_the_ceiling() {
    for ancestor in [false, true] {
        for retry in [false, true] {
            let e = env();
            let prompt = if retry { BG_START } else { BG_AT };
            let next = if retry {
                billed_error(ErrorClass::Dropped)
            } else {
                good()
            };
            let p = &prices().models[MODEL];
            let budget = turn_cost(p, &usage(prompt, 10)) + turn_cost(p, &usage(BG_START, 9));
            let ceiling = Arc::new(SpendMeter::new(Some(budget), None));
            let fake = Arc::new(FakeProvider::new(vec![
                read("r", "f.txt", prompt),
                next,
                end("past the ceiling"),
            ]));
            let mut deps = session_deps(&e, fake.clone(), Opts::default());
            deps.meter = if ancestor {
                Arc::new(SpendMeter::new(None, Some(ceiling.clone())))
            } else {
                ceiling.clone()
            };
            let mut config = cfg(Some(BG_AT));
            config.budget_usd = deps.meter.limit();
            let mut s = Session::new(deps, config).unwrap();
            assert_eq!(
                s.run("go".into(), CancellationToken::new()).await,
                TurnOutcome::BudgetReached
            );
            assert_eq!(s.spend_usd(), budget);
            assert_eq!(ceiling.spent(), budget);
            assert_eq!(fake.requests().len(), 2);
            let log = events(&e.store, s.id());
            if retry {
                assert!(started(&log).is_empty());
                assert!(has_result(&fake.requests()[1].messages[2]));
            } else {
                assert_eq!(started(&log), [(Threshold, 3)]);
                assert_eq!(replaced(&log).len(), 1);
                assert!(log.iter().any(|ev| matches!(
                    ev,
                    LogEvent::CompactionStarted {
                        background: Some(false),
                        ..
                    }
                )));
            }
        }
    }
    // Even a generous ceiling on plan access requires a serial summary.
    let e = env();
    let fake = Arc::new(
        FakeProvider::new(vec![read("r", "f.txt", BG_AT), good(), end("done")])
            .with_id(ProviderId::OpenAi)
            .on_plan(),
    );
    let mut deps = session_deps(&e, fake, Opts::default());
    let meter = Arc::new(SpendMeter::new(Some(Decimal::ONE), None));
    deps.meter = meter.clone();
    let mut config = cfg(Some(BG_AT));
    config.model = openai();
    config.budget_usd = meter.limit();
    let mut s = Session::new(deps, config).unwrap();
    assert_eq!(
        s.run("go".into(), CancellationToken::new()).await,
        completed("done")
    );
    let log = events(&e.store, s.id());
    assert_eq!(started(&log), [(Threshold, 3)]);
    assert!(log.iter().any(|ev| matches!(
        ev,
        LogEvent::CompactionStarted {
            access: Some(Access::Plan),
            background: Some(false),
            ..
        }
    )));
    assert_eq!(
        meter.totals(),
        (Decimal::ZERO, true, Some(usage(BG_AT + BG_START + 100, 29)))
    );

    for install in [false, true] {
        let e = env();
        let (mut s, mut d) = Driver::new(&e, vec![first(), end("done")], vec![good()], true);
        let out = d
            .run(&mut s, async |d| {
                d.idle().await;
                d.ready().await;
                let totals = (Decimal::ZERO, true, Some(usage(2 * BG_START, 19)));
                assert_eq!(d.meter.totals(), totals);
                if install {
                    d.chat.send("next");
                    d.held.wait_for(2).await;
                    assert_eq!(d.meter.totals(), totals);
                    d.held.release_at(2);
                    d.chat.wait(Pause::EndTurn).await;
                }
                d.chat.quit();
            })
            .await;
        assert_eq!(out, completed(if install { "done" } else { "one" }));
        assert_eq!(s.spend_usd(), Decimal::ZERO);
        let log = d.log();
        assert_eq!(log.iter().filter(|ev| summary_logged(ev)).count(), 1);
        assert_eq!(replaced(&log).len(), usize::from(install));
        assert_eq!(closed(&log), if install { vec![] } else { vec![Discarded] });
        assert_eq!(
            d.meter.totals().2,
            Some(usage(
                2 * BG_START + 100 * u64::from(install),
                19 + 10 * u64::from(install)
            ))
        );
    }
}

#[tokio::test]
async fn every_exit_collects_the_job() {
    for ready in [false, true] {
        // Esc interrupts only the ordinary stream. The next request must
        // contain the replacing message even if its arrival triggers install.
        let e = env();
        let (mut s, mut d) = Driver::new(
            &e,
            vec![first(), end("unfinished"), end("done")],
            vec![good()],
            false,
        );
        let out = d
            .run(&mut s, async |d| {
                d.idle().await;
                d.interrupt.fire();
                d.interrupt.clear(); // Esc at idle, as the chat clears it.
                d.chat.send("next");
                let old = d.held.wait_for(2).await;
                if ready {
                    d.ready().await;
                }
                d.interrupt.fire();
                d.chat.wait(Pause::Interrupted).await;
                d.held.wait_dropped(2).await;
                if !ready {
                    d.ready().await;
                }
                assert!(replaced(&d.log()).is_empty());
                assert!(closed(&d.log()).is_empty());
                d.chat.send("instead");
                let next = d.release(3).await;
                assert_eq!(next.messages[1..3], old.messages[1..]);
                assert_eq!(texts(&next.messages[3]), ["instead"]);
                d.chat.wait(Pause::EndTurn).await;
                d.chat.quit();
            })
            .await;
        assert_eq!(out, completed("done"));
        assert_eq!(replaced(&d.log()).len(), 1);
        assert_eq!(s.spend_usd(), d.meter.spent());

        // Quit, clear and resume all end the old inbox. Check the ended log,
        // then both possible successors, including reopening that exact id.
        for cancel in [false, true] {
            let e = env();
            let (mut s, mut d) = Driver::new(&e, vec![first()], vec![good()], false);
            let out = d
                .run(&mut s, async |d| {
                    d.idle().await;
                    if ready {
                        d.ready().await;
                    }
                    if cancel {
                        d.cancel.cancel();
                    } else {
                        d.chat.quit();
                    }
                    d.held.wait_dropped(1).await;
                })
                .await;
            assert_eq!(
                out,
                if cancel {
                    TurnOutcome::Interrupted
                } else {
                    completed("one")
                }
            );
            let log = d.log();
            assert_eq!(closed(&log), [if ready { Discarded } else { Cancelled }]);
            assert!(replaced(&log).is_empty());
            assert!(matches!(log.last(), Some(LogEvent::SessionEnded { .. })));
            assert_eq!(
                log.iter().filter(|ev| summary_logged(ev)).count(),
                usize::from(ready)
            );
            assert_eq!(d.held.requests().len(), 2);
            let bill = s.spend_usd();
            assert_eq!(bill, d.meter.spent());
            let id = *s.id();
            drop(s);
            let fresh = Arc::new(FakeProvider::new(vec![
                read("new", "f.txt", BG_AT),
                good(),
                end("fresh"),
            ]));
            let mut fresh_session = Session::new(
                session_deps(&e, fresh.clone(), Opts::default()),
                cfg(Some(BG_AT)),
            )
            .unwrap();
            assert_ne!(*fresh_session.id(), id);
            assert_eq!(
                fresh_session
                    .run("go".into(), CancellationToken::new())
                    .await,
                completed("fresh")
            );
            assert_eq!(fresh.requests()[0].messages.len(), 1);
            assert_eq!(
                started(&events(&e.store, fresh_session.id())),
                [(Threshold, 1)]
            );
            let resumed = Arc::new(FakeProvider::new(vec![end("resumed")]));
            let mut deps = session_deps(&e, resumed.clone(), Opts::default());
            deps.session = Some(fusor_agent::CreatedSession::reopen(&e.store, &id).unwrap());
            let mut s = Session::resume(deps, cfg(Some(BG_AT))).unwrap();
            assert_eq!(s.spend_usd(), bill);
            assert_eq!(
                s.run("again".into(), CancellationToken::new()).await,
                completed("resumed")
            );
            assert_eq!(
                resumed.requests()[0].messages[0],
                d.held.requests()[0].messages[0]
            );
            assert_eq!(resumed.requests()[0].messages[1], first().unwrap().message);
            assert_eq!(started(&d.log()), [(Threshold, 1)]);
        }
    }
    // No work to overlap when the run is known to be over.
    for last_turn in [false, true] {
        let e = env();
        let reply = if last_turn {
            read("r", "f.txt", BG_AT)
        } else {
            first()
        };
        let fake = Arc::new(FakeProvider::new(vec![reply, good()]));
        let mut config = cfg(Some(BG_AT));
        config.max_turns = last_turn.then_some(1);
        let mut s = Session::new(session_deps(&e, fake.clone(), Opts::default()), config).unwrap();
        let out = s.run("go".into(), CancellationToken::new()).await;
        assert_eq!(
            out,
            if last_turn {
                TurnOutcome::MaxTurns
            } else {
                completed("one")
            }
        );
        assert_eq!(fake.requests().len(), 1);
        assert!(started(&events(&e.store, s.id())).is_empty());
    }
    // The future's guard must cancel the worker even while s itself survives.
    let e = env();
    let (mut s, mut d) = Driver::new(&e, vec![first()], vec![good()], false);
    tokio::select! {
        result = s.run("go".into(), CancellationToken::new()) => panic!("ended early: {result:?}"),
        _ = d.idle() => {}
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), d.held.wait_dropped(1))
        .await
        .unwrap();
    assert_eq!(s.id(), &d.id);
    assert!(!d.log().iter().any(summary_logged));
    // Cancelling the run also releases a blocked foreground join, ending
    // the worker instead of preserving it for another human message.
    let e = env();
    let (mut s, mut d) = Driver::new(&e, vec![summary("one", BG_AT, 10)], vec![good()], false);
    let out = d
        .run(&mut s, async |d| {
            d.idle().await;
            d.chat.send("next");
            d.joining(Threshold).await;
            d.cancel.cancel();
            d.held.wait_dropped(1).await;
        })
        .await;
    assert_eq!(out, TurnOutcome::Interrupted);
    assert_eq!(d.held.requests().len(), 2);
    assert!(d.log().iter().any(|ev| matches!(
        ev,
        LogEvent::CompactionClosed {
            join_reason: Some(Threshold),
            waited_ms: Some(0),
            disposition: Cancelled,
            ..
        }
    )));
    cancellation_and_payment().await;
}

async fn cancellation_and_payment() {
    // A terminal result and cancellation are available in the same poll.
    // A broken log instead must wake an idle lead or stop an ordinary stream.
    for error in [false, true] {
        for (broken, idle) in [(false, true), (true, true), (true, false)] {
            let e = env();
            let reply = if error {
                billed_error(ErrorClass::Dropped)
            } else {
                good()
            };
            let (mut s, mut d) = Driver::new(
                &e,
                vec![first(), err(ErrorClass::Dropped)],
                vec![reply],
                false,
            );
            let out = d
                .run(&mut s, async |d| {
                    d.idle().await;
                    if !idle {
                        d.chat.send("next");
                        d.held.wait_for(2).await;
                    }
                    if broken {
                        use std::io::Write;
                        // A committed non-record forces append recovery to fail.
                        fs::OpenOptions::new()
                            .append(true)
                            .open(e.store.log_path(&d.id))
                            .unwrap()
                            .write_all(b"{}\n")
                            .unwrap();
                    }
                    d.held.release_at(1);
                    if !broken {
                        d.cancel.cancel();
                    }
                    d.held.wait_dropped(1).await;
                    if !idle {
                        d.held.wait_dropped(2).await;
                    }
                })
                .await;
            if broken {
                assert_eq!(
                    out,
                    TurnOutcome::Failed {
                        class: ErrorClass::Invalid
                    }
                );
            } else {
                assert_eq!(out, TurnOutcome::Interrupted);
                let log = d.log();
                assert_eq!(closed(&log), [if error { Failed } else { Discarded }]);
                assert!(matches!(log.last(), Some(LogEvent::SessionEnded { .. })));
                assert_eq!(
                    log.iter()
                        .filter(|ev| matches!(
                            ev,
                            LogEvent::ModelTurn {
                                compaction: Some(_),
                                ..
                            } | LogEvent::ProviderError {
                                compaction: Some(_),
                                ..
                            }
                        ))
                        .count(),
                    1
                );
            }
            let p = &prices().models[MODEL];
            let cost = turn_cost(p, &usage(BG_START, 10)) + turn_cost(p, &usage(BG_START, 9));
            assert_eq!(d.held.requests().len(), if idle { 2 } else { 3 });
            assert_eq!(s.spend_usd(), cost);
            assert_eq!(
                d.meter.totals(),
                (cost, false, Some(usage(BG_START * 2, 19)))
            );
        }
    }
}

#[tokio::test]
async fn a_new_choice_during_a_stale_wait_rechecks_the_threshold() {
    let e = env();
    let (mut s, mut d) = Driver::new(
        &e,
        vec![first(), summary("second", BG_AT, 10), end("done")],
        vec![good(), good()],
        false,
    );
    let switch = s.model_switch();
    let out = d
        .run(&mut s, async |d| {
            d.idle().await;
            switch.request(change(OTHER, Some(BG_AT))).unwrap();
            d.chat.send("second");
            assert_eq!(d.release(2).await.model, OTHER);
            d.chat.wait(Pause::EndTurn).await;
            d.chat.send("third");
            d.joining(Threshold).await;
            switch.request(change(MODEL, Some(BG_AT * 2))).unwrap();
            d.held.release_at(1);
            let next = d.release(3).await;
            assert_eq!(next.model, MODEL);
            assert_eq!(next.messages.len(), 5);
            d.chat.wait(Pause::EndTurn).await;
            d.chat.quit();
        })
        .await;
    assert_eq!(out, completed("done"));
    assert_eq!(started(&d.log()), [(Threshold, 1)]);
    assert_eq!(closed(&d.log()), [Discarded]);
    assert_wait_closed_before_switch(&mut d, OTHER, MODEL);
}

#[tokio::test]
async fn returning_to_the_same_model_and_client_cannot_revive_a_job() {
    let e = env();
    let (mut s, mut d) = Driver::new(
        &e,
        vec![first(), end("two"), end("three"), end("done")],
        vec![good()],
        false,
    );
    let switch = s.model_switch();
    let out = d
        .run(&mut s, async |d| {
            d.idle().await;
            // Neither change supplies a replacement provider. Both the client
            // and the model match the snapshot when the summary finishes.
            for (i, name) in [(2, OTHER), (3, MODEL)] {
                switch.request(change(name, Some(BG_AT))).unwrap();
                d.chat.send("continue");
                assert_eq!(d.release(i).await.model, name);
                d.chat.wait(Pause::EndTurn).await;
            }
            assert_eq!(switches(&d.log()), [(MODEL, OTHER), (OTHER, MODEL)]);
            d.ready().await;
            d.chat.send("last");
            let next = d.held.wait_for(4).await;
            // Check before shutdown, which would discard even a compatible job.
            assert_eq!(closed(&d.log()), [Discarded]);
            assert!(replaced(&d.log()).is_empty());
            assert_eq!(next.messages[0], d.held.requests()[0].messages[0]);
            d.held.release_at(4);
            d.chat.wait(Pause::EndTurn).await;
            d.chat.quit();
        })
        .await;
    assert_eq!(out, completed("done"));
    assert_eq!(started(&d.log()), [(Threshold, 1)]);
}

#[tokio::test]
async fn rejected_ready_install_at_threshold_does_not_send_another_summary() {
    for background in [false, true] {
        let e = env();
        let (inbox, mut chat) = chat();
        let (tx, mut live) = mpsc::unbounded_channel();
        let held = Arc::new(HeldProvider::indexed(
            vec![
                summary("one", BG_AT, 10),
                summary("two", BG_AT, 10),
                end("done"),
            ],
            vec![good(), good()],
        ));
        let mut deps = session_deps(
            &e,
            held.clone(),
            Opts {
                inbox: Some(inbox),
                compactor: Some(Arc::new(Unreadable)),
                live: Some(tx),
                ..Opts::default()
            },
        );
        deps.policy.unattended = false;
        let meter = deps.meter.clone();
        let mut config = cfg(Some(BG_AT));
        config.compact_background = background;
        let mut s = Session::new(deps, config).unwrap();
        let id = *s.id();
        let watch = async {
            let first = held.wait_for(0).await;
            held.release_at(0);
            chat.wait(Pause::EndTurn).await;
            if !background {
                chat.send("next");
            }
            held.wait_for(1).await;
            held.release_at(1);
            wait_log(&e, &id, summary_logged).await;
            if background {
                chat.send("next");
            }
            let next = held.wait_for(2).await;
            assert_eq!(closed(&events(&e.store, &id)), [Rejected]);
            assert_eq!(next.messages[0], first.messages[0]);
            assert_eq!(texts(&next.messages[1]), ["one"]);
            assert_eq!(texts(&next.messages[2]), ["next"]);
            assert_eq!(next.messages.len(), 3);
            held.release_at(2);
            chat.wait(Pause::EndTurn).await;
            // Still over the threshold. A broken journal is persistent, even
            // when the original summary was already ready at installation.
            chat.send("third");
            let third = held.wait_for(3).await;
            held.release_at(3);
            assert_eq!(
                started(&events(&e.store, &id)),
                [(Threshold, if background { 1 } else { 3 })]
            );
            assert_eq!(third.messages[..3], next.messages);
            assert_eq!(texts(&third.messages[3]), ["two"]);
            assert_eq!(texts(&third.messages[4]), ["third"]);
            assert_eq!(third.messages.len(), 5);
            chat.wait(Pause::EndTurn).await;
            chat.quit();
        };
        let (out, ()) = tokio::join!(s.run("go".into(), CancellationToken::new()), watch);
        assert_eq!(out, completed("done"));
        let log = events(&e.store, &id);
        assert_eq!(closed(&log), [Rejected]);
        assert!(replaced(&log).is_empty());
        let p = &prices().models[MODEL];
        let bill = turn_cost(p, &usage(BG_START, 9));
        let charges: Vec<_> = log
            .iter()
            .filter_map(|ev| match ev {
                LogEvent::ModelTurn {
                    compaction: Some(_),
                    cost_usd,
                    ..
                } => Some(*cost_usd),
                _ => None,
            })
            .collect();
        assert_eq!(charges, [bill]);
        let total =
            bill + turn_cost(p, &usage(BG_AT, 10)) * Decimal::TWO + turn_cost(p, &usage(100, 10));
        assert_eq!(s.spend_usd(), total);
        assert_eq!(meter.spent(), total);
        let notices: Vec<_> = live_events(&mut live)
            .into_iter()
            .filter(compaction_notice)
            .collect();
        if background {
            assert!(notices.is_empty(), "{notices:?}");
        } else {
            assert_eq!(
                notices,
                [
                    LiveEvent::CompactionStarted { reason: Threshold },
                    LiveEvent::CompactionDone { accepted: false }
                ]
            );
        }
    }
}

#[tokio::test]
async fn rejected_ready_install_below_threshold_allows_a_later_serial_summary() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct UnreadableOnce(AtomicBool);
    impl Compactor for UnreadableOnce {
        fn reinject(&self) -> Result<Vec<ContentBlock>, String> {
            if self.0.swap(false, Ordering::Relaxed) {
                Unreadable.reinject()
            } else {
                Fixed("current plan").reinject()
            }
        }
    }

    let e = env();
    let (mut s, mut d) = Driver::with_compactor(
        &e,
        vec![first(), summary("two", BG_AT, 10), end("done")],
        vec![good(), summary("full", BG_AT, 11)],
        false,
        Some(Arc::new(UnreadableOnce(AtomicBool::new(true)))),
    );
    let out = d
        .run(&mut s, async |d| {
            d.idle().await;
            d.ready().await;
            d.chat.send("next");
            let next = d.release(2).await;
            assert_eq!(closed(&d.log()), [Rejected]);
            assert!(replaced(&d.log()).is_empty());
            assert_eq!(next.messages[0], d.held.requests()[0].messages[0]);
            assert_eq!(texts(&next.messages[1]), ["one"]);
            assert_eq!(texts(&next.messages[2]), ["next"]);
            d.chat.wait(Pause::EndTurn).await;
            assert!(!live_events(&mut d.live).iter().any(compaction_notice));

            // Only this ordinary answer reached the hard threshold.
            d.chat.send("third");
            let serial = d.held.wait_for(3).await;
            assert_eq!(started(&d.log()), [(Threshold, 1), (Threshold, 5)]);
            assert!(matches!(
                d.log().last(),
                Some(LogEvent::CompactionStarted {
                    background: Some(false),
                    ..
                })
            ));
            assert_eq!(serial.messages[..3], next.messages);
            assert_eq!(texts(&serial.messages[3]), ["two"]);
            assert_eq!(texts(&serial.messages[4]), ["third"]);
            assert_eq!(serial.messages[5..], [instruction()]);
            d.joining(Threshold).await;
            d.held.release_at(3);
            let last = d.release(4).await;
            assert_eq!(last.messages.len(), 1);
            assert_eq!(
                texts(&last.messages[0]),
                [
                    "<fusor_summary>\nfull\n</fusor_summary>",
                    "current plan",
                    "Continue from here."
                ]
            );
            assert_eq!(replaced(&d.log()), [(5, last.messages[0].clone())]);
            d.chat.wait(Pause::EndTurn).await;
            d.chat.quit();
        })
        .await;
    assert_eq!(out, completed("done"));
    assert_wait_ended(&mut d, true);
    assert_eq!(
        rebuild_requests(&e.store, s.id()).unwrap(),
        d.held.requests()
    );
}

#[tokio::test]
async fn stale_job_does_not_suppress_threshold_after_a_rejected_serial_request() {
    let e = env();
    let (mut s, mut d) = Driver::new(
        &e,
        vec![first(), summary("two", BG_AT, 10), end("done")],
        vec![good(), end(""), good()],
        false,
    );
    let switch = s.model_switch();
    let out = d
        .run(&mut s, async |d| {
            d.idle().await;
            switch.request(change(OTHER, Some(BG_AT))).unwrap();
            d.chat.send("second");
            assert_eq!(d.release(2).await.model, OTHER);
            d.chat.wait(Pause::EndTurn).await;
            switch
                .request(SwitchRequest {
                    compact_first: true,
                    ..change(MODEL, Some(BG_AT))
                })
                .unwrap();
            d.chat.send("third");
            // The old worker holds the slot, but cannot provide this summary.
            d.joining(Requested).await;
            assert_eq!(d.held.requests().len(), 3);
            d.held.release_at(1);
            assert_serial_threshold(d, &d.held, 3, OTHER).await;
            d.chat.wait(Pause::EndTurn).await;
            d.chat.quit();
        })
        .await;
    assert_eq!(out, completed("done"));
    assert_eq!(switches(&d.log()), [(MODEL, OTHER)]);
    assert_eq!(switch.waiting(), None);
}

#[tokio::test]
async fn a_key_chosen_during_the_requested_join_preserves_the_threshold_check() {
    for during_install in [false, true] {
        let e = env();
        let hook = Arc::new(DuringCompaction(Mutex::new(None)));
        let (mut s, mut d) = Driver::with_compactor(
            &e,
            vec![first(), summary("two", BG_AT, 10)],
            vec![good()],
            true,
            Some(hook.clone()),
        );
        let key = Arc::new(
            HeldProvider::indexed(vec![end("done")], vec![end(""), good()])
                .with_id(ProviderId::OpenAi),
        );
        let switch = s.model_switch();
        let access = s.access_switch();
        let out = d
            .run(&mut s, async |d| {
                d.idle().await;
                d.chat.send("second");
                assert_eq!(d.release(2).await.model, GPT);
                d.chat.wait(Pause::EndTurn).await;
                switch
                    .request(SwitchRequest {
                        confirmed: true,
                        compact_first: true,
                        provider: Some(Arc::new(FakeProvider::default())),
                        ..change(MODEL, Some(BG_AT))
                    })
                    .unwrap();
                d.chat.send("third");
                d.joining(Requested).await;
                assert!(access.on_plan());
                if during_install {
                    let chosen = key.clone();
                    let access = access.clone();
                    *hook.0.lock().unwrap() = Some(Box::new(move || access.to_key(chosen)));
                } else {
                    access.to_key(key.clone());
                }
                d.held.release_at(1);
                assert_serial_threshold(d, &key, 0, GPT).await;
                assert!(!access.on_plan());
                d.chat.wait(Pause::EndTurn).await;
                d.chat.quit();
            })
            .await;
        assert_eq!(out, completed("done"));
        assert!(switches(&d.log()).is_empty());
        assert_eq!(switch.waiting(), None);
    }
}

async fn assert_serial_threshold(d: &Driver<'_>, held: &HeldProvider, index: usize, model: &str) {
    let requested = held.wait_for(index).await;
    assert_eq!(requested.model, model);
    assert_eq!(requested.messages.len(), 6);
    assert_eq!(requested.messages[5], instruction());
    held.release_at(index);
    let threshold = held.wait_for(index + 1).await;
    assert_eq!(closed(&d.log()), [Discarded, Rejected]);
    assert_eq!(
        started(&d.log()),
        [(Threshold, 1), (Requested, 5), (Threshold, 5)]
    );
    assert_eq!(threshold, requested);
    held.release_at(index + 1);
    let next = held.wait_for(index + 2).await;
    assert_eq!(next.model, model);
    assert_eq!(next.messages.len(), 1);
    assert_eq!(
        texts(&next.messages[0])[0],
        "<fusor_summary>\nshort\n</fusor_summary>"
    );
    assert_eq!(replaced(&d.log()), [(5, next.messages[0].clone())]);
    held.release_at(index + 2);
}

#[tokio::test]
async fn overflow_retries_an_oversized_join_once_at_the_latest_safe_input() {
    for advance in [false, true] {
        let e = env();
        let mut ordinary = vec![first()];
        if advance {
            ordinary.push(read("later", "f.txt", BG_START));
        }
        ordinary.extend([err(ErrorClass::ContextOverflow), end("done")]);
        // Valid by the provider's usage, but the candidate fails the local
        // size estimate. The serial attempt is not subject to that limit.
        let large = summary(&"x".repeat(3 * BG_START as usize), 3 * BG_START, BG_START);
        let (mut s, mut d) = Driver::new(&e, ordinary, vec![large, good()], false);
        let cut = if advance { 3 } else { 1 };
        let out = d
            .run(&mut s, async |d| {
                d.idle().await;
                d.chat.send("next");
                if advance {
                    d.release(2).await;
                }
                let i = 2 + usize::from(advance);
                let refused = d.release(i).await;
                d.joining(Overflow).await;
                d.clock.time.sleep(Duration::from_millis(23)).await;
                d.held.release_at(1);
                let ended = wait_log(&e, &d.id, |ev| matches!(ev, LogEvent::SessionEnded { .. }));
                let serial = tokio::select! {
                    req = d.release(i + 1) => req,
                    _ = ended => panic!("overflow ended without a serial attempt"),
                };
                assert_eq!(serial.messages[..cut], refused.messages[..cut]);
                assert_eq!(serial.origins[..cut], refused.origins[..cut]);
                assert_eq!(serial.messages[cut..], [instruction()]);
                assert_eq!(serial.origins[cut..], [None]);
                let retry = d.release(i + 2).await;
                assert_eq!(
                    texts(&retry.messages[0])[0],
                    "<fusor_summary>\nshort\n</fusor_summary>"
                );
                assert_eq!(retry.messages[1..], refused.messages[cut..]);
                assert_eq!(retry.origins[1..], refused.origins[cut..]);
                d.chat.wait(Pause::EndTurn).await;
                d.chat.quit();
            })
            .await;
        assert_eq!(out, completed("done"));
        assert_wait_ended(&mut d, true);
        let records = e.store.read_log(s.id()).unwrap();
        let ids: Vec<_> = records
            .iter()
            .filter_map(|r| match r.event {
                LogEvent::CompactionStarted { background, .. } => Some((r.seq, background)),
                _ => None,
            })
            .collect();
        let [(first, Some(true)), (second, Some(false))] = ids[..] else {
            panic!("expected one fresh serial id: {ids:?}");
        };
        assert!(first < second);
        let log = d.log();
        assert_eq!(started(&log), [(Threshold, 1), (Overflow, cut as u32)]);
        assert_eq!(closed(&log), [Discarded]);
        assert!(log.contains(&LogEvent::CompactionClosed {
            id: first,
            disposition: Discarded,
            join_reason: Some(Overflow),
            waited_ms: Some(23),
        }));
        assert!(log.iter().any(|ev| matches!(ev, LogEvent::HistoryReplaced {
            id: Some(id), messages, join_reason: None, waited_ms: None, ..
        } if *id == second && *messages == cut as u32)));
        let mut sent = d.held.requests();
        sent.remove(2 + usize::from(advance));
        if advance {
            sent.swap(1, 2);
        }
        assert_eq!(rebuild_requests(&e.store, s.id()).unwrap(), sent);
    }
}
