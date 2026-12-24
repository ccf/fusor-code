//! What a sidekick or scout session is given and can load.

use super::skills::*;
use super::*;
use crate::{FakeProvider, TaskPlace, TaskSkills, rebuild_requests};
use fusor_config::{ConfigPaths, TrustState};
use fusor_protocol::ParentRef;
use serde_json::json;

/// A child session of a lead at `root`, whose brief names these.
pub(super) struct Task {
    pub(super) session: Session,
    pub(super) fake: Arc<FakeProvider>,
    /// The lead stays open as long as its tasks.
    _lead: CreatedSession,
}

impl Task {
    fn new(root: &Path, names: &[&str], text_only: bool, script: Vec<Vec<ContentBlock>>) -> Self {
        Self::with(root, names, text_only, script, |_, _| {})
    }

    pub(super) fn with(
        root: &Path,
        names: &[&str],
        text_only: bool,
        script: Vec<Vec<ContentBlock>>,
        configure: impl FnOnce(&mut SessionDeps, &mut LeadConfig),
    ) -> Self {
        let (mut d, mut cfg) = setup(root, None, TrustState::Trusted);
        let lead = d.session.take().unwrap();
        let env = BTreeMap::from([(
            "HOME".into(),
            root.parent().unwrap().join("home").display().to_string(),
        )]);
        let fs = StdFs::new(&env);
        let mut paths = ConfigPaths::from_env(&env, root, &fs);
        paths.managed_dir = None;
        let place = TaskPlace {
            names: &names.iter().map(|n| n.to_string()).collect::<Vec<_>>(),
            files: &[],
            paths,
            fs: Arc::new(fs),
            policy: d.policy.clone(),
            text_only,
        };
        let (skills, refused) = TaskSkills::find(lead.skills().unwrap(), place);
        assert!(refused.is_empty(), "{refused:?}");
        cfg.role = AgentRole::Sidekick;
        cfg.final_tool = Some("Report");
        let parent = ParentRef {
            session: lead.id().to_string(),
            task: "t1".parse().unwrap(),
            attempt: 1,
        };
        d.task = Some(parent.task);
        let now = d.clock.utc_now();
        let meta = cfg.meta(root, root, false, now, AgentRole::Sidekick, Some(parent));
        let child = CreatedSession::child(&d.store, lead.lock(), meta).unwrap();
        d.session = Some(if skills.is_empty() {
            child
        } else {
            child.with_task_skills(skills)
        });
        let fake = Arc::new(FakeProvider::new(script.into_iter().map(reply).collect()));
        d.provider = fake.clone();
        configure(&mut d, &mut cfg);
        Self {
            session: Session::new(d, cfg).unwrap(),
            fake,
            _lead: lead,
        }
    }
}

fn repo(temp: &tempfile::TempDir) -> PathBuf {
    temp.path().canonicalize().unwrap().join("repo")
}

#[tokio::test]
async fn a_task_loads_from_its_own_list_only() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(
        root,
        "links",
        "---\ndescription: Check links. More.\n---\nBody of links for $ARGUMENTS.",
    );
    skill(root, "other", "Not for this task.\nBody of other.");
    let mut t = Task::new(
        root,
        &["links"],
        false,
        vec![
            vec![call("1", "Skill", json!({"query":""}))],
            vec![call("2", "Skill", json!({"name":"other"}))],
            vec![call(
                "3",
                "Skill",
                json!({"name":"links","arguments":"docs"}),
            )],
            vec![text("done".into())],
        ],
    );
    let end = t.session.run("The brief.".into(), CancellationToken::new());
    assert!(matches!(end.await, TurnOutcome::Completed { .. }));
    let requests = t.fake.requests();
    assert_eq!(requests.len(), 4);
    // The list is a block of its own after the brief, and not in the prefix.
    let first = &requests[0].messages[0].content;
    assert!(
        matches!(&first[first.len() - 2], ContentBlock::Text { text, .. } if text == "The brief.")
    );
    assert!(matches!(first.last(), Some(ContentBlock::Text { text, .. })
        if text == "<skills>\nLoad one with Skill if it fits your task.\nlinks: Check links.\n</skills>"));
    assert!(!format!("{:?}", requests[0].system).contains("Check links"));
    assert_eq!(requests[0].tools.last().unwrap().name, "Skill");
    let sent: Vec<_> = requests.iter().map(|r| format!("{r:?}")).collect();
    let loads = |text: &str| {
        sent.iter()
            .map(|s| s.matches(text).count())
            .collect::<Vec<_>>()
    };
    assert_eq!(loads("Body of links for docs."), [0, 0, 0, 1]);
    assert_eq!(loads("Not for this task"), [0; 4]);
    assert_eq!(loads("Body of other"), [0; 4]);
    assert!(sent[2].contains("unknown or unavailable skill"));
    // The log alone gives the same requests.
    let (store, id) = (t.session.store.clone(), *t.session.id());
    let rebuilt = rebuild_requests(&store, &id).unwrap();
    let messages = |r: &fusor_provider::ModelRequest| serde_json::to_value(&r.messages).unwrap();
    assert_eq!(
        rebuilt.iter().map(messages).collect::<Vec<_>>(),
        requests.iter().map(messages).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_task_listing_takes_a_quarter_and_keeps_named_entries() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let long = "word ".repeat(60);
    let names: Vec<_> = (0..40).map(|i| format!("skill-{i:02}")).collect();
    for name in &names {
        skill(
            root,
            name,
            &format!("---\ndescription: {name} {long}\npaths: docs/**\n---\nBody."),
        );
    }
    let (mut d, _) = setup(root, None, TrustState::Trusted);
    let lead = d.session.take().unwrap();
    let paths = lead.skills().unwrap().catalog().paths().clone();
    let place = TaskPlace {
        names: &names[39..],
        files: &["docs/a.md".into()],
        paths,
        fs: Arc::new(StdFs::new(&BTreeMap::new())),
        policy: d.policy.clone(),
        text_only: false,
    };
    let (skills, _) = TaskSkills::find(lead.skills().unwrap(), place);
    assert_eq!(skills.catalog.all().count(), 40);
    let window = Some(200_000);
    let scanner = Arc::new(Scanner::empty());
    let store = &d.store;
    let mut task =
        SessionSkills::for_task(skills, &scanner, window, store, Arc::default()).unwrap();
    let listing = task.take_listing().unwrap();
    assert!(
        crate::skill_index::change_cost(&listing) <= 500,
        "{listing}"
    );
    assert!(listing.contains(&format!("skill-39: skill-39 {}", long.trim())));
    assert!(!listing.contains("skill-00: "), "{listing}");
    assert!(task.take_listing().is_none());
}

