use super::*;
use crate::{FakeProvider, ScriptedTurn, rebuild_requests};
use fusor_config::{ConfigPaths, RuleOrigin, Scope, TrustState, load_settings};
use fusor_policy::{PermissionMode, parse_rule};
use serde_json::json;
use std::fs;

pub(super) const PRIVATE: &str = "fixture-very-private-1234";

pub(super) fn put(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

pub(super) fn skill(root: &Path, name: &str, text: &str) {
    put(root, &format!(".claude/skills/{name}/SKILL.md"), text);
}

pub(super) fn rule(root: &Path, text: &str) -> fusor_policy::Rule {
    parse_rule(
        text,
        RuleOrigin {
            scope: Scope::FusorUser,
            base_dir: root.into(),
        },
    )
    .unwrap()
}

pub(super) fn setup(
    root: &Path,
    resume: Option<SessionId>,
    trust: TrustState,
) -> (SessionDeps, LeadConfig) {
    setup_at(root, root, resume, trust)
}

fn setup_at(
    root: &Path,
    cwd: &Path,
    resume: Option<SessionId>,
    trust: TrustState,
) -> (SessionDeps, LeadConfig) {
    let (mut d, cfg) = fixture(root);
    d.cwd = cwd.into();
    let env = BTreeMap::from([(
        "HOME".into(),
        root.parent().unwrap().join("home").display().to_string(),
    )]);
    let fs = StdFs::new(&env);
    let mut paths = ConfigPaths::from_env(&env, cwd, &fs);
    paths.managed_dir = None;
    let (settings, _) = load_settings(&paths, &fs, trust, None);
    let catalog =
        fusor_config::skills::SkillCatalog::new(&paths, &fs, trust, &settings, Arc::new(|_| true));
    d.policy = Policy::new(
        PermissionMode::Default,
        true,
        root,
        &paths.home,
        &paths.fusor_dir,
    );
    d.policy.allow.push(rule(root, "Skill"));
    d.scanner = Some(Arc::new(Scanner::new(
        fusor_secrets::KnownSecrets::from_env(&env, &[("PRIVATE", PRIVATE)]),
    )));
    let lead = match resume {
        Some(id) => CreatedSession::reopen(&d.store, &id).unwrap(),
        None => CreatedSession::lead(
            &d.store,
            cfg.meta(cwd, root, true, d.clock.utc_now(), AgentRole::Lead, None),
        )
        .unwrap(),
    };
    d.session = Some(lead.with_skills(catalog));
    (d, cfg)
}

pub(super) fn call(id: &str, name: &str, input: Value) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
        extra: Map::new(),
    }
}

pub(super) fn reply(content: Vec<ContentBlock>) -> Result<ScriptedTurn, ProviderError> {
    let stop = if content
        .iter()
        .any(|b| matches!(b, ContentBlock::ToolUse { .. }))
    {
        StopReason::ToolUse
    } else {
        StopReason::EndTurn
    };
    Ok(ScriptedTurn {
        message: Message {
            role: Role::Assistant,
            content,
        },
        usage: Usage {
            input: 900,
            output: 10,
            ..Usage::default()
        },
        stop,
    })
}

