use super::*;

#[tokio::test]
async fn lead_skills_follow_trust_in_chat_and_print() {
    for kind in [LaunchMode::Interactive, LaunchMode::Print] {
        for trusted in [true, false] {
            let f = Fixture::new();
            let dir = f.repo_path().join(".claude/skills/release");
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("SKILL.md"),
                "---\ndescription: Prepare notes.\n---\nstart-withheld",
            )
            .unwrap();
            let dir = f.repo_path().join(".fusor/commands/review");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("links.md"), "Check links.\nlinks-withheld").unwrap();
            let mut flags = vec![
                if trusted { "--trust" } else { "--no-trust" },
                "--no-delegate",
            ];
            if matches!(kind, LaunchMode::Print) {
                flags.extend(["-p", "start"]);
            }
            let mut launch = prepare_in(f.process(), &args(&flags), kind).await.unwrap();
            assert_eq!(
                launch.role_lines.contains("Found 1 skill and 1 command."),
                trusted
            );
            let fake = fake_lead(1);
            launch.deps.provider = fake.clone();
            let mut session = Session::new(launch.deps, launch.cfg).unwrap();
            session.run("start".into(), launch.cancel).await;
            let requests = fake.requests();
            let first = &requests[0];
            assert_eq!(first.tools.iter().filter(|t| t.name == "Skill").count(), 1);
            assert_eq!(
                first.system.last().unwrap().text.contains("Prepare notes."),
                trusted
            );
            assert_eq!(
                first
                    .system
                    .last()
                    .unwrap()
                    .text
                    .contains("review:links: Check links."),
                trusted
            );
            assert!(first.system.last().unwrap().cache);
            assert_eq!(first.system.iter().filter(|b| b.cache).count(), 1);
            assert!(!format!("{first:?}").contains("-withheld"));
        }
    }
}

#[tokio::test]
async fn a_skipped_command_keeps_the_extensions_link_and_warning_on_the_first_launch() {
    let f = Fixture::new();
    let flags = args(&["--trust", "--no-delegate"]);
    let mut history = fusor_tui::StartHistory::default();
    let dir = f.repo_path().join(".claude/commands");
    fs::create_dir_all(&dir).unwrap();
    for (i, show) in [true, true, false, true, false].into_iter().enumerate() {
        if i == 1 {
            fs::write(dir.join("bad name.md"), "Skipped").unwrap();
        }
        if i == 3 {
            fs::write(dir.join("notes.md"), "Ready").unwrap();
        }
        let mut run = prepare_in(f.process(), &flags, LaunchMode::Interactive)
            .await
            .unwrap();
        run.first_run.begin(&mut history, i > 0);
        assert_eq!(run.first_run.start.is_some(), show, "launch {i}");
        assert_eq!(
            run.first_run.role_notes.contains("invalid command name"),
            i == 1,
            "launch {i}: {}",
            run.first_run.role_notes
        );
        run.cancel.cancel();
    }
}
