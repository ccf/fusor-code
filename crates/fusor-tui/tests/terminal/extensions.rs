use super::*;
use fusor_agent::rebuild_requests;
use fusor_store::SessionStore;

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
    rig.see("Found 1 skill and 1 command.");
    rig.send("/rel");
    rig.see("[day] Write the release notes.");
    rig.send("\t");
    rig.see("› /release");
    rig.send("Friday\r");
    rig.see("you typed /release");
    // The question takes keys once it is drawn and the person has paused.
    std::thread::sleep(Duration::from_millis(1200));
    rig.send("y");
    rig.see("the notes are done");
    rig.see(READY);
    rig.send("/review:links docs and site\r");
    rig.see("you typed /review:links");
    std::thread::sleep(Duration::from_millis(1200));
    rig.send("y");
    rig.see("the links are fine");
    rig.see(READY);
    rig.send("/extensions\r");
    rig.see("look for changes");
    let screen = rig.screen();
    assert!(
        screen.contains("Personal") && screen.contains("This project"),
        "{screen}"
    );
    rig.send(" ");
    rig.see("space turn on");
    rig.send("\x1b");
    rig.see("› ");
    std::thread::sleep(Duration::from_millis(1200));
    rig.send("/rev");
    rig.see("› /rev");
    assert!(!rig.screen().contains("/review:links Check"));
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
