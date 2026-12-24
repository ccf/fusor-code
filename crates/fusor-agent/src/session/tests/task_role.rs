//! What one role adds to a task's brief and takes away from its tools.

use super::skills::*;
use super::task_skills::Task;
use super::typed_skills::repo;
use super::*;
use crate::{TaskRole, rebuild_requests};
use PermissionMode::{BypassPermissions, DontAsk, Plan};
use fusor_config::roles::{Role, RoleCatalog};
use fusor_config::{ConfigPaths, TrustState, load_settings};
use fusor_policy::{GrantScope, WorkerLimits};
use fusor_tools::{EvidenceBook, Tool};
use serde_json::json;
use std::{fs, io};

const MODES: [PermissionMode; 6] = [
    PermissionMode::Default,
    PermissionMode::AcceptEdits,
    Plan,
    PermissionMode::Auto,
    DontAsk,
    BypassPermissions,
];

fn role(root: &Path, header: &str) -> Role {
    put(
        root,
        ".claude/agents/one.md",
        &format!("---\nname: private-name\ndescription: Private description.\n{header}\n---\n"),
    );
    let env = BTreeMap::from([(
        "HOME".into(),
        root.parent().unwrap().join("home").display().to_string(),
    )]);
    let fs = StdFs::new(&env);
    let mut paths = ConfigPaths::from_env(&env, root, &fs);
    paths.managed_dir = None;
    let trust = TrustState::Trusted;
    let (settings, _) = load_settings(&paths, &fs, trust, None);
    let roles = RoleCatalog::new(&paths, &fs, trust, &settings, Arc::new(|_| true));
    roles
        .get("private-name")
        .unwrap_or_else(|| panic!("{:?}", roles.diagnostics()))
        .clone()
}

fn attach(d: &mut SessionDeps, role: &Role, body: &str) {
    let child = d.session.take().unwrap();
    d.session = Some(child.with_task_role(TaskRole::new(role, body.into()).unwrap()));
}

fn worker(work: &Path) -> WorkerLimits {
    WorkerLimits {
        task_dir: work.parent().unwrap().into(),
        never_write: vec![],
        toolchain_dirs: vec![],
    }
}

fn book() -> Arc<EvidenceBook> {
    Arc::new(EvidenceBook::new("t1a1".into(), 1 << 20, 10))
}

fn task(root: &Path, header: &str, names: &[&str]) -> Task {
    with_tools(root, header, names, ToolRegistry::sidekick_default())
}

fn with_tools(root: &Path, header: &str, names: &[&str], tools: ToolRegistry) -> Task {
    let role = role(root, header);
    Task::with(root, names, false, vec![], |d, _| {
        d.tools = tools;
        attach(d, &role, "Private instructions.");
    })
}

async fn run(s: &mut Session, name: &str, input: Value) -> ToolOutput {
    s.call_tool("call", name, &input, &CancellationToken::new())
        .await
        .unwrap()
        .unwrap()
}

fn write(path: &str) -> Value {
    json!({"file_path":path,"content":"written"})
}

const COMMAND: &str = "---\nallowed-tools: Bash(touch *)\n---\n!`touch own`";

fn grant(root: &Path, rules: &str) {
    let text = format!("---\nallowed-tools: {rules}\n---\nGrant.");
    skill(root, "grant", &text);
}

fn denied(out: &ToolOutput, reason: &str) {
    assert!(out.is_error && out.content.contains(reason), "{out:?}");
}

fn left_out(out: &ToolOutput) {
    assert!(out.is_error, "{out:?}");
    assert_eq!(
        out.content,
        "permission denied: the task's role leaves this tool out"
    );
}

#[tokio::test]
async fn the_body_follows_the_brief_and_not_the_prefix() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(root, "links", "Check links.\nBody of links.");
    let mut role = role(root, "skills: links\ntools: Read");
    role.source = root.join(format!("{PRIVATE}.md"));
    let body = format!("/links $ARGUMENTS !`touch expanded` {PRIVATE}");
    let script = vec![vec![text("done".into())]];
    let mut t = Task::with(root, &["links"], false, script, |d, _| {
        attach(d, &role, &body)
    });
    let plain = Task::with(root, &["links"], false, vec![], |_, _| {});
    t.session
        .run("Brief.".into(), CancellationToken::new())
        .await;
    let sent = &t.fake.requests()[0];
    assert_eq!(prefix_bytes(sent), prefix_bytes(&plain.session.request(0)));
    let blocks = &sent.messages[0].content;
    assert_eq!(blocks.len(), 4);
    assert_eq!(blocks[1], text("Brief.".into()));
    let path = root.join("[redacted: PRIVATE].md");
    assert_eq!(
        blocks[2],
        text(format!(
            "<instructions path=\"{}\">\n/links $ARGUMENTS !`touch expanded` [redacted: PRIVATE]\n</instructions>",
            path.display()
        ))
    );
    assert!(matches!(&blocks[3], ContentBlock::Text {text,..} if text.starts_with("<skills>")));
    assert!(!root.join("expanded").exists());
    let s = &t.session;
    let log = s.store.read_log(s.id()).unwrap();
    assert!(!format!("{log:?}").contains(PRIVATE));
    assert!(log.iter().any(|r| matches!(&r.event,
        LogEvent::HistoryMessage { typed: Some(typed), instructions: Some(p), .. }
        if typed == &[1] && p[0].block == 2 && p[0].paths == [path.clone()] && p[0].skill.is_none())));
    let rebuilt = rebuild_requests(&s.store, s.id()).unwrap();
    assert_eq!(rebuilt[0].messages, sent.messages);
}

