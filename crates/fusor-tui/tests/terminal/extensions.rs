use super::*;
use fusor_agent::rebuild_requests;
use fusor_store::SessionStore;

#[test]
fn clear_shows_a_changed_extension_count_once_and_keeps_the_original_warning() {
    let home = Rig::home(false, vec![]);
    let dir = home.path().join("project/.claude/commands");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("bad name.md"), "Not loaded.").unwrap();
    let mut rig = Rig::spawn_in(open(100), false, home, &[]);
    rig.assert_launch_row("Check /extensions");
    rig.clear_chat();
    fs::write(dir.join("notes.md"), "Prepare notes.").unwrap();
    rig.clear_chat();
    rig.assert_launch_row("1 command is on: /extensions");
    rig.clear_chat();
    let history = rig.screen_with_history();
    let text = history
        .replace("│ ", "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for line in [
        "Check /extensions",
        "invalid command name",
        "1 command is on: /extensions",
    ] {
        assert_eq!(text.matches(line).count(), 1, "{line} in {history}");
    }
    assert_eq!(text.matches("Your code goes to Anthropic.").count(), 2);
    assert!(!text.contains("0 skills") && !text.contains("0 commands"));
    rig.quit();
}

/// From the files on disk to the request that the model receives.
#[test]
fn a_skill_and_a_command_run_from_the_menu() {
    let home = Rig::home(
        false,
        vec![reply("the notes are done"), reply("the links are fine")],
    );
    let put = |path: &str, body: &str| {
        let path = home.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    };
    put(
        "project/.claude/skills/release/SKILL.md",
        "---\ndescription: Write the release notes.\nargument-hint: '[day]'\n---\nNotes for $0, please.",
    );
    put(
        ".claude/commands/review/links.md",
        "Check the links.\nLook in $ARGUMENTS.",
    );
    let mut rig = Rig::spawn_in(open(100), false, home.clone(), &[]);
    rig.see("1 skill and 1 command are on: /extensions");
    rig.send("/rel");
    rig.see("[day]  Write the release notes.");
    rig.send("\t");
    rig.see("› /release");
    rig.send("Friday\r");
    rig.see("the notes are done");
    rig.see(READY);
    rig.send("/review:links docs and site\r");
    rig.see("the links are fine");
    rig.see(READY);
    // Typing the name is the approval.
    assert!(!rig.output.contains("Allow Skill?"), "{}", rig.output);
    rig.send("/extensions\r");
    rig.see("look for changes");
    let screen = rig.screen();
    assert!(
        screen.contains("Personal") && screen.contains("This project"),
        "{screen}"
    );
    rig.send(" ");
    rig.see("Space turn on");
    rig.send("\x1b");
    rig.see("› ");
    rig.see(READY);
    let history = rig.screen_with_history();
    for line in ["› /release Friday", "› /review:links docs and site"] {
        assert_eq!(history.matches(line).count(), 1, "{history}");
    }
    assert!(!history.contains("› /extensions"), "{history}");
    std::thread::sleep(Duration::from_millis(1200));
    rig.send("/rev");
    rig.see("› /rev");
    assert!(
        !rig.screen()
            .lines()
            .any(|s| s.contains("/review:links") && s.contains("Check"))
    );
    rig.send("\x15");
    rig.quit();

    let fusor = home.path().join(".fusor");
    let settings: Value =
        serde_json::from_slice(&fs::read(fusor.join("settings.json")).unwrap()).unwrap();
    assert_eq!(settings["skills"]["review:links"]["enabled"], false);
    let store = SessionStore::open(&fusor).unwrap();
    let id = store.latest_lead().unwrap().unwrap();
    let requests = rebuild_requests(&store, &id).unwrap();
    assert_eq!(requests.len(), 2);
    let sent = |i: usize| format!("{:?}", requests[i].messages);
    assert!(sent(0).contains("/release Friday") && sent(0).contains("Notes for Friday, please."));
    assert!(!sent(0).contains("Look in"));
    assert!(sent(1).contains("/review:links docs and site"));
    assert_eq!(sent(1).matches("Look in docs and site.").count(), 1);
    assert_eq!(requests[0].system, requests[1].system);
}

