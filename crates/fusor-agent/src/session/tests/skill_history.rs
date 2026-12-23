use super::*;
use crate::{FakeProvider, ScriptedTurn, rebuild_requests};
use fusor_protocol::SkillPlacement;

fn invocation(id: &str) -> SkillPlacement {
    SkillPlacement::Invocation {
        id: id.into(),
        name: "notes".into(),
        source: "skills/notes/SKILL.md".into(),
        version: "v1".into(),
        allowed_tools: Some(vec!["Read".into()]),
        disallowed_tools: vec!["Write".into()],
    }
}

fn listing(name: &str) -> Vec<SystemBlock> {
    let mut blocks = lead_system_prompt(&[], false);
    blocks.last_mut().unwrap().cache = false;
    blocks.push(SystemBlock {
        text: format!("<skills>\n{name}\n</skills>"),
        cache: true,
    });
    blocks
}

#[tokio::test]
async fn skill_history_preserves_only_the_summarized_placements_and_launch_listing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut deps, cfg) = fixture(dir.path());
    // A first successful request can already include an uncached directory note.
    let with_note = |mut blocks: Vec<SystemBlock>| {
        blocks.push(SystemBlock {
            text: "Working directory changed".into(),
            cache: false,
        });
        Some(blocks)
    };
    deps.system = with_note(listing("original"));
    deps.provider = Arc::new(FakeProvider::new(vec![Ok(ScriptedTurn {
        message: msg(Role::Assistant, "summary"),
        usage: Usage {
            input: 9000,
            output: 8,
            ..Usage::default()
        },
        stop: StopReason::EndTurn,
    })]));
    let mut s = Session::new(deps, cfg).unwrap();
    let prefix = prefix_bytes(&s.request(0));
    s.queue_skill(SkillPlacement::Changes, "changed row".into());
    s.queue_skill(invocation("call_1"), "whole".into());
    s.push_answers(vec![text("result".into())], &[]).unwrap();
    assert!(s.placed.is_empty(), "skill instructions have their own cap");
    assert_eq!(
        s.history[1].content,
        vec![text("changed row".into()), text("whole".into())]
    );
    let cut = s.history.len();
    let Preparation::Ready(prepared) = s
        .prepare(CompactionReason::Overflow, cut, false)
        .await
        .unwrap()
    else {
        panic!("expected a usable summary")
    };
    s.queue_skill(invocation("call_2"), "retained".into());
    s.push_answers(vec![text("tail".into())], &[0]).unwrap();
    assert!(matches!(
        s.install(prepared, None).unwrap(),
        Compacted::Accepted
    ));
    assert_eq!(s.history[0].content[1], text("changed row".into()));
    assert_eq!(s.history[0].content[2], text("whole".into()));
    assert!(!s.history[0].content.contains(&text("retained".into())));
    assert_eq!(s.history[1], msg(Role::User, "tail"));
    assert_eq!(s.history[2], msg(Role::System, "retained"));
    assert_eq!(prefix_bytes(&s.request(s.history.len())), prefix);
    let id = *s.id();
    let saved = s.history.clone();
    let rebuilt = rebuild_requests(&s.store, &id).unwrap();
    assert_eq!(prefix_bytes(&rebuilt[0]), prefix);
    drop(s);

    for current in [listing("changed"), lead_system_prompt(&[], false)] {
        let (mut deps, cfg) = fixture(dir.path());
        deps.system = with_note(current);
        deps.session = Some(CreatedSession::reopen(&deps.store, &id).unwrap());
        let s = Session::resume(deps, cfg).unwrap();
        assert_eq!(prefix_bytes(&s.request(s.history.len())), prefix);
        assert_eq!(s.history, saved);
        assert_eq!(
            s.skill_history.get("call_1"),
            Some((&invocation("call_1"), "whole"))
        );
        assert_eq!(
            s.skill_history.get("call_2"),
            Some((&invocation("call_2"), "retained"))
        );
    }
}