#[tokio::test]
async fn a_task_without_a_role_sends_the_same_request() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let empty = role(root, "");
    let request = async |with_role| {
        let mut t = Task::with(root, &[], false, vec![vec![text("done".into())]], |d, _| {
            if with_role {
                attach(d, &empty, "");
            }
        });
        t.session
            .run("Brief.".into(), CancellationToken::new())
            .await;
        let mut sent = t.fake.requests().pop().unwrap();
        sent.session_key = None;
        sent
    };
    let plain = request(false).await;
    assert_eq!(plain.messages[0].content.len(), 2);
    assert_eq!(plain.messages[0].content[1], text("Brief.".into()));
    assert_eq!(plain, request(true).await);
}

#[tokio::test]
async fn a_scout_without_a_role_keeps_its_skill_decision() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(root, "look", "Look.");
    let mut t = Task::with(root, &["look"], true, vec![], |d, _| {
        d.tools = ToolRegistry::scout(book());
        d.policy.mode = BypassPermissions;
        d.policy.allow.clear();
    });
    let out = invoke(&mut t.session, "1", json!({"name":"look"})).await;
    assert!(!out.is_error, "{out:?}");
}

fn patches() -> ToolRegistry {
    ToolRegistry::sidekick_for(&ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".into(),
    })
}

#[tokio::test]
async fn a_patch_is_judged_as_the_write_or_edit_it_is() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    for (header, create, edit) in [
        ("permissionMode: default", false, false),
        ("permissionMode: plan", false, false),
        ("tools: Edit", false, true),
        ("tools: Write", true, false),
        ("tools: Edit Write", true, true),
        ("disallowedTools: apply_patch", false, false),
        ("disallowedTools: Edit", true, false),
        ("disallowedTools: Write", false, true),
    ] {
        let s = &mut with_tools(root, header, &[], patches()).session;
        s.policy.mode = BypassPermissions;
        put(root, "old", "old\n");
        let new = json!({"type":"create_file","path":"new","diff":"+new\n"});
        let update = json!({"type":"update_file","path":"old","diff":"@@\n-old\n+updated\n"});
        let delete = json!({"type":"delete_file","path":"old"});
        for (input, works) in [(new, create), (update, edit), (delete, edit)] {
            let out = run(s, "apply_patch", input).await;
            if works {
                assert!(!out.is_error, "{header} {out:?}");
            } else {
                match header {
                    "permissionMode: default" => denied(&out, "unattended"),
                    "permissionMode: plan" => denied(&out, "plan mode"),
                    _ => left_out(&out),
                }
            }
        }
        assert_eq!(root.join("old").exists(), !edit);
        assert_eq!(root.join("new").exists(), create);
        if create {
            fs::remove_file(root.join("new")).unwrap();
        }
    }
    let s = &mut with_tools(root, "tools: Read", &[], patches()).session;
    s.policy.mode = BypassPermissions;
    put(root, "old", "keep");
    let malformed = json!({"type":"delete_file","path":"old","diff":42});
    let out = run(s, "apply_patch", malformed).await;
    assert!(out.is_error, "{out:?}");
    assert_eq!(fs::read_to_string(root.join("old")).unwrap(), "keep");
}

#[tokio::test]
async fn a_skills_allowed_tools_never_bring_back_what_a_role_leaves_out() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    grant(root, "Bash(touch *), Write");
    skill(root, "cmd", COMMAND);
    let s = &mut task(root, "tools: Skill", &["grant", "cmd"]).session;
    let out = invoke(s, "1", json!({"name":"grant"})).await;
    assert!(!out.is_error, "{out:?}");
    left_out(&run(s, "Write", write("file")).await);
    left_out(&run(s, "Bash", json!({"command":"touch direct"})).await);
    let own = invoke(s, "2", json!({"name":"cmd"})).await;
    denied(&own, "task's role");
    for file in ["file", "direct", "own"] {
        assert!(!root.join(file).exists());
    }
}

#[tokio::test]
async fn a_skills_allowed_tools_skip_a_question_in_a_role_but_not_plan() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    grant(root, "Write");
    skill(root, "cmd", COMMAND);
    for mode in ["plan", "dontAsk"] {
        let header = format!(
            "permissionMode: {mode}\ntools: Write Bash\nskills: grant cmd\ndisallowedTools: Read"
        );
        let s = &mut task(root, &header, &["grant", "cmd"]).session;
        let out = invoke(s, "1", json!({"name":"grant"})).await;
        assert!(!out.is_error, "{out:?}");
        let write = run(s, "Write", write("file")).await;
        let own = invoke(s, "2", json!({"name":"cmd"})).await;
        for out in [write, own] {
            assert_eq!(out.is_error, mode == "plan", "{mode} {out:?}");
        }
        for file in ["file", "own"] {
            assert_eq!(root.join(file).exists(), mode != "plan");
        }
    }
}