pub(super) async fn invoke(s: &mut Session, id: &str, input: Value) -> ToolOutput {
    s.call_tool(id, "Skill", &input, &CancellationToken::new())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn on_demand_only_and_every_request_keeps_the_launch_prefix() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(
        root,
        "release",
        &format!(
            "---\ndescription: Draft notes {PRIVATE}. More info.\n---\nOnly-on-use $ARGUMENTS {PRIVATE}"
        ),
    );
    put(
        root,
        ".claude/skills/release/references/page.md",
        &format!("Asset-only {PRIVATE}"),
    );
    let (mut d, cfg) = setup(root, None, TrustState::Trusted);
    let fake = Arc::new(FakeProvider::new(vec![
        reply(vec![call("q", "Skill", json!({"query":"Draft"}))]),
        reply(vec![call(
            "use",
            "Skill",
            json!({"name":"release","arguments":"Friday"}),
        )]),
        reply(vec![call(
            "asset",
            "Skill",
            json!({"name":"release","file":"references/page.md"}),
        )]),
        reply(vec![text("finished".into())]),
        reply(vec![text("summary".into())]),
    ]));
    d.provider = fake.clone();
    let mut s = Session::new(d, cfg).unwrap();
    let initial = prefix_bytes(&s.request(0));
    assert!(s.system.last().unwrap().text.contains("Draft notes"));
    assert!(!s.system.last().unwrap().text.contains("More info"));
    skill(root, "new", "Newly installed.\nNew body");
    assert!(
        !invoke(&mut s, "late", json!({"query":"new"}))
            .await
            .content
            .contains("Newly installed")
    );
    s.extensions().unwrap().refresh();
    assert!(matches!(
        s.run("start".into(), CancellationToken::new()).await,
        TurnOutcome::Completed { .. }
    ));
    fake.assert_tool_pairing();
    let requests = fake.requests();
    assert_eq!(requests.len(), 4);
    for (i, request) in requests.iter().enumerate() {
        assert_eq!(prefix_bytes(request), initial);
        let sent = format!("{request:?}");
        assert!(!sent.contains(PRIVATE));
        assert!(sent.contains("Newly installed"));
        assert_eq!(
            sent.matches("Only-on-use Friday").count(),
            usize::from(i >= 2)
        );
        assert_eq!(sent.matches("Asset-only").count(), usize::from(i >= 3));
    }
    let log = s.store.read_log(s.id()).unwrap();
    assert!(!format!("{log:?}").contains(PRIVATE));
    assert!(log.iter().any(|r|matches!(&r.event,LogEvent::ToolResult{id,content,is_error:false,..} if id=="use" && content=="release")));
    let n = s.history.len() - 1;
    s.arm(&CancellationToken::new());
    let Preparation::Ready(prepared) = s
        .prepare(CompactionReason::Overflow, n, true)
        .await
        .unwrap()
    else {
        panic!("expected summary")
    };
    assert_eq!(s.install(prepared, None).unwrap(), Compacted::Accepted);
    assert_eq!(prefix_bytes(&s.request(0)), initial);
    assert_eq!(
        format!("{:?}", s.history)
            .matches("Only-on-use Friday")
            .count(),
        1
    );
    let id = *s.id();
    drop(s);
    skill(root, "extra", "Another install");
    skill(root, "release", "---\ndescription: changed\n---\n!`never`");
    let (d, cfg) = setup(root, Some(id), TrustState::Trusted);
    let mut s = Session::resume(d, cfg).unwrap();
    assert_eq!(prefix_bytes(&s.request(0)), initial);
    assert!(
        !invoke(&mut s, "q2", json!({"query":"extra"}))
            .await
            .content
            .contains("Another install")
    );
    let invocation = invocation_ids(&s).pop().unwrap();
    let saved = invoke(&mut s, "saved", json!({"invocation_id":invocation})).await;
    assert!(saved.content.contains("Only-on-use Friday"), "{saved:?}");
    assert!(!saved.content.contains("never"));
    assert!(
        rebuild_requests(&s.store, &id)
            .unwrap()
            .iter()
            .all(|r| prefix_bytes(r) == initial)
    );
}

#[tokio::test]
async fn restrictions_are_immediate_and_intersect_in_one_reply() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(root, "one", "---\nallowed-tools: Read Skill\n---\nFirst.");
    skill(root, "two", "---\ndisallowed-tools: Read\n---\nSecond.");
    put(root, "example", "public");
    let (d, cfg) = setup(root, None, TrustState::Trusted);
    let mut s = Session::new(d, cfg).unwrap();
    let requests = Message {
        role: Role::Assistant,
        content: vec![
            call("1", "Skill", json!({"name":"one"})),
            call("2", "Skill", json!({"name":"two"})),
            call("3", "Read", json!({"file_path":"example"})),
            call("4", "Bash", json!({"command":"pwd"})),
        ],
    };
    s.answer_tools(&requests, false, &CancellationToken::new())
        .await
        .unwrap();
    for (i, result) in s.outbox.iter().enumerate() {
        assert!(
            matches!(result,ContentBlock::ToolResult{is_error,..} if *is_error==(i>=2)),
            "{result:?}"
        );
    }
    assert_eq!(s.outbox.len(), 4);
}

