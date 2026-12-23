//! What a resume takes from the sidekick, or None, last chosen in chat.

use super::*;
use fusor_protocol::LogEvent;
use fusor_supervisor::SidekickChange;

const PLAIN: &[&str] = &["--trust"];

fn haiku() -> ModelRef {
    model(ProviderId::Anthropic, "claude-haiku-5-5")
}

fn both_keys(f: &Fixture) -> Process {
    let mut process = f.process();
    let key = SWITCH_KEY.into();
    process.env.insert("OPENAI_API_KEY".into(), key);
    process
}

/// The person's own settings.
fn save(f: &Fixture, settings: serde_json::Value) {
    let dir = f.process().paths.fusor_dir;
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("settings.json"), settings.to_string()).unwrap();
}

async fn resumed(
    process: Process,
    id: SessionId,
    kind: LaunchMode,
    flags: &[&str],
) -> Result<Launch, u8> {
    let prompt: &[&str] = match kind {
        LaunchMode::Print => &["-p", "go on"],
        LaunchMode::Interactive => &[],
    };
    let flags = args(&[prompt, flags].concat());
    prepare_resuming(process, &flags, kind, Some(id)).await
}

/// Ends the launch and waits until another can take the session.
async fn close(run: Launch, id: &SessionId) {
    let store = run.store.clone();
    run.cancel.cancel();
    drop(run);
    wait_for_lead_lock(&store, id).await;
}

/// Resumes the session on Sonnet and picks `to`, or None, as `/model` does.
async fn choose(f: &Fixture, id: SessionId, to: Option<ModelRef>) {
    let flags = ["--trust", "--sidekick-model", "sonnet"];
    let run = resumed(both_keys(f), id, LaunchMode::Interactive, &flags)
        .await
        .unwrap();
    let sup = run.sup.as_ref().unwrap();
    match to {
        None => sup.choose_no_sidekick().unwrap(),
        Some(to) => {
            let with = (run.pair)(&run.cfg.model, &to);
            sup.change_sidekick(SidekickChange {
                lead: run.cfg.model.clone(),
                provider: Some(fake_lead_at(to.provider, 0)),
                model: to,
                effort: with.sidekick_effort,
                cache_intent: with.cache_intent,
                fusion: None,
                profile: Some(with.label),
                confirmed: true,
            })
            .unwrap();
        }
    }
    close(run, &id).await;
}

fn side_row(run: &Launch) -> &str {
    run.role_lines.lines().nth(1).unwrap()
}

const CHOSE_NONE: &str = "off: you chose no sidekick in this session";

