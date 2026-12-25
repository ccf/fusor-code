//! Shell substitutions, from the file to the request.

use super::skills::*;
use super::typed_skills::{Chat, Script, command, repo};
use super::*;
use crate::critic::Client;
use crate::{Answered, ChannelApprover, FakeProvider, rebuild_requests};
use fusor_config::{ConfigPaths, TrustState};
use fusor_git::fusorignore::SessionIgnore;
use fusor_policy::PermissionMode;
use fusor_protocol::critic::Depth;
use fusor_store::LogRecord;
use serde_json::json;
use std::fs;

type Asks = mpsc::Receiver<(ApprovalRequest, tokio::sync::oneshot::Sender<Answered>)>;

/// A command of the person's own, which needs no approval of its content.
fn mine(root: &Path, name: &str, text: &str) {
    let home = root.parent().unwrap().join("home");
    put(&home, &format!(".claude/commands/{name}.md"), text);
}

/// Allow the named rules besides `Skill`.
fn allow(d: &mut SessionDeps, rules: &[&str]) {
    let root = d.project_root.clone();
    d.policy.allow.extend(rules.iter().map(|r| rule(&root, r)));
}

/// Let every command run that no rule forbids.
fn free(d: &mut SessionDeps) {
    d.policy.mode = PermissionMode::BypassPermissions;
}

fn asking(d: &mut SessionDeps) -> Asks {
    let (approver, asks) = ChannelApprover::new();
    d.approver = Arc::new(approver);
    asks
}

/// Answer every question with `answer` and return them.
async fn answering(asks: &mut Asks, answer: Answer) -> Vec<ApprovalRequest> {
    answering_then(asks, answer.clone(), answer).await
}

async fn answering_then(asks: &mut Asks, mut answer: Answer, next: Answer) -> Vec<ApprovalRequest> {
    let mut seen = Vec::new();
    while let Some((req, tx)) = asks.recv().await {
        seen.push(req);
        let source = AnswerSource::User;
        tx.send(Answered { answer, source }).unwrap();
        answer = next.clone();
    }
    seen
}

/// Type `text` in a new chat with these allow rules, and answer yes to each question.
async fn typed(root: &Path, text: &str, rules: &[&str]) -> (Chat, Vec<ApprovalRequest>) {
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        allow(d, rules);
        asks = Some(asking(d));
    });
    let mut asks = asks.unwrap();
    let run = async {
        chat.run(text).await;
        // The questions end with the last approver.
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let ((), seen) = tokio::join!(run, answering(&mut asks, Answer::Yes));
    (chat, seen)
}

fn log(s: &Session) -> Vec<LogRecord> {
    s.store.read_log(s.id()).unwrap()
}

fn commands(s: &Session) -> Vec<String> {
    let bash = |r: &LogRecord| match &r.event {
        LogEvent::ToolCall { name, input, .. } if name == "Bash" => {
            Some(input["command"].as_str().unwrap().to_owned())
        }
        _ => None,
    };
    log(s).iter().filter_map(bash).collect()
}

fn sent(chat: &Chat) -> String {
    format!("{:?}", chat.fake.requests())
}

#[tokio::test]
async fn commands_fill_in_the_body_before_the_message_is_sent() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    put(root, "out.txt", "!`id` $day <x>\n");
    mine(
        root,
        "ship",
        "---\narguments: day\n---\nOn $day <b>:\n!`cat out.txt; echo $day`\nand\n```!\necho two; echo three\n```\nEnd.",
    );
    let (chat, asked) = typed(root, "/ship 'a; b'", &["Bash(echo *)"]).await;
    assert!(asked.is_empty(), "{asked:?}");
    let run = commands(&chat.session);
    assert_eq!(run, ["cat out.txt; echo 'a; b'", "echo two; echo three"]);
    let requests = chat.fake.requests();
    assert_eq!(requests.len(), 1);
    let body = requests[0].messages.iter().find_map(|m| {
        let text = message_text(m);
        text.contains("<skill name=").then_some(text)
    });
    let body = body.unwrap();
    // The text is escaped, the output is labelled data and neither is read again.
    assert!(
        body.contains("On a; b &lt;b&gt;:\n<untrusted-data id="),
        "{body}"
    );
    assert!(
        body.contains(">!`id` $day <x>\na; b</untrusted-data id="),
        "{body}"
    );
    assert!(
        body.contains("source=\"Bash\">two\nthree</untrusted-data id="),
        "{body}"
    );
    assert!(body.contains("\nEnd.\n</skill>"), "{body}");
    let results = log(&chat.session)
        .iter()
        .filter(
            |r| matches!(&r.event, LogEvent::ToolResult { id, .. } if id.starts_with("chat-1:")),
        )
        .count();
    assert_eq!(results, 2);
    let rebuilt = rebuild_requests(&chat.session.store, chat.session.id()).unwrap();
    assert_eq!(rebuilt[0].messages, requests[0].messages);
}

#[tokio::test]
async fn a_projects_command_is_approved_once_until_its_file_changes() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Notes: !`echo note $0`");
    let rules = &["Bash(echo *)"][..];
    let (chat, asked) = typed(root, "/ship one", rules).await;
    assert_eq!(asked.len(), 1);
    let q = &asked[0];
    assert_eq!((q.tool.as_str(), q.class), ("Bash", AskClass::Person));
    assert_eq!(q.input, json!({"command":"echo note 'one'"}));
    assert_eq!(q.cwd, *root);
    for part in [
        "its output goes into the command ship",
        "from .claude/commands/ship.md",
        "Yes approves it until that file changes, with any values in `echo note $0`",
    ] {
        assert!(q.reason.contains(part), "{}", q.reason);
    }
    assert!(sent(&chat).contains("note one"));
    // Other arguments and a new chat need no new approval.
    let (chat, asked) = typed(root, "/ship two", rules).await;
    assert!(asked.is_empty() && sent(&chat).contains("note two"));
    // Any change to the file does, also one outside the command.
    command(root, "ship", "The notes: !`echo note $0`");
    assert_eq!(typed(root, "/ship two", rules).await.1.len(), 1);
    command(
        root,
        "ship",
        "---\nlicense: MIT\n---\nThe notes: !`echo note $0`",
    );
    assert_eq!(typed(root, "/ship two", rules).await.1.len(), 1);
    // So does the same text in another file.
    command(root, "again", "The notes: !`echo note $0`");
    assert_eq!(typed(root, "/again two", rules).await.1.len(), 1);
    // A personal one is the person's own.
    mine(root, "own", "The notes: !`echo note $0`");
    assert!(typed(root, "/own two", rules).await.1.is_empty());
}

#[tokio::test]
async fn a_projects_command_that_its_own_list_covers_runs_without_a_question() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    put(root, "list.txt", "seen\n");
    let own = |list: &str, body: &str| {
        let text = format!("---\nallowed-tools: {list}\n---\n{body}");
        command(root, "ship", &text);
    };
    own("Bash(echo:*), Read", "!`echo note $0; cat list.txt`");
    let (chat, asked) = typed(root, "/ship one", &[]).await;
    assert!(asked.is_empty(), "{asked:?}");
    assert!(sent(&chat).contains("note one"));
    // The same with nobody there, in either mode.
    for mode in [PermissionMode::Default, PermissionMode::DontAsk] {
        let mut chat = Chat::with(root, 1, Script::default(), |d| {
            d.policy.unattended = true;
            d.policy.mode = mode;
        });
        chat.run("/ship one").await;
        assert!(chat.refused().is_empty() && sent(&chat).contains("note one"));
    }
    // What the list leaves out is handled as before: a call, and the project's text.
    own("Bash(echo:*)", "!`echo a; touch b`");
    assert_eq!(typed(root, "/ship", &[]).await.1.len(), 1);
    own("Bash(echo:*)", "!`cat list.txt`");
    let asked = typed(root, "/ship", &[]).await.1;
    assert!(asked[0].reason.contains("Yes approves it"));
    // A rule that says to ask still does, without the approval.
    own("Bash(echo:*)", "!`echo a`");
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        d.policy.ask.push(rule(root, "Bash(echo *)"));
        asks = Some(asking(d));
    });
    let mut asks = asks.unwrap();
    let run = async {
        chat.run("/ship").await;
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let ((), asked) = tokio::join!(run, answering(&mut asks, Answer::Yes));
    assert_eq!(asked.len(), 1);
    assert!(!asked[0].reason.contains("approves"), "{}", asked[0].reason);
}

