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