#[test]
fn restore_budget_keeps_recent_bodies_whole_and_identifies_the_others() {
    let mut history = crate::skill_history::SkillHistory::default();
    let old = "a".repeat(650);
    let recent = "b".repeat(650);
    history.record(0, invocation("call_1"), old.clone());
    history.record(1, invocation("call_2"), recent.clone());
    history.record(2, SkillPlacement::Changes, "c".repeat(500));
    history.record(3, SkillPlacement::Changes, "updated".into());
    let restored = history.restore(4, Some(15_000));
    assert_eq!(restored[0], text("updated".into()));
    assert_eq!(restored[1], text(recent.clone()));
    assert!(matches!(&restored[2], ContentBlock::Text { text, .. }
        if text.contains("notes") && text.contains("call_1") && !text.contains("aaaa")));
    assert_eq!(
        history.get("call_1"),
        Some((&invocation("call_1"), old.as_str()))
    );
    assert!(history.get("call_missing").is_none());
    let all = history.restore(4, None);
    assert_eq!(all[2..], [text(recent), text(old)]);
    assert!(history.restore(4, Some(1)).is_empty());

    // A newer body that fits alone must not erase the only reference to older text.
    let tight = history.restore(2, Some(12_000));
    let shown = format!("{tight:?}");
    assert!(shown.contains("call_1"));
    assert!(shown.contains("call_2") || shown.contains("bbbb"));
}

#[test]
fn only_updates_after_the_latest_compaction_count_against_refresh_on_resume() {
    use crate::skill_index::{SkillIndex, SkillRows};

    let mut history = crate::skill_history::SkillHistory::default();
    let old = "x".repeat(250);
    let new = "y".repeat(250);
    let additions = SkillRows::from([("new".into(), "new listing".into())]);
    let can_list = |history: &crate::skill_history::SkillHistory| {
        let mut index = SkillIndex::new(Some(11_000), BTreeMap::new());
        history.charge_changes(&mut index);
        index
            .changes(&SkillRows::new(), &additions, false)
            .is_some()
    };
    history.record(1, SkillPlacement::Changes, old.clone());
    assert!(!can_list(&history));
    history.replace(2);
    assert!(can_list(&history));
    history.record(2, SkillPlacement::Changes, new.clone());
    assert!(!can_list(&history));
    // The newer update is still present in the tail.
    assert_eq!(history.restore(2, Some(11_000)), [text(old)]);
    history.replace(2);
    // A later cut now includes both. Only the latest update fits.
    assert_eq!(history.restore(2, Some(11_000)), [text(new)]);
}

#[test]
fn combined_references_fit_at_the_exact_escaped_block_budget() {
    let mut h = crate::skill_history::SkillHistory::default();
    for id in ["old", "new\\<&"] {
        h.record(0, invocation(id), "x".repeat(900));
    }
    let first = "Saved skill notes (new\\&lt;&amp;)";
    let both = format!("{first}\nSaved skill notes (old)");
    let cost = crate::skill_index::change_cost(&both);
    assert_eq!(h.restore(1, Some(cost * 50)), vec![text(both)]);
    assert_eq!(
        h.restore(1, Some((cost - 1) * 50)),
        vec![text(first.into())]
    );
}

#[test]
fn a_small_body_can_share_the_budget_with_older_references() {
    use crate::skill_index::change_cost;

    let mut h = crate::skill_history::SkillHistory::default();
    h.record(0, invocation("old"), "x".repeat(900));
    h.record(0, invocation("new"), "tiny".into());
    let old = "Saved skill notes (old)";
    let both = format!("Saved skill notes (new)\n{old}");
    let compact = change_cost(&both);
    let expanded = change_cost("tiny") + change_cost(old);
    assert!(compact < expanded);
    assert_eq!(h.restore(1, Some(compact * 50)), [text(both)]);
    assert_eq!(
        h.restore(1, Some(expanded * 50)),
        [text("tiny".into()), text(old.into())]
    );
    assert_eq!(
        h.restore(1, Some(change_cost("tiny") * 50)),
        [text("tiny".into())]
    );

    // For a long id, even a single line inside a shared block costs more than the body.
    let mut h = crate::skill_history::SkillHistory::default();
    h.record(0, invocation(&"a".repeat(200)), "tiny".into());
    h.record(0, invocation("old"), "x".repeat(900));
    assert_eq!(
        h.restore(1, Some(expanded * 50)),
        [text("tiny".into()), text(old.into())]
    );
}