#[tokio::test]
async fn a_skills_exclusions_hold_in_a_role() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    for tool in ["apply_patch", "Edit", "Read"] {
        skill(
            root,
            "look",
            &format!("---\ndisallowed-tools: {tool}\n---\nLook."),
        );
        let s = &mut with_tools(root, "tools: Edit Skill", &["look"], patches()).session;
        s.policy.mode = BypassPermissions;
        assert!(!invoke(s, "1", json!({"name":"look"})).await.is_error);
        put(root, "old", "old");
        let out = if tool == "Read" {
            invoke(s, "2", json!({"name":"look"})).await
        } else {
            run(s, "apply_patch", json!({"type":"delete_file","path":"old"})).await
        };
        denied(&out, &format!("excludes {tool}"));
        assert!(root.join("old").exists());
    }
}

#[tokio::test]
async fn a_roles_mode_and_an_active_skill_can_each_stop_a_personal_command() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let home = temp.path().join("home");
    skill(&home, "run", "Run:\n!`touch own`");
    skill(root, "block", "---\ndisallowed-tools: Bash\n---\nStop.");
    for (mode, block, reason) in [
        ("default", false, "unattended"),
        ("bypassPermissions", true, "excludes Bash"),
        ("bypassPermissions", false, ""),
    ] {
        let header = format!("permissionMode: {mode}");
        let s = &mut task(root, &header, &["block", "run"]).session;
        s.policy.mode = BypassPermissions;
        if block {
            assert!(!invoke(s, "1", json!({"name":"block"})).await.is_error);
        }
        let out = invoke(s, "2", json!({"name":"run"})).await;
        assert_eq!(out.is_error, !reason.is_empty(), "{out:?}");
        assert!(out.content.contains(reason), "{out:?}");
        assert_eq!(root.join("own").exists(), reason.is_empty());
    }
}

#[tokio::test]
async fn a_roles_tools_grant_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let s = &mut task(root, "tools: Write", &[]).session;
    let out = run(s, "Write", write("file")).await;
    denied(&out, "unattended");
    assert!(!root.join("file").exists());
    s.policy.mode = BypassPermissions;
    left_out(&run(s, "Bash", json!({"command":"touch banned"})).await);
    assert!(!root.join("banned").exists());
    assert!(!run(s, "Write", write("file")).await.is_error);
    assert_eq!(fs::read_to_string(root.join("file")).unwrap(), "written");

    let tools = ToolRegistry::scout_with_git_reads(book(), vec![rule(root, "Bash(pwd)")]);
    let header = "tools: Bash\npermissionMode: bypassPermissions";
    let s = &mut with_tools(root, header, &[], tools).session;
    s.policy.mode = BypassPermissions;
    s.policy.allow.push(rule(root, "GitObjectRead"));
    let pwd = json!({"command":"pwd"});
    let out = run(s, "Bash", pwd.clone()).await;
    assert!(!out.is_error, "{out:?}");
    for tool in ["GitObjectRead", "Bash"] {
        s.policy.deny.push(rule(root, tool));
        let out = run(s, "Bash", pwd.clone()).await;
        denied(&out, tool);
        s.policy.deny.clear();
    }
    s.policy.allow.push(rule(root, "Bash"));
    assert!(
        run(s, "Bash", json!({"command":"touch held"}))
            .await
            .is_error
    );
    assert!(!root.join("held").exists());
}

struct Named(&'static str);

#[async_trait::async_trait]
impl Tool for Named {
    fn name(&self) -> &'static str {
        self.0
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: self.0.into(),
            description: String::new(),
            input_schema: json!({}),
        }
    }

    async fn call(&self, _: Value, _: &ToolCtx) -> ToolOutput {
        ToolOutput::ok("ran")
    }
}

#[tokio::test]
async fn report_and_stored_output_stay_available() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(root, "look", "---\ndisallowed-tools: Report\n---\nLook.");
    for excluded in [false, true] {
        let mut role = role(root, "tools: Read\nskills: look\npermissionMode: plan");
        if excluded {
            role.limits.disallowed.push("ReadStored".into());
        }
        let report = json!({"done":true});
        let script = vec![vec![call("end", "Report", report.clone())]];
        let mut t = Task::with(root, &["look"], false, script, |d, _| {
            d.tools = ToolRegistry::sidekick_default().with(Box::new(Named("Report")));
            d.policy.worker = Some(worker(root));
            attach(d, &role, "");
        });
        let s = &mut t.session;
        assert!(!invoke(s, "1", json!({"name":"look"})).await.is_error);
        let blob = s.store.put_blob(s.lock(), b"stored result").unwrap();
        s.stored().remember(&blob);
        let out = run(s, "ReadStored", json!({"pointer":blob.to_string()})).await;
        if excluded {
            left_out(&out);
        } else {
            assert!(
                !out.is_error && out.content.contains("stored result"),
                "{out:?}"
            );
        }
        let end = s.run("Brief.".into(), CancellationToken::new()).await;
        assert_eq!(end, TurnOutcome::Reported { report });
    }
}