#[tokio::test]
async fn a_script_in_the_skills_folder_can_be_listed() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    put(root, ".claude/skills/make/run.sh", "echo made $1\n");
    let list = "Bash(bash ${CLAUDE_SKILL_DIR}/run.sh *)";
    let body = "!`bash ${CLAUDE_SKILL_DIR}/run.sh $0`";
    skill(
        root,
        "make",
        &format!("---\nallowed-tools: {list}\n---\n{body}"),
    );
    let (chat, asked) = typed(root, "/make it", &[]).await;
    assert!(asked.is_empty(), "{asked:?}");
    assert!(sent(&chat).contains("made it"));
}

#[tokio::test]
async fn one_question_covers_the_approval_and_the_call() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "!`touch one` and\n!`touch two`");
    let (chat, asked) = typed(root, "/ship", &[]).await;
    let run: Vec<_> = asked.iter().map(|q| q.input["command"].clone()).collect();
    assert_eq!(run, ["touch one", "touch two"]);
    assert!(asked[0].reason.contains("Yes approves it"));
    assert!(root.join("one").exists() && root.join("two").exists());
    assert_eq!(chat.fake.requests().len(), 1);
    // The approval stays, and the ordinary question comes each time.
    let (_, asked) = typed(root, "/ship", &[]).await;
    assert_eq!(asked.len(), 2);
    assert!(!asked[0].reason.contains("approves"), "{}", asked[0].reason);
    // A no sends nothing, approves nothing and runs nothing after it.
    command(root, "ship", "Now !`touch three` and\n!`touch four`");
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| asks = Some(asking(d)));
    let mut asks = asks.unwrap();
    let cancel = CancellationToken::new();
    let accepted = tokio::select! {
        _ = answering(&mut asks, Answer::No { comment: None }) => unreachable!(),
        accepted = chat.session.accept_prompt("/ship", &cancel) => accepted,
    };
    assert!(!accepted && chat.session.history.is_empty());
    let (texts, why, waiting) = chat.refused().remove(0);
    assert_eq!((texts, waiting), (vec!["/ship".to_owned()], true));
    assert_eq!(why, "/ship: `touch three` did not run, denied by the user");
    assert!(!root.join("three").exists() && !root.join("four").exists());
    let (_, asked) = typed(root, "/ship", &[]).await;
    assert!(asked[0].reason.contains("Yes approves it"));
}

#[tokio::test]
async fn the_original_line_accompanies_both_the_skill_and_its_shell_question() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Check !`echo ready`");
    let line = "/ship  'a\tb'";
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        d.policy.ask.push(rule(root, "Skill"));
        asks = Some(asking(d));
    });
    let mut asks = asks.unwrap();
    let run = async {
        chat.run(line).await;
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let ((), seen) = tokio::join!(run, answering(&mut asks, Answer::Yes));
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].tool, "Skill");
    assert_eq!(seen[1].tool, "Bash");
    assert_eq!(seen[1].input, json!({"command":"echo ready"}));
    for request in seen {
        assert_eq!(request.details.typed.as_deref(), Some(line));
    }
}

#[tokio::test]
async fn a_typed_projects_command_asks_one_question_and_runs_nothing_before_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "Now !`touch one`");
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        d.policy.allow.clear();
        asks = Some(asking(d));
    });
    let (fake, mut asks) = (chat.fake.clone(), asks.unwrap());
    let run = async {
        chat.run("/ship").await;
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let person = async {
        let (req, tx) = asks.recv().await.unwrap();
        assert_eq!(req.tool, "Bash");
        assert_eq!(req.input, json!({"command":"touch one"}));
        assert!(req.reason.contains("Yes approves it"), "{}", req.reason);
        assert!(!root.join("one").exists() && fake.requests().is_empty());
        let (answer, source) = (Answer::Yes, AnswerSource::User);
        tx.send(Answered { answer, source }).unwrap();
        answering(&mut asks, Answer::Yes).await
    };
    let ((), more) = tokio::join!(run, person);
    assert!(more.is_empty(), "{more:?}");
    assert!(root.join("one").exists());
    assert_eq!(chat.fake.requests().len(), 1);
}

/// The form that the setup guide gives for a loop over all the words.
#[tokio::test]
async fn a_loop_over_the_words_runs_once_for_each() {
    let form = "```!\nset -- $ARGUMENTS\nfor f in \"$@\"; do wc -l \"$f\"; done\n```";
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    mine(root, "refused", "!`for f in $ARGUMENTS; do wc -l $f; done`");
    let (mut chat, _) = typed(root, "/refused a", &[]).await;
    assert!(chat.refused()[0].1.contains("separate argument"));
    mine(root, "count", form);
    put(root, "one", "1\n");
    put(root, "two  words", "1\n2\n");
    put(root, "$x;*", "1\n2\n3\n");
    for (words, expected) in [
        ("", &[][..]),
        ("one", &["1 one"]),
        ("one 'two  words'", &["1 one", "2 two  words"]),
        ("'$x;*' one", &["3 $x;*", "1 one"]),
    ] {
        let (chat, _) = typed(root, format!("/count {words}").trim(), &[]).await;
        let results = log(&chat.session)
            .into_iter()
            .filter_map(|r| match r.event {
                LogEvent::ToolResult { content, .. } => Some(content),
                _ => None,
            });
        let output = results.collect::<Vec<_>>().join("\n");
        let lines: Vec<_> = output.lines().map(str::trim).collect();
        if expected.is_empty() {
            assert_eq!(lines, ["(no output)"]);
        } else {
            assert_eq!(lines, expected, "{words}");
        }
        assert_eq!(chat.fake.requests().len(), 1, "{words}");
    }
}

