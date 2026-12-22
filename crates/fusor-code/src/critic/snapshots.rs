//! The launch decision belongs to the lead, even when no sidekick can run.

use fusor_agent::CreatedSession;
use fusor_config::{ConfigPaths, TrustState};

use super::Choice;

/// Bind the folder at launch. Opening it waits for a request with review enabled.
pub(crate) fn bind(
    lead: CreatedSession,
    paths: &ConfigPaths,
    trust: TrustState,
    critic: &Choice,
) -> CreatedSession {
    if critic.selected.is_some() {
        lead.with_snapshots(paths.clone(), trust, true)
            .with_critic_rounds(critic.controls.rounds)
    } else {
        lead.with_snapshots(paths.clone(), trust, false)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use clap::Parser;
    use fusor_agent::changes::Revision;
    use fusor_agent::{FakeProvider, Session, TurnOutcome};
    use fusor_config::{TrustState, load_settings};
    use fusor_protocol::{Access, ModelRef, ProviderId};

    use crate::access::{Snapshot, tests::scripted};
    use crate::critic::{Choice, Selected, resolved};
    use crate::headless::ModelSource;
    use crate::launch::{
        Launch, LaunchMode, prepare_access,
        tests::{Fixture, fake_lead},
    };
    use crate::prechat::Asker;

    async fn solo(f: &Fixture, mode: LaunchMode) -> (Launch, Arc<FakeProvider>) {
        let process = f.process();
        let paths = process.paths.clone();
        let trust = TrustState::Trusted;
        let (settings, _) = load_settings(&paths, &process.fs, trust, None);
        let mut flags = vec![
            "fusor",
            "--trust",
            "--no-delegate",
            "--model",
            "opus",
            "--critic-depth",
            "diff",
            "--critic-rounds",
            "2",
        ];
        if mode == LaunchMode::Print {
            flags.extend(["-p", "hello"]);
        }
        let args = crate::Cli::parse_from(flags).run;
        let mut run = prepare_access(
            process,
            &args,
            mode,
            None,
            None::<Asker<'_>>,
            |_, _, _, _| Ok(scripted(Snapshot::missing(), false, &[])),
            None,
        )
        .await
        .unwrap();
        assert!(run.sup.is_none());
        // Exercise snapshot capture alone with a scripted lead.
        let critic = Choice {
            selected: Some(Selected {
                resolved: resolved(ModelRef {
                    provider: ProviderId::Anthropic,
                    model: "claude-fable-5-2".into(),
                }),
                access: Access::Metered,
            }),
            source: ModelSource::Flag("--critic-model"),
            automatic: false,
            controls: args.critic.controls(&settings),
        };
        let lead = run.deps.session.take().unwrap();
        run.deps.session = Some(super::bind(lead, &paths, trust, &critic));
        assert!(!paths.fusor_dir.join("repos").exists());
        let fake = fake_lead(1);
        run.deps.provider = fake.clone();

        (run, fake)
    }

    #[tokio::test]
    async fn a_solo_lead_can_take_snapshots_without_starting_a_supervisor() {
        for mode in [LaunchMode::Interactive, LaunchMode::Print] {
            let f = Fixture::new();
            let (run, fake) = solo(&f, mode).await;
            let mut session = Session::new(run.deps, run.cfg).unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            session.on_proposal(move |proposal| {
                let Revision::Snapshots { delta, .. } = proposal.revision else {
                    panic!("trusted solo snapshot unavailable")
                };
                tx.send(delta.changes.len()).unwrap();
            });
            assert!(matches!(
                session.run("hello".into(), run.cancel).await,
                TurnOutcome::Completed { .. }
            ));
            assert_eq!(fake.requests().len(), 1);
            assert_eq!(rx.try_recv().unwrap(), 0);
            let log = run.store.read_log(session.id()).unwrap();
            assert!(log.iter().any(|r| matches!(
                r.event,
                fusor_protocol::LogEvent::CriticStarted { rounds: 2, .. }
            )));
        }
    }

    #[tokio::test]
    async fn print_keeps_the_answer_and_failed_status_after_exhausting_lead_backoff() {
        use crate::headless::{OutputFormat, drive};
        use fusor_agent::{ScriptedTurn, critic::Client};
        use fusor_git::fusorignore::SessionIgnore;
        use fusor_protocol::{ContentBlock, ErrorClass, Message, Role, StopReason};
        use fusor_provider::{ProviderError, retry::FakeClock};
        use serde_json::{Value, json};

        // Drive the real printer with a fake clock so even the last backoff
        // costs no wall time. Capture stdout separately from diagnostics.
        const CHILD: &str = "FUSOR_TEST_EXHAUSTED_BACKOFF";
        let Ok(format) = std::env::var(CHILD) else {
            for format in ["text", "json", "stream-json"] {
                let out = std::process::Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        std::thread::current().name().unwrap(),
                        "--nocapture",
                    ])
                    .env(CHILD, format)
                    .output()
                    .unwrap();
                let err = String::from_utf8(out.stderr).unwrap();
                assert!(out.status.success(), "{err}");
                assert!(
                    err.contains("Showing its earlier answer.") && err.contains("failed (dropped)"),
                    "{err}"
                );
                let stdout = String::from_utf8(out.stdout).unwrap();
                if format == "text" {
                    assert_eq!(stdout.lines().filter(|s| *s == "earlier answer").count(), 1);
                } else {
                    let result = stdout
                        .lines()
                        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                        .find(|v| v["type"] == "result")
                        .unwrap();
                    assert_eq!(result["result"], "earlier answer");
                    assert_eq!(result["is_error"], true);
                    assert_eq!(result["fusor"]["outcome"]["error_class"], "dropped");
                    assert_eq!(result["fusor"]["outcome"]["exit_code"], crate::exit::FAILED);
                }
            }
            return;
        };
        let fixture = Fixture::new();
        let (mut run, _) = solo(&fixture, LaunchMode::Print).await;
        let turn = |block, stop| {
            Ok(ScriptedTurn {
                message: Message {
                    role: Role::Assistant,
                    content: vec![block],
                },
                usage: Default::default(),
                stop,
            })
        };
        let end = |text: &str| {
            turn(
                ContentBlock::Text {
                    text: text.into(),
                    extra: Default::default(),
                },
                StopReason::EndTurn,
            )
        };
        let write = ContentBlock::ToolUse {
            id: "edit".into(),
            name: "Write".into(),
            input: json!({"file_path":"new.txt","content":"first"}),
            extra: Default::default(),
        };
        let mut script = vec![turn(write, StopReason::ToolUse), end("earlier answer")];
        let attempts = run.cfg.retry.max_backoff_attempts + 1;
        script.extend((0..attempts).map(|_| {
            Err(ProviderError {
                class: ErrorClass::Dropped,
                status: None,
                message: "lost connection".into(),
                usage: None,
            })
        }));
        let fake = Arc::new(FakeProvider::new(script));
        run.deps.provider = fake.clone();
        run.deps.policy.mode = fusor_policy::PermissionMode::BypassPermissions;
        run.deps.clock = Arc::new(FakeClock::new());
        let paths = fixture.process().paths;
        let ignore =
            SessionIgnore::load(&paths.project_root, &paths.fusor_dir, None, None).unwrap();
        let critic = Client {
            depth: fusor_protocol::critic::Depth::Diff,
            provider: Arc::new(FakeProvider::new(vec![end(
                r#"{"findings":[{"path":"new.txt","line":1,"severity":"major","problem":"Wrong value."}]}"#,
            )])),
            model: ModelRef {
                provider: ProviderId::Anthropic,
                model: "claude-fable-5-2".into(),
            },
            ignore: Arc::new(ignore),
            context_percent: 75,
            limits: Default::default(),
        };
        run.deps.session = Some(run.deps.session.take().unwrap().with_critic(critic));
        let format = match format.as_str() {
            "text" => OutputFormat::Text,
            "json" => OutputFormat::Json,
            _ => OutputFormat::StreamJson,
        };
        assert_eq!(drive(run, format).await, crate::exit::FAILED);
        assert_eq!(fake.requests().len(), 2 + attempts as usize);
    }

    #[tokio::test]
    async fn print_reports_snapshot_fallback_once_on_stderr() {
        use crate::headless::{OutputFormat, drive};
        use fusor_agent::changes::FALLBACK;

        // Run the actual printer with separate stdout and stderr pipes.
        const CHILD: &str = "FUSOR_TEST_SNAPSHOT_STDERR";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stderr = String::from_utf8(out.stderr).unwrap();
            let stdout = String::from_utf8(out.stdout).unwrap();
            assert!(out.status.success(), "{stdout}{stderr}");
            let notice = format!("fusor: {FALLBACK}");
            assert_eq!(
                stderr.lines().filter(|line| *line == notice).count(),
                1,
                "{stderr}"
            );
            assert!(!stdout.contains(FALLBACK));
            assert!(stdout.contains(r#""subtype":"success""#), "{stdout}");
            return;
        }

        let f = Fixture::new();
        let (run, fake) = solo(&f, LaunchMode::Print).await;
        // Break capture after launch. An unsafe ignore file must stop the walk.
        std::os::unix::fs::symlink("missing", run.deps.project_root.join(".fusorignore")).unwrap();
        assert_eq!(drive(run, OutputFormat::Json).await, crate::exit::OK);
        assert_eq!(fake.requests().len(), 1);
    }
}