#[tokio::test]
async fn permissions_and_visibility_gate_each_file_and_exact_invocation() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(
        root,
        "manual",
        "---\ndisable-model-invocation: true\n---\nNo dispatch.",
    );
    skill(root, "example", "---\ndescription: Example.\n---\nText");
    skill(
        root,
        "unsafe",
        "---\ndescription: Never run.\n---\n!`touch marker`",
    );
    put(
        root,
        ".claude/skills/example/references/secret.md",
        "should stay private",
    );
    let (d, cfg) = setup(root, None, TrustState::Trusted);
    let mut s = Session::new(d, cfg).unwrap();
    assert!(invoke(&mut s, "a", json!({"name":"manual"})).await.is_error);
    let shell = invoke(&mut s, "b", json!({"name":"unsafe"})).await;
    assert!(shell.is_error && shell.content.contains("permission denied"));
    assert!(!root.join("marker").exists());
    s.policy.deny.push(rule(root, "Read(**/secret.md)"));
    for bad in ["references/secret.md", "../unsafe/SKILL.md", "/etc/passwd"] {
        let out = invoke(&mut s, "c", json!({"name":"example","file":bad})).await;
        assert!(
            out.is_error && !out.content.contains("should stay private"),
            "{out:?}"
        );
    }
    s.policy.deny.push(rule(root, "Read(**/SKILL.md)"));
    assert!(
        invoke(&mut s, "d", json!({"name":"example"}))
            .await
            .is_error
    );
    s.policy.deny.clear();
    s.policy.allow = vec![rule(root, "Skill(example)")];
    assert!(
        invoke(&mut s, "e", json!({"name":"example"}))
            .await
            .is_error
    );
    s.policy.allow.push(rule(root, "Skill"));
    s.policy.deny.push(rule(root, "Skill(other)"));
    assert!(
        invoke(&mut s, "f", json!({"name":"example"}))
            .await
            .is_error
    );
    // Forms with a colon hold for the lead's own call too.
    for text in ["Skill(example:*)", "Skill(skill:example)"] {
        s.policy.deny = vec![rule(root, text)];
        let out = invoke(&mut s, text, json!({"name":"example"})).await;
        assert!(out.is_error, "{text}");
    }
    s.policy.deny.clear();
    assert!(
        !invoke(&mut s, "g", json!({"name":"example"}))
            .await
            .is_error
    );
    put(
        temp.path(),
        "home/.fusor/settings.json",
        r#"{"skills":{"example":{"enabled":false}}}"#,
    );
    assert!(
        invoke(&mut s, "h", json!({"name":"example"}))
            .await
            .is_error
    );
    assert!(
        !invoke(&mut s, "i", json!({"query":"example"}))
            .await
            .content
            .contains("Example.")
    );
}

#[tokio::test]
async fn a_skill_call_cannot_put_secret_arguments_in_history_or_the_log() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(
        root,
        "demo",
        "---\ndescription: Test arguments.\n---\nOriginal $ARGUMENTS",
    );
    let (mut deps, cfg) = setup(root, None, TrustState::Trusted);
    let fake = Arc::new(FakeProvider::new(vec![
        reply(vec![call(
            "dispatch",
            "Skill",
            json!({"name":"demo","arguments":PRIVATE}),
        )]),
        reply(vec![text("finished".into())]),
    ]));
    deps.provider = fake.clone();
    let mut s = Session::new(deps, cfg).unwrap();
    s.run("start".into(), CancellationToken::new()).await;
    assert_eq!(fake.requests().len(), 2);
    assert!(!format!("{:?}", fake.requests()).contains(PRIVATE));
    assert!(!format!("{:?}", s.store.read_log(s.id()).unwrap()).contains(PRIVATE));
    assert_eq!(rebuild_requests(&s.store, s.id()).unwrap(), fake.requests());
}

#[tokio::test]
async fn read_reaches_nested_skills_before_the_next_call_even_in_one_batch() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    put(
        root,
        "pkg/.claude/skills/nested/SKILL.md",
        "---\ndescription: Nested notes.\npaths: ['*.rs']\n---\nKeep out of search.",
    );
    put(root, "pkg/lib.rs", "file");
    let (d, cfg) = setup(root, None, TrustState::Trusted);
    let mut s = Session::new(d, cfg).unwrap();
    let prefix = prefix_bytes(&s.request(0));
    assert!(
        !invoke(&mut s, "before", json!({"query":"nested"}))
            .await
            .content
            .contains("Nested notes")
    );
    let batch = Message {
        role: Role::Assistant,
        content: vec![
            call("read", "Read", json!({"file_path":"pkg/lib.rs"})),
            call("after", "Skill", json!({"query":"nested"})),
        ],
    };
    s.answer_tools(&batch, false, &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        matches!(&s.outbox[1],ContentBlock::ToolResult{content,is_error:false,..} if content.contains("Nested notes.")),
        "{:?}",
        s.outbox
    );
    s.flush().unwrap();
    assert_eq!(prefix_bytes(&s.request(0)), prefix);
    let sent = format!("{:?}", s.history);
    assert!(sent.contains("skill_changes"));
    assert!(!sent.contains("Keep out of search"));
}

