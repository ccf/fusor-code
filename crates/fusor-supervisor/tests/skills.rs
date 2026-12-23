//! Skills and commands in tasks, from the brief to the requests of the sidekick.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use common::sup::*;
use common::{brief, git};
use fusor_agent::Answer;
use fusor_config::skills::SkillCatalog;
use fusor_config::{ContentKind, ReadFs, StdFs, TrustStore};
use fusor_policy::PermissionMode;
use fusor_protocol::ContentBlock;
use fusor_protocol::journal::JournalEntry;
use fusor_protocol::task::{TaskBrief, TaskId, TaskKind};
use fusor_supervisor::base_fs::BaseTreeFs;
use fusor_tools::ToolOutput;
use serde_json::{Value, json};

const LINKS: &str = "---\ndescription: Check links.\n---\nBody of links for $ARGUMENTS.";

fn opts(allow: &[&str]) -> Opts {
    Opts {
        skills: true,
        allow: ["Bash(test -f done.txt)"]
            .iter()
            .chain(allow)
            .map(|r| r.to_string())
            .collect(),
        ..Opts::default()
    }
}

async fn harness(files: &[(&str, &str)], o: Opts) -> H {
    H::try_new(Repo::with(files), o).await.unwrap()
}

fn naming(mut b: TaskBrief, names: &[&str]) -> TaskBrief {
    b.skills = names.iter().map(|n| n.to_string()).collect();
    b
}

fn query() -> TaskBrief {
    let mut b = brief(&[], &[], false);
    b.kind = TaskKind::Query;
    b
}

fn load(id: &str, name: &str) -> Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError> {
    call(id, "Skill", json!({"name": name, "arguments": "docs"}))
}

/// What the `n`th request of a task (from 1) says, prefix included.
fn sent(h: &H, task: &str, n: usize) -> String {
    format!("{:?}", h.router.sidekick_requests(task)[n - 1])
}

/// The text of the events up to the next one of a task.
async fn finished(h: &H) -> String {
    loop {
        let events = h.next_events().await.expect("a result event");
        let text: String = events.iter().map(|e| e.text.as_str()).collect();
        if text.contains("kind=\"task\"") {
            return text;
        }
    }
}