#[tokio::test(flavor = "multi_thread")]
async fn resume_takes_the_last_sidekick_or_none_chosen_in_chat() {
    let f = Fixture::new();
    save(&f, json!({"sidekick": {"model": "sonnet"}}));
    let id = delegated_session(&f, &[]).await;
    let kinds = [LaunchMode::Interactive, LaunchMode::Print];
    for to in [Some(luna()), None, Some(haiku())] {
        choose(&f, id, to.clone()).await;
        // A second resume finds the same choice.
        for kind in kinds {
            let run = resumed(both_keys(&f), id, kind, PLAIN).await.unwrap();
            assert_eq!(run.sidekick(), to, "{kind:?}");
            assert!(side_row(&run).contains("session"), "{}", run.role_lines);
            assert_eq!(run.none_chosen, to.is_none());
            assert_eq!(run.delegation == CHOSE_NONE, to.is_none());
            close(run, &id).await;
        }
    }
    // A resume that only restores a choice writes none.
    let store = SessionStore::open(&f.process().paths.fusor_dir).unwrap();
    let log = store.read_log(&id).unwrap();
    let choices = |r: &&fusor_store::LogRecord| {
        matches!(
            r.event,
            LogEvent::ModelSwitch { .. } | LogEvent::RoleDisabled { .. }
        )
    };
    assert_eq!(log.iter().filter(choices).count(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_resume_without_a_sidekick_choice_reads_settings() {
    let f = Fixture::new();
    let id = delegated_session(&f, &[]).await;
    for (saved, expected) in [
        ("haiku", Some(haiku())),
        ("none", None),
        ("openai:gpt-6-luna", Some(luna())),
    ] {
        save(&f, json!({"sidekick": {"model": saved}}));
        let kind = LaunchMode::Interactive;
        let run = resumed(both_keys(&f), id, kind, PLAIN).await.unwrap();
        assert_eq!(run.sidekick(), expected);
        assert!(!side_row(&run).contains("session"), "{}", run.role_lines);
        // A saved None is not a choice made in this chat.
        assert!(!run.none_chosen);
        close(run, &id).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_flag_or_policy_overrides_the_restored_sidekick() {
    let f = Fixture::new();
    let id = delegated_session(&f, &[]).await;
    let team = f.repo_path().join("team.json");
    fs::write(&team, r#"{"sidekick":{"model":"haiku"}}"#).unwrap();
    let managed = f.home.path().join("managed");
    fs::create_dir(&managed).unwrap();
    fs::write(
        managed.join("managed-settings.json"),
        r#"{"sidekick":{"model":"haiku"}}"#,
    )
    .unwrap();
    for last in [Some(luna()), None] {
        choose(&f, id, last).await;
        for (flags, policy, expected, source) in [
            (
                &["--sidekick-model", "haiku"][..],
                false,
                Some(haiku()),
                "--sidekick-model",
            ),
            (
                &["--settings", "team.json"],
                false,
                Some(haiku()),
                "team.json",
            ),
            (&[], true, Some(haiku()), "managed"),
            (
                &["--sidekick-model", "sonnet"],
                true,
                Some(haiku()),
                "managed",
            ),
            (
                &["--sidekick-model", "none"],
                false,
                None,
                "--sidekick-model",
            ),
            (&["--no-delegate"], false, None, "--no-delegate"),
        ] {
            let mut process = both_keys(&f);
            process.paths.managed_dir = policy.then(|| managed.clone());
            let flags = [PLAIN, flags].concat();
            let run = resumed(process, id, LaunchMode::Interactive, &flags)
                .await
                .unwrap();
            assert_eq!(run.sidekick(), expected, "{flags:?} {policy}");
            assert!(side_row(&run).contains(source), "{}", run.role_lines);
            assert!(!run.none_chosen, "{flags:?}");
            assert_ne!(run.delegation, CHOSE_NONE, "{flags:?}");
            close(run, &id).await;
        }
    }
}

/// Resumes with only the lead's key, and answers a question with this row.
async fn ask(
    f: &Fixture,
    id: SessionId,
    answer: Option<usize>,
) -> (Result<Launch, u8>, Vec<Question>) {
    let mut p = f.process();
    p.env.insert("TERM".into(), "xterm".into());
    let flags = args(PLAIN);
    let mut io = Screen::new(unexpected_login);
    io.folder = first_run::unattended(&p, &flags).unwrap();
    io.answer = answer;
    let run = prepare_access(
        p,
        &flags,
        LaunchMode::Interactive,
        Some(id),
        Some(&mut io),
        |_, _, _, _| Ok(scripted(Snapshot::missing(), false, &[])),
        None,
    )
    .await;
    (run, io.questions)
}

/// Adds a task that a quit parked, as `t1`.
fn park_a_task(f: &Fixture, id: &SessionId) {
    use fusor_protocol::task::{GitSha, TaskState};

    let store = SessionStore::open(&f.process().paths.fusor_dir).unwrap();
    let lock = store.lock_session(id).unwrap().unwrap();
    let JournalEntry::TaskClaimed {
        task,
        mut envelope,
        brief,
    } = scout_claim()
    else {
        unreachable!()
    };
    // A private query, which a restart does not withdraw.
    envelope.base_sha = Some(GitSha::parse(&"a".repeat(40)).unwrap());
    for entry in [
        JournalEntry::TaskClaimed {
            task,
            envelope,
            brief,
        },
        JournalEntry::TaskMoved {
            task,
            from: TaskState::Queued,
            to: TaskState::Parked,
            event: "RunLimit".into(),
            attempt: 0,
            elapsed: None,
        },
        JournalEntry::Parked {
            task,
            reason: "user_quit".into(),
        },
    ] {
        store.journal_append(&lock, &entry).unwrap();
    }
}

/// None waits for every task in chat, and so does a None that launch would record.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_without_a_sidekick_is_not_kept_while_a_task_is_unfinished() {
    let f = Fixture::new();
    let id = delegated_session(&f, &[]).await;
    choose(&f, id, Some(luna())).await;
    park_a_task(&f, &id);
    let store = SessionStore::open(&f.process().paths.fusor_dir).unwrap();
    let before = store.read_log(&id).unwrap();
    let (_, questions) = ask(&f, id, None).await;
    let row = questions[0]
        .rows
        .iter()
        .position(|r| r.label == "Use Opus 5.5 alone for this session");
    let (run, _) = ask(&f, id, row).await;
    let run = run.unwrap();
    assert!(run.sup.is_none() && !run.none_chosen);
    assert_eq!(run.unfinished_note.as_deref(), Some(LEFT));
    close(run, &id).await;
    assert_eq!(store.read_log(&id).unwrap(), before);

    // With the key back, the sidekick is the session's again. This fixture has no private copy
    // to restore the task in, and a supervisor that cannot start leaves it named too.
    let run = resumed(both_keys(&f), id, LaunchMode::Interactive, PLAIN)
        .await
        .unwrap();
    assert!(run.delegation.contains("cannot resume the delegated tasks"));
    assert_eq!(run.unfinished_note.as_deref(), Some(LEFT_SOLO));
    close(run, &id).await;
}

const LEFT_SOLO: &str = "t1 is not finished, and delegation is off.";
const LEFT: &str = "t1 is not finished, and delegation is off. Resume this session with \
                    --sidekick-model NAME to finish or cancel it.";

/// The lead alone has no tool for the task, so the person is told how to get it back.
#[tokio::test(flavor = "multi_thread")]
async fn a_resume_on_none_names_a_task_left_by_a_run_with_the_flag() {
    let f = Fixture::new();
    let id = delegated_session(&f, &[]).await;
    choose(&f, id, None).await;
    park_a_task(&f, &id);
    for kind in [LaunchMode::Interactive, LaunchMode::Print] {
        for (flags, note) in [(PLAIN, LEFT), (&["--trust", "--no-delegate"], LEFT_SOLO)] {
            let run = resumed(both_keys(&f), id, kind, flags).await.unwrap();
            assert!(run.sup.is_none());
            assert_eq!(run.unfinished, [fusor_protocol::task::TaskId(1)]);
            assert_eq!(run.unfinished_note.as_deref(), Some(note), "{kind:?}");
            close(run, &id).await;
        }
    }
}

/// The last the lead was told is that new tasks are refused, until Fusor says otherwise.
#[tokio::test(flavor = "multi_thread")]
async fn a_sidekick_after_a_recorded_none_tells_the_lead_it_can_delegate() {
    let f = Fixture::new();
    let id = delegated_session(&f, &[]).await;
    let flags = ["--trust", "--sidekick-model", "haiku"];
    for last in [None, Some(luna())] {
        choose(&f, id, last.clone()).await;
        let run = resumed(both_keys(&f), id, LaunchMode::Interactive, &flags)
            .await
            .unwrap();
        assert!(run.own_sidekick);
        let inbox = run.deps.inbox.clone().unwrap();
        let events = inbox.at_safe_point().await.events;
        let open = events.iter().filter(|e| {
            e.text.contains("status=\"open\"") && e.text.contains(&haiku().to_string())
        });
        assert_eq!(open.count(), usize::from(last.is_none()));
        drop(inbox);
        close(run, &id).await;
    }
}

/// As for a last lead: chat asks, `-p` stops, and the answer is the session's from then on.
#[tokio::test(flavor = "multi_thread")]
async fn a_last_sidekick_without_its_key_asks_in_chat_and_stops_in_print() {
    for (label, answer) in [
        ("Use Opus 5.5 ✦ Haiku 5.5 for this session", Some(haiku())),
        ("Use Opus 5.5 alone for this session", None),
    ] {
        let f = Fixture::new();
        let id = delegated_session(&f, &[]).await;
        choose(&f, id, Some(luna())).await;
        let store = SessionStore::open(&f.process().paths.fusor_dir).unwrap();
        let before = store.read_log(&id).unwrap();
        // Only the lead's key is left.
        let print = resumed(f.process(), id, LaunchMode::Print, PLAIN).await;
        assert_eq!(print.err(), Some(exit::USAGE));
        assert_eq!(store.read_log(&id).unwrap(), before);

        let ask = async |answer| ask(&f, id, answer).await;
        let (quit, questions) = ask(None).await;
        assert_eq!(quit.err(), Some(exit::USAGE));
        assert_eq!(store.read_log(&id).unwrap(), before);
        assert_eq!(
            questions[0].text,
            [
                "This session's sidekick is GPT-6 Luna (openai:gpt-6-luna), but no OpenAI key was found."
            ]
        );
        let labels: Vec<_> = questions[0].rows.iter().map(|r| r.label.as_str()).collect();
        assert!(labels.contains(&"Enter an OpenAI key"), "{labels:?}");
        let row = labels.iter().position(|l| *l == label).expect(label);

        let (run, _) = ask(Some(row)).await;
        let run = run.unwrap();
        assert_eq!(run.sidekick(), answer);
        // `/model save` leaves the saved sidekick alone after an answer that only drops it.
        assert!(!run.none_chosen);
        close(run, &id).await;
        let last = store.read_log(&id).unwrap().pop().unwrap().event;
        match &answer {
            Some(to) => assert!(matches!(&last, LogEvent::ModelSwitch {
                role: AgentRole::Sidekick, from: Some(from), to: now, ..
            } if *from == luna() && now == to)),
            None => assert!(matches!(&last, LogEvent::RoleDisabled {
                role: AgentRole::Sidekick, from: Some(from),
            } if *from == luna())),
        }
        // Nothing is asked again, in chat or in print.
        let (run, questions) = ask(None).await;
        let run = run.unwrap();
        assert!(questions.is_empty());
        assert_eq!(run.sidekick(), answer);
        close(run, &id).await;
        let run = resumed(f.process(), id, LaunchMode::Print, PLAIN).await;
        assert_eq!(run.unwrap().sidekick(), answer);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sidekick_changed_during_launch_stops_the_resume() {
    let f = Fixture::new();
    let id = delegated_session(&f, &[]).await;
    let store = SessionStore::open(&f.process().paths.fusor_dir).unwrap();
    let planned = Recorded::read(&store, &id).unwrap();
    assert_eq!(planned.sidekick, None);
    choose(&f, id, None).await;
    let now = Recorded::read(&store, &id).unwrap();
    assert_eq!(now.sidekick.as_deref(), Some("none"));
    let prices = stats::prices(&f.process().paths.fusor_dir).unwrap();
    let meter = SpendMeter::new(None, None);
    let stale = reopen(&store, &id, &prices, &meter, Some(&planned));
    assert_eq!(stale.err(), Some(exit::USAGE));
    assert!(reopen(&store, &id, &prices, &meter, Some(&now)).is_ok());
}