#[tokio::test]
async fn resume_restores_launch_discovery_without_selecting_the_old_subtree() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    fs::create_dir_all(root.join(".git")).unwrap();
    let pkg = root.join("pkg");
    skill(&pkg, "nested", "Nested notes.");
    let src = pkg.join("src");
    put(&src, "lib.rs", "file");
    let (d, cfg) = setup_at(root, &src, None, TrustState::Trusted);
    let mut s = Session::new(d, cfg).unwrap();
    assert!(s.system.last().unwrap().text.contains("Nested notes."));
    s.push_history(msg(Role::User, "start"), &[0], vec![])
        .unwrap();
    let id = *s.id();
    drop(s);

    // There was no pin at all in src, but it was already visited at launch.
    skill(&src, "late", "New install.");
    let (d, cfg) = setup(root, Some(id), TrustState::Trusted);
    let mut s = Session::resume(d, cfg).unwrap();
    assert!(
        !invoke(&mut s, "root", json!({"query":"nested"}))
            .await
            .content
            .contains("Nested notes.")
    );
    let batch = Message {
        role: Role::Assistant,
        content: vec![
            call("read", "Read", json!({"file_path":"pkg/src/lib.rs"})),
            call("search", "Skill", json!({"query":""})),
            call("use", "Skill", json!({"name":"nested"})),
        ],
    };
    s.answer_tools(&batch, false, &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        matches!(&s.outbox[1], ContentBlock::ToolResult { content, is_error: false, .. }
        if content.contains("Nested notes.") && !content.contains("New install.")),
        "{:?}",
        s.outbox
    );
    assert!(matches!(
        &s.outbox[2],
        ContentBlock::ToolResult {
            is_error: false,
            ..
        }
    ));
}

#[test]
fn older_snapshots_recover_nested_pins_only_within_the_current_repository() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    fs::create_dir_all(root.join(".git")).unwrap();
    let pkg = root.join("pkg");
    skill(&pkg, "nested", "Nested notes.");
    let (d, _) = setup_at(root, &pkg, None, TrustState::Trusted);
    let catalog = d.session.unwrap().skills.unwrap().catalog().clone();
    let snapshot = serde_json::to_vec(&json!({
        "trusted": true, "uses": {}, "pins": catalog.pins(), "touched": []
    }))
    .unwrap();
    let fs = StdFs::new(&BTreeMap::new());
    let resume = || {
        let (d, _) = setup(root, None, TrustState::Trusted);
        let mut c = d.session.unwrap().skills.unwrap().catalog().clone();
        super::super::skills::restore(&mut c, &fs, &snapshot).unwrap();
        c
    };
    let mut resumed = resume();
    assert!(resumed.get("nested").is_none());
    resumed.touch(&fs, Path::new("pkg/lib.rs"));
    assert!(resumed.get("nested").is_some());

    put(&pkg, ".git", "gitdir: elsewhere");
    let resumed = resume();
    assert!(!resumed.visited().contains(&pkg));
}

#[tokio::test]
async fn consent_for_a_supporting_file_does_not_follow_a_retargeted_link() {
    use crate::{Answered, ChannelApprover};
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(
        root,
        "demo",
        "---\ndescription: Example.\n---\nInstructions.",
    );
    put(root, ".claude/skills/demo/first", "example");
    put(root, ".claude/skills/demo/second", "withheld");
    let link = root.join(".claude/skills/demo/link");
    symlink("first", &link).unwrap();
    let (mut d, cfg) = setup(root, None, TrustState::Trusted);
    d.policy.unattended = false;
    d.policy.ask.push(rule(root, "Read(**/first)"));
    d.policy.deny.push(rule(root, "Read(**/second)"));
    let (approver, mut asks) = ChannelApprover::new();
    d.approver = Arc::new(approver);
    let mut s = Session::new(d, cfg).unwrap();
    let approval = async {
        let (_, tx) = asks.recv().await.unwrap();
        fs::remove_file(&link).unwrap();
        symlink("second", &link).unwrap();
        tx.send(Answered {
            answer: Answer::Yes,
            source: AnswerSource::User,
        })
        .unwrap();
    };
    let (out, ()) = tokio::join!(
        invoke(&mut s, "asset", json!({"name":"demo","file":"link"})),
        approval
    );
    assert!(out.is_error && !out.content.contains("withheld"));
}

#[tokio::test]
async fn both_permission_questions_are_visible_and_declining_withholds_the_file() {
    use crate::{Answered, ChannelApprover};
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(
        root,
        "demo",
        "---\ndescription: Example.\n---\nInstructions.",
    );
    put(root, ".claude/skills/demo/page", "protected asset");
    let (mut d, cfg) = setup(root, None, TrustState::Trusted);
    d.policy.unattended = false;
    d.policy.allow.clear();
    d.policy.ask.push(rule(root, "Read(**/page)"));
    let (approver, mut asks) = ChannelApprover::new();
    d.approver = Arc::new(approver);
    let mut s = Session::new(d, cfg).unwrap();
    let approval = async {
        let (req, tx) = asks.recv().await.unwrap();
        assert!(
            req.reason.contains("Read(**/page)") && req.reason.contains("Skill"),
            "{}",
            req.reason
        );
        tx.send(Answered {
            answer: Answer::No { comment: None },
            source: AnswerSource::User,
        })
        .unwrap();
    };
    let (out, ()) = tokio::join!(
        invoke(&mut s, "asset", json!({"name":"demo","file":"page"})),
        approval
    );
    assert!(out.is_error && !out.content.contains("protected asset"));
}