#[tokio::test]
async fn without_a_list_a_task_has_no_skill_tool() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(root, "links", "Check links.\nBody.");
    let mut t = Task::new(root, &[], false, vec![vec![text("done".into())]]);
    let end = t.session.run("The brief.".into(), CancellationToken::new());
    assert!(matches!(end.await, TurnOutcome::Completed { .. }));
    let requests = t.fake.requests();
    assert!(requests[0].tools.iter().all(|t| t.name != "Skill"));
    assert!(!format!("{requests:?}").contains("Check links"));
}

#[tokio::test]
async fn an_exclusion_leaves_report_alone() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(
        root,
        "look",
        "---\ndisallowed-tools: Edit Report\n---\nOnly look.",
    );
    let mut t = Task::new(root, &["look"], false, vec![]);
    let out = invoke(&mut t.session, "1", json!({"name":"look"})).await;
    assert!(!out.is_error, "{out:?}");
    let decide = |tool: &str| t.session.restrict_skill(tool, Decision::Allow);
    assert_eq!(decide("Report"), Decision::Allow);
    assert_eq!(decide("Read"), Decision::Allow);
    assert!(matches!(decide("Edit"), Decision::Deny { .. }));
}

#[tokio::test]
async fn a_brief_is_never_a_typed_command() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    skill(root, "links", "Check links.\nBody of links.");
    let mut t = Task::new(root, &["links"], false, vec![vec![text("done".into())]]);
    let end = t.session.run("/links".into(), CancellationToken::new());
    assert!(matches!(end.await, TurnOutcome::Completed { .. }));
    let sent = format!("{:?}", t.fake.requests());
    assert!(sent.contains("\"/links\"") && !sent.contains("Body of links"));
}

#[tokio::test]
async fn a_query_runs_no_command_of_a_skill() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let home = root.parent().unwrap().join("home");
    for text_only in [true, false] {
        // The command comes after the list, which leaves out what a query cannot load.
        put(&home, ".claude/commands/log.md", "Log:\nnothing");
        let mut t = Task::new(root, &["log"], text_only, vec![]);
        put(&home, ".claude/commands/log.md", "Log:\n!`echo ran`");
        let allow = rule(root, "Bash(echo *)");
        t.session.policy.allow.push(allow);
        let out = invoke(&mut t.session, "1", json!({"name":"log"})).await;
        assert_eq!(out.is_error, text_only, "{out:?}");
        assert_eq!(out.content.contains("a query runs no commands"), text_only);
    }
}

/// A query can use none of the tools a skill lists, so its question does not offer them.
#[tokio::test]
async fn the_question_for_a_query_offers_no_tools() {
    let temp = tempfile::tempdir().unwrap();
    let root = &repo(&temp);
    let text = "---\ndescription: Tag.\nallowed-tools: Bash(touch *), Edit\n---\nTag.";
    skill(root, "tag", text);
    for text_only in [true, false] {
        let t = Task::new(root, &["tag"], text_only, vec![]);
        let input = json!({"name":"tag"});
        let call = t.session.resolve_skill(&input, false).ok().unwrap();
        let mut policy = t.session.policy.clone();
        policy.allow.clear();
        policy.unattended = false;
        let decision = t.session.skill_decision(&call, &policy, root, &input);
        let Decision::Ask { reason, .. } = decision else {
            panic!("{decision:?}")
        };
        assert_eq!(reason.contains("touch, edit files"), !text_only, "{reason}");
    }
}
