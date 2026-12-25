//! Skills and commands that the person runs by typing their name.

use super::skills::*;
use super::*;
use crate::critic::Client;
use crate::{Answered, ChannelApprover, FakeProvider, SafePoint, rebuild_requests};
use fusor_config::{ConfigPaths, TrustState};
use fusor_git::fusorignore::SessionIgnore;
use fusor_policy::PermissionMode;
use fusor_protocol::critic::Depth;
use serde_json::json;
use std::collections::VecDeque;
use std::fs;

pub(super) fn command(root: &Path, name: &str, text: &str) {
    put(root, &format!(".claude/commands/{name}.md"), text);
}

/// Hands out the scripted events, then ends the session.
#[derive(Default)]
pub(super) struct Script {
    safe: Mutex<VecDeque<Vec<LeadEvent>>>,
    pub(super) waits: Mutex<VecDeque<Vec<LeadEvent>>>,
    accepted: Arc<Mutex<Vec<String>>>,
    /// What comes before a review, which clears the closing mark as the chat's inbox does.
    reviews: Mutex<VecDeque<Vec<LeadEvent>>>,
    closing: Mutex<bool>,
    /// The mark at the start of each wait before a review.
    marked: Arc<Mutex<Vec<bool>>>,
}

#[async_trait::async_trait]
impl Inbox for Script {
    async fn at_safe_point(&self) -> SafePoint {
        SafePoint {
            events: guard(&self.safe).pop_front().unwrap_or_default(),
            deadline: false,
        }
    }

    fn accepted(&self, text: &str) {
        guard(&self.accepted).push(text.to_owned());
    }

    fn set_request_closing(&self, closing: bool) {
        *guard(&self.closing) = closing;
    }

    async fn before_review(&self, _: &CancellationToken) -> Vec<LeadEvent> {
        guard(&self.marked).push(*guard(&self.closing));
        let events = guard(&self.reviews).pop_front().unwrap_or_default();
        if !events.is_empty() {
            *guard(&self.closing) = false;
        }
        events
    }

    async fn wait(&self, _: Pause, _: &CancellationToken) -> Option<Vec<LeadEvent>> {
        guard(&self.waits).pop_front()
    }
}

pub(super) struct Chat {
    pub(super) session: Session,
    pub(super) fake: Arc<FakeProvider>,
    live: mpsc::UnboundedReceiver<LiveEvent>,
}

impl Chat {
    /// A chat with an allow rule for `Skill`, whose lead answers `replies` times.
    pub(super) fn new(root: &Path, replies: usize, script: Script) -> Self {
        Self::with(root, replies, script, |_| {})
    }

    pub(super) fn with(
        root: &Path,
        replies: usize,
        script: Script,
        change: impl FnOnce(&mut SessionDeps),
    ) -> Self {
        let (mut d, cfg) = setup(root, None, TrustState::Trusted);
        let done = |_| reply(vec![text("done".into())]);
        let fake = Arc::new(FakeProvider::new((0..replies).map(done).collect()));
        let (tx, live) = mpsc::unbounded_channel();
        d.provider = fake.clone();
        d.policy.unattended = false;
        d.inbox = Some(Arc::new(script));
        d.live = Some(tx);
        change(&mut d);
        let session = Session::new(d, cfg).unwrap();
        Self {
            session,
            fake,
            live,
        }
    }

    pub(super) async fn run(&mut self, prompt: &str) -> TurnOutcome {
        let cancel = CancellationToken::new();
        self.session.run(prompt.into(), cancel).await
    }

    pub(super) fn refused(&mut self) -> Vec<(Vec<String>, String, bool)> {
        let mut out = Vec::new();
        while let Ok(event) = self.live.try_recv() {
            if let LiveEvent::Refused {
                texts,
                reason,
                waiting,
                ..
            } = event
            {
                out.push((texts, reason, waiting));
            }
        }
        out
    }
}

pub(super) fn repo(temp: &tempfile::TempDir) -> PathBuf {
    temp.path().canonicalize().unwrap().join("repo")
}