#[test]
fn a_saved_catalog_requires_a_fresh_matching_trust_decision() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(
        root,
        "demo",
        "---\ndescription: Example.\n---\nInstructions.",
    );
    let (d, cfg) = setup(root, None, TrustState::Trusted);
    let mut s = Session::new(d, cfg).unwrap();
    s.push_history(msg(Role::User, "start"), &[0], vec![])
        .unwrap();
    let id = *s.id();
    drop(s);
    let (d, cfg) = setup(root, Some(id), TrustState::Untrusted);
    assert!(Session::resume(d, cfg).is_err());
    let (mut d, cfg) = fixture(root);
    d.session = Some(CreatedSession::reopen(&d.store, &id).unwrap());
    assert!(Session::resume(d, cfg).is_err());
}

#[tokio::test]
async fn active_skill_exclusions_cover_the_patch_operation_and_its_aliases() {
    for excluded in ["Write", "apply_patch"] {
        let temp = tempfile::tempdir().unwrap();
        let root = &temp.path().canonicalize().unwrap().join("repo");
        skill(
            root,
            "demo",
            &format!("---\ndisallowed-tools: {excluded}\n---\nInstructions."),
        );
        let (mut d, cfg) = setup(root, None, TrustState::Trusted);
        d.policy.mode = PermissionMode::AcceptEdits;
        d.tools = ToolRegistry::sidekick_for(&ModelRef {
            provider: ProviderId::OpenAi,
            model: "example".into(),
        });
        let mut s = Session::new(d, cfg).unwrap();
        assert!(!invoke(&mut s, "a", json!({"name":"demo"})).await.is_error);
        let out = s
            .call_tool(
                "b",
                "apply_patch",
                &json!({"type":"create_file","path":"blocked","diff":"+value"}),
                &CancellationToken::new(),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(
            out.is_error && out.content.contains("active skill"),
            "{out:?}"
        );
        assert!(!root.join("blocked").exists());
    }
}

#[tokio::test]
async fn even_a_rejected_summary_never_logs_secret_skill_arguments() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(
        root,
        "demo",
        "---\ndescription: Example.\n---\nInstructions.",
    );
    let (mut d, cfg) = setup(root, None, TrustState::Trusted);
    d.provider = Arc::new(FakeProvider::new(vec![reply(vec![call(
        "s",
        "Skill",
        json!({"name":"demo","arguments":PRIVATE}),
    )])]));
    let mut s = Session::new(d, cfg).unwrap();
    s.push_history(msg(Role::User, "start"), &[0], vec![])
        .unwrap();
    assert!(matches!(
        s.prepare(CompactionReason::Overflow, 1, true)
            .await
            .unwrap(),
        Preparation::Ended(Compacted::Rejected)
    ));
    assert!(!format!("{:?}", s.store.read_log(s.id()).unwrap()).contains(PRIVATE));
}

#[tokio::test]
async fn a_refresh_requested_during_a_turn_appends_only_changed_rows() {
    use crate::HeldProvider;
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(
        root,
        "demo",
        "---\ndescription: Unchanged.\n---\nInstructions.",
    );
    let (mut d, cfg) = setup(root, None, TrustState::Trusted);
    let provider = Arc::new(HeldProvider::new(vec![
        reply(vec![call("first", "Skill", json!({"query":"extra"}))]),
        reply(vec![text("done".into())]),
    ]));
    d.provider = provider.clone();
    let mut s = Session::new(d, cfg).unwrap();
    let extensions = s.extensions().unwrap();
    let drive = async {
        let before = provider.wait_for(0).await;
        skill(
            root,
            "extra",
            "---\ndescription: Just installed.\n---\nWait for use.",
        );
        extensions.refresh();
        provider.release();
        let after = provider.wait_for(1).await;
        assert_eq!(prefix_bytes(&before), prefix_bytes(&after));
        let updates = format!("{:?}", after.messages);
        assert!(updates.contains("Just installed."));
        assert!(!updates.contains("Unchanged.") && !updates.contains("Wait for use."));
        provider.release();
    };
    let (out, ()) = tokio::join!(s.run("start".into(), CancellationToken::new()), drive);
    assert!(matches!(out, TurnOutcome::Completed { .. }));
}