async fn review(h: &H, action: &str, task: &str, mut input: Value) -> ToolOutput {
    input["action"] = action.into();
    input["task"] = task.into();
    h.tool("TaskReview", input).await
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_named_skill_reaches_one_task_and_no_other() {
    let files = [
        (".claude/skills/links/SKILL.md", LINKS),
        (
            ".claude/skills/sql/SKILL.md",
            "---\npaths: '*.sql'\n---\nCheck SQL.",
        ),
    ];
    let h = harness(&files, opts(&["Skill"])).await;
    let mut script = vec![load("k1", "links")];
    script.extend(writes_done("did it"));
    h.router.sidekick("t1", script);
    let mut script = vec![load("k2", "links")];
    script.extend(writes_done("did it too"));
    h.router.sidekick("t2", script);
    let s = h.add_step("one").await;
    let out = h.start(&s, &naming(done_brief(), &["links"])).await;
    assert!(!out.is_error, "{}", out.content);
    finished(&h).await;
    let s = h.add_step("two").await;
    let mut b = done_brief();
    b.files.push("db/a.sql".into());
    assert!(!h.start(&s, &b).await.is_error);
    finished(&h).await;

    let body = "Body of links for docs.";
    let seen: Vec<_> = (1..=3)
        .map(|n| sent(&h, "t1", n).matches(body).count())
        .collect();
    assert_eq!(seen, [0, 1, 1]);
    assert!(sent(&h, "t1", 1).contains("links: Check links."));
    assert!(!sent(&h, "t1", 1).contains("Check SQL"));
    for n in 1..=3 {
        assert!(!sent(&h, "t2", n).contains(body));
    }
    assert!(sent(&h, "t2", 1).contains("sql: Check SQL."));
    assert!(!sent(&h, "t2", 1).contains("Check links"));
    assert!(sent(&h, "t2", 2).contains("unknown or unavailable skill"));
    // Only the plan so far tells their prefixes apart.
    let first = |t: &str| h.router.sidekick_requests(t)[0].clone();
    assert_eq!(first("t1").tools, first("t2").tools);
    for t in ["t1", "t2"] {
        assert!(!format!("{:?}", first(t).system).contains("Check"));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn without_skills_the_requests_and_tools_stay_the_same() {
    let nothing: &[(&str, &str)] = &[];
    let mut seen = Vec::new();
    // No catalog, an empty one, and one with nothing for this task.
    for (files, skills) in [
        (nothing, false),
        (nothing, true),
        (&[(".claude/skills/links/SKILL.md", LINKS)], true),
    ] {
        let h = harness(
            files,
            Opts {
                skills,
                ..Opts::default()
            },
        )
        .await;
        h.router.sidekick("t1", writes_done("did it"));
        let s = h.add_step("one").await;
        assert!(!h.start(&s, &done_brief()).await.is_error);
        finished(&h).await;
        let request = h.router.sidekick_requests("t1")[0].clone();
        assert!(request.tools.iter().all(|t| t.name != "Skill"));
        // The folders and commits of two runs differ.
        let ContentBlock::Text { text, .. } = request.messages[0].content.last().unwrap() else {
            panic!("the brief is text");
        };
        let (start, rest) = text.split_once("base=\"").unwrap();
        let brief = format!("{start}{}", rest.split_once('"').unwrap().1);
        let sent = format!("{:?}{:?}{brief}", request.system, request.tools);
        let tools = h.sup.lead_tools();
        let schemas: Vec<_> = tools.iter().map(|t| format!("{:?}", t.spec())).collect();
        seen.push((sent, request.messages[0].content.len(), schemas.join("\n")));
    }
    assert_eq!(seen[0], seen[1]);
    assert_eq!((&seen[0].0, seen[0].1), (&seen[2].0, seen[2].1));
    // Only a lead with skills hears of the field, and nothing else changes.
    assert!(!seen[0].2.contains("\"skills\""));
    assert!(seen[2].2.contains("\"skills\""));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_name_is_refused_before_anything_starts() {
    let files = [
        (".claude/skills/links/SKILL.md", LINKS),
        (
            ".claude/commands/ship.md",
            "---\ndisable-model-invocation: true\n---\nShip it.",
        ),
        (".claude/skills/off/SKILL.md", "Off.\nBody."),
    ];
    let h = harness(&files, opts(&["Skill"])).await;
    write(
        &h.repo.fusor.join("settings.json"),
        r#"{"skills":{"off":{"enabled":false}}}"#,
    );
    let s = h.add_step("one").await;
    for (name, why) in [
        ("nope", "nothing at the project root"),
        ("ship", "disable-model-invocation"),
        ("off", "turned off"),
    ] {
        for b in [done_brief(), query()] {
            let out = h.start(&s, &naming(b, &["links", name])).await;
            assert!(out.is_error && out.content.contains(why), "{}", out.content);
            assert!(!out.content.contains("\"links\""), "{}", out.content);
        }
    }
    let claims = |h: &H| {
        let claimed = |e: &JournalEntry| matches!(e, JournalEntry::TaskClaimed { .. });
        h.journal().iter().filter(|e| claimed(e)).count()
    };
    assert_eq!(claims(&h), 0);
    // A rebrief with one leaves the task as it was, and one with a good name starts.
    let blocked = json!({"claimed_status": "blocked", "findings": [],
        "open_questions": ["which?"], "notes": "stuck"});
    h.router.sidekick("t1", vec![call("r1", "Report", blocked)]);
    h.router.sidekick("t2", writes_done("did it"));
    assert!(!h.start(&s, &done_brief()).await.is_error);
    finished(&h).await;
    let state = h.sup.task_state(TaskId(1));
    for action in ["rebrief", "split"] {
        let bad = naming(done_brief(), &["nope"]);
        let briefs = json!({"brief": bad.clone(), "briefs": [done_brief(), bad]});
        let field = if action == "split" { "briefs" } else { "brief" };
        let out = review(&h, action, "t1", json!({field: briefs[field]})).await;
        assert!(
            out.is_error && out.content.contains("nope"),
            "{}",
            out.content
        );
        assert_eq!(h.sup.task_state(TaskId(1)), state);
    }
    assert_eq!(claims(&h), 1);
    let good = naming(done_brief(), &["links"]);
    let out = review(&h, "rebrief", "t1", json!({"brief": good})).await;
    assert!(!out.is_error, "{}", out.content);
    finished(&h).await;
    assert!(sent(&h, "t2", 1).contains("links: Check links."));

    // A session that never looked for any says so.
    let h = H::new(Opts::default()).await;
    let s = h.add_step("one").await;
    let out = h.start(&s, &naming(done_brief(), &["links"])).await;
    assert!(out.is_error && out.content.contains("this session has none"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_private_task_reads_its_base_and_a_scout_the_live_folder() {
    let h = harness(
        &[(".claude/skills/links/SKILL.md", LINKS)],
        opts(&["Skill"]),
    )
    .await;
    let live = h.repo.user.join(".claude/skills/links/SKILL.md");
    let changed = live.clone();
    // Changed as the sidekick is about to load it, in the live folder and in its checkout.
    let copy = h.task_dir(1).join("work/.claude/skills/links/SKILL.md");
    h.router.before("t1", 1, move || {
        for file in [&changed, &copy] {
            assert!(file.exists());
            fs::write(file, "---\ndescription: New.\n---\nNew body.").unwrap();
        }
    });
    let mut script = vec![load("k1", "links")];
    script.extend(writes_done("did it"));
    h.router.sidekick("t1", script);
    let s = h.add_step("one").await;
    assert!(
        !h.start(&s, &naming(done_brief(), &["links"]))
            .await
            .is_error
    );
    finished(&h).await;
    assert!(sent(&h, "t1", 2).contains("Body of links for docs."));
    assert!(!sent(&h, "t1", 2).contains("New body"));

    h.router.sidekick(
        "t2",
        vec![load("k2", "links"), call("r2", "Report", report("seen"))],
    );
    let s = h.add_step("two").await;
    let out = h.start(&s, &naming(query(), &["links"])).await;
    assert!(!out.is_error, "{}", out.content);
    finished(&h).await;
    assert!(sent(&h, "t2", 2).contains("New body."));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_personal_skill_loads_without_a_read_question() {
    let repo = Repo::new();
    let mine = repo.home.join(".claude/skills/style");
    write(&mine.join("SKILL.md"), "Keep the style.\nBody of style.");
    write(&mine.join("more.md"), "Supporting text.");
    let h = H::try_new(repo, opts(&["Skill"])).await.unwrap();
    let mut script = vec![
        load("k1", "style"),
        call("k2", "Skill", json!({"name": "style", "file": "more.md"})),
    ];
    script.extend(writes_done("did it"));
    h.router.sidekick("t1", script);
    let s = h.add_step("one").await;
    let out = h.start(&s, &naming(done_brief(), &["style"])).await;
    assert!(!out.is_error, "{}", out.content);
    finished(&h).await;
    assert!(sent(&h, "t1", 3).contains("Body of style."));
    assert!(sent(&h, "t1", 3).contains("Supporting text."));
    assert!(h.approver.asked().is_empty(), "{:?}", h.approver.asked());
}

/// The files of a project command that writes a file of the checkout.
const MAKES: &[(&str, &str)] = &[(
    ".claude/commands/make.md",
    "Make it.\n!`echo made > made.txt && cat made.txt`",
)];

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_task_runs_substitutions_and_a_query_none() {
    let h = harness(MAKES, opts(&["Skill"])).await;
    let mut script = vec![load("k1", "make")];
    script.extend(writes_done("did it"));
    h.router.sidekick("t1", script);
    let s = h.add_step("one").await;
    let mut b = naming(done_brief(), &["make"]);
    b.files.push("made.txt".into());
    assert!(!h.start(&s, &b).await.is_error);
    let event = finished(&h).await;
    // The person approved the project's command, as a question of the task.
    let asked = h.approver.asked();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert!(asked[0].reason.contains("new or changed"), "{asked:?}");
    assert!(
        matches!(asked[0].asker, fusor_agent::Asker::Sidekick { .. }),
        "{asked:?}"
    );
    assert!(sent(&h, "t1", 2).contains(">made"), "{}", sent(&h, "t1", 2));
    // What it wrote is part of the patch, and not in the person's folder.
    assert!(event.contains("made.txt"), "{event}");
    assert!(!h.repo.user.join("made.txt").exists());

    // A query could never load it, so it does not start with it.
    let s = h.add_step("ask").await;
    let b = naming(query(), &["make"]);
    for out in [h.private_query(&s, &b).await, h.start(&s, &b).await] {
        assert!(out.is_error, "{}", out.content);
        assert!(
            out.content.contains("a query runs no commands"),
            "{}",
            out.content
        );
    }
    assert_eq!(h.approver.asked().len(), 1);
    assert!(!h.repo.user.join("made.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn unattended_tasks_ask_nothing_and_plan_mode_runs_nothing() {
    let mut o = opts(&[]);
    o.attended = false;
    let h = harness(MAKES, o).await;
    let mut script = vec![load("k1", "make")];
    script.extend(writes_done("did it"));
    h.router.sidekick("t1", script);
    let s = h.add_step("one").await;
    assert!(!h.start(&s, &naming(done_brief(), &["make"])).await.is_error);
    finished(&h).await;
    assert!(
        sent(&h, "t1", 2).contains("no allow rule"),
        "{}",
        sent(&h, "t1", 2)
    );
    assert!(h.approver.asked().is_empty());

    let mut o = opts(&["Skill"]);
    o.attended = false;
    let h = harness(MAKES, o).await;
    let mut script = vec![load("k1", "make")];
    script.extend(writes_done("did it"));
    h.router.sidekick("t1", script);
    let s = h.add_step("one").await;
    assert!(!h.start(&s, &naming(done_brief(), &["make"])).await.is_error);
    finished(&h).await;
    assert!(
        sent(&h, "t1", 2).contains("did not run"),
        "{}",
        sent(&h, "t1", 2)
    );
    assert!(h.approver.asked().is_empty());

    // Its command came after the check at the start.
    let h = harness(
        &[(".claude/commands/make.md", "Make it.\nBy hand.")],
        opts(&["Skill"]),
    )
    .await;
    h.sup.set_mode(PermissionMode::Plan);
    let live = h.repo.user.join(".claude/commands/make.md");
    h.router
        .before("t1", 1, move || fs::write(&live, MAKES[0].1).unwrap());
    h.router.sidekick(
        "t1",
        vec![load("k1", "make"), call("r1", "Report", report("seen"))],
    );
    let s = h.add_step("one").await;
    let out = h.start(&s, &naming(query(), &["make"])).await;
    assert!(!out.is_error, "{}", out.content);
    finished(&h).await;
    assert!(
        sent(&h, "t1", 2).contains("did not run"),
        "{}",
        sent(&h, "t1", 2)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_query_is_not_offered_a_skill_that_needs_a_command() {
    let files = [
        (
            ".claude/skills/history/SKILL.md",
            "---\npaths: '**'\n---\nHistory.\n!`git log`",
        ),
        (
            ".claude/skills/plain/SKILL.md",
            "---\npaths: '**'\n---\nPlain text.",
        ),
    ];
    let h = harness(&files, opts(&["Skill"])).await;
    let mut b = query();
    b.files.push("README.md".into());
    h.router
        .sidekick("t1", vec![call("r1", "Report", report("seen"))]);
    let s = h.add_step("one").await;
    let out = h.start(&s, &b).await;
    assert!(!out.is_error, "{}", out.content);
    finished(&h).await;
    let first = sent(&h, "t1", 1);
    assert!(first.contains("plain: Plain text."), "{first}");
    assert!(!first.contains("history: "), "{first}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_skills_of_a_base_are_read_together_within_their_limits() {
    let files = [
        (".claude/skills/a/SKILL.md", "A."),
        (".fusor/skills/b/SKILL.md", "B."),
        ("web/.claude/skills/c/SKILL.md", ""),
        ("web/.claude/skills/d/SKILL.md", "D\n\n"),
        ("docs/SKILL.md", "Not a skill."),
        (
            "web/.claude/skills/big/SKILL.md",
            &"x".repeat(4 * 1024 * 1024 + 1),
        ),
    ];
    let h = harness(&files, opts(&[])).await;
    let s = h.add_step("one").await;
    h.router.sidekick("t1", writes_done("did it"));
    assert!(!h.start(&s, &done_brief()).await.is_error);
    finished(&h).await;
    let repo = &h.repo.harness;
    let tip = h.repo.repo.head().unwrap();
    let work = Path::new("/work");
    let fs = BaseTreeFs::new(repo.clone(), &tip, work).unwrap();
    let read = |file: &str| {
        fs.read(&work.join(file))
            .map(|b| String::from_utf8(b).unwrap())
    };
    assert_eq!(read(files[0].0).unwrap(), "A.");
    // Git finds nothing any more, and the others are known.
    let away = repo.path().with_extension("away");
    std::fs::rename(repo.path(), &away).unwrap();
    for (file, text) in &files[1..4] {
        assert_eq!(read(file).unwrap(), *text);
    }
    assert!(read(files[5].0).is_err());
    assert!(read(files[4].0).is_err());
    std::fs::rename(&away, repo.path()).unwrap();
    assert_eq!(read(files[4].0).unwrap(), "Not a skill.");
    // One over the limit was not read with them, and a read of its own refuses it.
    let big = work.join(files[5].0);
    assert!(fs.read_bounded(&big, 4 * 1024 * 1024).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_approval_for_the_live_file_covers_only_the_same_text() {
    let h = harness(MAKES, opts(&["Skill"])).await;
    // As an approval in the lead's chat saves it.
    let paths = h.repo.paths(None);
    let approved = {
        let skills = h.lead.skills().unwrap();
        let catalog: SkillCatalog = skills.catalog().clone();
        let skill = catalog.get("make").unwrap();
        let body = skill.body(&StdFs::new(&BTreeMap::new())).unwrap();
        let command = "echo made > made.txt && cat made.txt";
        catalog.shell_approval(skill, &body, command).unwrap()
    };
    let mut trust = TrustStore::load(&paths.fusor_dir, &paths.home).unwrap();
    trust
        .trust_content(ContentKind::SkillCommand, &approved)
        .unwrap();

    let run = async |task: &str| {
        let mut script = vec![load("k1", "make")];
        script.extend(writes_done("did it"));
        h.router.sidekick(task, script);
        let s = h.add_step(task).await;
        let mut b = naming(done_brief(), &["make"]);
        b.files.push("made.txt".into());
        let out = h.start(&s, &b).await;
        assert!(!out.is_error, "{}", out.content);
        finished(&h).await;
        assert!(sent(&h, task, 2).contains(">made"));
        h.approver.asked()
    };
    let asks = |asked: &[fusor_agent::ApprovalRequest]| {
        let new = asked.iter().filter(|a| a.reason.contains("new or changed"));
        new.count()
    };
    let asked = run("t1").await;
    assert_eq!(asks(&asked), 0, "{asked:?}");
    // The same command in a file with other text is asked about again.
    let live = h.repo.user.join(".claude/commands/make.md");
    let text = fs::read_to_string(&live).unwrap();
    fs::write(&live, text.replace("Make it.", "Make it again.")).unwrap();
    git(&h.repo.home, &h.repo.user, &["commit", "-qam", "changed"]);
    let asked = run("t2").await;
    assert_eq!(asks(&asked), 1, "{asked:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn limits_last_through_an_answer_and_end_with_the_attempt() {
    let look = "---\ndescription: Look.\nallowed-tools: Read\n---\nOnly look.";
    let h = harness(&[(".claude/skills/look/SKILL.md", look)], opts(&["Skill"])).await;
    let blocked = json!({"claimed_status": "blocked", "findings": [],
        "open_questions": ["which?"], "notes": "stuck"});
    let edit = |id: &str| {
        let input = json!({"file_path": "done.txt", "content": "done\n"});
        call(id, "Write", input)
    };
    h.router.sidekick(
        "t1",
        vec![
            load("k1", "look"),
            call("r1", "Report", blocked),
            edit("w1"),
            call("r2", "Report", report("could not")),
            edit("w2"),
            call("r3", "Report", report("did it")),
        ],
    );
    let s = h.add_step("one").await;
    assert!(!h.start(&s, &naming(done_brief(), &["look"])).await.is_error);
    finished(&h).await;
    let out = review(&h, "answer", "t1", json!({"text": "this one"})).await;
    assert!(!out.is_error, "{}", out.content);
    let event = finished(&h).await;
    let excluded = "an active skill excludes Write";
    assert!(
        sent(&h, "t1", 4).contains(excluded),
        "{}",
        sent(&h, "t1", 4)
    );
    // The gate failed, so the next attempt starts by itself or on a rejection.
    if h.router.sidekick_requests("t1").len() < 5 {
        let out = review(&h, "reject", "t1", json!({"hints": ["again"]})).await;
        assert!(!out.is_error, "{} after {event}", out.content);
        finished(&h).await;
    }
    let requests = h.router.sidekick_requests("t1");
    assert_eq!(requests.len(), 6);
    assert!(sent(&h, "t1", 5).contains("look: Look."));
    assert!(!sent(&h, "t1", 6).contains(excluded));
    assert_eq!(h.repo.store.children(h.lead.id()).unwrap().ids.len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_name_that_is_not_the_tasks_is_no_question() {
    let files = [(".claude/skills/links/SKILL.md", LINKS)];
    let repo = Repo::with(&files);
    write(
        &repo.home.join(".claude/skills/style/SKILL.md"),
        "Style.\nBody.",
    );
    let h = H::try_new(repo, opts(&[])).await.unwrap();
    for (task, b) in [("t1", query()), ("t2", done_brief())] {
        let mut script = vec![load("k1", "links")];
        if b.kind == TaskKind::Edit {
            script.extend(writes_done("did it"));
        } else {
            script.push(call("r1", "Report", report("seen")));
        }
        h.router.sidekick(task, script);
        let s = h.add_step(task).await;
        let out = h.start(&s, &naming(b, &["style"])).await;
        assert!(!out.is_error, "{}", out.content);
        finished(&h).await;
        assert!(sent(&h, task, 2).contains("unknown or unavailable skill"));
    }
    assert!(h.approver.asked().is_empty(), "{:?}", h.approver.asked());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_question_leaves_the_skill_out() {
    let mut o = opts(&["Skill"]);
    o.approver = Some(Scripted::answering(Answer::No { comment: None }));
    let h = harness(MAKES, o).await;
    let mut script = vec![load("k1", "make")];
    script.extend(writes_done("did it"));
    h.router.sidekick("t1", script);
    let s = h.add_step("one").await;
    assert!(!h.start(&s, &naming(done_brief(), &["make"])).await.is_error);
    finished(&h).await;
    assert!(!sent(&h, "t1", 2).contains("<skill name="));
    assert_eq!(h.approver.asked().len(), 1);
}