/// A project's command with a shell substitution, from the question to the request, and
/// from a failure back to the input line.
#[test]
fn a_projects_shell_substitution_asks_once_and_fills_in_the_request() {
    let home = Rig::home(false, vec![reply("looks fine"), reply("looks fine too")]);
    let put = |path: &str, body: &str| {
        let path = home.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    };
    put(
        "project/.claude/commands/look.md",
        "Look at this list:\n!`cat $0`\nSay $0.",
    );
    put("project/list.txt", "first $0 line\nsecond line\n");
    put(".claude/commands/broken.md", "Now !`cat missing-file`.");
    let mut rig = Rig::spawn_in(open(100), false, home.clone(), &[]);
    rig.assert_launch_row("2 commands are on: /extensions");
    rig.send("/look list.txt\r");
    rig.see("The look command wants to run a command");
    rig.see("cat 'list.txt'");
    rig.see("Yes, and don't ask again until that file changes. Other values of $0 may still ask.");
    // The question takes keys once it is drawn and the person has paused.
    std::thread::sleep(Duration::from_millis(1200));
    rig.send("y");
    rig.see("looks fine");
    rig.see(READY);
    rig.send("/broken\r");
    rig.see("not sent: /broken: `cat missing-file` failed");
    rig.see("› /broken");
    rig.send("\x15");
    // The same command again asks nothing.
    rig.send("/look list.txt\r");
    rig.see("looks fine too");
    rig.see(READY);
    assert!(!rig.output.contains("Allow Skill?"), "{}", rig.output);
    rig.quit();

    let fusor = home.path().join(".fusor");
    let trust: Value =
        serde_json::from_slice(&fs::read(fusor.join("trust.json")).unwrap()).unwrap();
    assert_eq!(
        trust["content"]["skill_command"].as_array().unwrap().len(),
        1
    );
    let store = SessionStore::open(&fusor).unwrap();
    let id = store.latest_lead().unwrap().unwrap();
    let requests = rebuild_requests(&store, &id).unwrap();
    assert_eq!(requests.len(), 2);
    let sent = |i: usize| format!("{:?}", requests[i].messages);
    assert!(sent(0).contains("/look list.txt") && sent(0).contains("Say list.txt."));
    assert_eq!(
        sent(0)
            .matches("first $0 line\\nsecond line</untrusted-data")
            .count(),
        1
    );
    assert!(!sent(1).contains("missing-file"));
    assert_eq!(sent(1).matches("Say list.txt.").count(), 2);
}

/// From the files on disk to the requests of two tasks, one of whose briefs names a skill.
#[test]
fn a_sidekick_loads_the_skill_its_brief_names() {
    let task = |step: &str, skills: Value| {
        json!({"type":"tool_use", "id":format!("d{step}"), "name":"Delegate", "input":{
            "action":"start", "step":step, "brief":{
                "kind":"query", "goal":"check the links", "files":[], "constraints":[],
                "acceptance":[], "may_edit_tests":false, "capabilities":{},
                "budget":{"usd_cents":100, "wall_clock_s":600}, "skills":skills
            }
        }})
    };
    let step = |id: &str| {
        json!({"type":"tool_use", "id":id, "name":"Plan",
            "input":{"action":"add","text":"check"}})
    };
    let load = |id: &str| {
        json!({"type":"tool_use", "id":id, "name":"Skill",
            "input":{"name":"links","arguments":"docs"}})
    };
    let report = |id: &str| {
        json!({"type":"tool_use", "id":id, "name":"Report", "input":{
            "claimed_status":"done", "findings":[], "open_questions":[], "notes":"checked"
        }})
    };
    let home = Rig::home(
        false,
        vec![
            step("p1"),
            task("s1", json!(["links"])),
            reply("the first is under way"),
            step("p2"),
            task("s2", json!(["style"])),
            reply("the second is under way"),
            reply("both are checked"),
        ],
    );
    trust::commit(&home);
    let side = vec![load("k1"), report("r1"), load("k2"), report("r2")];
    let script = home.path().join("side.json");
    fs::write(&script, serde_json::to_vec(&(false, side)).unwrap()).unwrap();
    fs::write(
        home.path().join(".fusor/settings.json"),
        r#"{"launchBanner":"off","sidekick":{"model":"openai:gpt-6-luna"}}"#,
    )
    .unwrap();
    for (name, text) in [
        ("links", "Check links.\nLook in $ARGUMENTS."),
        ("style", "Keep the style.\nBody of style."),
    ] {
        let dir = home.path().join("project/.claude/skills").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("SKILL.md"), text).unwrap();
    }
    let project = home.path().join("project");
    let mut rig = Rig::bare(
        home.clone(),
        &project,
        &["--trust"],
        &[
            ("ANTHROPIC_API_KEY", "sk-ant-test-key"),
            ("OPENAI_API_KEY", "sk-FAKE-openai"),
            ("FUSOR_FAKE_PROVIDER_OPENAI", script.to_str().unwrap()),
        ],
        READY,
    );
    rig.assert_launch_row("2 skills are on: /extensions");
    rig.send("check it\r");
    // No rule allows it, so it is a question of the task.
    rig.see("Waiting for your answer");
    std::thread::sleep(Duration::from_millis(1200));
    rig.send("y");
    // A name that is not on its list is not a question of the second one.
    rig.see("both are checked");
    rig.see(READY);
    rig.quit();

    let store = SessionStore::open(&home.path().join(".fusor")).unwrap();
    let lead = store.latest_lead().unwrap().unwrap();
    let mut tasks: Vec<_> = store.children(&lead).unwrap().ids;
    tasks.sort_by_key(|id| store.meta(id).unwrap().created_at);
    assert_eq!(tasks.len(), 2);
    let sent = |task: usize| -> Vec<String> {
        let requests = rebuild_requests(&store, &tasks[task]).unwrap();
        let text = requests.iter().map(|r| format!("{:?}", r.messages));
        text.collect()
    };
    let (first, second) = (sent(0), sent(1));
    assert_eq!((first.len(), second.len()), (2, 2));
    assert!(first[0].contains("links: Check links.") && !first[0].contains("Look in docs."));
    assert_eq!(first[1].matches("Look in docs.").count(), 1);
    assert!(!first[1].contains("Keep the style"));
    assert!(second[0].contains("style: Keep the style."));
    assert!(!second[1].contains("Check links") && !second[1].contains("Look in docs"));
}