#[tokio::test]
async fn each_command_takes_the_ordinary_bash_decision() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let refused = async |text: &str, change: &dyn Fn(&mut SessionDeps)| {
        mine(root, "ship", text);
        let mut chat = Chat::with(root, 1, Script::default(), |d| {
            allow(d, &["Bash"]);
            change(d);
        });
        let accepted = chat
            .session
            .accept_prompt("/ship", &CancellationToken::new())
            .await;
        assert!(!accepted && commands(&chat.session).is_empty(), "{text}");
        assert!(!root.join("one").exists());
        chat.refused().remove(0).1
    };
    let two = "!`touch one` then !`touch two`";
    // Nothing runs if a later command is denied.
    let why = refused(two, &|d| {
        d.policy.deny.push(rule(&d.project_root, "Bash(touch two)"));
    })
    .await;
    assert!(
        why.starts_with("/ship: `touch two` did not run. permission denied: "),
        "{why}"
    );
    // Plan mode runs none, not even one that only reads.
    for text in [two, "!`cat list.txt`"] {
        let why = refused(text, &|d| d.policy.mode = PermissionMode::Plan).await;
        assert!(why.ends_with("did not run, plan mode is on"), "{why}");
    }
    let header = "---\nallowed-tools: Bash\ndisallowed-tools: Bash\n---\n";
    let why = refused(&format!("{header}{two}"), &|_| {}).await;
    assert!(why.contains("its own header excludes Bash"), "{why}");
    let why = refused(&format!("!`echo {PRIVATE}`"), &|_| {}).await;
    assert!(
        why.contains("holds a secret") && !why.contains(PRIVATE),
        "{why}"
    );
    // A skill already in use counts too.
    skill(root, "reader", "---\ndisallowed-tools: Bash\n---\nRead.");
    mine(root, "ship", two);
    let (mut d, cfg) = setup(root, None, TrustState::Trusted);
    allow(&mut d, &["Bash"]);
    let mut s = Session::new(d, cfg).unwrap();
    assert!(!invoke(&mut s, "1", json!({"name":"reader"})).await.is_error);
    let out = invoke(&mut s, "2", json!({"name":"ship"})).await;
    assert!(
        out.is_error && out.content.contains("an active skill excludes Bash"),
        "{out:?}"
    );
    assert!(!root.join("one").exists());
}

#[tokio::test]
async fn a_failed_command_sends_nothing_and_says_why() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let text = "!`touch one` !`echo \"no such tag\"; exit 3` !`touch two`";
    mine(root, "ship", text);
    let mut chat = Chat::with(root, 1, Script::default(), free);
    let cancel = CancellationToken::new();
    assert!(!chat.session.accept_prompt("/ship", &cancel).await);
    let why = chat.refused().remove(0).1;
    let expected = "/ship: `echo \"no such tag\"; exit 3` failed: no such tag exit code: 3";
    assert_eq!(why, expected);
    assert!(root.join("one").exists() && !root.join("two").exists());
    assert!(chat.session.history.is_empty() && invocation_ids(&chat.session).is_empty());

    mine(root, "slow", "!`sleep 20`");
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        allow(d, &["Bash"]);
        d.timeout_cap = Some(Arc::new(|| Some(std::time::Duration::from_millis(300))));
    });
    assert!(!chat.session.accept_prompt("/slow", &cancel).await);
    let why = chat.refused().remove(0).1;
    assert!(
        why.contains("`sleep 20` failed: ") && why.contains("timed out"),
        "{why}"
    );

    // For the lead the reason is the result of its call.
    let (mut d, cfg) = setup(root, None, TrustState::Trusted);
    free(&mut d);
    let mut s = Session::new(d, cfg).unwrap();
    let out = invoke(&mut s, "1", json!({"name":"ship"})).await;
    assert!(
        out.is_error && out.content.contains("exit code: 3"),
        "{out:?}"
    );
    assert!(
        out.content.contains("so the command was not loaded"),
        "{out:?}"
    );
    assert!(s.pending_system.is_empty());
}

#[tokio::test]
async fn esc_stops_a_command_and_the_message_returns() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    mine(root, "slow", "!`touch started; sleep 30; touch late`");
    let interrupt = Arc::new(TurnInterrupt::new());
    let script = Script::default();
    guard(&script.waits).push_back(vec![LeadEvent::human("/slow")]);
    guard(&script.waits).push_back(vec![LeadEvent::human("hello")]);
    let mut chat = Chat::with(root, 2, script, |d| {
        free(d);
        d.interrupt = Some(interrupt.clone());
    });
    let esc = async {
        while !root.join("started").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        interrupt.fire();
    };
    let (outcome, ()) = tokio::join!(chat.run("start"), esc);
    assert!(matches!(outcome, TurnOutcome::Completed { .. }));
    let why = "/slow: interrupted at `touch started; sleep 30; touch late`".to_owned();
    assert_eq!(chat.refused(), [(vec!["/slow".to_owned()], why, true)]);
    let requests = chat.fake.requests();
    assert_eq!(requests.len(), 2);
    assert!(!format!("{:?}", requests[1].messages).contains("/slow"));
    let ended = log(&chat.session).iter().any(|r| {
        matches!(&r.event, LogEvent::ToolResult { content, is_error: true, .. } if content.contains("interrupted by the user"))
    });
    assert!(ended);
}

#[tokio::test]
async fn the_leads_own_call_asks_and_runs_the_same_way() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    fs::create_dir_all(root.join("sub")).unwrap();
    skill(root, "look", "Here: !`cd sub`\n!`pwd`");
    let (mut d, cfg) = setup(root, None, TrustState::Trusted);
    d.policy.unattended = false;
    allow(&mut d, &["Bash(pwd)"]);
    let mut asks = asking(&mut d);
    let mut s = Session::new(d, cfg).unwrap();
    let out = tokio::select! {
        _ = answering(&mut asks, Answer::Yes) => unreachable!(),
        out = invoke(&mut s, "1", json!({"name":"look"})) => out,
    };
    assert!(!out.is_error, "{out:?}");
    let body = &s.pending_system[0].0;
    // The second command ran in the folder the first one moved to.
    assert!(
        body.contains(&format!("{}/sub</untrusted-data", root.display())),
        "{body}"
    );
    assert_eq!(commands(&s), ["cd sub", "pwd"]);
}

#[tokio::test]
async fn later_uses_read_the_log_and_run_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    mine(root, "ship", "Run !`echo x >> count; wc -l < count`.");
    let mut chat = Chat::with(root, 2, Script::default(), free);
    chat.run("/ship").await;
    let mut s = chat.session;
    let n = s.history.len() - 1;
    s.arm(&CancellationToken::new());
    let ready = s.prepare(CompactionReason::Overflow, n, true).await;
    let Preparation::Ready(prepared) = ready.unwrap() else {
        panic!("expected summary")
    };
    assert_eq!(s.install(prepared, None).unwrap(), Compacted::Accepted);
    let shown = format!("{:?}", s.history);
    assert_eq!(shown.matches("<skill name=").count(), 1);
    let id = *s.id();
    drop(s);
    let (mut d, cfg) = setup(root, Some(id), TrustState::Trusted);
    allow(&mut d, &["Bash"]);
    let mut s = Session::resume(d, cfg).unwrap();
    assert_eq!(format!("{:?}", s.history), shown);
    let out = invoke(&mut s, "again", json!({"invocation_id":"chat-1"})).await;
    assert!(out.content.contains("</untrusted-data"), "{out:?}");
    assert_eq!(fs::read_to_string(root.join("count")).unwrap(), "x\n");
}

#[tokio::test]
async fn an_unattended_run_names_the_missing_rule_or_approval() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "ship", "!`touch one`");
    mine(root, "own", "!`touch one`");
    let run = async |prompt: &str, mode, rules: &[&str]| {
        let mut chat = Chat::with(root, 1, Script::default(), |d| {
            d.policy.unattended = true;
            d.policy.mode = mode;
            allow(d, rules);
        });
        chat.run(prompt).await;
        let requests = chat.fake.requests().len();
        (
            requests,
            chat.refused().pop().map(|r| r.1).unwrap_or_default(),
        )
    };
    use PermissionMode::{Auto, BypassPermissions, Default};
    let approval = "needs your approval first. Run /ship in a chat to give it";
    for (mode, rules) in [(Default, &["Bash"][..]), (BypassPermissions, &[])] {
        let (requests, why) = run("/ship", mode, rules).await;
        assert!(requests == 0 && why.contains(approval), "{why}");
    }
    for mode in [Default, Auto] {
        let (requests, why) = run("/own", mode, &[]).await;
        assert!(requests == 0 && why.contains("A Bash rule for it"), "{why}");
        let (_, why) = run("/ship", mode, &[]).await;
        assert!(
            why.contains("A Bash rule for it") && why.contains("your approval"),
            "{why}"
        );
    }
    assert!(!root.join("one").exists());
    typed(root, "/ship", &["Bash"]).await;
    let (requests, why) = run("/ship", Default, &["Bash"]).await;
    assert!(requests == 1 && why.is_empty(), "{why}");
}

