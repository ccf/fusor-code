//! A hand-built session with a snapshot, a second request of the same length
//! and a tool round. Only the order of the logged outcomes matters to replay.
use super::*;
use crate::{FakeProvider, ScriptedTurn, rebuild_requests};

fn put_rule(s: &mut Session, rule: &str) {
    s.push_history(
        msg(Role::System, rule),
        &[],
        vec![InstructionPlacement {
            block: 0,
            paths: vec![rule.into()],
            skill: None,
        }],
    )
    .unwrap();
}

fn answer(
    s: &Session,
    req: &ModelRequest,
    message: Message,
    compaction: Option<CompactionLink>,
) -> LogEvent {
    let (input, cost_usd) = match compaction {
        Some(_) => (900_000, Decimal::TEN),
        None => (60_000, Decimal::ONE),
    };
    let stop = if has_tool_use(&message) {
        StopReason::ToolUse
    } else {
        StopReason::EndTurn
    };
    LogEvent::ModelTurn {
        draft: None,
        model: req.model.clone(),
        request: s
            .request_meta(req, s.provider.id(), Access::Metered)
            .unwrap(),
        message,
        usage: Usage {
            input,
            ..Usage::default()
        },
        cost_usd,
        stop,
        duration_ms: 1,
        billing: None,
        compaction,
    }
}

fn snapshot(root: &Path) -> (Session, CompactionLink, ModelRequest) {
    let (deps, cfg) = fixture(root);
    let mut s = Session::new(deps, cfg).unwrap();
    s.push_history(msg(Role::User, "go"), &[0], vec![]).unwrap();
    let reply = msg(Role::Assistant, "first");
    s.log(&answer(&s, &s.request(1), reply.clone(), None))
        .unwrap();
    s.history.push(reply);
    s.origins.push(Some(Destination::of(&s.cfg.model)));
    put_rule(&mut s, "before");
    let messages = 3;
    let id = s
        .log(&LogEvent::CompactionStarted {
            messages,
            model: Some(s.cfg.model.clone()),
            access: Some(Access::Metered),
            background: Some(true),
            reason: CompactionReason::Threshold,
        })
        .unwrap();
    let mut req = s.request(3);
    req.messages.push(instruction());
    req.origins.push(None);
    (s, CompactionLink { id, messages }, req)
}

fn failure(s: &Session, compaction: Option<CompactionLink>) -> LogEvent {
    LogEvent::ProviderError {
        model: Some(s.cfg.model.clone()),
        attempt: 1,
        class: ErrorClass::Overloaded,
        message: Some("retry".into()),
        billing: None,
        usage: Some(Usage {
            input: 50,
            ..Usage::default()
        }),
        compaction,
    }
}

fn replacement(link: CompactionLink) -> LogEvent {
    LogEvent::HistoryReplaced {
        id: Some(link.id),
        messages: link.messages,
        message: msg(Role::User, "installed"),
        join_reason: None,
        waited_ms: None,
    }
}

fn resume(s: Session) -> (Session, Arc<FakeProvider>) {
    let (mut deps, mut cfg) = fixture(&s.cwd);
    let id = *s.id();
    drop(s);
    deps.session = Some(CreatedSession::reopen(&deps.store, &id).unwrap());
    let fake = Arc::new(FakeProvider::new(vec![Ok(ScriptedTurn {
        message: msg(Role::Assistant, "done"),
        usage: Usage::default(),
        stop: StopReason::EndTurn,
    })]));
    deps.provider = fake.clone();
    cfg.max_turns = Some(3);
    (Session::resume(deps, cfg).unwrap(), fake)
}

fn tool_round(s: &Session, ordinary: &ModelRequest) -> (Message, Message) {
    let call = Message {
        role: Role::Assistant,
        content: vec![ContentBlock::ToolUse {
            id: "r".into(),
            name: "Read".into(),
            input: Value::Null,
            extra: Map::new(),
        }],
    };
    s.log(&answer(s, ordinary, call.clone(), None)).unwrap();
    s.log(&LogEvent::ToolResult {
        id: "r".into(),
        content: "kept".into(),
        pointer: None,
        pointer_source: None,
        skill_activation: None,
        is_error: false,
        duration_ms: 1,
    })
    .unwrap();
    let result = Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: "r".into(),
            content: "kept".into(),
            is_error: false,
            extra: Map::new(),
        }],
    };
    (call, result)
}

