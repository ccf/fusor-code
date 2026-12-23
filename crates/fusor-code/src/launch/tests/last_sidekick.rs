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
const STILL_LOST: &str = "off: the session's sidekick, GPT-6 Luna, still cannot run because no \
                          OpenAI API key was found";
const STILL_LOST_NOTE: &str = "This session's sidekick, GPT-6 Luna, still cannot run because no \
                               OpenAI API key was found. The lead works alone";
const COMES_BACK: &str = "GPT-6 Luna comes back on a resume where it can run. To keep None, use \
                          /model sidekick none in the chat.";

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

/// Adds a task that a quit parked, as `t1`, with the private copy it needs to go on. `moved`
/// is false where recovery found it still queued, and left it.
fn leave_a_task(f: &Fixture, id: &SessionId, moved: bool) {
    use fusor_protocol::journal::{BranchState, LandMode};
    use fusor_protocol::task::{GitSha, TaskState};

    let paths = f.process().paths;
    let user = fusor_git::UserRepo::discover(&f.repo_path()).unwrap();
    let copy = format!("repos/{}.git", user.repo_hash());
    fs::create_dir_all(paths.fusor_dir.join(&copy)).unwrap();
    let store = SessionStore::open(&paths.fusor_dir).unwrap();
    let lock = store.lock_session(id).unwrap().unwrap();
    let base = GitSha::parse(&"a".repeat(40)).unwrap();
    let init = JournalEntry::SessionInit {
        // Another folder, so recovery leaves the journal as it is.
        repo: "/elsewhere".into(),
        harness_repo: paths.fusor_dir.join(copy),
        integration_ref: "refs/fusor/integration".into(),
        base: base.clone(),
        branch: BranchState::Branch("main".into()),
        attended: true,
        land: LandMode::Attended,
        approve_exec_config: false,
        policy_hashes: BTreeMap::new(),
    };
    store.journal_append(&lock, &init).unwrap();
    let JournalEntry::TaskClaimed {
        task,
        mut envelope,
        brief,
    } = scout_claim()
    else {
        unreachable!()
    };
    // A private query, which a restart does not withdraw.
    envelope.base_sha = Some(base);
    let claimed = JournalEntry::TaskClaimed {
        task,
        envelope,
        brief,
    };
    store.journal_append(&lock, &claimed).unwrap();
    if !moved {
        return;
    }
    for entry in [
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

/// An answer that leaves the sidekick out strands no task: with the key back, the sidekick is
/// the session's again.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_without_a_sidekick_holds_until_it_can_run_again() {
    let f = Fixture::new();
    let id = delegated_session(&f, &[]).await;
    choose(&f, id, Some(luna())).await;
    leave_a_task(&f, &id, true);
    let (_, questions) = ask(&f, id, None).await;
    let row = questions[0]
        .rows
        .iter()
        .position(|r| r.label == "Use Opus 5.5 alone for this session");
    assert!(row.is_some());
    // The answer, and then a resume that asks nothing.
    for (row, asked) in [(row, 1), (None, 0)] {
        let (run, questions) = ask(&f, id, row).await;
        let run = run.unwrap();
        assert_eq!(questions.len(), asked);
        assert!(run.sup.is_none() && !run.none_chosen);
        assert_eq!(run.unfinished_note.as_deref(), Some(LEFT));
        assert_eq!(run.recoverable.as_deref(), Some(HELD));
        close(run, &id).await;
    }

    // This fixture's private copy is empty, so the supervisor cannot start on it.
    let run = resumed(both_keys(&f), id, LaunchMode::Interactive, PLAIN)
        .await
        .unwrap();
    assert!(
        run.delegation.contains("cannot resume the delegated tasks"),
        "{}",
        run.delegation
    );
    assert_eq!(run.unfinished_note.as_deref(), Some(LEFT_SOLO));
    close(run, &id).await;
}

const HELD: &str = "t1 is not finished. To keep None, resume with --sidekick-model NAME, finish \
                    or cancel it, then choose None.";
const LEFT_SOLO: &str = "t1 is not finished, and delegation is off.";
const LEFT: &str = "t1 is not finished, and delegation is off. Resume this session with \
                    --sidekick-model NAME to finish or cancel it.";

/// The lead alone has no tool for the task, so the person is told how to get it back.
#[tokio::test(flavor = "multi_thread")]
async fn a_resume_on_none_names_a_task_left_by_a_run_with_the_flag() {
    let f = Fixture::new();
    let id = delegated_session(&f, &[]).await;
    choose(&f, id, None).await;
    leave_a_task(&f, &id, true);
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

/// A task that stopped where only recovery can settle it: a supervisor could neither finish
/// nor cancel it, so nothing says to bring one back.
#[tokio::test(flavor = "multi_thread")]
async fn a_task_only_recovery_can_settle_is_named_without_advice() {
    let f = Fixture::new();
    let id = delegated_session(&f, &[]).await;
    choose(&f, id, Some(luna())).await;
    leave_a_task(&f, &id, false);
    let (_, questions) = ask(&f, id, None).await;
    let row = questions[0]
        .rows
        .iter()
        .position(|r| r.label == "Use Opus 5.5 alone for this session");
    let run = ask(&f, id, row).await.0.unwrap();
    assert_eq!(run.unfinished, [fusor_protocol::task::TaskId(1)]);
    assert_eq!(run.recoverable, None);
    assert_eq!(run.unfinished_note.as_deref(), Some(LEFT_SOLO));
    close(run, &id).await;
}

#[test]
fn the_unfinished_note_advises_only_on_tasks_a_supervisor_could_finish() {
    let [one, two, three] = [1, 2, 3].map(fusor_protocol::task::TaskId);
    let left = "t1, t2 and t3 are not finished, and delegation is off.";
    let resume = "Resume this session with --sidekick-model NAME to finish or cancel";
    let all = [one, two, three];
    for (recoverable, note) in [
        (None, left.to_owned()),
        (Some(&[][..]), left.to_owned()),
        (Some(&all[1..]), format!("{left} {resume} t2 and t3.")),
        (Some(&all[..]), format!("{left} {resume} them.")),
    ] {
        assert_eq!(unfinished_note(&all, recoverable), Some(note));
    }
    assert_eq!(unfinished_note(&[], Some(&[])), None);
    // Where the flag would not bring delegation back, only the tasks are named.
    for (tasks, flag, why) in [
        (&all[..0], true, None),
        (&all[..1], true, Some(HELD)),
        (&all[..1], false, Some("t1 is not finished.")),
        (
            &all[..2],
            true,
            Some(
                "t1 and t2 are not finished. To keep None, resume with --sidekick-model NAME, \
                 finish or cancel them, then choose None.",
            ),
        ),
    ] {
        assert_eq!(none_held(tasks, flag).as_deref(), why);
    }
}

/// The lead is told once, and only where its history says that new tasks are refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_sidekick_after_a_recorded_none_tells_the_lead_it_can_delegate() {
    use fusor_protocol::{ContentBlock, Message, Role};

    let f = Fixture::new();
    let id = delegated_session(&f, &[]).await;
    let store = SessionStore::open(&f.process().paths.fusor_dir).unwrap();
    let flags = ["--trust", "--sidekick-model", "haiku"];
    // None as a chat records it, with what it tells the lead.
    let run = resumed(both_keys(&f), id, LaunchMode::Interactive, &flags)
        .await
        .unwrap();
    run.sup.as_ref().unwrap().choose_no_sidekick().unwrap();
    let inbox = run.deps.inbox.clone().unwrap();
    let closed = inbox.at_safe_point().await.events.remove(0).text;
    assert!(closed.contains("status=\"closed\""), "{closed}");
    drop(inbox);
    close(run, &id).await;

    let deliver = |text: &str, typed: Vec<usize>| {
        let lock = store.lock_session(&id).unwrap().unwrap();
        let block = ContentBlock::Text {
            text: text.into(),
            extra: Default::default(),
        };
        let event = LogEvent::HistoryMessage {
            message: Message {
                role: Role::User,
                content: vec![block],
            },
            review: None,
            skill_catalog: None,
            instructions: None,
            typed: Some(typed),
        };
        store.append(&lock, &event).unwrap();
    };
    // The chat ended before the lead read it, a person quoted it, the lead read it, and the
    // lead then read that delegation is open.
    let mut open = None;
    for (step, expected) in [("unread", 0), ("typed", 0), ("read", 1), ("told", 0)] {
        match step {
            "typed" => deliver(&closed, vec![0]),
            "read" => deliver(&closed, vec![]),
            "told" => deliver(open.as_deref().unwrap(), vec![]),
            _ => {}
        }
        let run = resumed(both_keys(&f), id, LaunchMode::Interactive, &flags)
            .await
            .unwrap();
        assert!(run.own_sidekick);
        let inbox = run.deps.inbox.clone().unwrap();
        let events = inbox.at_safe_point().await.events;
        let told: Vec<_> = events
            .iter()
            .filter(|e| e.text.contains("status=\"open\""))
            .collect();
        assert_eq!(told.len(), expected, "{step}");
        if let [event] = &told[..] {
            assert!(event.text.contains(&haiku().to_string()));
            open = Some(event.text.clone());
        }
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
        // Only the row that leaves the sidekick out says how long that holds.
        for r in &questions[0].rows {
            let detail = r.detail.as_deref().unwrap_or_default();
            let alone = r.label == "Use Opus 5.5 alone for this session";
            assert_eq!(detail.ends_with(COMES_BACK), alone, "{}: {detail}", r.label);
        }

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
                role: AgentRole::Sidekick, from: Some(from), unavailable: true, ..
            } if *from == luna())),
        }
        // Nothing is asked again, in chat or in print.
        let (run, questions) = ask(None).await;
        let run = run.unwrap();
        assert!(questions.is_empty());
        assert_eq!(run.sidekick(), answer);
        // Nor does it look like None picked by the person: not to save, and not in the notes.
        assert!(!run.none_chosen);
        assert_eq!(
            run.delegation == STILL_LOST,
            answer.is_none(),
            "{}",
            run.delegation
        );
        // The chat clears what launch printed, so its opening rows say it.
        let rows = &run.role_lines;
        assert_eq!(rows.contains(STILL_LOST_NOTE), answer.is_none(), "{rows}");
        close(run, &id).await;
        let run = resumed(f.process(), id, LaunchMode::Print, PLAIN).await;
        assert_eq!(run.as_ref().unwrap().sidekick(), answer);
        close(run.unwrap(), &id).await;
        // With the key back, the sidekick the person chose is the session's again, unless
        // the answer chose another. That lasts only as long as the key.
        let chosen = answer.clone().or(Some(luna()));
        let run = resumed(both_keys(&f), id, LaunchMode::Print, PLAIN).await;
        assert_eq!(run.as_ref().unwrap().sidekick(), chosen);
        close(run.unwrap(), &id).await;
        let (run, questions) = ask(None).await;
        assert!(questions.is_empty());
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