#[tokio::test]
async fn malformed_skill_inputs_are_replaced_before_recording_or_dispatch() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(root, "demo", "Must not expand.");
    let (mut deps, cfg) = setup(root, None, TrustState::Trusted);
    deps.scanner.as_ref().unwrap().learn("PIN", "87654321");
    let fake = Arc::new(FakeProvider::new(vec![
        reply(vec![
            call("n", "Skill", json!({"name":"demo","arguments":87654321})),
            call(
                "o",
                "Skill",
                json!({"name":"demo","arguments":{"unexpected":"payload"}}),
            ),
            call("a", "Skill", json!(["payload"])),
            call("x", "Skill", json!({"name":"demo","unknown":"payload"})),
        ]),
        reply(vec![text("finished".into())]),
    ]));
    deps.provider = fake.clone();
    let mut s = Session::new(deps, cfg).unwrap();
    s.run("start".into(), CancellationToken::new()).await;
    let log = s.store.read_log(s.id()).unwrap();
    let shown = format!("{:?} {log:?}", s.history);
    for bad in ["87654321", "payload", "<skill name="] {
        assert!(!shown.contains(bad), "found {bad}");
    }
    let calls: Vec<_> = log
        .iter()
        .filter_map(|r| match &r.event {
            LogEvent::ToolCall { input, .. } => Some(input),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 4);
    assert!(
        calls
            .iter()
            .all(|i| i.get("refused").is_some() && i == &calls[0])
    );
    assert_eq!(
        log.iter()
            .filter(|r| matches!(r.event, LogEvent::ToolResult { is_error: true, .. }))
            .count(),
        4
    );
    assert_eq!(fake.requests().len(), 2);
    assert_eq!(rebuild_requests(&s.store, s.id()).unwrap(), fake.requests());
}

#[tokio::test]
async fn interrupted_batch_recovers_the_redacted_activation_exactly_once() {
    for results_written in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = &temp.path().canonicalize().unwrap().join("repo");
        skill(
            root,
            "demo",
            &format!("---\ndescription: Demo\n---\nOriginal $0 {PRIVATE}"),
        );
        put(root, "later", "needs approval");
        let (mut d, cfg) = setup(root, None, TrustState::Trusted);
        d.policy.unattended = false;
        d.policy.ask.push(rule(root, "Read(**/later)"));
        let (approver, mut asks) = crate::ChannelApprover::new();
        d.approver = Arc::new(approver);
        d.provider = Arc::new(FakeProvider::new(vec![reply(vec![
            call(
                "first",
                "Skill",
                json!({"name":"demo","arguments":"Friday"}),
            ),
            call("second", "Read", json!({"file_path":"later"})),
        ])]));
        let mut s = Session::new(d, cfg).unwrap();
        tokio::select! {
            out = s.run("go".into(), CancellationToken::new()) => panic!("expected approval, got {out:?}"),
            req = asks.recv() => assert_eq!(req.unwrap().0.tool, "Read"),
        }
        let id = *s.id();
        assert_eq!(s.pending_system.len(), 1);
        let expected = s.pending_system[0].0.clone();
        assert!(expected.contains("Original Friday") && !expected.contains(PRIVATE));
        if results_written {
            // Crash between the user results and the separate system message.
            let results = [("first", "demo", false), ("second", "declined", true)];
            s.push_history(
                Message {
                    role: Role::User,
                    content: results
                        .into_iter()
                        .map(|(id, content, is_error)| ContentBlock::ToolResult {
                            tool_use_id: id.into(),
                            content: content.into(),
                            is_error,
                            extra: Map::new(),
                        })
                        .collect(),
                },
                &[],
                vec![],
            )
            .unwrap();
        }
        drop(s);
        skill(root, "demo", "Never reinvoke.");
        for _ in 0..2 {
            let (d, cfg) = setup(root, Some(id), TrustState::Trusted);
            let s = Session::resume(d, cfg).unwrap();
            let results = s
                .history
                .iter()
                .flat_map(|m| &m.content)
                .filter_map(|b| match b {
                    ContentBlock::ToolResult {
                        tool_use_id,
                        is_error,
                        ..
                    } => Some((tool_use_id.as_str(), *is_error)),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(results, [("first", false), ("second", true)]);
            assert_eq!(s.history.last(), Some(&msg(Role::System, &expected)));
            assert_eq!(
                format!("{:?}", s.history)
                    .matches("Original Friday")
                    .count(),
                1
            );
            assert!(!s.skill_history.is_empty());
            assert!(!format!("{:?}", s.store.read_log(&id).unwrap()).contains(PRIVATE));
        }
    }
}

#[tokio::test]
async fn resume_refuses_support_from_a_retargeted_skill_with_the_same_header() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    let skills = root.join(".claude/skills");
    for target in ["original", "replacement"] {
        let dir = skills.join("synced").join(target);
        put(
            &dir,
            "SKILL.md",
            "---\ndescription: Demo.\n---\nInstructions.",
        );
        put(&dir, "page", target);
    }
    let link = skills.join("demo");
    symlink("synced/original", &link).unwrap();
    let (mut d, cfg) = setup(root, None, TrustState::Trusted);
    d.provider = Arc::new(FakeProvider::new(vec![
        reply(vec![call("first", "Skill", json!({"name":"demo"}))]),
        reply(vec![text("done".into())]),
    ]));
    let mut s = Session::new(d, cfg).unwrap();
    s.run("go".into(), CancellationToken::new()).await;
    let page = json!({"name":"demo","file":"page"});
    assert_eq!(invocation_ids(&s).len(), 1);
    assert!(
        invoke(&mut s, "before", page.clone())
            .await
            .content
            .contains("original")
    );
    let id = *s.id();
    drop(s);

    fs::remove_file(&link).unwrap();
    symlink("synced/replacement", &link).unwrap();
    let (d, cfg) = setup(root, Some(id), TrustState::Trusted);
    let mut s = Session::resume(d, cfg).unwrap();
    let out = invoke(&mut s, "after", page.clone()).await;
    assert!(
        out.is_error && !out.content.contains("replacement"),
        "{out:?}"
    );
    s.extensions().unwrap().refresh();
    assert!(invoke(&mut s, "refreshed", page.clone()).await.is_error);
    assert!(
        !invoke(&mut s, "next", json!({"name":"demo"}))
            .await
            .is_error
    );
    assert!(
        invoke(&mut s, "new", page)
            .await
            .content
            .contains("replacement")
    );
}