#[tokio::test]
async fn interleaved_summary_rebuilds_by_id() {
    for early in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut s, link, req) = snapshot(dir.path());
        let summary = answer(&s, &req, msg(Role::Assistant, "hidden"), Some(link));
        put_rule(&mut s, "after");
        let ordinary = s.request(4);
        s.log(&failure(&s, None)).unwrap();
        if early {
            s.log(&summary).unwrap();
        }
        let (call, result) = tool_round(&s, &ordinary);
        if !early {
            s.log(&summary).unwrap();
        }
        s.push_history(result.clone(), &[], vec![]).unwrap();
        s.log(&replacement(link)).unwrap();
        let rebuilt = rebuild_requests(&s.store, s.id()).unwrap();
        let expected = if early {
            [req, ordinary]
        } else {
            [ordinary, req]
        };
        assert_eq!(rebuilt[1..], expected);
        let (mut s, fake) = resume(s);
        assert_eq!(
            s.history,
            [
                msg(Role::User, "installed"),
                msg(Role::System, "after"),
                call,
                result
            ]
        );
        assert_eq!(s.placed, [(0, "before".into()), (1, "after".into())]);
        assert_eq!(
            s.origins,
            [None, None, Some(Destination::of(&s.cfg.model)), None]
        );
        assert_eq!((s.prompt_tokens, s.last_ok, s.turns), (0, 0, 2));
        assert_eq!(
            s.run("more".into(), CancellationToken::new()).await,
            TurnOutcome::Completed {
                text: "done".into()
            }
        );
        fake.assert_tool_pairing();
        assert_eq!(
            rebuild_requests(&s.store, s.id()).unwrap().last(),
            fake.requests().first()
        );
    }
}

#[test]
fn resume_at_each_compaction_record() {
    use CompactionDisposition::{Cancelled, Discarded, Failed, Rejected};
    use std::fs;
    for last in [
        "start",
        "success",
        "torn",
        "install",
        "error",
        "failed",
        "rejected",
        "discarded",
        "cancelled",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut s, link, req) = snapshot(dir.path());
        if last != "start" {
            put_rule(&mut s, "after");
        }
        let close = |disposition| {
            s.log(&LogEvent::CompactionClosed {
                id: link.id,
                disposition,
                join_reason: None,
                waited_ms: None,
            })
            .map(|_| ())
        };
        let mut expected = Decimal::ONE;
        match last {
            "start" => {}
            "cancelled" => close(Cancelled).unwrap(),
            "error" | "failed" => {
                s.log(&failure(&s, Some(link))).unwrap();
                expected += turn_cost(
                    &s.price,
                    &Usage {
                        input: 50,
                        ..Usage::default()
                    },
                );
                if last == "failed" {
                    close(Failed).unwrap();
                }
            }
            _ => {
                s.log(&answer(
                    &s,
                    &req,
                    msg(Role::Assistant, "hidden"),
                    Some(link),
                ))
                .unwrap();
                expected += Decimal::TEN;
                match last {
                    "install" | "torn" => {
                        s.log(&replacement(link)).unwrap();
                        if last == "torn" {
                            let path = s.store.log_path(s.id());
                            let len = fs::metadata(&path).unwrap().len();
                            fs::OpenOptions::new()
                                .write(true)
                                .open(path)
                                .unwrap()
                                .set_len(len - 10)
                                .unwrap();
                        }
                    }
                    "discarded" => close(Discarded).unwrap(),
                    "rejected" => close(Rejected).unwrap(),
                    _ => {}
                }
            }
        }
        let mut history = s.history.clone();
        let mut origins = s.origins.clone();
        let mut placed = s.placed.clone();
        let (s, _) = resume(s);
        assert_eq!(s.background.attempted, last != "install", "{last}");
        assert!(!s.running());
        if last == "install" {
            history = vec![msg(Role::User, "installed"), msg(Role::System, "after")];
            origins = vec![None, None];
            placed = vec![(0, "before".into()), (1, "after".into())];
            assert_eq!((s.prompt_tokens, s.last_ok), (0, 0));
        } else {
            assert_eq!((s.prompt_tokens, s.last_ok), (60_000, 1));
        }
        assert_eq!(s.history, history, "{last}");
        assert_eq!(s.origins, origins, "{last}");
        assert_eq!(s.placed, placed, "{last}");
        assert_eq!(s.turns, 1);
        assert_eq!(s.spend, expected);
        let tokens = if last == "install" {
            size::tokens(s.prefix_len + size::message_bytes(&history))
        } else {
            60_000 + size::tokens(size::message_bytes(&history[1..]))
        };
        assert_eq!(
            s.context(),
            Some(ContextReading {
                tokens,
                estimated: true
            })
        );
        // Reopening expires even a successfully prepared result.
        s.log(&replacement(link)).unwrap();
        assert!(matches!(
            rebuild_requests(&s.store, s.id()),
            Err(StoreError::Corrupt(_))
        ));
    }
}