#[tokio::test]
async fn the_stricter_mode_wins_for_every_pair_of_modes() {
    let rank = |d: &Decision| match d {
        Decision::Deny { .. } => 0,
        Decision::Ask { class, .. } => match class {
            AskClass::Person => 1,
            AskClass::Reviewable => 2,
        },
        Decision::Allow => 3,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp).join("work");
    put(root, "sample", "sample");
    for mode in MODES {
        let header = format!("permissionMode: {}", mode.name());
        let s = &mut task(root, &header, &[]).session;
        let mut expected = Vec::new();
        for base in MODES {
            for unattended in [false, true] {
                s.policy.mode = base;
                s.policy.unattended = unattended;
                for (private, tool, input) in [
                    (false, "Read", json!({"file_path":"sample"})),
                    (false, "Write", write("created")),
                    (false, "Bash", json!({"command":"touch created"})),
                    (true, "Write", write("created")),
                    (true, "Write", write("../outside")),
                ] {
                    s.policy.worker = private.then(|| worker(root));
                    let mut other = s.policy.clone();
                    other.mode = mode;
                    let file = root.join(input["file_path"].as_str().unwrap_or("created"));
                    let call = ToolCall {
                        tool,
                        input: &input,
                        cwd: root,
                    };
                    let decision = [evaluate(&s.policy, &call), evaluate(&other, &call)]
                        .into_iter()
                        .min_by_key(rank)
                        .unwrap();
                    let out = run(s, tool, input).await;
                    let allowed = decision == Decision::Allow;
                    assert_eq!(
                        !out.is_error, allowed,
                        "{mode:?} {base:?} {unattended} {tool}: {out:?}"
                    );
                    if tool != "Read" {
                        assert_eq!(file.exists(), allowed);
                        if allowed {
                            fs::remove_file(file).unwrap();
                        }
                    }
                    expected.push(decision);
                }
            }
        }
        let log = s.store.read_log(s.id()).unwrap();
        let actual: Vec<_> = log
            .into_iter()
            .filter_map(|r| match r.event {
                LogEvent::ToolCall { decision, .. } => Some(decision),
                _ => None,
            })
            .collect();
        assert_eq!(actual, expected, "{mode:?}");
    }
    let ask = |class, reason: &str| Decision::Ask {
        class,
        reason: reason.into(),
    };
    let person = ask(AskClass::Person, "first");
    let asks = [
        ask(AskClass::Reviewable, "a"),
        person.clone(),
        ask(AskClass::Person, "second"),
    ];
    assert_eq!(strictest(asks.into_iter()), person);
}

#[tokio::test]
async fn the_overlay_reaches_both_modes_on_the_next_call() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let s = &mut task(root, "permissionMode: default", &[]).session;
    let input = json!({"command":"touch later"});
    assert!(run(s, "Bash", input.clone()).await.is_error);
    s.overlay
        .add_exact("touch later", GrantScope::Task(s.task.unwrap()))
        .unwrap();
    assert!(!run(s, "Bash", input.clone()).await.is_error);
    assert!(root.join("later").exists());
    fs::remove_file(root.join("later")).unwrap();
    let mut base = s.policy.clone();
    base.mode = Plan;
    s.overlay.set_base(Some(base.clone()));
    assert!(run(s, "Bash", input).await.is_error);
    assert!(!root.join("later").exists());
    base.mode = BypassPermissions;
    s.overlay.set_base(Some(base));
    assert!(run(s, "Write", write("no")).await.is_error);
    assert!(!root.join("no").exists());
}

struct Cards(Answer, Mutex<Vec<ApprovalRequest>>);

impl Cards {
    fn capture(s: &mut Session, answer: Answer) -> Arc<Self> {
        s.policy.unattended = false;
        let cards = Arc::new(Self(answer, Mutex::default()));
        s.approver = cards.clone();
        cards
    }
}

#[async_trait::async_trait]
impl Approver for Cards {
    async fn ask(&self, req: ApprovalRequest) -> Answered {
        guard(&self.1).push(req);
        Answered {
            answer: self.0.clone(),
            source: AnswerSource::User,
        }
    }
}

#[tokio::test]
async fn a_grant_can_help_only_the_role_and_still_reach_the_session() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let s = &mut task(root, "permissionMode: default", &[]).session;
    s.policy.mode = BypassPermissions;
    let cards = Cards::capture(
        s,
        Answer::YesRule {
            scope: GrantScope::Session,
        },
    );
    let input = json!({"command":"touch first && touch second"});
    for _ in 0..2 {
        assert!(!run(s, "Bash", input.clone()).await.is_error);
    }
    let asks = guard(&cards.1);
    assert_eq!(asks.len(), 1);
    let req = &asks[0];
    assert_eq!(
        req.reason,
        "`touch first` is not read-only and no allow rule matches it"
    );
    assert_eq!(req.details.cause, crate::ApprovalCause::Uncovered);
    assert_eq!(s.overlay.grants().len(), 2);
    assert_eq!(req.details.coverage, crate::ApprovalCoverage::Unnamed);
}

#[tokio::test]
async fn an_outside_write_that_still_asks_in_the_role_has_no_lasting_yes() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let s = &mut task(root, "permissionMode: default", &[]).session;
    s.policy.mode = BypassPermissions;
    let cards = Cards::capture(s, Answer::No { comment: None });
    let line = "cp src ../outside";
    let input = json!({"command":line});
    let call = ToolCall {
        tool: "Bash",
        input: &input,
        cwd: root,
    };
    assert_eq!(evaluate(&s.policy, &call), Decision::Allow);
    let trial = PolicyOverlay::new();
    trial.add_exact(line, GrantScope::Session).unwrap();
    assert!(matches!(
        s.decide(&trial.apply(&s.policy, None), "Bash", call),
        Decision::Ask { .. }
    ));
    assert!(run(s, "Bash", input).await.is_error);
    let asks = guard(&cards.1);
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].details.coverage, crate::ApprovalCoverage::None);
}