#[tokio::test]
async fn a_typed_command_follows_the_message_once_and_keeps_the_prefix() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(
        root,
        "review/links",
        &format!(
            "---\narguments: page depth\n---\nCheck $page to $depth, all: $ARGUMENTS. {PRIVATE}"
        ),
    );
    skill(root, "release", "Write the notes for $0.");
    let script = Script::default();
    guard(&script.waits).push_back(vec![LeadEvent::human("/release Friday")]);
    let mut chat = Chat::new(root, 2, script);
    let initial = prefix_bytes(&chat.session.request(0));
    let typed = "/review:links 'the index' 2";
    assert!(matches!(
        chat.run(typed).await,
        TurnOutcome::Completed { .. }
    ));
    assert!(chat.refused().is_empty());
    let requests = chat.fake.requests();
    assert_eq!(requests.len(), 2);
    let last = &requests[1].messages;
    let at = |needle: &str| {
        let holds = |m: &&Message| format!("{m:?}").contains(needle);
        let found: Vec<_> = last.iter().filter(holds).collect();
        assert_eq!(found.len(), 1, "{needle}: {last:?}");
        found[0].role
    };
    assert_eq!(at(typed), Role::User);
    let body = "Check the index to 2, all: 'the index' 2.";
    assert_eq!(at(body), Role::System);
    assert_eq!(at("/release Friday"), Role::User);
    assert_eq!(at("Write the notes for Friday."), Role::System);
    for request in &requests {
        assert_eq!(prefix_bytes(request), initial);
        assert!(!format!("{request:?}").contains(PRIVATE));
    }
    assert_eq!(invocation_ids(&chat.session), ["chat-1", "chat-2"]);
    // The words the person typed are the only human text.
    let log = chat.session.store.read_log(chat.session.id()).unwrap();
    let mut human = Vec::new();
    for record in &log {
        if let LogEvent::HistoryMessage {
            message,
            typed: Some(typed),
            ..
        } = &record.event
        {
            human.extend(typed.iter().map(|&i| message.content[i].clone()));
        }
    }
    assert_eq!(human, [text(typed.into()), text("/release Friday".into())]);
    let id = *chat.session.id();
    let rebuilt = rebuild_requests(&chat.session.store, &id).unwrap();
    assert_eq!(rebuilt[1].messages, *last);
}

#[tokio::test]
async fn human_sent_carries_a_first_skill_alone_and_the_queued_texts_together() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Ship it now.");
    let script = Script::default();
    let batch = ["first", "/ship", "last"];
    guard(&script.waits).push_back(batch.map(LeadEvent::human).into());
    let mut chat = Chat::new(root, 2, script);
    chat.run("/ship").await;
    let mut sent = Vec::new();
    while let Ok(event) = chat.live.try_recv() {
        if let LiveEvent::HumanSent { texts, .. } = event {
            sent.push(texts);
        }
    }
    assert_eq!(sent, [vec!["/ship"], batch.to_vec()]);
}

#[tokio::test]
async fn a_refused_command_sends_nothing_and_the_session_waits() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "shell", "Look: !`touch marker");
    skill(
        root,
        "lead",
        "---\nuser-invocable: false\n---\nOnly the lead.",
    );
    skill(root, "off", "Not now.");
    let settings = r#"{"skills":{"off":{"enabled":false}}}"#;
    put(temp.path(), "home/.fusor/settings.json", settings);
    let script = Script::default();
    for typed in ["/shell", "/lead", "/off", "/missing", "hello"] {
        guard(&script.waits).push_back(vec![LeadEvent::human(typed)]);
    }
    let mut chat = Chat::new(root, 2, script);
    let cancel = CancellationToken::new();
    assert!(!chat.session.accept_prompt("/shell now", &cancel).await);
    assert!(chat.session.history.is_empty());
    assert!(chat.session.accept_prompt("start", &cancel).await);
    chat.run("start").await;
    let refused = chat.refused();
    let why: Vec<_> = refused.iter().map(|(_, why, _)| why.as_str()).collect();
    for (why, part) in why.iter().zip([
        "/shell: a shell substitution has no closing backtick",
        "/shell: a shell substitution has no closing backtick",
        "/lead: only the lead can use this skill",
        "/off: it is turned off",
        "/missing: nothing has that name",
    ]) {
        assert!(why.starts_with(part), "{why}");
    }
    assert_eq!(refused[0].0, ["/shell now"]);
    assert!(refused.len() == 5 && refused.iter().all(|(_, _, waiting)| *waiting));
    let requests = chat.fake.requests();
    assert_eq!(requests.len(), 2);
    let sent = format!("{:?}", requests[1].messages);
    assert!(sent.contains("hello"));
    for typed in ["/shell", "/lead", "/off", "/missing"] {
        assert!(!sent.contains(typed), "{sent}");
    }
    assert!(!root.join("marker").exists());
    assert!(invocation_ids(&chat.session).is_empty());
}