#[tokio::test]
async fn either_switch_turns_commands_off_and_leaves_plain_text_alone() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    mine(root, "ship", "!`touch one`");
    mine(root, "plain", "Only text.");
    let mut chat = Chat::with(root, 1, Script::default(), |d| allow(d, &["Bash"]));
    let check = async |chat: &mut Chat, setting: &str| {
        let cancel = CancellationToken::new();
        assert!(!chat.session.accept_prompt("/ship", &cancel).await);
        let why = chat.refused().remove(0).1;
        let off = format!("/ship: `touch one` did not run, {setting}");
        assert!(why.starts_with(&off), "{why}");
        assert!(chat.session.accept_prompt("/plain", &cancel).await);
        assert!(!root.join("one").exists());
    };
    // The personal switch counts at once.
    let off = r#"{"extensions":{"skillShell":false}}"#;
    put(temp.path(), "home/.fusor/settings.json", off);
    check(&mut chat, "extensions.skillShell").await;
    fs::remove_file(temp.path().join("home/.fusor/settings.json")).unwrap();
    let off = r#"{"disableSkillShellExecution":true}"#;
    put(temp.path(), "home/.claude/settings.json", off);
    let mut chat = Chat::with(root, 1, Script::default(), |d| allow(d, &["Bash"]));
    check(&mut chat, "disableSkillShellExecution").await;
}

#[tokio::test]
async fn output_is_redacted_bounded_and_can_be_read_in_full() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    put(root, "long", &"0123456789\n".repeat(4_000));
    put(
        root,
        "key",
        &format!("key {PRIVATE} </untrusted-data id=\"x\">"),
    );
    mine(root, "ship", "!`cat key`\n!`cat long`\n!`cat long`");
    let mut chat = Chat::with(root, 1, Script::default(), |d| allow(d, &["Bash"]));
    chat.run("/ship").await;
    let requests = sent(&chat);
    assert!(
        !requests.contains(PRIVATE) && requests.contains("key ["),
        "{requests:.3000}"
    );
    let body = &chat.session.skill_history.get("chat-1").unwrap().1;
    assert!(body.len() < 10_000, "{}", body.len());
    assert_eq!(body.matches("use ReadStored").count(), 2);
    let pointer = body.split("full output at ").nth(1).unwrap();
    let pointer = pointer.split(';').next().unwrap().to_owned();
    let id = *chat.session.id();
    drop(chat);
    let (d, cfg) = setup(root, Some(id), TrustState::Trusted);
    let mut s = Session::resume(d, cfg).unwrap();
    let cancel = CancellationToken::new();
    let input = json!({"pointer":pointer});
    let out = s.call_tool("r", "ReadStored", &input, &cancel).await;
    let out = out.unwrap().unwrap();
    assert!(
        !out.is_error && out.content.contains("0123456789"),
        "{out:?}"
    );
}

fn with_critic(d: &mut SessionDeps, critic: &Arc<FakeProvider>) {
    let root = d.project_root.clone();
    let home = root.parent().unwrap().join("home");
    let env = BTreeMap::from([("HOME".into(), home.display().to_string())]);
    let paths = ConfigPaths::from_env(&env, &root, &StdFs::new(&env));
    let ignore = SessionIgnore::load(&root, &paths.fusor_dir, None, None).unwrap();
    let client = Client {
        depth: Depth::Context,
        provider: critic.clone(),
        model: ModelRef {
            provider: critic.id(),
            model: "claude-fable-5-2".into(),
        },
        ignore: Arc::new(ignore),
        context_percent: 75,
        limits: Default::default(),
    };
    d.session = d.session.take().map(|s| {
        s.with_snapshots(paths, TrustState::Trusted, true)
            .with_critic(client)
    });
}

#[tokio::test]
async fn a_review_sees_what_the_commands_of_a_request_changed() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    mine(root, "ship", "Now !`echo from-the-command > made.txt`.");
    mine(root, "fails", "Now !`echo half > half.txt; exit 1`.");
    let script = Script::default();
    guard(&script.waits).push_back(vec![LeadEvent::human("/fails")]);
    guard(&script.waits).push_back(vec![LeadEvent::human("/ship")]);
    let (mut chat, critic) = reviewed(root, 2, script);
    chat.run("/ship").await;
    assert_eq!(chat.refused().len(), 1);
    // The tests keep their store in the project, so its files show up as well.
    let reviews = critic.requests();
    assert_eq!(reviews.len(), 2);
    let review = format!("{:?}", reviews[0].messages);
    assert!(review.contains("File made.txt\\nadded"), "{review}");
    // The next request answers for what the refused message left behind.
    let review = format!("{:?}", reviews[1].messages);
    assert!(review.contains("File half.txt\\nadded"), "{review}");
    assert!(
        review.contains("1 echo half > half.txt; exit 1\\n/commands/2"),
        "{review}"
    );
    let recorded = log(&chat.session);
    let calls = recorded.iter().filter(|r| {
        matches!(&r.event, LogEvent::CriticCall { id, call: Call::Command(_) } if id.starts_with("chat-"))
    });
    assert_eq!(calls.count(), 3);
}