#[tokio::test]
async fn a_role_that_still_asks_about_a_protected_write_never_gets_a_false_promise() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let s = &mut task(root, "permissionMode: default", &[]).session;
    s.policy.mode = BypassPermissions;
    let cards = Cards::capture(s, Answer::No { comment: None });
    let protected = "cp src .git/config";
    for line in [protected.to_owned(), format!("{protected} && touch marker")] {
        assert!(run(s, "Bash", json!({"command":line})).await.is_error);
    }
    let asks = guard(&cards.1);
    assert_eq!(asks.len(), 2);
    for req in asks.iter() {
        assert!(req.reason.contains("protected path"), "{}", req.reason);
        assert_eq!(req.details.explanation(&req.reason), req.reason);
    }
    assert_eq!(asks[0].details.coverage, crate::ApprovalCoverage::None);
    assert_eq!(asks[1].details.coverage, crate::ApprovalCoverage::Unnamed);
    assert!(s.overlay.grants().is_empty());
}

#[tokio::test]
async fn a_widened_grant_names_parts_only_when_the_session_and_role_agree() {
    use crate::ApprovalCoverage;
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    for mode in ["bypassPermissions", "auto"] {
        let s = &mut task(root, &format!("permissionMode: {mode}"), &[]).session;
        s.policy.ask.push(rule(root, "Bash(touch guarded)"));
        let cards = Cards::capture(
            s,
            Answer::YesRule {
                scope: GrantScope::Session,
            },
        );
        let input = json!({"command":"touch guarded && mkdir -p marker"});
        assert!(!run(s, "Bash", input).await.is_error);
        // A session grant reaches the lead without the role's mode.
        let lead = s.overlay.apply(&s.policy, None);
        let repeat = |text: &str| {
            evaluate(
                &lead,
                &ToolCall {
                    tool: "Bash",
                    input: &json!({"command":text}),
                    cwd: root,
                },
            )
        };
        assert_eq!(repeat("mkdir -p marker"), Decision::Allow);
        assert!(matches!(repeat("touch guarded"), Decision::Ask { .. }));
        let asks = guard(&cards.1);
        assert_eq!(asks.len(), 1);
        let expected = if mode == "auto" {
            ApprovalCoverage::Partial {
                covered: vec!["mkdir".into()],
                still_ask: vec!["touch".into()],
            }
        } else {
            ApprovalCoverage::Unnamed
        };
        assert_eq!(asks[0].details.coverage, expected);
    }
}

#[tokio::test]
async fn a_quoted_separator_keeps_a_partial_role_grant_only_if_a_question_stops() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let s = &mut task(root, "permissionMode: default", &[]).session;
    s.policy.mode = BypassPermissions;
    let cards = Cards::capture(s, Answer::No { comment: None });
    for separator in [" && ", "; "] {
        for tail in ["cp src ../outside", "touch marker"] {
            let line = ["grep -E 'a|b' README.md", "git push origin main", tail].join(separator);
            assert!(run(s, "Bash", json!({"command":line})).await.is_error);
        }
    }
    let asks = guard(&cards.1);
    assert_eq!(asks.len(), 4);
    for [outside, useful] in asks.as_chunks::<2>().0 {
        assert_eq!(outside.details.coverage, crate::ApprovalCoverage::None);
        assert_eq!(useful.details.coverage, crate::ApprovalCoverage::Unnamed);
    }
}

#[tokio::test]
async fn a_skills_bash_card_checks_the_role_mode_too() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(
        &temp.path().join("home"),
        "build",
        "!`touch one && touch two`",
    );
    let s = &mut task(root, "permissionMode: default", &["build"]).session;
    s.policy.mode = BypassPermissions;
    let cards = Cards::capture(s, Answer::No { comment: None });
    assert!(invoke(s, "1", json!({"name":"build"})).await.is_error);
    let asks = guard(&cards.1);
    assert_eq!(asks.len(), 1);
    let req = &asks[0];
    assert_eq!(req.tool, "Bash");
    assert!(req.details.skill.is_some());
    assert_eq!(req.details.coverage, crate::ApprovalCoverage::Unnamed);
}

#[derive(Default)]
struct Yes(Mutex<Vec<ApprovalRequest>>);

#[async_trait::async_trait]
impl Approver for Yes {
    async fn ask(&self, req: ApprovalRequest) -> Answered {
        guard(&self.0).push(req);
        Answered {
            answer: Answer::Yes,
            source: AnswerSource::User,
        }
    }
}

#[tokio::test]
async fn a_project_approval_cannot_promise_other_tasks_this_roles_mode() {
    for (header, lasts) in [("", true), ("permissionMode: default", false)] {
        let temp = tempfile::tempdir().unwrap();
        let root = &repo(&temp);
        skill(root, "notes", "Run:\n!`pwd`");
        let s = &mut task(root, header, &["notes"]).session;
        s.policy.unattended = false;
        let yes = Arc::new(Yes::default());
        s.approver = yes.clone();
        let out = invoke(s, "1", json!({"name":"notes"})).await;
        assert!(!out.is_error, "{out:?}");
        let asks = guard(&yes.0);
        assert_eq!(asks.len(), 1);
        let skill = asks[0].details.skill.as_ref().unwrap();
        assert!(skill.project);
        assert_eq!(skill.lasts, lasts, "{header}");
    }
}