/// Starts the session as a chat does, and leaves it for a resume.
async fn begin(run: Launch) -> SessionId {
    let store = run.store.clone();
    run.cancel.cancel();
    drop(run.sup);
    let session = Session::new(run.deps, run.cfg).unwrap();
    let id = *session.id();
    drop(session);
    wait_for_lead_lock(&store, &id).await;
    id
}

/// No file holds what `s` picks, so the session does. `/clear` starts another with it.
#[tokio::test(flavor = "multi_thread")]
async fn a_resume_keeps_the_sidekick_or_none_picked_for_one_run() {
    let sonnet = model(ProviderId::Anthropic, "claude-sonnet-5-5");
    // Haiku is marked, so neither is what a launch would take unasked.
    for (keys, picked) in [(">vv s", None), (">^^ s", Some(sonnet))] {
        for flags in [&[][..], &["--no-delegate"]] {
            let f = Fixture::new();
            let mut io = Screen::new(unexpected_login);
            io.keys = keys;
            for first in [true, false] {
                io.first = first;
                let run = asked(&f, flags, None, &mut io).await;
                assert_eq!(run.sidekick(), picked.clone().filter(|_| flags.is_empty()));
                assert!(run.own_sidekick && !run.none_chosen);
                let id = begin(run).await;
                let store = SessionStore::open(&f.process().paths.fusor_dir).unwrap();
                let log = store.read_log(&id).unwrap();
                assert!(matches!(log[0].event, LogEvent::SessionStarted { .. }));
                // Twice, as a resume records nothing of its own.
                for _ in 0..2 {
                    let mut later = Screen::new(unexpected_login);
                    let run = asked(&f, &[], Some(id), &mut later).await;
                    assert!(later.screens.is_empty() && later.questions.is_empty());
                    assert_eq!(run.sidekick(), picked, "{flags:?} {first}");
                    assert!(side_row(&run).contains("session"), "{}", run.role_lines);
                    // `/model save` leaves this None out here as well.
                    assert!(run.own_sidekick && !run.none_chosen);
                    close(run, &id).await;
                }
                assert_eq!(store.read_log(&id).unwrap(), log);
            }
            assert_eq!(io.screens.len(), 1);
        }
    }
}