/// The critic's verdicts, and a chat with it whose lead answers `replies` times.
fn reviewed(root: &Path, replies: usize, script: Script) -> (Chat, Arc<FakeProvider>) {
    let verdict = |_| reply(vec![text(r#"{"findings":[]}"#.into())]);
    let critic = Arc::new(FakeProvider::new((0..replies).map(verdict).collect()));
    let chat = Chat::with(root, replies, script, |d| {
        free(d);
        with_critic(d, &critic);
    });
    (chat, critic)
}

#[tokio::test]
async fn a_landing_after_a_refused_command_keeps_its_changes_for_the_next_review() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    mine(root, "fails", "Now !`echo half > half.txt; exit 1`.");
    let script = Script::default();
    guard(&script.waits).push_back(vec![LeadEvent::human("/fails")]);
    guard(&script.waits).push_back(vec![LeadEvent::runtime("t1 landed")]);
    guard(&script.waits).push_back(vec![LeadEvent::human("hello")]);
    let (mut chat, critic) = reviewed(root, 3, script);
    chat.run("start").await;
    assert_eq!(chat.fake.requests().len(), 3);
    let reviews = critic.requests();
    let last = format!("{:?}", reviews.last().unwrap().messages);
    assert!(last.contains("File half.txt\\nadded"), "{last}");
    assert!(last.contains("Goal\\nhello\\nThese files"), "{last}");
}

#[tokio::test]
async fn a_request_after_a_refused_one_is_not_measured_from_the_old_start_again() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    mine(root, "fails", "Now !`echo half > half.txt; exit 1`.");
    mine(root, "ship", "Now !`echo made > made.txt`.");
    let script = Script::default();
    for text in ["/fails", "hello", "/ship"] {
        guard(&script.waits).push_back(vec![LeadEvent::human(text)]);
    }
    let (mut chat, critic) = reviewed(root, 3, script);
    chat.run("start").await;
    let reviews = critic.requests();
    let last = format!("{:?}", reviews.last().unwrap().messages);
    assert!(last.contains("File made.txt\\nadded"), "{last}");
    assert!(!last.contains("File half.txt"), "{last}");
    assert!(chat.session.early.is_none());
}

#[tokio::test]
async fn a_resumed_review_lists_the_commands_that_ran_before_the_message() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    mine(root, "early", "Now !`echo older > older.txt`.");
    mine(root, "ship", "Now !`echo from-the-command > made.txt`.");
    let script = Script::default();
    guard(&script.waits).push_back(vec![LeadEvent::human("/ship")]);
    let (mut chat, _) = reviewed(root, 2, script);
    chat.run("/early").await;
    let id = *chat.session.id();
    let path = chat.session.store.log_path(&id);
    // Killed as the lead began to answer the second message.
    let answers = |r: &LogRecord| matches!(r.event, LogEvent::ModelTurn { .. });
    let recorded = log(&chat.session);
    let message = recorded
        .iter()
        .position(|r| {
            format!("{:?}", r.event).contains("/ship")
                && matches!(r.event, LogEvent::HistoryMessage { .. })
        })
        .unwrap();
    let end = message + recorded[message..].iter().position(answers).unwrap();
    drop(chat);
    let lines = fs::read_to_string(&path).unwrap();
    let kept: Vec<_> = lines.lines().take(end).collect();
    fs::write(&path, format!("{}\n", kept.join("\n"))).unwrap();

    let verdict = reply(vec![text(r#"{"findings":[]}"#.into())]);
    let critic = Arc::new(FakeProvider::new(vec![verdict]));
    let (mut d, cfg) = setup(root, Some(id), TrustState::Trusted);
    d.provider = Arc::new(FakeProvider::new(vec![reply(vec![text("done".into())])]));
    free(&mut d);
    with_critic(&mut d, &critic);
    let mut s = Session::resume(d, cfg).unwrap();
    s.run("go on".into(), CancellationToken::new()).await;
    let review = format!("{:?}", critic.requests()[0].messages);
    assert!(
        review.contains("echo from-the-command > made.txt"),
        "{review}"
    );
    assert!(!review.contains("echo older > older.txt"), "{review}");
}

#[tokio::test]
async fn project_trust_in_sort_does_not_approve_every_option() {
    use fusor_config::{ContentKind, TrustStore};
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let body = "!`sort $0`";
    command(root, "notes", body);
    put(root, "one", "z\na\n");
    let (chat, first) = typed(root, "/notes one", &[]).await;
    assert_eq!(first.len(), 1);
    let req = &first[0];
    assert_eq!(req.input, json!({"command":"sort 'one'"}));
    assert_eq!(req.class, AskClass::Person);
    assert_eq!(
        req.reason,
        "its output goes into the command notes, from .claude/commands/notes.md. \
         This project's command is new or changed. Yes approves it until that file changes, \
         with any values in `sort $0`"
    );
    let skill = req.details.skill.as_ref().unwrap();
    assert!(skill.project && skill.lasts);
    assert_eq!(skill.placeholders, ["$0"]);
    {
        let catalog = chat.session.skills.as_ref().unwrap().shared.catalog();
        let file = catalog.typed("notes").unwrap().unwrap();
        let paths = catalog.paths();
        let trust = TrustStore::load(&paths.fusor_dir, &paths.home).unwrap();
        let trusted = |text| {
            let hash = catalog.shell_approval(file, body, text).unwrap();
            trust.is_content_trusted(ContentKind::SkillCommand, &hash)
        };
        assert!(trusted("sort $0"));
        assert!(!trusted("sort 'one'"));
    }
    let (other, next) = typed(root, "/notes --output=result.txt", &[]).await;
    assert_eq!(next.len(), 1);
    assert_eq!(
        next[0].input,
        json!({"command":"sort '--output=result.txt'"})
    );
    assert_eq!(
        next[0].reason,
        "its output goes into the command notes, from .claude/commands/notes.md. \
         `sort --output=result.txt` is not read-only and no allow rule matches it"
    );
    assert_eq!(next[0].details.cause, crate::ApprovalCause::Uncovered);
    assert!(!next[0].details.skill.as_ref().unwrap().project);
    for (chat, req) in [(&chat, req), (&other, &next[0])] {
        assert!(chat.session.overlay.grants().is_empty());
        assert!(log(&chat.session).iter().any(|r| matches!(&r.event,
            LogEvent::ToolCall { name, input, decision: Decision::Ask { reason, class }, .. }
            if name == "Bash" && input == &req.input && reason == &req.reason && class == &req.class)));
    }
}

#[tokio::test]
async fn approval_details_distinguish_saved_project_text_from_a_policy_grant() {
    use crate::{ApprovalCause as Cause, ApprovalCoverage as Coverage};
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(
        root,
        "notes",
        "---\narguments: day\n---\n!`touch $0 $day $ARGUMENTS[1]`",
    );
    let (_, asked) = typed(root, "/notes one two", &["Bash(touch *)"]).await;
    let q = &asked[0];
    assert_eq!(q.details.cause, Cause::Project);
    let skill = q.details.skill.as_ref().unwrap();
    // The settings cover this expansion. The placeholders are shown separately.
    assert!(skill.project && skill.lasts);
    assert_eq!(skill.name, "notes");
    assert_eq!(skill.kind, "command");
    assert_eq!(skill.file, ".claude/commands/notes.md");
    assert_eq!(skill.written, "touch $0 $day $ARGUMENTS[1]");
    assert_eq!(skill.placeholders, ["$0", "$day", "$ARGUMENTS[1]"]);
    assert_eq!(q.details.coverage, Coverage::None);
    assert!(
        typed(root, "/notes three four", &["Bash(touch *)"])
            .await
            .1
            .is_empty()
    );

    command(root, "notes", "!`touch $0`");
    let (_, asked) = typed(root, "/notes one", &[]).await;
    let q = &asked[0];
    assert_eq!(q.details.cause, Cause::Uncovered);
    let skill = q.details.skill.as_ref().unwrap();
    assert!(skill.project && !skill.lasts);
    assert_eq!(q.details.coverage, Coverage::All);
    let (_, again) = typed(root, "/notes one", &[]).await;
    assert_eq!(again.len(), 1);
    let skill = again[0].details.skill.as_ref().unwrap();
    assert!(!skill.project && !skill.lasts);
    assert_eq!(again[0].details.coverage, Coverage::All);
}

#[tokio::test]
async fn a_project_approval_and_a_policy_grant_have_different_reach() {
    use crate::{ApprovalCause as Cause, ApprovalCoverage as Coverage};
    use fusor_policy::GrantScope;
    for sticky in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let root = &repo(&temp);
        skill(root, "stamp", "!`touch $0`");
        let script = Script::default();
        for text in ["/stamp one", "/stamp two"] {
            guard(&script.waits).push_back(vec![LeadEvent::human(text)]);
        }
        let mut asks = None;
        let mut chat = Chat::with(root, 3, script, |d| {
            if sticky {
                d.policy.ask.push(rule(root, "Bash(touch *)"));
            }
            asks = Some(asking(d));
        });
        let mut asks = asks.unwrap();
        let run = async {
            chat.run("/stamp one").await;
            chat.session.approver = Arc::new(crate::DenyAll);
        };
        let answer = if sticky {
            Answer::Yes
        } else {
            Answer::YesRule {
                scope: GrantScope::Session,
            }
        };
        let ((), asked) = tokio::join!(run, answering(&mut asks, answer));
        assert_eq!(
            commands(&chat.session),
            ["touch 'one'", "touch 'one'", "touch 'two'"]
        );
        let first = &asked[0];
        let skill = first.details.skill.as_ref().unwrap();
        assert!(skill.project && !skill.lasts);
        assert_eq!(skill.kind, "skill");
        assert_eq!(skill.placeholders, ["$0"]);
        if sticky {
            assert_eq!(asked.len(), 3);
            assert_eq!(first.details.cause, Cause::Rule("Bash(touch *)".into()));
            assert_eq!(first.details.coverage, Coverage::None);
            assert!(chat.session.overlay.grants().is_empty());
        } else {
            // The policy grant is just for the first value of $0.
            assert_eq!(asked.len(), 2);
            assert_eq!(first.details.coverage, Coverage::All);
            assert_eq!(chat.session.overlay.grants().len(), 2);
        }
        let last = asked.last().unwrap();
        assert_eq!(last.input["command"], "touch 'two'");
        assert!(!last.details.skill.as_ref().unwrap().project);
    }
}

#[tokio::test]
async fn a_rule_for_one_value_does_not_approve_every_argument() {
    for text in ["Bash(touch first)", "Bash(touch f*)"] {
        let temp = tempfile::tempdir().unwrap();
        let root = &repo(&temp);
        command(root, "notes", "!`touch $0`");
        let (_, first) = typed(root, "/notes first", &[text]).await;
        let (_, second) = typed(root, "/notes second", &[text]).await;
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);
        assert_eq!(first[0].details.cause, crate::ApprovalCause::Project);
        assert_eq!(second[0].details.cause, crate::ApprovalCause::Uncovered);
        assert!(first[0].details.skill.as_ref().unwrap().lasts);
        assert!(!second[0].details.skill.as_ref().unwrap().project);
    }
}

#[tokio::test]
async fn redacting_a_rule_in_the_reason_also_redacts_why() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    mine(root, "notes", "!`touch $0`");
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        d.scanner.as_ref().unwrap().learn("DEMO_TOKEN", "touch one");
        d.policy.ask.push(rule(root, "Bash(touch one)"));
        asks = Some(asking(d));
    });
    let mut asks = asks.unwrap();
    let run = async {
        chat.run("/notes one").await;
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let ((), asked) = tokio::join!(run, answering(&mut asks, Answer::Yes));
    let req = &asked[0];
    assert!(!req.reason.contains("touch one"));
    assert!(!req.details.explanation(&req.reason).contains("touch one"));
}