#[tokio::test]
async fn a_roles_mode_covers_skills_their_commands_and_searches() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(root, "read", "---\nallowed-tools: Bash(pwd)\n---\n!`pwd`");
    skill(root, "project", "Run:\n!`touch project`");
    let s = &mut task(root, "permissionMode: plan", &["read"]).session;
    s.policy.mode = BypassPermissions;
    s.policy.allow.clear();
    let load = json!({"name":"read"});
    let out = invoke(s, "1", load.clone()).await;
    denied(&out, "no allow rule covers Skill");
    s.policy.allow.push(rule(root, "Skill"));
    let out = invoke(s, "2", load.clone()).await;
    denied(&out, "plan mode");

    let s = &mut task(root, "permissionMode: dontAsk", &["project", "read"]).session;
    s.policy.unattended = false;
    s.policy.allow.push(rule(root, "Bash"));
    let yes = Arc::new(Yes::default());
    s.approver = yes.clone();
    let out = invoke(s, "1", json!({"name":"project"})).await;
    denied(&out, "approval first");
    assert!(!root.join("project").exists());
    s.policy.ask.push(rule(root, "Read"));
    let out = invoke(s, "2", load).await;
    denied(&out, "dontAsk");
    assert!(guard(&yes.0).is_empty());

    for mode in MODES {
        check_searches(root, Some(mode), Some(book())).await;
    }
}

#[tokio::test]
async fn private_searches_filter_each_file_only_with_a_role_mode() {
    let temp = tempfile::tempdir().unwrap();
    let work = repo(&temp).join("work");
    for mode in [None, Some(DontAsk), Some(PermissionMode::Default)] {
        check_searches(&work, mode, None).await;
    }
}

async fn search_results(s: &mut Session, dir: &Path, names: &[&str]) {
    let expected: Vec<_> = names.iter().map(|name| dir.join(name)).collect();
    for (tool, pattern) in [("Glob", "**/*"), ("Grep", "match")] {
        let out = run(s, tool, json!({"path":dir,"pattern":pattern})).await;
        assert!(!out.is_error, "{out:?}");
        let mut paths: Vec<_> = out.content.lines().map(PathBuf::from).collect();
        paths.sort();
        assert_eq!(paths, expected, "{tool}");
    }
}

#[tokio::test]
async fn approving_a_search_outside_the_task_still_checks_each_file() {
    let temp = tempfile::tempdir().unwrap();
    let work = repo(&temp).join("work");
    let outside = temp.path().canonicalize().unwrap().join("outside");
    let all = ["blocked", "hidden", "notes"];
    for name in all {
        put(&outside, name, "match\n");
    }
    let s = &mut task(&work, "permissionMode: default", &[]).session;
    let mut limits = worker(&work);
    limits.never_write.push(outside.clone());
    s.policy.worker = Some(limits);
    s.policy.unattended = false;
    s.policy.allow.clear();
    let yes = Arc::new(Yes::default());
    s.approver = yes.clone();

    search_results(s, &outside, &all).await;
    s.policy
        .deny
        .push(rule(&work, "Read(../../outside/blocked)"));
    s.policy.ask.push(rule(&work, "Read(../../outside/hidden)"));
    search_results(s, &outside, &["notes"]).await;
    assert_eq!(guard(&yes.0).len(), 4);
    s.policy.ask.insert(0, rule(&work, "Read"));
    search_results(s, &outside, &["notes"]).await;
    s.policy.ask.clear();
    s.policy.deny = vec![rule(&work, "Read(./unrelated)")];
    search_results(s, &outside, &all).await;
    assert_eq!(guard(&yes.0).len(), 8);
}

#[tokio::test]
async fn a_toolchain_secret_still_requires_approval_of_the_walk() {
    let temp = tempfile::tempdir().unwrap();
    let work = repo(&temp).join("work");
    let cache = temp.path().canonicalize().unwrap().join("cache");
    put(&cache, "notes", "match\n");
    let s = &mut task(&work, "permissionMode: default", &[]).session;
    let mut limits = worker(&work);
    limits.toolchain_dirs.push(cache.clone());
    s.policy.worker = Some(limits);
    s.policy.unattended = false;
    s.policy.ask.push(rule(&work, "Read(./unrelated)"));
    let yes = Arc::new(Yes::default());
    s.approver = yes.clone();
    search_results(s, &cache, &["notes"]).await;
    assert!(guard(&yes.0).is_empty());
    put(&cache, ".env", "match\n");
    search_results(s, &cache, &["notes"]).await;
    assert_eq!(guard(&yes.0).len(), 2);
}

#[tokio::test]
async fn a_private_search_follows_no_links_out_of_the_task_with_or_without_a_role() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let work = repo(&temp).join("work");
    let src = work.join("src");
    let outside = temp.path().join("outside");
    put(&src, "local", "match\n");
    put(&outside, "notes", "match\n");
    symlink(&outside, src.join("dir")).unwrap();
    symlink(outside.join("notes"), src.join("file")).unwrap();
    let mut plain = Task::with(&work, &[], false, vec![], |_, _| {});
    let mut role = task(&work, "permissionMode: default", &[]);
    for s in [&mut plain.session, &mut role.session] {
        s.policy.worker = Some(worker(&work));
        s.policy.deny.push(rule(&work, "Read(./unrelated)"));
        search_results(s, &src, &["local"]).await;
        let out = run(s, "Glob", json!({"path":"src/dir","pattern":"*"})).await;
        denied(&out, "outside the task directory");
    }
}