/// Enter saved it, so the session reads the file as it is at the resume.
#[tokio::test(flavor = "multi_thread")]
async fn a_saved_pick_is_not_the_sessions_own() {
    let f = Fixture::new();
    let mut io = Screen::new(unexpected_login);
    io.keys = ">vv !";
    let run = asked(&f, &[], None, &mut io).await;
    assert!(!run.own_sidekick);
    let id = begin(run).await;
    save(&f, json!({"sidekick": {"model": "sonnet"}}));
    let mut later = Screen::new(unexpected_login);
    let run = asked(&f, &[], Some(id), &mut later).await;
    let sonnet = model(ProviderId::Anthropic, "claude-sonnet-5-5");
    assert_eq!(run.sidekick(), Some(sonnet.clone()));
    close(run, &id).await;
    // Nor does the run hold it, so `/clear` reads the file too.
    io.first = false;
    let run = asked(&f, &[], None, &mut io).await;
    assert_eq!(run.sidekick(), Some(sonnet));
    assert!(!run.own_sidekick);
    run.cancel.cancel();
}

/// Saves with `/model save`, in the personal file, the lead in use and these.
fn save_in_chat(run: &Launch, sidekick: &str, critic: Option<&str>) -> Result<(), String> {
    save_at(run, "Save for me", sidekick, critic)
}