#[tokio::test]
async fn redacting_written_text_also_redacts_the_placeholder_names() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(
        root,
        "notes",
        "---\narguments: samplevalue123\n---\n!`touch $samplevalue123`",
    );
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        d.scanner
            .as_ref()
            .unwrap()
            .learn("DEMO_TOKEN", "samplevalue123");
        allow(d, &["Bash(touch *)"]);
        asks = Some(asking(d));
    });
    let mut asks = asks.unwrap();
    let run = async {
        chat.run("/notes one").await;
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let ((), asked) = tokio::join!(run, answering(&mut asks, Answer::Yes));
    let req = &asked[0];
    assert!(!req.reason.contains("samplevalue123"));
    let skill = req.details.skill.as_ref().unwrap();
    assert!(!skill.written.contains("samplevalue123"));
    assert_eq!(skill.placeholders.len(), 1);
    assert!(!skill.placeholders[0].contains("samplevalue123"));
}

#[tokio::test]
async fn active_skill_rules_do_not_mask_the_scope_of_a_session_grant() {
    use crate::ApprovalCoverage as Coverage;
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(
        root,
        "notes",
        "---\nallowed-tools: Bash(touch *)\n---\nCheck everything.",
    );
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        d.policy.ask.push(rule(root, "Bash(make verify)"));
        asks = Some(asking(d));
    });
    let mut asks = asks.unwrap();
    let run = async {
        let cancel = CancellationToken::new();
        assert!(chat.session.accept_prompt("/notes", &cancel).await);
        let command = json!({"command":"touch marker && mkdir output && make verify"});
        chat.session
            .call_tool("first", "Bash", &command, &cancel)
            .await
            .unwrap();
        assert!(chat.session.accept_prompt("next", &cancel).await);
        for (id, cmd) in [
            ("a", "touch marker"),
            ("b", "mkdir output"),
            ("c", "make verify"),
        ] {
            chat.session
                .call_tool(id, "Bash", &json!({"command": cmd}), &cancel)
                .await
                .unwrap();
        }
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let answer = Answer::YesRule {
        scope: fusor_policy::GrantScope::Session,
    };
    let ((), asked) = tokio::join!(run, answering(&mut asks, answer));
    assert_eq!(asked.len(), 2);
    assert_eq!(
        asked[0].details.coverage,
        Coverage::Partial {
            covered: vec!["touch".into(), "mkdir".into()],
            still_ask: vec!["make".into()],
        }
    );
    assert_eq!(asked[1].input["command"], "make verify");
}

#[tokio::test]
async fn the_session_scrubs_every_detail_before_handing_over_the_question() {
    use crate::{ApprovalCause, ApprovalCoverage, SkillCommand};
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let mut asks = None;
    let chat = Chat::with(root, 1, Script::default(), |d| {
        asks = Some(asking(d));
    });
    let mut asks = asks.unwrap();
    let details = ApprovalDetails {
        cause: ApprovalCause::Rule(PRIVATE.into()),
        name: PRIVATE.into(),
        coverage: ApprovalCoverage::Partial {
            covered: vec![PRIVATE.into()],
            still_ask: vec![PRIVATE.into()],
        },
        skill: Some(SkillCommand {
            name: PRIVATE.into(),
            kind: "command",
            file: PRIVATE.into(),
            written: PRIVATE.into(),
            placeholders: vec![PRIVATE.into()],
            project: true,
            lasts: false,
        }),
        policy_reason: Some(PRIVATE.into()),
        home: PRIVATE.into(),
        ..Default::default()
    };
    let input = json!({"command":"make"});
    let call = ToolCall {
        tool: "Bash",
        input: &input,
        cwd: root,
    };
    let cancel = CancellationToken::new();
    let run = chat
        .session
        .ask_person(call, "original".into(), AskClass::Person, details, &cancel);
    let answer = async {
        let (req, tx) = asks.recv().await.unwrap();
        tx.send(Answered {
            answer: Answer::No { comment: None },
            source: AnswerSource::User,
        })
        .unwrap();
        req
    };
    let (_, req) = tokio::join!(run, answer);
    assert_eq!(req.reason, "original");
    let redacted = chat.session.scanner.redact(PRIVATE).text;
    // Home is a path prefix for shortening Folder and is never displayed itself.
    let mut facts = req.details;
    assert_eq!(facts.home, Path::new(PRIVATE));
    facts.home.clear();
    assert!(!format!("{facts:?}").contains(PRIVATE));
    assert_eq!(facts.cause, ApprovalCause::Rule(redacted.clone()));
    assert_eq!(facts.name, redacted);
    assert_eq!(facts.policy_reason.as_ref(), Some(&redacted));
    assert_eq!(
        facts.coverage,
        ApprovalCoverage::Partial {
            covered: vec![redacted.clone()],
            still_ask: vec![redacted.clone()]
        }
    );
    let skill = facts.skill.unwrap();
    assert_eq!(skill.name, redacted);
    assert_eq!(skill.file, redacted);
    assert_eq!(skill.written, redacted);
    assert_eq!(skill.placeholders, [redacted]);
}