#[tokio::test]
async fn typing_a_name_is_the_approval_for_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Ship $ARGUMENTS.");
    let type_it = async |change: &dyn Fn(&mut Policy)| {
        // Nobody answers, so a question would refuse it.
        let mut chat = Chat::with(root, 1, Script::default(), |d| {
            d.policy.allow.clear();
            change(&mut d.policy);
        });
        chat.run("/ship it").await;
        let sent = format!("{:?}", chat.fake.requests());
        let why = chat.refused().pop().map(|r| r.1).unwrap_or_default();
        assert_eq!(sent.contains("Ship it."), why.is_empty(), "{why}");
        why
    };
    use PermissionMode::{Default, DontAsk, Plan};
    for mode in [Default, Plan, DontAsk] {
        assert_eq!(type_it(&|p| p.mode = mode).await, "", "{mode:?}");
        for text in ["Skill", "Skill(ship)", "Read(**/ship.md)"] {
            let why = type_it(&|p| {
                p.mode = mode;
                p.deny.push(rule(root, text));
            })
            .await;
            assert!(why.contains("matches the deny rule"), "{text}: {why}");
        }
    }
    // The mode that never asks refuses what a rule says to ask about.
    let why = type_it(&|p| {
        p.mode = DontAsk;
        p.ask.push(rule(root, "Skill"));
    })
    .await;
    assert!(why.contains("matches the ask rule Skill"), "{why}");
    // Without a person at the prompt the rule is still needed.
    let why = type_it(&|p| p.unattended = true).await;
    assert!(why.contains("Add Skill to permissions.allow"), "{why}");
    // An entry that is off and a restriction in use still refuse it.
    skill(root, "reader", "---\ndisallowed-tools: Skill\n---\nRead.");
    skill(root, "off", "Not now.");
    let settings = r#"{"skills":{"off":{"enabled":false}}}"#;
    put(temp.path(), "home/.fusor/settings.json", settings);
    let script = Script::default();
    let messages = ["/reader", "/off", "/ship it"].map(LeadEvent::human);
    guard(&script.waits).push_back(messages.into());
    let mut chat = Chat::with(root, 2, script, |d| d.policy.allow.clear());
    chat.run("start").await;
    let why: Vec<_> = chat.refused().into_iter().map(|r| r.1).collect();
    assert_eq!(why.len(), 2, "{why:?}");
    assert!(why[0].starts_with("/off: it is turned off"), "{why:?}");
    assert!(why[1].contains("an active skill excludes Skill"), "{why:?}");
}

/// The frozen matcher reads the text before a colon as an input parameter.
#[tokio::test]
async fn a_rule_with_a_colon_still_covers_a_typed_name() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Ship $ARGUMENTS.");
    command(root, "review/links", "Check $ARGUMENTS.");
    let type_it = async |text: &str, change: &dyn Fn(&mut Policy)| {
        // Nobody answers, so a question would refuse it.
        let mut chat = Chat::with(root, 1, Script::default(), |d| {
            d.policy.allow.clear();
            change(&mut d.policy);
        });
        chat.run(text).await;
        let why = chat.refused().pop().map(|r| r.1).unwrap_or_default();
        assert_eq!(chat.fake.requests().is_empty(), !why.is_empty(), "{why}");
        why
    };
    use PermissionMode::{Default, DontAsk, Plan};
    let covering = [
        ("/ship it", "Skill(ship:*)"),
        ("/ship it", "Skill(skill:ship)"),
        ("/ship it", "Skill(skill:ship *)"),
        ("/ship it", "Skill(skill:sh*)"),
        ("/ship it", "Skill(name:ship)"),
        ("/ship it", "Skill(args:it)"),
        ("/review:links it", "Skill(review:*)"),
        ("/review:links it", "Skill(name:review:*)"),
        ("/review:links it", "Skill(review:li*)"),
        ("/review:links it", "Skill(review:links)"),
        ("/review:links it", "Skill(review:links *)"),
        ("/review:links it", "Skill(review:links:*)"),
        ("/review:links it", "Skill(skill:review:*)"),
    ];
    for mode in [Default, Plan, DontAsk] {
        for (typed, text) in covering {
            let deny = |p: &mut Policy| {
                p.mode = mode;
                p.deny.push(rule(root, text));
            };
            let why = type_it(typed, &deny).await;
            assert!(why.contains("matches the deny rule"), "{text}: {why}");
            let ask = |p: &mut Policy| {
                p.mode = mode;
                p.ask.push(rule(root, text));
            };
            let why = type_it(typed, &ask).await;
            if mode == DontAsk {
                assert!(why.contains("matches the ask rule"), "{text}: {why}");
            } else {
                assert!(why.ends_with(": you did not allow it"), "{text}: {why}");
            }
        }
        // One for something else leaves the approval alone.
        for (typed, text) in [
            ("/ship it", "Skill(review:*)"),
            ("/ship it", "Skill(review:links)"),
            ("/ship it", "Skill(deploy:*)"),
            ("/ship it", "Skill(skill:shipping)"),
            ("/ship it", "Skill(name:deploy)"),
            ("/ship it", "Skill(arguments:now)"),
            ("/review:links it", "Skill(ship:*)"),
        ] {
            let other = |p: &mut Policy| {
                p.mode = mode;
                p.deny.push(rule(root, text));
                p.ask.push(rule(root, text));
            };
            assert_eq!(type_it(typed, &other).await, "", "{text}");
        }
    }
    // A test of a parameter that does not exist could mean this name.
    for ask in [false, true] {
        let unclear = |p: &mut Policy, mode| {
            p.mode = mode;
            let list = if ask { &mut p.ask } else { &mut p.deny };
            list.push(rule(root, "Skill(skill_name:ship)"));
        };
        let why = type_it("/ship it", &|p| unclear(p, DontAsk)).await;
        assert!(why.contains("Skill(skill_name:ship) might"), "{why}");
        assert!(!why.contains("Add Skill"), "{why}");
        let why = type_it("/ship it", &|p| unclear(p, Default)).await;
        assert_eq!(why, "/ship: you did not allow it");
        // Unattended, the missing allow rule is the reason, whatever other rules say.
        let unattended = |p: &mut Policy| {
            unclear(p, Default);
            p.unattended = true;
        };
        let why = type_it("/ship it", &unattended).await;
        assert!(why.contains("Add Skill to permissions.allow"), "{why}");
        assert!(!why.contains("might"), "{why}");
    }
}