#[test]
fn inconsistent_committed_links_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (s, link, req) = snapshot(dir.path());
    let wrong_id = CompactionLink {
        id: link.id + 1,
        ..link
    };
    let wrong_cut = CompactionLink {
        messages: 2,
        ..link
    };
    // Unlike the cut after the assistant reply, this one is safe on its own.
    let short_cut = CompactionLink {
        messages: 1,
        ..link
    };
    assert_eq!(link.messages, 3);
    assert!(safe_cut(&s.history, short_cut.messages as usize));
    let success = answer(&s, &req, msg(Role::Assistant, "hidden"), Some(link));
    let mut wrong_count = success.clone();
    if let LogEvent::ModelTurn { request, .. } = &mut wrong_count {
        request.message_count -= 1;
    }
    let install = replacement(link);
    let log = s.store.read_log(s.id()).unwrap();
    let start = log.last().unwrap().event.clone();
    for bad in [
        vec![failure(&s, Some(wrong_id))],
        vec![failure(&s, Some(wrong_cut))],
        vec![wrong_count],
        vec![success.clone(), success.clone()],
        vec![success.clone(), failure(&s, Some(link))],
        vec![install.clone()],
        vec![failure(&s, Some(link)), install.clone()],
        vec![success.clone(), replacement(wrong_id)],
        vec![success.clone(), replacement(wrong_cut)],
        vec![success.clone(), replacement(short_cut)],
        vec![success.clone(), install.clone(), install],
        vec![start],
    ] {
        let mut records = log.clone();
        for event in bad {
            records.push(fusor_store::LogRecord {
                seq: records.len() as u64,
                schema: 4,
                ts: Timestamp::now(),
                event,
            });
        }
        assert!(
            crate::classify_compactions(&records).any(|r| matches!(r, Err(StoreError::Corrupt(_))))
        );
    }
    for messages in [0, 2, 4] {
        let mut records = log.clone();
        if let LogEvent::CompactionStarted { messages: n, .. } =
            &mut records.last_mut().unwrap().event
        {
            *n = messages;
        }
        assert!(
            crate::classify_compactions(&records).any(|r| matches!(r, Err(StoreError::Corrupt(_)))),
            "cut {messages}"
        );
    }
    // A failed reopen must leave the evidence intact.
    s.log(&failure(&s, Some(wrong_id))).unwrap();
    let id = *s.id();
    drop(s);
    let (mut deps, cfg) = fixture(dir.path());
    let store = deps.store.clone();
    let before = store.read_log(&id).unwrap();
    deps.session = Some(CreatedSession::reopen(&store, &id).unwrap());
    assert!(matches!(
        Session::resume(deps, cfg),
        Err(SessionError::Store(StoreError::Corrupt(_)))
    ));
    assert_eq!(store.read_log(&id).unwrap(), before);
}