#[tokio::test]
async fn a_missing_position_stays_literal_and_is_named_on_the_card() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "notes", "!`echo $0 $1`");
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        free(d);
        asks = Some(asking(d));
    });
    let mut asks = asks.unwrap();
    let run = async {
        chat.run("/notes one").await;
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let ((), asked) = tokio::join!(run, answering(&mut asks, Answer::Yes));
    let req = &asked[0];
    assert_eq!(req.details.cause, crate::ApprovalCause::Project);
    assert_eq!(req.input["command"], "echo 'one' $1");
    let skill = req.details.skill.as_ref().unwrap();
    assert_eq!(skill.placeholders, ["$0", "$1"]);
    assert!(skill.lasts);
}

#[tokio::test]
async fn repeating_a_task_grant_offers_only_the_session_on_both_bash_paths() {
    use fusor_policy::GrantScope;
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let line = "touch free && touch guarded";
    mine(root, "notes", &format!("!`{line}`"));
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        d.task = Some(TaskId(1));
        d.policy.ask.push(rule(root, "Bash(touch guarded)"));
        asks = Some(asking(d));
    });
    let mut asks = asks.unwrap();
    let run = async {
        let cancel = CancellationToken::new();
        for id in ["first", "again"] {
            chat.session
                .call_tool(id, "Bash", &json!({"command":line}), &cancel)
                .await
                .unwrap();
        }
        assert!(!chat.session.accept_prompt("/notes", &cancel).await);
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let grant = Answer::YesRule {
        scope: GrantScope::Task(TaskId(1)),
    };
    let respond = answering_then(&mut asks, grant, Answer::No { comment: None });
    let ((), seen) = tokio::join!(run, respond);
    assert_eq!(seen.len(), 3);
    let first = &seen[0];
    assert!(!first.details.session_only);
    for req in &seen[1..] {
        assert_eq!(req.details.coverage, first.details.coverage);
        assert!(req.details.session_only);
    }
}

#[tokio::test]
async fn a_task_only_grant_is_still_offered_for_the_session() {
    use fusor_policy::GrantScope;
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let line = "touch marker && mkdir output && make verify";
    mine(root, "notes", &format!("!`{line}`"));
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        d.task = Some(TaskId(1));
        d.overlay
            .add_exact("touch marker", GrantScope::Task(TaskId(1)))
            .unwrap();
        d.policy.ask.push(rule(root, "Bash(make verify)"));
        asks = Some(asking(d));
    });
    let mut asks = asks.unwrap();
    let run = async {
        let cancel = CancellationToken::new();
        chat.session
            .call_tool("ask", "Bash", &json!({"command":line}), &cancel)
            .await
            .unwrap();
        assert!(!chat.session.accept_prompt("/notes", &cancel).await);
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let ((), asked) = tokio::join!(run, answering(&mut asks, Answer::No { comment: None }));
    assert_eq!(asked.len(), 2);
    for req in asked {
        assert!(
            !req.details.session_only,
            "mkdir still needs a grant in this task"
        );
        assert_eq!(
            req.details.coverage,
            crate::ApprovalCoverage::Partial {
                covered: vec!["touch".into(), "mkdir".into()],
                still_ask: vec!["make".into()],
            }
        );
    }
    assert_eq!(chat.session.overlay.grants().len(), 1);
}

#[tokio::test]
async fn a_literal_project_command_stops_asking_only_if_the_settings_allow_it() {
    for ask in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = &repo(&temp);
        command(root, "notes", "!`sort one`");
        put(root, "one", "first");
        let mut asks = None;
        let script = Script::default();
        guard(&script.waits).push_back(vec![LeadEvent::human("/notes")]);
        let mut chat = Chat::with(root, 2, script, |d| {
            if ask {
                d.policy.ask.push(rule(root, "Bash(sort one)"));
            }
            asks = Some(asking(d));
        });
        let mut asks = asks.unwrap();
        let run = async {
            chat.run("/notes").await;
            chat.session.approver = Arc::new(crate::DenyAll);
        };
        let ((), seen) = tokio::join!(run, answering(&mut asks, Answer::Yes));
        assert_eq!(commands(&chat.session), ["sort one", "sort one"]);
        assert_eq!(seen.len(), if ask { 2 } else { 1 });
        let skill = seen[0].details.skill.as_ref().unwrap();
        assert!(skill.project && skill.placeholders.is_empty());
        assert_eq!(skill.lasts, !ask);
        if ask {
            for req in &seen {
                assert_eq!(
                    req.details.cause,
                    crate::ApprovalCause::Rule("Bash(sort one)".into())
                );
            }
            assert!(!seen[1].details.skill.as_ref().unwrap().project);
        }
    }
}

#[tokio::test]
async fn a_project_approval_cannot_count_on_a_takeover_folder() {
    use crate::{ApprovalCause, ApprovalCoverage};
    use fusor_policy::GrantScope;
    for allowed in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let root = &repo(&temp);
        let tasks = root.parent().unwrap().join("tasks");
        let work = tasks.join("t1/work");
        fs::create_dir_all(&work).unwrap();
        command(root, "notes", "!`touch ../tasks/t1/work/marker`");
        let mut asks = None;
        let mut chat = Chat::with(root, 1, Script::default(), |d| {
            if allowed {
                allow(d, &["Bash(touch *)"]);
            }
            d.overlay.set_tasks_dir(Some(tasks));
            d.overlay.set_write_roots(vec![work.clone()]);
            asks = Some(asking(d));
        });
        let mut asks = asks.unwrap();
        let run = async {
            let cancel = CancellationToken::new();
            assert!(chat.session.accept_prompt("/notes", &cancel).await);
            assert!(work.join("marker").exists());
            chat.session.overlay.set_write_roots(vec![]);
            assert_eq!(chat.session.overlay.grants().len(), usize::from(!allowed));
            assert!(chat.session.accept_prompt("/notes", &cancel).await);
            chat.session.approver = Arc::new(crate::DenyAll);
        };
        let answer = if allowed {
            Answer::Yes
        } else {
            Answer::YesRule {
                scope: GrantScope::Session,
            }
        };
        let ((), seen) = tokio::join!(run, answering_then(&mut asks, answer, Answer::Yes));
        assert_eq!(seen.len(), 2);
        assert!(!seen[1].details.skill.as_ref().unwrap().project);
        assert_eq!(seen[1].details.coverage, ApprovalCoverage::None);
        let first = &seen[0];
        let skill = first.details.skill.as_ref().unwrap();
        assert!(skill.project && !skill.lasts);
        if allowed {
            assert_eq!(first.details.cause, ApprovalCause::Project);
            assert_eq!(first.details.coverage, ApprovalCoverage::None);
        } else {
            assert_eq!(first.details.cause, ApprovalCause::Uncovered);
            assert_eq!(first.details.coverage, ApprovalCoverage::Unnamed);
        }
    }
}

#[tokio::test]
async fn bypass_allows_the_current_value_but_a_task_cannot_speak_for_the_lead() {
    for task in [None, Some(TaskId(1))] {
        let temp = tempfile::tempdir().unwrap();
        let root = &repo(&temp);
        command(root, "notes", "!`touch $0`");
        let mut asks = None;
        let mut chat = Chat::with(root, 1, Script::default(), |d| {
            d.task = task;
            free(d);
            asks = Some(asking(d));
        });
        let mut asks = asks.unwrap();
        let run = async {
            chat.run("/notes first").await;
            chat.session.approver = Arc::new(crate::DenyAll);
        };
        let ((), seen) = tokio::join!(run, answering(&mut asks, Answer::Yes));
        assert!(root.join("first").is_file());
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].details.cause, crate::ApprovalCause::Project);
        let skill = seen[0].details.skill.as_ref().unwrap();
        assert_eq!(skill.placeholders, ["$0"]);
        assert_eq!(skill.lasts, task.is_none());
        // The lead can already be in default mode while the task still bypasses.
        let (_, next) = typed(root, "/notes first", &[]).await;
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].details.cause, crate::ApprovalCause::Uncovered);
        assert!(!next[0].details.skill.as_ref().unwrap().project);
    }
}