#[tokio::test]
async fn an_ask_rule_still_asks_about_a_typed_name() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Ship $ARGUMENTS.");
    command(root, "shell", "!`date");
    for (text, allow) in [
        ("Skill", true),
        ("Skill(ship)", false),
        ("Skill(ship:*)", true),
        ("Skill(skill:ship)", false),
        ("Read(**/ship.md)", true),
    ] {
        let (approver, mut asks) = ChannelApprover::new();
        let script = Script::default();
        guard(&script.waits).push_back(vec![LeadEvent::human("/ship it")]);
        let mut chat = Chat::with(root, 2, script, |d| {
            d.policy.allow.clear();
            d.policy.ask.push(rule(root, text));
            d.approver = Arc::new(approver);
        });
        // What cannot run is refused without a question.
        assert!(
            !chat
                .session
                .accept_prompt("/shell", &CancellationToken::new())
                .await
        );
        let answer = async {
            let (req, tx) = asks.recv().await.unwrap();
            assert_eq!(req.tool, "Skill");
            assert_eq!(req.input, json!({"name":"ship","arguments":"it"}));
            assert!(
                req.reason.starts_with("you typed /ship, and"),
                "{}",
                req.reason
            );
            assert!(req.reason.contains("the ask rule"), "{}", req.reason);
            assert!(req.reason.contains("ship.md"), "{}", req.reason);
            let answer = if allow {
                Answer::Yes
            } else {
                Answer::No { comment: None }
            };
            let source = AnswerSource::User;
            tx.send(Answered { answer, source }).unwrap();
        };
        let (_, ()) = tokio::join!(chat.run("start"), answer);
        let sent = format!("{:?}", chat.fake.requests().last().unwrap().messages);
        assert_eq!(sent.contains("Ship it."), allow);
        assert_eq!(sent.contains("/ship it"), allow);
        assert_eq!(chat.refused().len(), if allow { 1 } else { 2 });
    }
}

#[tokio::test]
async fn an_interrupt_during_the_question_sends_nothing_and_the_next_message_runs() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Ship it now.");
    let (approver, mut asks) = ChannelApprover::new();
    let interrupt = Arc::new(TurnInterrupt::new());
    let script = Script::default();
    guard(&script.waits).push_back(vec![LeadEvent::human("/ship")]);
    guard(&script.waits).push_back(vec![LeadEvent::human("hello")]);
    let mut chat = Chat::with(root, 2, script, |d| {
        d.policy.ask.push(rule(root, "Skill"));
        d.approver = Arc::new(approver);
        d.interrupt = Some(interrupt.clone());
    });
    let esc = async {
        let _question = asks.recv().await.unwrap();
        interrupt.fire();
    };
    let (outcome, ()) = tokio::join!(chat.run("start"), esc);
    assert!(matches!(outcome, TurnOutcome::Completed { .. }));
    assert_eq!(
        chat.refused(),
        [(
            vec!["/ship".to_owned()],
            "/ship: interrupted".to_owned(),
            true
        )]
    );
    let requests = chat.fake.requests();
    assert_eq!(requests.len(), 2);
    let sent = format!("{:?}", requests[1].messages);
    assert!(sent.contains("hello") && !sent.contains("/ship"), "{sent}");
}