#[test]
fn invalid_compaction_records_name_the_broken_rule() {
    use CompactionDisposition::{Cancelled, Discarded, Failed, Rejected};

    let dir = tempfile::tempdir().unwrap();
    let (s, link, req) = snapshot(dir.path());
    let success = answer(&s, &req, msg(Role::Assistant, "hidden"), Some(link));
    let install = replacement(link);
    let start = link.id as usize;
    let turn = s.log(&success).unwrap() as usize;
    let end = s.log(&install).unwrap() as usize;
    let mut log = s.store.read_log(s.id()).unwrap();
    let LogEvent::CompactionStarted { background, .. } = &mut log[start].event else {
        unreachable!()
    };
    *background = Some(false);
    assert!(crate::classify_compactions(&log).all(|row| row.is_ok()));

    let mut billed = success.clone();
    if let LogEvent::ModelTurn { billing, .. } = &mut billed {
        *billing = Some(Billing::Plan);
    }
    let mut other_model = success.clone();
    if let LogEvent::ModelTurn { model, .. } = &mut other_model {
        *model = "another-model".into();
    }
    let mut other_provider = failure(&s, Some(link));
    if let LogEvent::ProviderError {
        model: Some(model), ..
    } = &mut other_provider
    {
        model.provider = ProviderId::OpenAi;
    }
    let close = |disposition, join_reason, waited_ms| LogEvent::CompactionClosed {
        id: link.id,
        disposition,
        join_reason,
        waited_ms,
    };
    let disposition = "compaction disposition disagrees with outcome";
    let model = "summary model differs from start";
    let serial = log[start].event.clone();
    let waited = close(Rejected, Some(CompactionReason::Threshold), Some(0));
    // Replacing the turn tests a pending job. Replacing the install tests
    // a job with a successful provider outcome.
    for (at, schema, event, why) in [
        (end, 4, close(Failed, None, None), disposition),
        (turn, 4, close(Rejected, None, None), disposition),
        (end, 4, close(Cancelled, None, None), disposition),
        (turn, 4, close(Discarded, None, None), disposition),
        (turn, 4, billed, "summary billing disagrees with access"),
        (turn, 4, other_model, model),
        (turn, 4, other_provider, model),
        (start, 3, serial, "compaction start requires schema 4"),
        (turn, 3, success, "compaction outcome requires schema 4"),
        (end, 3, install, "compaction ending requires schema 4"),
        (end, 4, waited, "serial compaction cannot have a wait"),
        (
            end,
            4,
            close(Rejected, None, Some(0)),
            "join_reason and waited_ms must appear together",
        ),
    ] {
        let mut records = log[..=at].to_vec();
        records[at].schema = schema;
        records[at].event = event;
        let error = crate::classify_compactions(&records).find_map(Result::err);
        assert!(
            matches!(&error, Some(StoreError::Corrupt(message)) if *message == format!("seq {at}: {why}")),
            "expected {why} at {at}, got {error:?}"
        );
    }
}

#[test]
fn summary_is_never_an_inbox_wait() {
    for error in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (s, link, req) = snapshot(dir.path());
        let (call, result) = tool_round(&s, &s.request(3));
        let event = if error {
            failure(&s, Some(link))
        } else {
            answer(&s, &req, msg(Role::Assistant, "hidden"), Some(link))
        };
        s.log(&event).unwrap();
        let (s, _) = resume(s);
        assert_eq!((s.turns, s.last_ok, s.prompt_tokens), (2, 3, 60_000));
        assert_eq!(s.history[3..], [call, result]);
    }
}

#[test]
fn an_old_unplaced_skill_activation_is_interrupted_but_a_search_keeps_its_result() {
    let dir = tempfile::tempdir().unwrap();
    let (deps, cfg) = fixture(dir.path());
    let mut s = Session::new(deps, cfg).unwrap();
    s.push_history(msg(Role::User, "go"), &[0], vec![]).unwrap();
    let calls = [
        ("invoke", serde_json::json!({"name":"demo"})),
        ("search", serde_json::json!({"query":"demo"})),
    ];
    let message = Message {
        role: Role::Assistant,
        content: calls
            .iter()
            .map(|(id, input)| ContentBlock::ToolUse {
                id: (*id).into(),
                name: "Skill".into(),
                input: input.clone(),
                extra: Map::new(),
            })
            .collect(),
    };
    s.log(&answer(&s, &s.request(1), message, None)).unwrap();
    for (id, _) in calls {
        s.log(&LogEvent::ToolResult {
            id: id.into(),
            content: "demo".into(),
            pointer: None,
            pointer_source: None,
            skill_activation: None,
            is_error: false,
            duration_ms: 1,
        })
        .unwrap();
    }
    let (s, _) = resume(s);
    let answers = &s.history.last().unwrap().content;
    assert!(
        matches!(&answers[0], ContentBlock::ToolResult {is_error: true, content, ..} if content.contains("interrupted"))
    );
    assert!(
        matches!(&answers[1], ContentBlock::ToolResult {is_error: false, content, ..} if content == "demo")
    );
}