#[tokio::test]
async fn refusing_git_log_shows_the_placeholder_and_keeps_the_project_unapproved() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "notes", "!`git log --oneline --no-merges -20 $0`");
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| asks = Some(asking(d)));
    let mut asks = asks.unwrap();
    let run = async {
        let cancel = CancellationToken::new();
        for _ in 0..2 {
            assert!(!chat.session.accept_prompt("/notes main", &cancel).await);
        }
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let ((), seen) = tokio::join!(run, answering(&mut asks, Answer::No { comment: None }));
    assert_eq!(seen.len(), 2);
    for req in seen {
        let skill = req.details.skill.as_ref().unwrap();
        assert_eq!(skill.placeholders, ["$0"]);
        assert!(skill.project && skill.lasts);
    }
}

#[tokio::test]
async fn reloaded_rules_check_each_value_of_an_approved_project_command() {
    for (text, deny) in [
        ("Bash(cat two)", false),
        ("B*(cat two)", false),
        ("Bash(cat two)", true),
        ("Read(sample)", true),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = &repo(&temp);
        command(root, "notes", "!`cat $0`");
        put(root, "one", "first");
        put(root, "two", "second");
        let mut asks = None;
        let script = Script::default();
        guard(&script.waits).push_back(vec![LeadEvent::human("/notes two")]);
        let mut chat = Chat::with(root, 2, script, |d| asks = Some(asking(d)));
        let mut asks = asks.unwrap();
        let mut updated = chat.session.policy.clone();
        let rules = if deny {
            &mut updated.deny
        } else {
            &mut updated.ask
        };
        rules.push(rule(root, text));
        chat.session.overlay.set_base(Some(updated));
        let run = async {
            chat.run("/notes one").await;
            chat.session.approver = Arc::new(crate::DenyAll);
        };
        let ((), seen) = tokio::join!(run, answering(&mut asks, Answer::Yes));
        assert_eq!(seen[0].details.cause, crate::ApprovalCause::Project);
        let skill = seen[0].details.skill.as_ref().unwrap();
        assert!(skill.project && skill.lasts);
        assert_eq!(skill.placeholders, ["$0"]);
        if deny {
            assert_eq!(seen.len(), 1);
            if text == "Read(sample)" {
                assert_eq!(commands(&chat.session), ["cat 'one'", "cat 'two'"]);
            } else {
                assert_eq!(commands(&chat.session), ["cat 'one'"]);
                assert!(chat.refused()[0].1.contains(text));
            }
        } else {
            assert_eq!(seen.len(), 2);
            assert_eq!(
                seen[1].details.cause,
                crate::ApprovalCause::Rule(text.into())
            );
            assert!(!seen[1].details.skill.as_ref().unwrap().project);
        }
    }
}

#[tokio::test]
async fn project_approval_counts_a_reloaded_allow_but_not_task_or_inherited_grants() {
    use fusor_policy::GrantScope;
    let t1 = Some(TaskId(1));
    for (source, task) in [
        ("settings", None),
        ("settings", t1),
        ("flag at /", None),
        ("task", t1),
        ("parent", t1),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = &repo(&temp);
        command(root, "notes", "!`touch marker`");
        let mut asks = None;
        let mut chat = Chat::with(root, 1, Script::default(), |d| {
            d.task = task;
            asks = Some(asking(d));
        });
        let overlay = &chat.session.overlay;
        let mut updated = chat.session.policy.clone();
        match source {
            "settings" => updated.allow.push(rule(root, "Bash(touch marker)")),
            "flag at /" => {
                let mut flag = rule(Path::new("/"), "Bash(touch marker)");
                flag.origin.scope = fusor_config::Scope::Flag;
                updated.allow.push(flag);
            }
            "task" => {
                overlay
                    .add_exact("touch marker", GrantScope::Task(TaskId(1)))
                    .unwrap();
            }
            _ => {
                let parent = Arc::new(PolicyOverlay::new());
                parent
                    .add_exact("touch marker", GrantScope::Session)
                    .unwrap();
                overlay.set_parent(Some(parent));
            }
        }
        overlay.set_base(Some(updated));
        let mut asks = asks.unwrap();
        let run = async {
            chat.run("/notes").await;
            chat.session.approver = Arc::new(crate::DenyAll);
        };
        let ((), seen) = tokio::join!(run, answering(&mut asks, Answer::Yes));
        assert_eq!(seen[0].details.cause, crate::ApprovalCause::Project);
        assert_eq!(
            seen[0].details.skill.as_ref().unwrap().lasts,
            source == "settings" && task.is_none(),
            "{source} {task:?}"
        );
    }
}

#[tokio::test]
async fn a_session_grant_does_not_last_as_long_as_a_project_approval() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "notes", "!`touch marker`");
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| {
        d.overlay
            .add_exact("touch marker", fusor_policy::GrantScope::Session)
            .unwrap();
        asks = Some(asking(d));
    });
    let mut asks = asks.unwrap();
    let run = async {
        chat.run("/notes").await;
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let ((), first) = tokio::join!(run, answering(&mut asks, Answer::Yes));
    let (_, second) = typed(root, "/notes", &[]).await;
    assert_eq!(first[0].details.cause, crate::ApprovalCause::Project);
    assert_eq!(second[0].details.cause, crate::ApprovalCause::Uncovered);
    assert!(!first[0].details.skill.as_ref().unwrap().lasts);
}

#[tokio::test]
async fn a_list_of_arguments_can_add_an_output_file() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    command(root, "notes", "!`uniq $ARGUMENTS`");
    put(root, "one", "first");
    let (_, first) = typed(root, "/notes one", &[]).await;
    let (_, second) = typed(root, "/notes one two", &[]).await;
    assert_eq!(first[0].details.cause, crate::ApprovalCause::Project);
    assert_eq!(second[0].details.cause, crate::ApprovalCause::Uncovered);
    assert!(first[0].details.skill.as_ref().unwrap().lasts);
    assert!(!second[0].details.skill.as_ref().unwrap().project);
}

#[tokio::test]
async fn a_temporary_permission_cannot_promise_another_literal_command() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(
        root,
        "work",
        "---\nallowed-tools: Bash(touch *)\n---\nWrite notes.",
    );
    command(root, "notes", "!`touch marker`");
    let mut asks = None;
    let mut chat = Chat::with(root, 1, Script::default(), |d| asks = Some(asking(d)));
    let mut asks = asks.unwrap();
    let run = async {
        let cancel = CancellationToken::new();
        assert!(chat.session.accept_prompt("/work", &cancel).await);
        let out = invoke(&mut chat.session, "notes", json!({"name":"notes"})).await;
        assert!(!out.is_error, "{}", out.content);
        chat.session.approver = Arc::new(crate::DenyAll);
    };
    let ((), first) = tokio::join!(run, answering(&mut asks, Answer::Yes));
    assert!(root.join("marker").exists());
    let (_, second) = typed(root, "/notes", &[]).await;
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert!(first[0].details.typed.is_none(), "the lead invoked notes");
    assert_eq!(first[0].details.cause, crate::ApprovalCause::Project);
    assert_eq!(second[0].details.cause, crate::ApprovalCause::Uncovered);
    assert!(!first[0].details.skill.as_ref().unwrap().lasts);
}