#[tokio::test]
async fn only_the_persons_messages_run_commands() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Ship it now.");
    let script = Script::default();
    // The lead's words name one, an event names one, and steering names one.
    guard(&script.waits).push_back(vec![LeadEvent::runtime("/ship")]);
    guard(&script.waits).push_back(vec![
        LeadEvent::human("say /ship"),
        LeadEvent::human("/tmp/ship is a path"),
    ]);
    guard(&script.safe).push_back(Vec::new());
    guard(&script.safe).push_back(Vec::new());
    guard(&script.safe).push_back(vec![LeadEvent::human("/ship"), LeadEvent::human("/nope")]);
    let mut chat = Chat::with(root, 0, script, |d| {
        d.provider = Arc::new(FakeProvider::new(vec![
            reply(vec![text("/ship".into())]),
            reply(vec![text("done".into())]),
            reply(vec![call("s", "Skill", json!({"query":"ship"}))]),
            reply(vec![text("done".into())]),
        ]));
    });
    chat.run("start").await;
    assert_eq!(invocation_ids(&chat.session), ["chat-1"]);
    let refused = chat.refused();
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].0, ["/nope"]);
    assert!(!refused[0].2, "the turn goes on");
}

#[tokio::test]
async fn the_tools_of_a_typed_skill_hold_until_its_request_ends() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(
        root,
        "look",
        "---\nallowed-tools: Bash(touch *)\ndisallowed-tools: Write\n---\nLook.",
    );
    let bash = |name: &str| {
        let input = json!({"command":format!("touch {name}")});
        reply(vec![call(name, "Bash", input)])
    };
    let done = || reply(vec![text("done".into())]);
    let script = Script::default();
    // The first message of the person comes while the lead works, the second after.
    guard(&script.safe).extend([vec![], vec![], vec![LeadEvent::human("and this")]]);
    guard(&script.waits).push_back(vec![LeadEvent::runtime("a task ended")]);
    guard(&script.waits).push_back(vec![LeadEvent::human("next")]);
    let write = json!({"file_path":"no","content":"x"});
    let mut chat = Chat::with(root, 0, script, |d| {
        d.provider = Arc::new(FakeProvider::new(vec![
            bash("one"),
            bash("two"),
            reply(vec![call("w", "Write", write)]),
            done(),
            bash("three"),
            done(),
            bash("four"),
            done(),
        ]));
    });
    chat.run("/look").await;
    let made = ["one", "two", "three", "four"].map(|f| root.join(f).exists());
    assert_eq!(made, [true, true, true, false]);
    let history = format!("{:?}", chat.session.history);
    assert!(history.contains("an active skill excludes Write") && history.contains("and this"));
    let mut told = Vec::new();
    while let Ok(event) = chat.live.try_recv() {
        if let LiveEvent::SkillActive { name, tools } = event {
            told.push((name, tools));
        }
    }
    assert_eq!(told, [("look".to_owned(), "touch".to_owned())]);
}

/// The line would promise what plan mode refuses.
#[tokio::test]
async fn plan_mode_holds_back_what_a_skill_may_do() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(
        root,
        "look",
        "---\nallowed-tools: Bash(touch *)\n---\nLook.",
    );
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        d.policy.mode = PermissionMode::Plan;
    });
    let told = |chat: &mut Chat| {
        std::iter::from_fn(|| chat.live.try_recv().ok())
            .filter(|e| matches!(e, LiveEvent::SkillActive { .. }))
            .count()
    };
    chat.run("/look").await;
    assert_eq!(told(&mut chat), 0);
    chat.session.policy.mode = PermissionMode::Default;
    for expected in [1, 0] {
        chat.session.show_active();
        assert_eq!(told(&mut chat), expected);
    }
}

#[tokio::test]
async fn a_refused_message_leaves_the_running_request_and_its_skill_alone() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(
        root,
        "look",
        "---\nallowed-tools: Bash(touch *)\ndisallowed-tools: Write\n---\nLook.",
    );
    let result = || LeadEvent::runtime("the task finished");
    let nope = || LeadEvent::human("/nope");
    for waits in [
        vec![vec![nope()], vec![result()]],
        vec![vec![nope(), result()]],
    ] {
        let together = waits.len() == 1;
        let script = Script::default();
        guard(&script.waits).extend(waits);
        let mut chat = Chat::with(root, 0, script, |d| {
            d.provider = Arc::new(FakeProvider::new(vec![
                reply(vec![text("waiting".into())]),
                reply(vec![call("b", "Bash", json!({"command":"touch marker"}))]),
                reply(vec![text("done".into())]),
            ]));
        });
        chat.run("/look").await;
        assert!(root.join("marker").exists(), "together: {together}");
        std::fs::remove_file(root.join("marker")).unwrap();
        let mut flags = Vec::new();
        while let Ok(event) = chat.live.try_recv() {
            if let LiveEvent::Refused { waiting, more, .. } = event {
                flags.push((waiting, more));
            }
        }
        // With the result the lead goes on, and nothing of the person's follows.
        assert_eq!(flags, [(!together, false)]);
    }
}