async fn check_searches(
    root: &Path,
    mode: Option<PermissionMode>,
    scout: Option<Arc<EvidenceBook>>,
) {
    for name in ["visible", "blocked", "hidden"] {
        put(root, &format!("src/{name}"), "match\n");
    }
    let mut header = "tools: Grep Glob".to_owned();
    if let Some(mode) = mode {
        header.push_str(&format!("\npermissionMode: {}", mode.name()));
    }
    let tools = scout
        .clone()
        .map_or_else(ToolRegistry::sidekick_default, ToolRegistry::scout);
    let s = &mut with_tools(root, &header, &[], tools).session;
    if scout.is_none() {
        s.policy.worker = Some(worker(root));
        // Every private call must clear stale takeover roots.
        s.ctx.set_takeover_roots(vec![root.into()]);
    }
    s.policy.mode = BypassPermissions;
    s.policy.unattended = false;
    s.policy.ask.push(rule(root, "Read(./src/hidden)"));
    s.policy.deny.push(rule(root, "Read(./src/blocked)"));
    let mut other = s.policy.clone();
    other.mode = mode.unwrap_or(other.mode);
    // Approve the root for this walk only. Child-only rules must still hold.
    s.policy.ask.insert(0, rule(root, "Read"));
    s.approver = Arc::new(Yes::default());
    if mode == Some(DontAsk) {
        let out = run(s, "Glob", json!({"path":"src","pattern":"*"})).await;
        denied(&out, "dontAsk");
        s.policy.ask.remove(0);
    }
    for (tool, pattern, id) in [("Glob", "*", "t1a1e1"), ("Grep", "match", "t1a1e2")] {
        let input = json!({"path":"src","pattern":pattern});
        let out = run(s, tool, input.clone()).await;
        assert!(!out.is_error && !s.ctx.takes_over(tool, &input), "{out:?}");
        let result = scout.as_ref().map_or(out.content, |b| b.text(id).unwrap());
        assert!(result.contains("/visible"), "{result}");
        for name in ["visible", "blocked", "hidden"] {
            let input = json!({"path":root.join("src").join(name)});
            let read = ToolCall {
                tool,
                input: &input,
                cwd: root,
            };
            let shown = mode.is_none() || evaluate(&other, &read) == Decision::Allow;
            assert_eq!(
                result.contains(&format!("/{name}")),
                shown,
                "{mode:?} {tool}: {result}"
            );
        }
    }
}

struct CountSettings(StdFs, AtomicU64);

impl ReadFs for CountSettings {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        if path.ends_with(".fusor/settings.json") {
            self.1.fetch_add(1, Ordering::Relaxed);
        }
        self.0.read(path)
    }
    fn exists(&self, path: &Path) -> bool {
        self.0.exists(path)
    }
    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        self.0.read_dir(path)
    }
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        self.0.canonicalize(path)
    }
    fn read_link(&self, path: &Path) -> io::Result<Option<PathBuf>> {
        self.0.read_link(path)
    }
}

#[tokio::test]
async fn a_call_takes_the_active_rules_once() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    put(temp.path(), "home/.fusor/settings.json", "{}");
    grant(root, "Skill");
    skill(root, "look", "Look.");
    let fs = Arc::new(CountSettings(
        StdFs::new(&BTreeMap::new()),
        AtomicU64::new(0),
    ));
    let mut t = Task::with(root, &["grant", "look"], true, vec![], |d, _| {
        d.tools = ToolRegistry::scout(book());
        let child = d.session.as_mut().unwrap();
        child.task_skills.as_mut().unwrap().fs = fs.clone();
    });
    let s = &mut t.session;
    let reads = || fs.1.swap(0, Ordering::Relaxed);
    reads();
    assert!(!invoke(s, "1", json!({"name":"grant"})).await.is_error);
    // Both invocations check the named skill before and after the decision.
    let baseline = reads();
    s.policy.allow.clear();
    assert!(!invoke(s, "2", json!({"name":"look"})).await.is_error);
    let named = reads();
    s.policy.unattended = false;
    s.policy
        .ask
        .extend([rule(root, "Read"), rule(root, "Read(./hidden)")]);
    s.approver = Arc::new(Yes::default());
    let out = run(s, "Glob", json!({"pattern":"*"})).await;
    assert!(!out.is_error, "{out:?}");
    assert_eq!((named, reads()), (baseline + 1, 1));
}