#[tokio::test]
async fn supporting_files_follow_the_invoked_definition_through_discovery_and_resume() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(root, "demo", "Original instructions");
    put(root, ".claude/skills/demo/page", "original asset");
    put(
        root,
        "pkg/.claude/skills/demo/SKILL.md",
        "Different instructions",
    );
    put(root, "pkg/.claude/skills/demo/page", "different asset");
    put(root, "pkg/lib.rs", "file");
    let (d, cfg) = setup(root, None, TrustState::Trusted);
    let mut s = Session::new(d, cfg).unwrap();
    let batch = Message {
        role: Role::Assistant,
        content: vec![
            call("first", "Skill", json!({"name":"demo"})),
            call("read", "Read", json!({"file_path":"pkg/lib.rs"})),
            call("asset", "Skill", json!({"name":"demo","file":"page"})),
        ],
    };
    s.answer_tools(&batch, false, &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        matches!(&s.outbox[2], ContentBlock::ToolResult { content, is_error: false, .. }
        if content.contains("original asset")),
        "{:?}",
        s.outbox
    );
    s.flush().unwrap();
    let id = *s.id();
    drop(s);
    let (d, cfg) = setup(root, Some(id), TrustState::Trusted);
    let mut s = Session::resume(d, cfg).unwrap();
    let page = json!({"name":"demo","file":"page"});
    assert!(
        invoke(&mut s, "again", page.clone())
            .await
            .content
            .contains("original asset")
    );
    s.policy.deny.push(rule(root, "Read(**/page)"));
    assert!(invoke(&mut s, "denied", page.clone()).await.is_error);
    s.policy.deny.clear();
    assert!(
        !invoke(&mut s, "next", json!({"name":"demo"}))
            .await
            .is_error
    );
    assert!(
        invoke(&mut s, "after", page.clone())
            .await
            .content
            .contains("different asset")
    );
    fs::remove_file(root.join("pkg/.claude/skills/demo/SKILL.md")).unwrap();
    s.extensions().unwrap().refresh();
    assert!(invoke(&mut s, "gone", page).await.is_error);
}