#[tokio::test]
async fn a_refused_message_after_an_interrupt_does_not_restart_the_lead() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let interrupt = Arc::new(TurnInterrupt::new());
    let script = Script::default();
    guard(&script.waits).push_back(vec![
        LeadEvent::human("/nope"),
        LeadEvent::runtime("the task finished"),
    ]);
    guard(&script.waits).push_back(vec![LeadEvent::human("hello")]);
    let mut chat = Chat::with(root, 1, script, |d| d.interrupt = Some(interrupt.clone()));
    interrupt.fire();
    chat.run("start").await;
    let requests = chat.fake.requests();
    assert_eq!(requests.len(), 1);
    let sent = format!("{:?}", requests[0].messages);
    assert!(sent.contains("the task finished") && sent.contains("hello"));
    let refused = chat.refused();
    assert!(refused.len() == 1 && refused[0].2, "{refused:?}");
}

#[tokio::test]
async fn a_refused_message_at_a_plan_stop_does_not_send_the_request_again() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(root, "look", "Look only.");
    let script = Script::default();
    guard(&script.waits).push_back(vec![
        LeadEvent::human("/nope"),
        LeadEvent::runtime("the task finished"),
    ]);
    guard(&script.waits).push_back(vec![LeadEvent::human("hello")]);
    let stop = ProviderError {
        class: ErrorClass::PlanLimit,
        status: None,
        message: "limit".into(),
        usage: None,
    };
    let done = reply(vec![text("done".into())]);
    let fake = Arc::new(FakeProvider::new(vec![Err(stop), done]));
    let mut chat = Chat::with(root, 0, script, |d| d.provider = fake.clone());
    chat.run("start").await;
    let requests = fake.requests();
    assert_eq!(requests.len(), 2);
    let sent = format!("{:?}", requests[1].messages);
    assert!(sent.contains("the task finished") && sent.contains("hello"));
    let mut shown = Vec::new();
    while let Ok(event) = chat.live.try_recv() {
        match event {
            LiveEvent::Refused { waiting, .. } => shown.push(format!("refused {waiting}")),
            LiveEvent::Paused(Pause::PlanStopped(_)) => shown.push("stopped".into()),
            LiveEvent::Resumed => shown.push("resumed".into()),
            _ => {}
        }
    }
    assert_eq!(shown, ["stopped", "refused true", "stopped", "resumed"]);
}

#[tokio::test]
async fn a_refused_message_does_not_end_the_wait_before_a_review() {
    let temp = tempfile::tempdir().unwrap();
    for at_safe_point in [false, true] {
        let root = &temp.path().canonicalize().unwrap().join(if at_safe_point {
            "a/repo"
        } else {
            "b/repo"
        });
        skill(root, "look", "Look only.");
        let script = Script::default();
        let nope = vec![LeadEvent::human("/nope")];
        if at_safe_point {
            guard(&script.safe).extend([vec![], nope]);
        } else {
            guard(&script.reviews).push_back(nope);
        }
        let result = vec![LeadEvent::runtime("the task finished")];
        guard(&script.reviews).push_back(result);
        let marked = script.marked.clone();
        let critic = Arc::new(FakeProvider::new(vec![reply(vec![text(
            r#"{"findings":[]}"#.into(),
        )])]));
        let mut chat = Chat::with(root, 0, script, |d| {
            let write = json!({"file_path":"note.txt","content":"new\n"});
            d.provider = Arc::new(FakeProvider::new(vec![
                reply(vec![call("w", "Write", write)]),
                reply(vec![text("waiting".into())]),
                reply(vec![text("done".into())]),
            ]));
            d.policy.mode = PermissionMode::BypassPermissions;
            let home = root.parent().unwrap().join("home");
            let env = BTreeMap::from([("HOME".into(), home.display().to_string())]);
            let paths = ConfigPaths::from_env(&env, root, &StdFs::new(&env));
            let ignore = SessionIgnore::load(root, &paths.fusor_dir, None, None).unwrap();
            let model = ModelRef {
                provider: critic.id(),
                model: "claude-fable-5-2".into(),
            };
            d.session = d.session.take().map(|s| {
                s.with_snapshots(paths, TrustState::Trusted, true)
                    .with_critic(Client {
                        depth: Depth::Diff,
                        provider: critic.clone(),
                        model,
                        ignore: Arc::new(ignore),
                        context_percent: 75,
                        limits: Default::default(),
                    })
            });
        });
        chat.run("start").await;
        // The task's result goes to the lead before the review, not after it.
        let history = format!("{:?}", chat.session.history);
        assert!(history.contains("the task finished"), "{history}");
        assert_eq!(critic.requests().len(), 1);
        let waits = if at_safe_point { 2 } else { 3 };
        assert_eq!(*guard(&marked), vec![true; waits]);
        let refused = chat.refused();
        assert!(refused.len() == 1 && !refused[0].2, "{refused:?}");
    }
}