#[tokio::test]
async fn a_skills_question_offers_only_what_the_role_leaves_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let plain = ToolRegistry::sidekick_default;
    let both = "Bash(touch *), Edit";
    let no_patch = "disallowedTools: apply_patch";
    for (header, tools, rules, offer) in [
        ("tools: Skill Bash", plain(), both, Some("touch")),
        ("disallowedTools: Bash", plain(), both, Some("edit files")),
        (no_patch, patches(), both, Some("touch")),
        ("permissionMode: plan", plain(), both, None),
        ("tools: Skill Write", plain(), "Edit", Some("write files")),
        ("tools: Skill Write", patches(), "Edit(x)", Some("write x")),
        ("tools: Skill Glob", plain(), "Read", Some("read files")),
        ("tools: Skill Grep", plain(), "Read(x)", Some("read x")),
    ] {
        grant(root, rules);
        let s = &mut with_tools(root, header, &["grant"], tools).session;
        s.policy.unattended = false;
        s.policy.allow.clear();
        let yes = Arc::new(Yes::default());
        s.approver = yes.clone();
        let (tx, mut live) = mpsc::unbounded_channel();
        s.live = Some(tx);
        let out = invoke(s, "1", json!({"name":"grant"})).await;
        assert!(!out.is_error, "{out:?}");
        if rules == "Edit" {
            assert!(!run(s, "Write", write("granted")).await.is_error);
            assert!(root.join("granted").exists());
        }
        let asks = guard(&yes.0);
        assert_eq!(asks.len(), 1);
        let reason = &asks[0].reason;
        assert_eq!(
            reason
                .split_once("Yes also allows, without asking: ")
                .map(|(_, what)| what),
            offer,
            "{reason}"
        );
        s.show_active();
        let told = std::iter::from_fn(|| live.try_recv().ok()).find_map(|event| match event {
            LiveEvent::SkillActive { tools, .. } => Some(tools),
            _ => None,
        });
        assert_eq!(told.as_deref(), offer);
    }
}

#[tokio::test]
async fn a_role_cannot_delegate() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let tools = LEAD_TOOLS
        .into_iter()
        .fold(ToolRegistry::sidekick_default(), |tools, name| {
            tools.with(Box::new(Named(name)))
        });
    let mut t = with_tools(root, "", &[], tools);
    for mode in MODES {
        t.session.policy.mode = mode;
        for name in LEAD_TOOLS.into_iter().chain(["MadeUp", "Skill"]) {
            left_out(&run(&mut t.session, name, json!({})).await);
        }
    }
    skill(root, "look", "Look.");
    for header in ["tools: Read", "skills: look\ndisallowedTools: Skill"] {
        let mut t = task(root, header, &["look"]);
        for name in ["look", "missing"] {
            left_out(&invoke(&mut t.session, name, json!({"name":name})).await);
        }
    }
}

#[test]
fn an_unknown_role_mode_is_an_error() {
    let temp = tempfile::tempdir().unwrap();
    let mut role = role(&repo(&temp), "");
    role.mode = Some("unknown");
    assert!(TaskRole::new(&role, String::new()).is_err());
}

#[tokio::test]
async fn the_turn_limit_ends_the_session() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    for (limit, turns, count, report) in [
        (None, 1, 1, false),
        (Some(3), 1, 1, false),
        (Some(1), 3, 1, false),
        (None, 2, 2, false),
        (None, 2, 2, true),
    ] {
        let role = role(root, &format!("maxTurns: {turns}\npermissionMode: default"));
        let second = if report {
            call("2", "Report", json!({}))
        } else {
            call("2", "Read", json!({"file_path":"done"}))
        };
        let script = vec![
            vec![call("1", "Write", write("done"))],
            vec![second],
            vec![text("again".into())],
        ];
        let mut t = Task::with(root, &[], false, script, |d, cfg| {
            cfg.max_turns = limit;
            d.policy.mode = BypassPermissions;
            d.policy.allow.push(rule(root, "Write"));
            d.tools = ToolRegistry::sidekick_default().with(Box::new(Named("Report")));
            attach(d, &role, "");
        });
        let end = t
            .session
            .run("Brief.".into(), CancellationToken::new())
            .await;
        let expected = if report {
            TurnOutcome::Reported { report: json!({}) }
        } else {
            TurnOutcome::MaxTurns
        };
        assert_eq!(end, expected);
        assert_eq!(t.fake.requests().len(), count);
        assert!(root.join("done").exists());
        fs::remove_file(root.join("done")).unwrap();
    }
}

#[tokio::test]
async fn the_card_keeps_the_full_scrubbed_offer_for_the_role() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    // Five commands would be shortened in the notice after a yes.
    grant(
        root,
        "Bash(make build), Bash(make lint), Bash(make test), \
        Bash(touch ${CLAUDE_PROJECT_DIR}/private), Bash(make clean), Edit(result), Read(hidden)",
    );
    let s = &mut task(root, "tools: Skill Bash Write", &["grant"]).session;
    // Only the expanded rule holds a secret. Unsafe headers never reach the question.
    s.scanner
        .learn("PRIVATE", &root.join("private").to_string_lossy());
    s.policy.unattended = false;
    s.policy.allow.clear();
    let yes = Arc::new(Yes::default());
    s.approver = yes.clone();
    let out = invoke(s, "1", json!({"name":"grant"})).await;
    assert!(!out.is_error, "{out:?}");
    let asks = guard(&yes.0);
    assert_eq!(asks.len(), 1);
    let req = &asks[0];
    let why = req.details.explanation(&req.reason);
    assert_eq!(why, req.reason);
    let offer = "Yes also allows, without asking: make build, make lint, make test, \
                 touch [redacted: PRIVATE], make clean, write result";
    assert!(why.ends_with(offer), "{why}");
}