#[tokio::test]
async fn repeated_provider_call_ids_have_distinct_recallable_invocations_across_resume() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(root, "demo", "---\ndescription: Demo\n---\nExpanded $0");
    let mut session_id = None;
    for arg in ["first", "second"] {
        let (mut d, cfg) = setup(root, session_id, TrustState::Trusted);
        d.provider = Arc::new(FakeProvider::new(vec![
            reply(vec![call(
                "call_1",
                "Skill",
                json!({"name":"demo","arguments":arg}),
            )]),
            reply(vec![text("done".into())]),
        ]));
        let mut s = if session_id.is_none() {
            Session::new(d, cfg)
        } else {
            Session::resume(d, cfg)
        }
        .unwrap();
        s.run("go".into(), CancellationToken::new()).await;
        session_id = Some(*s.id());
    }
    let (d, cfg) = setup(root, session_id, TrustState::Trusted);
    let mut s = Session::resume(d, cfg).unwrap();
    let ids = invocation_ids(&s);
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    for (id, arg) in ids.iter().zip(["first", "second"]) {
        assert_ne!(id, "call_1");
        let out = invoke(&mut s, "recall", json!({"invocation_id":id})).await;
        assert!(out.content.contains(&format!("invocation=\"{id}\"")));
        assert!(out.content.contains(&format!("Expanded {arg}")));
    }
}

pub(super) fn invocation_ids(s: &Session) -> Vec<String> {
    s.store
        .read_log(s.id())
        .unwrap()
        .into_iter()
        .filter_map(|r| match r.event {
            LogEvent::HistoryMessage { instructions, .. } => instructions,
            _ => None,
        })
        .flatten()
        .filter_map(|p| match p.skill {
            Some(SkillPlacement::Invocation { id, .. }) => Some(id),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn interrupted_nested_activation_preserves_its_source_for_support_but_grants_no_blob_access()
{
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    put(root, "pkg/lib.rs", "file");
    put(
        root,
        "pkg/.claude/skills/demo/SKILL.md",
        "Nested instructions.",
    );
    put(root, "pkg/.claude/skills/demo/page", "nested asset");
    put(root, "later", "needs approval");
    let (mut d, cfg) = setup(root, None, TrustState::Trusted);
    d.policy.unattended = false;
    d.policy.ask.push(rule(root, "Read(**/later)"));
    let (approver, mut asks) = crate::ChannelApprover::new();
    d.approver = Arc::new(approver);
    d.provider = Arc::new(FakeProvider::new(vec![reply(vec![
        call("read", "Read", json!({"file_path":"pkg/lib.rs"})),
        call("nested", "Skill", json!({"name":"demo"})),
        call("last", "Read", json!({"file_path":"later"})),
    ])]));
    let mut s = Session::new(d, cfg).unwrap();
    tokio::select! {
        out = s.run("go".into(), CancellationToken::new()) => panic!("expected approval, got {out:?}"),
        req = asks.recv() => assert_eq!(req.unwrap().0.tool, "Read"),
    }
    let id = *s.id();
    drop(s);
    let (d, cfg) = setup(root, Some(id), TrustState::Trusted);
    let mut s = Session::resume(d, cfg).unwrap();
    let blob = s
        .store
        .read_log(&id)
        .unwrap()
        .into_iter()
        .find_map(|r| match r.event {
            LogEvent::ToolResult {
                skill_activation, ..
            } => skill_activation,
            _ => None,
        })
        .unwrap();
    assert!(s.stored.get(&blob.expansion.sha256).is_none());
    assert!(s.stored.get(&blob.catalog.unwrap().sha256).is_none());
    let out = invoke(&mut s, "asset", json!({"name":"demo","file":"page"})).await;
    assert!(out.content.contains("nested asset"), "{out:?}");
}

#[tokio::test]
async fn empty_launch_skips_prior_skill_usage() {
    let temp = tempfile::tempdir().unwrap();
    let root = &temp.path().canonicalize().unwrap().join("repo");
    skill(root, "demo", "Demo instructions.");
    let (mut d, cfg) = setup(root, None, TrustState::Trusted);
    d.provider = Arc::new(FakeProvider::new(vec![
        reply(vec![call("use", "Skill", json!({"name":"demo"}))]),
        reply(vec![text("finished".into())]),
    ]));
    let mut s = Session::new(d, cfg).unwrap();
    assert!(matches!(
        s.run("go".into(), CancellationToken::new()).await,
        TurnOutcome::Completed { .. }
    ));
    assert_eq!(invocation_ids(&s).len(), 1);
    drop(s);

    let fresh = || {
        let (d, cfg) = setup(root, None, TrustState::Trusted);
        Session::new(d, cfg).unwrap()
    };
    // A discovered skill can become applicable after the launch listing.
    skill(root, "demo", "---\npaths: '*.rs'\n---\nDemo instructions.");
    let filtered = fresh();
    assert!(!filtered.system.iter().any(|b| b.text.contains("<skills>")));
    assert_eq!(filtered.skills.unwrap().index.uses().get("demo"), Some(&1));
    fs::remove_dir_all(root.join(".claude/skills")).unwrap();
    assert!(fresh().skills.unwrap().index.uses().is_empty());
}