#[tokio::test]
async fn a_first_skill_and_a_replacement_echo_their_history_time() {
    for prompt in ["/ship", "try again"] {
        let temp = tempfile::tempdir().unwrap();
        let root = &repo(&temp);
        command(root, "ship", "Ship it now.");
        let mut chat = Chat::new(root, 1, Script::default());
        let cancel = CancellationToken::new();
        if prompt == "try again" {
            assert!(!chat.session.accept_prompt("/missing", &cancel).await);
        }
        assert!(chat.session.accept_prompt(prompt, &cancel).await);
        chat.run(prompt).await;
        let times: Vec<_> = std::iter::from_fn(|| chat.live.try_recv().ok())
            .filter(|ev| matches!(ev, LiveEvent::HumanSent { .. }))
            .map(|ev| ev.record_time())
            .collect();
        let history = chat.session.store.read_log(chat.session.id()).unwrap();
        let sent = history
            .iter()
            .find(|r| {
                matches!(&r.event,
            LogEvent::HistoryMessage { typed: Some(t), .. } if !t.is_empty())
            })
            .unwrap();
        assert_eq!(times, [Some(sent.ts)], "{prompt}");
    }
}

#[tokio::test]
async fn only_an_accepted_command_counts_as_said() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Ship it now.");
    let script = Script::default();
    let accepted = script.accepted.clone();
    guard(&script.waits).push_back(vec![LeadEvent::human("/nope\nmake check")]);
    guard(&script.waits).push_back(vec![LeadEvent::human("/ship\nmake check")]);
    let mut chat = Chat::new(root, 2, script);
    let cancel = CancellationToken::new();
    assert!(!chat.session.accept_prompt("/missing", &cancel).await);
    assert!(chat.session.accept_prompt("/ship first", &cancel).await);
    chat.run("/ship first").await;
    assert_eq!(*guard(&accepted), ["/ship first", "/ship\nmake check"]);
}

#[tokio::test]
async fn a_command_added_before_a_resume_is_refused_and_not_sent_as_text() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Ship it now.");
    let mut chat = Chat::new(root, 1, Script::default());
    chat.run("/ship").await;
    let id = *chat.session.id();
    drop(chat);
    command(root, "fresh", "Fresh.");
    let (mut d, cfg) = setup(root, Some(id), TrustState::Trusted);
    let fake = Arc::new(FakeProvider::new(vec![]));
    let (tx, live) = mpsc::unbounded_channel();
    d.provider = fake.clone();
    d.policy.unattended = true;
    d.live = Some(tx);
    let session = Session::resume(d, cfg).unwrap();
    let mut chat = Chat {
        session,
        fake,
        live,
    };
    assert!(matches!(
        chat.run("/fresh go").await,
        TurnOutcome::Failed { .. }
    ));
    assert!(chat.fake.requests().is_empty());
    let why = chat.refused().remove(0).1;
    assert!(
        why.starts_with("/fresh: it was added after this session started"),
        "{why}"
    );
}

#[tokio::test]
async fn a_refresh_in_a_resumed_chat_lasts_once_a_message_follows() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Ship it now.");
    let mut chat = Chat::new(root, 1, Script::default());
    chat.run("start").await;
    let id = *chat.session.id();
    drop(chat);
    // The lead's list does not change, so only the message itself can carry the refresh.
    let mine = "---\ndisable-model-invocation: true\n---\nFresh.";
    command(root, "fresh", mine);
    let resume = || {
        let (mut d, cfg) = setup(root, Some(id), TrustState::Trusted);
        d.provider = Arc::new(FakeProvider::new(vec![reply(vec![text("done".into())])]));
        Session::resume(d, cfg).unwrap()
    };
    let cancel = CancellationToken::new;
    for (message, known) in [(None, false), (Some("hello"), false), (None, true)] {
        let mut session = resume();
        assert_eq!(session.accept_prompt("/fresh", &cancel()).await, known);
        session.extensions().unwrap().refresh();
        if let Some(message) = message {
            session.run(message.into(), cancel()).await;
        }
    }
}