fn save_at(run: &Launch, place: &str, sidekick: &str, critic: Option<&str>) -> Result<(), String> {
    let in_use = fusor_tui::InUse {
        lead: run.cfg.model.clone(),
        sidekick: Some(sidekick.into()),
        critic: critic.map(str::to_owned),
        effort: None,
    };
    let offers = run.roles.save(&in_use);
    let offer = offers.iter().find(|offer| offer.label == place);
    (offer.expect(place).save)().map(drop)
}

/// The sidekick choices in a session's log.
fn sidekick_records(f: &Fixture, id: &SessionId) -> Vec<LogEvent> {
    let store = SessionStore::open(&f.process().paths.fusor_dir).unwrap();
    let log = store.read_log(id).unwrap().into_iter().map(|r| r.event);
    let role = |e: &LogEvent| {
        matches!(
            e,
            LogEvent::ModelSwitch {
                role: AgentRole::Sidekick,
                ..
            } | LogEvent::RoleDisabled {
                role: AgentRole::Sidekick,
                ..
            }
        )
    };
    log.filter(role).collect()
}

/// `/clear` after a `/model save` reads the file, whatever the first screen picked and
/// whether Enter had saved that.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_chat_after_a_save_starts_on_what_was_saved() {
    // Luna is marked, and one row up is Haiku.
    for keys in [">^ s", ">^ !"] {
        let f = Fixture::new();
        let mut io = Screen::new(unexpected_login);
        io.keys = keys;
        let run = asked_with(both_keys(&f), &[], None, &mut io).await.unwrap();
        assert_eq!(run.sidekick(), Some(haiku()), "{keys}");
        run.sup.as_ref().unwrap().choose_no_sidekick().unwrap();
        save_in_chat(&run, "none", None).unwrap();
        begin(run).await;

        io.first = false;
        let run = asked_with(both_keys(&f), &[], None, &mut io).await.unwrap();
        assert_eq!(run.sidekick(), None, "{keys}");
        assert!(!run.own_sidekick);
        let id = begin(run).await;
        assert_eq!(sidekick_records(&f, &id), []);
        // Another process finds nothing held, and the same None.
        let mut later = Screen::new(unexpected_login);
        let run = asked_with(both_keys(&f), &[], Some(id), &mut later).await;
        let run = run.unwrap();
        assert_eq!(run.sidekick(), None, "{keys}");
        close(run, &id).await;
        assert_eq!(io.screens.len() + later.screens.len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_chat_after_a_save_for_the_repository_reads_the_files() {
    // The settings file is written though .gitignore cannot be.
    for ignore in [true, false] {
        let f = Fixture::new();
        if !ignore {
            fs::create_dir(f.repo_path().join(".gitignore")).unwrap();
        }
        let mut store = first_run::load_store(&f.process().paths).unwrap();
        store.remember(&f.repo_path(), &Default::default()).unwrap();
        let mut io = Screen::new(unexpected_login);
        io.keys = ">^ s";
        let run = asked_with(both_keys(&f), &[], None, &mut io).await.unwrap();
        assert_eq!(run.sidekick(), Some(haiku()));
        save_at(&run, "Save for this repository", "none", None).unwrap();
        begin(run).await;
        io.first = false;
        let run = asked_with(both_keys(&f), &[], None, &mut io).await.unwrap();
        assert_eq!(run.sidekick(), None);
        assert!(side_row(&run).contains(".fusor/settings.json"));
        assert!(!run.own_sidekick);
        run.cancel.cancel();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_chat_after_a_save_has_the_saved_critic() {
    for keys in [">>v s", ">>v !"] {
        let f = Fixture::new();
        let mut io = Screen::new(unexpected_login);
        // Auto as the critic.
        io.keys = keys;
        let run = asked_with(both_keys(&f), &[], None, &mut io).await.unwrap();
        assert!(run.critic.active().is_some(), "{keys}");
        save_in_chat(&run, "none", Some("anthropic:claude-sonnet-5-5")).unwrap();
        begin(run).await;
        io.first = false;
        let run = asked_with(both_keys(&f), &[], None, &mut io).await.unwrap();
        let critic = run.critic.active().unwrap();
        assert_eq!(critic.model.model, "claude-sonnet-5-5", "{keys}");
        run.cancel.cancel();
    }
}

/// A save that is declined or fails writes no file, so the picks still hold.
#[tokio::test(flavor = "multi_thread")]
async fn a_save_that_did_not_happen_keeps_the_picks() {
    for fails in [false, true] {
        let f = Fixture::new();
        let mut io = Screen::new(unexpected_login);
        io.keys = ">^ >v s";
        let run = asked_with(both_keys(&f), &[], None, &mut io).await.unwrap();
        if fails {
            let dir = f.process().paths.fusor_dir;
            fs::create_dir_all(dir.join(format!(".settings.json.{}", std::process::id()))).unwrap();
            save_in_chat(&run, "none", Some("none")).unwrap_err();
        }
        begin(run).await;
        io.first = false;
        let run = asked_with(both_keys(&f), &[], None, &mut io).await.unwrap();
        assert_eq!(run.sidekick(), Some(haiku()), "{fails}");
        assert!(run.critic.active().is_some(), "{fails}");
        let id = begin(run).await;
        assert_eq!(sidekick_records(&f, &id).len(), 1);
        assert_eq!(io.screens.len(), 1);
    }
}

/// The question was about the resumed session, so its answer is that session's alone.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_for_a_resumed_session_leaves_the_picks_for_new_chats() {
    let sonnet = model(ProviderId::Anthropic, "claude-sonnet-5-5");
    for held in [true, false] {
        let f = Fixture::new();
        let id = delegated_session(&f, &[]).await;
        choose(&f, id, Some(luna())).await;
        let mut io = Screen::new(unexpected_login);
        if held {
            // Only the lead's key is left, so Haiku is marked.
            io.keys = "s";
            begin(asked(&f, &[], None, &mut io).await).await;
        } else {
            let lead = "anthropic:claude-opus-5-5";
            save(
                &f,
                json!({"lead": {"model": lead}, "sidekick": {"model": "sonnet"}}),
            );
        }
        io.first = false;
        let (_, questions) = ask(&f, id, None).await;
        let mut rows = questions[0].rows.iter();
        io.answer = rows.position(|r| r.label == "Use Opus 5.5 alone for this session");
        assert!(io.answer.is_some());
        let run = asked(&f, &[], Some(id), &mut io).await;
        assert_eq!((run.sidekick(), io.questions.len()), (None, 1));
        close(run, &id).await;

        let run = asked(&f, &[], None, &mut io).await;
        let expected = if held { haiku() } else { sonnet.clone() };
        assert_eq!(run.sidekick(), Some(expected), "{held}");
        assert_eq!(run.own_sidekick, held);
        let id = begin(run).await;
        let records = sidekick_records(&f, &id);
        assert_eq!(records.len(), usize::from(held), "{records:?}");
        if let [record] = &records[..] {
            assert!(matches!(record, LogEvent::ModelSwitch { to, .. } if *to == haiku()));
        }
        assert_eq!(io.questions.len(), 1);
    }
}

/// The person may have left a destination out, so what they picked holds here as well.
#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_session_without_a_choice_uses_the_held_sidekick_unrecorded() {
    // Down from Luna is None.
    for (keys, picked) in [(">^ s", Some(haiku())), (">v s", None)] {
        let f = Fixture::new();
        let id = delegated_session(&f, &[]).await;
        let mut io = Screen::new(unexpected_login);
        io.keys = keys;
        begin(asked_with(both_keys(&f), &[], None, &mut io).await.unwrap()).await;
        io.first = false;
        let run = asked_with(both_keys(&f), &[], Some(id), &mut io).await;
        let run = run.unwrap();
        assert_eq!(run.sidekick(), picked);
        assert!(!run.own_sidekick);
        close(run, &id).await;
        assert_eq!(sidekick_records(&f, &id), []);
    }
}

/// No pair starts with OpenAI alone, so the lead that was picked has to last, though a file
/// or policy that comes first sets the sidekick.
#[tokio::test(flavor = "multi_thread")]
async fn clear_keeps_a_picked_lead_beside_a_sidekick_that_is_set() {
    for policy in [false, true] {
        let f = Fixture::new();
        let team = f.repo_path().join("team.json");
        let sidekick = r#"{"sidekick":{"model":"openai:gpt-6-luna"}}"#;
        fs::write(&team, sidekick).unwrap();
        let managed = f.home.path().join("managed");
        fs::create_dir(&managed).unwrap();
        fs::write(managed.join("managed-settings.json"), sidekick).unwrap();
        let flags: &[&str] = if policy {
            &[]
        } else {
            &["--settings", "team.json"]
        };
        let mut io = Screen::new(unexpected_login);
        io.keys = "s";
        for first in [true, false] {
            io.first = first;
            let mut p = both_keys(&f);
            p.env.remove("ANTHROPIC_API_KEY");
            p.paths.managed_dir = policy.then(|| managed.clone());
            let run = asked_with(p, flags, None, &mut io).await.unwrap();
            let lead = model(ProviderId::OpenAi, "gpt-6.3-astra");
            assert_eq!(run.cfg.model, lead, "{policy} {first}");
            assert_eq!(run.sidekick(), Some(luna()));
            assert!(!run.own_sidekick);
            assert_eq!(io.screens.len(), 1, "{policy}");
            run.cancel.cancel();
        }
    }
}

/// An answer that a new chat asked for is held like the screen's picks: `/clear` starts on it
/// and each of its sessions records it. A save ends it, and the flag that the answer replaced
/// does not come back.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_for_a_new_chat_is_held_and_recorded() {
    let sonnet = model(ProviderId::Anthropic, "claude-sonnet-5-5");
    for (flag, pair, picked) in [
        ("--sidekick-model", "\u{2726} Haiku 5.5", Some(haiku())),
        ("--sidekick-model", "alone", None),
        ("--model", "\u{2726} Haiku 5.5", Some(haiku())),
    ] {
        let f = Fixture::new();
        // The person's own None must not cost the held sidekick its private copy.
        if flag == "--sidekick-model" {
            save(&f, json!({"sidekick": {"model": "none"}}));
        }
        let flags = [flag, "openai:gpt-6-luna"];
        let mut quit = Screen::new(unexpected_login);
        let stopped = asked_with(f.process(), &flags, None, &mut quit).await;
        assert_eq!(stopped.err(), Some(exit::USAGE));
        let mut io = Screen::new(unexpected_login);
        let label = format!("Use Opus 5.5 {pair} for this session");
        let mut rows = quit.questions[0].rows.iter();
        io.answer = rows.position(|r| r.label == label);
        assert!(io.answer.is_some(), "{label}");
        let mut run_args = args(&flags);
        let mut said = Vec::new();
        let mut resumed = None;
        for first in [true, false] {
            io.first = first;
            let run = asked_as(f.process(), &mut run_args, None, &mut io).await;
            let run = run.unwrap();
            assert_eq!(run.cfg.model.model, "claude-opus-5-5");
            assert_eq!(run.sidekick(), picked, "{flag} {first}");
            said.push(run.role_lines.clone());
            if !first {
                save_in_chat(&run, "anthropic:claude-sonnet-5-5", None).unwrap();
            }
            let id = begin(run).await;
            assert_eq!(sidekick_records(&f, &id).len(), 1, "{flag} {first}");
            resumed = Some(id);
        }
        assert_eq!(said[0], said[1]);
        let run = asked_as(f.process(), &mut run_args, None, &mut io).await;
        let run = run.unwrap();
        assert_eq!(run.cfg.model.model, "claude-opus-5-5");
        assert_eq!(run.sidekick(), Some(sonnet.clone()), "{flag}");
        assert!(!run.own_sidekick);
        assert!(
            side_row(&run).contains("settings.json"),
            "{}",
            run.role_lines
        );
        run.cancel.cancel();
        // Nor does it come before what a resumed session recorded.
        let run = asked_as(f.process(), &mut run_args, resumed, &mut io).await;
        let run = run.unwrap();
        assert_eq!(run.cfg.model.model, "claude-opus-5-5");
        assert_eq!(run.sidekick(), picked, "{flag}");
        close(run, &resumed.unwrap()).await;
        assert_eq!(io.questions.len(), 1);
    }
}

/// A flag that the question kept is no answer, so it still comes before the files.
#[tokio::test(flavor = "multi_thread")]
async fn a_flag_that_can_run_outlasts_the_answer_and_the_save() {
    let f = Fixture::new();
    let mut run_args = args(&["--model", "openai:gpt-6-luna", "--sidekick-model", "haiku"]);
    let mut io = Screen::new(unexpected_login);
    io.answer = Some(0);
    for first in [true, false] {
        io.first = first;
        let run = asked_as(f.process(), &mut run_args, None, &mut io).await;
        let run = run.unwrap();
        assert_eq!(run.sidekick(), Some(haiku()), "{first}");
        assert!(side_row(&run).contains("--sidekick-model"));
        save_in_chat(&run, "none", None).unwrap();
        run.cancel.cancel();
    }
    assert_eq!(io.questions.len(), 1);
}

/// The question about a critic is asked for a new chat too, so its answer lasts as long.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_about_the_critic_is_held_for_new_chats_until_a_save() {
    let f = Fixture::new();
    let old = delegated_session(&f, &[]).await;
    let critic = "openai:gpt-6.3-astra";
    save(
        &f,
        json!({
            "lead": {"model": "opus"}, "sidekick": {"model": "haiku"},
            "critic": {"model": critic},
        }),
    );
    // Asked for a resumed session, it is not held.
    let mut io = Screen::new(unexpected_login);
    io.answer = Some(0);
    let run = asked(&f, &[], Some(old), &mut io).await;
    close(run, &old).await;
    assert!(io.models.is_empty());

    let mut io = Screen::new(unexpected_login);
    io.answer = Some(0);
    let mut picked = None;
    for first in [true, false] {
        io.first = first;
        let run = asked(&f, &[], None, &mut io).await;
        let model = run.critic.active().unwrap().model.clone();
        assert_eq!(*picked.get_or_insert(model.clone()), model);
        assert_eq!(run.sidekick(), Some(haiku()));
        assert_eq!(io.questions.len(), 1, "{first}");
        if !first {
            save_in_chat(&run, "haiku", Some("none")).unwrap();
        }
        begin(run).await;
    }
    let run = asked(&f, &[], None, &mut io).await;
    assert!(run.critic.active().is_none());
    assert_eq!(io.questions.len(), 1);
    run.cancel.cancel();

    // None is an answer as well.
    save(
        &f,
        json!({"lead": {"model": "opus"}, "critic": {"model": critic}}),
    );
    let mut io = Screen::new(unexpected_login);
    io.first = false;
    asked_with(f.process(), &[], None, &mut io).await.err();
    let mut rows = io.questions[0].rows.iter();
    let none = rows.position(|r| r.label == "None for this session");
    let mut io = Screen::new(unexpected_login);
    (io.first, io.answer) = (false, none);
    for _ in 0..2 {
        let run = asked(&f, &[], None, &mut io).await;
        assert!(run.critic.active().is_none());
        assert_eq!(io.questions.len(), 1);
        run.cancel.cancel();
    }
}

/// Nobody was asked about a sidekick here, so none is recorded as chosen.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_about_the_lead_alone_records_no_sidekick_choice() {
    let f = Fixture::new();
    save(&f, json!({"lead": {"model": "openai:gpt-6-luna"}}));
    let mut io = Screen::new(unexpected_login);
    io.answer = Some(0);
    let run = asked(&f, &["--no-delegate"], None, &mut io).await;
    assert_eq!(io.questions.len(), 1);
    assert!(!run.own_sidekick);
    let id = begin(run).await;
    assert_eq!(sidekick_records(&f, &id), []);
}