#[tokio::test]
async fn a_typed_command_survives_a_summary_and_a_resume() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Ship $ARGUMENTS.");
    let mut chat = Chat::new(root, 2, Script::default());
    chat.run("/ship Friday").await;
    let mut s = chat.session;
    let initial = prefix_bytes(&s.request(0));
    let n = s.history.len() - 1;
    s.arm(&CancellationToken::new());
    let ready = s.prepare(CompactionReason::Overflow, n, true).await;
    let Preparation::Ready(prepared) = ready.unwrap() else {
        panic!("expected summary")
    };
    assert_eq!(s.install(prepared, None).unwrap(), Compacted::Accepted);
    let body = |s: &Session| format!("{:?}", s.history).matches("Ship Friday.").count();
    assert_eq!(body(&s), 1);
    let id = *s.id();
    drop(s);
    // The saved text is used, not the file.
    fs::remove_dir_all(root.join(".claude/commands")).unwrap();
    command(root, "next", "Next.");
    let (mut d, cfg) = setup(root, Some(id), TrustState::Trusted);
    d.provider = Arc::new(FakeProvider::new(vec![reply(vec![text("ok".into())])]));
    let mut s = Session::resume(d, cfg).unwrap();
    assert_eq!(body(&s), 1);
    assert_eq!(prefix_bytes(&s.request(0)), initial);
    s.extensions().unwrap().refresh();
    s.run("/next".into(), CancellationToken::new()).await;
    assert_eq!(invocation_ids(&s), ["chat-1", "chat-2"]);
    assert_eq!(prefix_bytes(&s.request(0)), initial);
}

#[tokio::test]
async fn an_unattended_prompt_runs_a_known_name_and_sends_an_unknown_one() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Ship it now.");
    let run = async |prompt: &str, allow: bool| {
        let mut chat = Chat::with(root, 1, Script::default(), |d| {
            d.policy.unattended = true;
            if !allow {
                d.policy.allow.clear();
            }
        });
        let outcome = chat.run(prompt).await;
        let sent = format!("{:?}", chat.fake.requests());
        (outcome, sent, chat.refused())
    };
    let (outcome, sent, refused) = run("/ship", true).await;
    assert!(matches!(outcome, TurnOutcome::Completed { .. }) && refused.is_empty());
    assert!(sent.contains("<skill name="));
    for unknown in ["/other thing", "/help", "/usr/bin is missing"] {
        let (outcome, sent, refused) = run(unknown, true).await;
        assert!(matches!(outcome, TurnOutcome::Completed { .. }) && refused.is_empty());
        assert!(sent.contains(unknown) && !sent.contains("<skill name="));
    }
    let (outcome, sent, refused) = run("/ship", false).await;
    assert!(matches!(
        outcome,
        TurnOutcome::Failed {
            class: ErrorClass::Invalid
        }
    ));
    assert_eq!(sent, "[]");
    assert!(
        refused[0].1.contains("Add Skill to permissions.allow"),
        "{refused:?}"
    );
}

#[tokio::test]
async fn the_view_shows_what_the_lead_knows_and_follows_a_switch_and_a_refresh() {
    use crate::extensions::Reach;
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(
        root,
        "ship",
        &format!("---\ndescription: Ship \"\\e[31m{PRIVATE}\"\nargument-hint: '[day]'\n---\nShip."),
    );
    skill(
        root,
        "manual",
        "---\ndisable-model-invocation: true\n---\nMine.",
    );
    skill(root, "lead", "---\nuser-invocable: false\n---\nThe lead's.");
    let mut chat = Chat::new(root, 1, Script::default());
    let shared = chat.session.extensions().unwrap();
    let initial = prefix_bytes(&chat.session.request(0));
    let reach = |name: &str| {
        let view = shared.view();
        view.entries.iter().find(|e| e.name == name).unwrap().reach
    };
    let names = || {
        shared
            .view()
            .typable
            .iter()
            .map(|t| t.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(), ["manual", "ship"]);
    assert_eq!(reach("ship"), Some(Reach::Listed));
    assert_eq!(reach("manual"), Some(Reach::PersonOnly));
    assert_eq!(reach("lead"), Some(Reach::LeadOnly));
    let ship = shared.view().typable[1].clone();
    assert_eq!(ship.hint.as_deref(), Some("[day]"));
    assert!(!ship.description.contains(PRIVATE) && !ship.description.contains('\u{1b}'));
    command(root, "new", "Brand new.");
    shared.refresh();
    assert_eq!(names(), ["manual", "new", "ship"]);
    assert_eq!(reach("new"), Some(Reach::Next));
    let settings = r#"{"skills":{"ship":{"enabled":false}}}"#;
    put(temp.path(), "home/.fusor/settings.json", settings);
    shared.switched();
    assert_eq!(names(), ["manual", "new"]);
    assert_eq!(reach("ship"), None);
    chat.run("/new").await;
    assert_eq!(reach("new"), Some(Reach::Listed));
    let sent = &chat.fake.requests()[0];
    assert_eq!(prefix_bytes(sent), initial);
    let sent = format!("{:?}", sent.messages);
    assert!(
        sent.contains("new: Brand new.") && sent.contains("- ship"),
        "{sent}"
    );
}
