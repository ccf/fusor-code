//! What a new chat starts on after an answer or a save in the same run (`held.rs`).

use super::last_sidekick::{begin, both_keys, save, sidekick_records};
use super::*;

const LUNA: &str = "openai:gpt-6-luna";
const ASTRA: &str = "openai:gpt-6.3-astra";
const TERRA: &str = "openai:gpt-6.1-terra";
const OPUS: &str = "anthropic:claude-opus-5-5";
const FABLE: &str = "anthropic:claude-fable-5-2";
const SONNET: &str = "anthropic:claude-sonnet-5-5";
const HAIKU: &str = "anthropic:claude-haiku-5-5";
const NONE: &str = "none";

/// The lead, sidekick, critic and lead effort of a chat.
type Roles = (String, String, String, Effort);

fn roles(lead: &str, sidekick: &str, critic: &str, effort: Effort) -> Roles {
    (lead.into(), sidekick.into(), critic.into(), effort)
}

fn started(run: &Launch) -> Roles {
    let name = |m: Option<ModelRef>| m.map_or(NONE.to_owned(), |m| m.to_string());
    let critic = run.critic.active().map(|c| c.model.clone());
    let lead = run.cfg.model.to_string();
    (lead, name(run.sidekick()), name(critic), run.cfg.effort)
}

fn with_keys(f: &Fixture, keys: &[ProviderId]) -> Process {
    let mut p = both_keys(f);
    for id in [ProviderId::Anthropic, ProviderId::OpenAi] {
        if !keys.contains(&id) {
            p.env.remove(key_var(id).0);
        }
    }
    p
}

const ANTHROPIC: &[ProviderId] = &[ProviderId::Anthropic];
const OPENAI: &[ProviderId] = &[ProviderId::OpenAi];
const BOTH: &[ProviderId] = &[ProviderId::Anthropic, ProviderId::OpenAi];

fn team(f: &Fixture, settings: serde_json::Value) {
    fs::write(f.repo_path().join("team.json"), settings.to_string()).unwrap();
}

/// Makes the personal file impossible to replace, and possible again.
fn block(f: &Fixture, blocked: bool) {
    let dir = f.process().paths.fusor_dir;
    let staged = dir.join(format!(".settings.json.{}", std::process::id()));
    if blocked {
        fs::create_dir_all(staged).unwrap();
        // The name above is used only for a file with this mode.
        if let Ok(file) = fs::File::open(dir.join("settings.json")) {
            let mode = std::os::unix::fs::PermissionsExt::from_mode(0o600);
            file.set_permissions(mode).unwrap();
        }
    } else {
        fs::remove_dir(staged).unwrap();
    }
}

/// `/model save` with these in use.
fn save_these(run: &Launch, place: &str, in_use: &fusor_tui::InUse) -> Result<(), String> {
    let offers = run.roles.save(in_use);
    let offer = offers.iter().find(|offer| offer.label == place);
    (offer.expect(place).save)().map(drop)
}

const FOR_ME: &str = "Save for me";
const FOR_REPOSITORY: &str = "Save for this repository";

/// The choices of an earlier value for every role at once.
fn earlier() -> serde_json::Value {
    json!({
        "lead": {"model": "fable"}, "sidekick": {"model": "haiku"},
        "critic": {"model": "opus"}, "pairEffort": "low",
    })
}

/// A save comes before each source that the first chat read. One that did not happen leaves
/// them as they were.
#[tokio::test(flavor = "multi_thread")]
async fn a_save_comes_before_every_flag_and_file_for_the_rest_of_the_run() {
    let before = roles(FABLE, HAIKU, OPUS, Effort::Low);
    let after = roles(OPUS, LUNA, ASTRA, Effort::High);
    let in_use = fusor_tui::InUse {
        lead: model(ProviderId::Anthropic, "claude-opus-5-5"),
        sidekick: Some(LUNA.into()),
        critic: Some(ASTRA.into()),
        effort: Some(Effort::High),
    };
    for source in ["flags", "--settings", "repository", "personal", "nothing"] {
        for place in [FOR_ME, FOR_REPOSITORY] {
            let f = Fixture::new();
            let mut store = first_run::load_store(&f.process().paths).unwrap();
            store.remember(&f.repo_path(), &Default::default()).unwrap();
            let mut flags: Vec<&str> = Vec::new();
            match source {
                "flags" => flags.extend([
                    "--model",
                    "fable",
                    "--sidekick-model",
                    "haiku",
                    "--critic-model",
                    "opus",
                    "--effort",
                    "low",
                ]),
                "--settings" => {
                    team(&f, earlier());
                    flags.extend(["--settings", "team.json"]);
                }
                "repository" => {
                    fs::create_dir_all(f.repo_path().join(".fusor")).unwrap();
                    let file = f.repo_path().join(".fusor/settings.json");
                    fs::write(file, earlier().to_string()).unwrap();
                }
                "personal" => save(&f, earlier()),
                _ => {}
            }
            let run_args = args(&flags);
            let mut io = Screen::new(unexpected_login);
            // Esc, where the screen opens.
            io.keys = "x";
            let run = asked_as(both_keys(&f), &run_args, None, &mut io).await;
            let run = run.unwrap();
            let first = started(&run);
            if source != "nothing" {
                assert_eq!(first, before, "{source}");
            }
            let asked = io.screens.len();
            io.first = false;
            // Closing the list, a save that fails, and one that works. Then another new chat.
            let mut run = Some(run);
            let mut saved = false;
            for (saves, expected) in [
                (None, &first),
                (Some(false), &first),
                (Some(true), &after),
                (None, &after),
            ] {
                let last = run.take().unwrap();
                // A change in the chat holds for nothing else.
                if let Some(sup) = &last.sup {
                    sup.choose_no_sidekick().unwrap();
                }
                match saves {
                    None => {}
                    Some(true) => save_these(&last, place, &in_use).unwrap(),
                    Some(false) => {
                        block(&f, true);
                        save_these(&last, FOR_ME, &in_use).unwrap_err();
                        block(&f, false);
                    }
                }
                begin(last).await;
                let next = asked_as(both_keys(&f), &run_args, None, &mut io).await;
                let next = next.unwrap();
                let what = format!("{source}, {place}, {saves:?}");
                assert_eq!(&started(&next), expected, "{what}");
                // The session follows the file, unless the repository's comes before the one saved.
                saved |= saves == Some(true);
                let own = saved && source == "repository" && place == FOR_ME;
                assert_eq!(next.own_sidekick, own, "{what}");
                run = Some(next);
            }
            let id = begin(run.unwrap()).await;
            let own = source == "repository" && place == FOR_ME;
            let records = sidekick_records(&f, &id);
            assert_eq!(records.len(), usize::from(own), "{source}, {place}");
            assert!(io.questions.is_empty() && io.screens.len() == asked);
        }
    }
}

/// A role that the save left out keeps what was held, unless the file has the None in use.
#[tokio::test(flavor = "multi_thread")]
async fn a_save_leaves_a_role_it_did_not_write_as_it_was() {
    let in_use = |sidekick: Option<&str>| fusor_tui::InUse {
        lead: model(ProviderId::Anthropic, "claude-fable-5-2"),
        sidekick: sidekick.map(str::to_owned),
        critic: None,
        effort: None,
    };
    // Haiku, Auto as the critic and high.
    let f = Fixture::new();
    let mut io = Screen::new(unexpected_login);
    io.keys = ">^ >v >u s";
    let run = asked_with(both_keys(&f), &[], None, &mut io).await.unwrap();
    let picked = started(&run);
    assert_eq!((&*picked.1, picked.3), (HAIKU, Effort::High));
    assert_ne!(picked.2, NONE);
    save_these(&run, FOR_ME, &in_use(None)).unwrap();
    begin(run).await;
    io.first = false;
    let run = asked_with(both_keys(&f), &[], None, &mut io).await.unwrap();
    let now = started(&run);
    assert_eq!((&*now.0, now.1, now.3), (FABLE, picked.1, picked.3));
    // Auto chooses again beside the saved lead.
    assert_ne!(now.2, NONE);
    // No file has Haiku, so the session keeps it.
    let id = begin(run).await;
    assert_eq!(sidekick_records(&f, &id).len(), 1);

    // The None in use is what the file has, though the save writes no sidekick.
    let f = Fixture::new();
    save(
        &f,
        json!({"lead": {"model": "opus"}, "sidekick": {"model": "none"}}),
    );
    team(&f, json!({"sidekick": {"model": "haiku"}}));
    let mut io = Screen::new(unexpected_login);
    let run = asked(&f, &[], None, &mut io).await;
    save_these(&run, FOR_ME, &in_use(None)).unwrap();
    begin(run).await;
    io.first = false;
    let run = asked(&f, &["--settings", "team.json"], None, &mut io).await;
    assert_eq!((&*started(&run).0, &*started(&run).1), (FABLE, NONE));
    run.cancel.cancel();
}

/// `s`, Enter, and Enter with a save that fails all hold. Only the log differs: a saved
/// sidekick follows the file.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_run_screen_is_answered_once_for_the_run() {
    let nothing = json!({});
    for (keys, flags, file, picks, expected) in [
        (BOTH, &[][..], &nothing, ">^ ", (OPUS, HAIKU)),
        (BOTH, &[], &nothing, ">vv ", (OPUS, NONE)),
        // The model that this names is no model of an OpenAI key.
        (
            OPENAI,
            &["--model", "opusplan"],
            &nothing,
            "",
            (ASTRA, TERRA),
        ),
        (
            OPENAI,
            &["--model", "default"],
            &nothing,
            "",
            (ASTRA, TERRA),
        ),
        (
            OPENAI,
            &[],
            &json!({"lead": {"model": "opusplan"}}),
            "",
            (ASTRA, TERRA),
        ),
        (
            BOTH,
            &[],
            &json!({"lead": {"model": "fable"}}),
            "^ ",
            (FABLE, HAIKU),
        ),
    ] {
        for act in ["s", "saved", "failed"] {
            let what = format!("{keys:?} {flags:?} {file} {act}");
            let f = Fixture::new();
            save(&f, file.clone());
            let mut io = Screen::new(unexpected_login);
            io.keys = Box::leak(format!("{picks}{}", if act == "s" { "s" } else { "!" }).into());
            if act == "failed" {
                block(&f, true);
            }
            let run_args = args(flags);
            let mut last = None;
            for first in [true, false, false] {
                io.first = first;
                let run = asked_as(with_keys(&f, keys), &run_args, None, &mut io).await;
                let run = run.unwrap_or_else(|code| panic!("{what}: {code}"));
                let now = started(&run);
                assert_eq!((&*now.0, &*now.1), expected, "{what}");
                let id = begin(run).await;
                let records = usize::from(act != "saved");
                assert_eq!(sidekick_records(&f, &id).len(), records, "{what}");
                last = Some(id);
            }
            assert_eq!((io.screens.len(), io.questions.len()), (1, 0), "{what}");
            if act == "failed" {
                block(&f, false);
            }
            // Another process resumes on the session's own sidekick, or on the file's.
            save(&f, json!({"sidekick": {"model": "openai:gpt-6-luna"}}));
            let mut later = Screen::new(unexpected_login);
            let run = asked_with(with_keys(&f, keys), &[], last, &mut later).await;
            let sidekick = if act == "saved" { LUNA } else { expected.1 };
            assert_eq!(started(&run.unwrap()).1, sidekick, "{what}");
        }
    }
}

/// The row with this label of the question that these flags lead to.
async fn row(p: Process, flags: &[&str], label: &str) -> usize {
    let mut io = Screen::new(unexpected_login);
    io.first = false;
    asked_with(p, flags, None, &mut io).await.err().unwrap();
    let labels: Vec<_> = io.questions[0].rows.iter().map(|r| &*r.label).collect();
    let row = labels.iter().position(|l| *l == label);
    row.unwrap_or_else(|| panic!("no {label:?} in {labels:?}"))
}

/// An answer replaces the model that could not run, wherever it came from, and leaves every
/// role that the question did not ask about to its flag or file.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_at_launch_is_given_once_and_only_for_its_roles() {
    let dead_lead = ["--model", LUNA];
    let dead_side = ["--sidekick-model", LUNA];
    let with = ["--settings", "team.json"];
    let (lead, side) = (
        |m: &str| json!({"lead": {"model": m}}),
        |m: &str| json!({"sidekick": {"model": m}}),
    );
    for (flags, team_file, own, answer, expected, records) in [
        // A dead lead: from a flag, a --settings file and the person's own.
        (
            dead_lead.to_vec(),
            json!({}),
            json!({}),
            "Opus 5.5 ✦ Haiku 5.5",
            (OPUS, HAIKU),
            1,
        ),
        (
            with.to_vec(),
            lead(LUNA),
            json!({}),
            "Opus 5.5 ✦ Haiku 5.5",
            (OPUS, HAIKU),
            1,
        ),
        (
            vec![],
            json!({}),
            lead(LUNA),
            "Opus 5.5 ✦ Haiku 5.5",
            (OPUS, HAIKU),
            1,
        ),
        // It is beside a live sidekick, which stays and is not the session's own.
        (
            [&dead_lead[..], &["--sidekick-model", "sonnet"]].concat(),
            json!({}),
            json!({}),
            "Opus 5.5 ✦ Sonnet 5.5",
            (OPUS, SONNET),
            0,
        ),
        (
            [&dead_lead[..], &with].concat(),
            side("sonnet"),
            json!({}),
            "Opus 5.5 ✦ Sonnet 5.5",
            (OPUS, SONNET),
            0,
        ),
        (
            dead_lead.to_vec(),
            json!({}),
            side("sonnet"),
            "Opus 5.5 ✦ Sonnet 5.5",
            (OPUS, SONNET),
            0,
        ),
        // A dead sidekick, alone and beside a --settings file with a live one.
        (
            dead_side.to_vec(),
            json!({}),
            json!({}),
            "Opus 5.5 ✦ Haiku 5.5",
            (OPUS, HAIKU),
            1,
        ),
        (
            dead_side.to_vec(),
            json!({}),
            json!({}),
            "Opus 5.5 alone",
            (OPUS, NONE),
            1,
        ),
        (
            [&dead_side[..], &with].concat(),
            side("sonnet"),
            json!({}),
            "Opus 5.5 alone",
            (OPUS, NONE),
            1,
        ),
        (
            [&dead_side[..], &with].concat(),
            side("sonnet"),
            json!({}),
            "Opus 5.5 ✦ Haiku 5.5",
            (OPUS, HAIKU),
            1,
        ),
        // The lead was not asked about, so its flag stays in force.
        (
            [&dead_side[..], &["--model", "fable"]].concat(),
            json!({}),
            json!({}),
            "Fable 5.2 alone",
            (FABLE, NONE),
            1,
        ),
        // The file has the None that was chosen.
        (
            dead_side.to_vec(),
            json!({}),
            side(NONE),
            "Opus 5.5 alone",
            (OPUS, NONE),
            0,
        ),
    ] {
        let what = format!("{flags:?} {team_file} {own} {answer}");
        let f = Fixture::new();
        team(&f, team_file);
        save(&f, own);
        let label = format!("Use {answer} for this session");
        let mut io = Screen::new(unexpected_login);
        io.answer = Some(row(f.process(), &flags, &label).await);
        io.first = false;
        let run_args = args(&flags);
        let in_use = fusor_tui::InUse {
            lead: model(ProviderId::Anthropic, "claude-sonnet-5-5"),
            sidekick: Some(HAIKU.into()),
            critic: None,
            effort: None,
        };
        // The save that works comes last, before the last of these chats.
        let mut saved = false;
        for saves in [None, Some(false), Some(true), None] {
            let run = asked_as(f.process(), &run_args, None, &mut io).await;
            let run = run.unwrap();
            let now = started(&run);
            let (roles, records) = if saved {
                ((SONNET, HAIKU), 0)
            } else {
                (expected, records)
            };
            assert_eq!((&*now.0, &*now.1), roles, "{what}");
            match saves {
                None => {}
                Some(true) => {
                    save_these(&run, FOR_ME, &in_use).unwrap();
                    saved = true;
                }
                Some(false) => {
                    block(&f, true);
                    save_these(&run, FOR_ME, &in_use).unwrap_err();
                    block(&f, false);
                }
            }
            let id = begin(run).await;
            assert_eq!(sidekick_records(&f, &id).len(), records, "{what}");
        }
        assert_eq!((io.questions.len(), io.screens.len()), (1, 0), "{what}");
    }
}

/// A resume follows the first file that sets the sidekick. The None that was answered is in a
/// file after that one, so the session keeps its own.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_another_file_overrides_is_the_sessions_own() {
    let flags = ["--sidekick-model", LUNA];
    // The second one cannot run yet, but can when the session is resumed.
    for shared in ["haiku", ASTRA] {
        let f = Fixture::new();
        save(&f, json!({"sidekick": {"model": NONE}}));
        fs::create_dir_all(f.repo_path().join(".fusor")).unwrap();
        let file = f.repo_path().join(".fusor/settings.json");
        let settings = json!({"sidekick": {"model": shared}});
        fs::write(file, settings.to_string()).unwrap();
        let mut io = Screen::new(unexpected_login);
        let label = "Use Opus 5.5 alone for this session";
        io.answer = Some(row(f.process(), &flags, label).await);
        io.first = false;
        let run_args = args(&flags);
        // The save writes no sidekick, so None is still only an answer.
        for saves in [false, true, false] {
            let run = asked_as(f.process(), &run_args, None, &mut io).await;
            let run = run.unwrap();
            assert_eq!(started(&run).1, NONE, "{shared}");
            if saves {
                let in_use = fusor_tui::InUse {
                    lead: model(ProviderId::Anthropic, "claude-opus-5-5"),
                    sidekick: None,
                    critic: None,
                    effort: None,
                };
                save_these(&run, FOR_ME, &in_use).unwrap();
            }
            let id = begin(run).await;
            assert_eq!(sidekick_records(&f, &id).len(), 1, "{shared}");
            let mut later = Screen::new(unexpected_login);
            let run = asked_with(both_keys(&f), &[], Some(id), &mut later).await;
            let run = run.unwrap();
            assert_eq!(started(&run).1, NONE, "{shared}");
            let store = run.store.clone();
            run.cancel.cancel();
            drop(run);
            wait_for_lead_lock(&store, &id).await;
        }
        assert_eq!(io.questions.len(), 1, "{shared}");
    }
}

/// Enter saves None to the personal file. The repository's file comes before it on a resume, and
/// its sidekick can run by then, so the session keeps its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_none_that_enter_saved_behind_the_repositorys_sidekick_is_the_sessions_own() {
    let f = Fixture::new();
    let mut store = first_run::load_store(&f.process().paths).unwrap();
    store.remember(&f.repo_path(), &Default::default()).unwrap();
    fs::create_dir_all(f.repo_path().join(".fusor")).unwrap();
    let file = f.repo_path().join(".fusor/settings.json");
    fs::write(file, json!({"sidekick": {"model": "haiku"}}).to_string()).unwrap();
    let mut io = Screen::new(unexpected_login);
    io.keys = ">vvvvvvv !";
    let run = asked_with(with_keys(&f, OPENAI), &[], None, &mut io).await;
    let run = run.unwrap();
    assert_eq!((io.screens.len(), started(&run).1.as_str()), (1, NONE));
    let id = begin(run).await;
    assert_eq!(sidekick_records(&f, &id).len(), 1);
    let mut later = Screen::new(unexpected_login);
    let run = asked_with(both_keys(&f), &[], Some(id), &mut later).await;
    let run = run.unwrap();
    assert_eq!(started(&run).1, NONE);
    run.cancel.cancel();
}

/// A resume reads the session's own record first. The run's answer has replaced the flag, and a
/// held sidekick is only for a session without a choice of its own.
#[tokio::test(flavor = "multi_thread")]
async fn a_resume_after_an_answer_or_a_save_takes_the_sessions_own_record_first() {
    let f = Fixture::new();
    team(
        &f,
        json!({"sidekick": {"model": "sonnet"}, "critic": {"model": "fable"}}),
    );
    let mut ids = Vec::new();
    // One session with every choice of its own, and one with only a lead.
    for (keys, critic) in [(">vv s", "sonnet"), ("x", "")] {
        let mut io = Screen::new(unexpected_login);
        io.keys = keys;
        let flags = ["--critic-model", critic];
        let flags = if critic.is_empty() { &[][..] } else { &flags };
        ids.push(begin(asked(&f, flags, None, &mut io).await).await);
    }
    let flags = [
        "--model",
        "fable",
        "--sidekick-model",
        LUNA,
        "--settings",
        "team.json",
        "--critic-model",
        "haiku",
    ];
    let mut io = Screen::new(unexpected_login);
    let label = "Use Fable 5.2 ✦ Haiku 5.5 for this session";
    io.answer = Some(row(f.process(), &flags, label).await);
    let run_args = args(&flags);
    let run = asked_as(f.process(), &run_args, None, &mut io).await;
    let run = run.unwrap();
    io.first = false;
    // The lead's and the critic's flags are live, and nothing has replaced them yet.
    let resumed = asked_as(f.process(), &run_args, Some(ids[0]), &mut io).await;
    let now = started(&resumed.unwrap());
    assert_eq!((&*now.0, &*now.1, &*now.2), (FABLE, NONE, HAIKU));
    wait_for_lead_lock(&run.store.clone(), &ids[0]).await;
    let in_use = fusor_tui::InUse {
        lead: model(ProviderId::Anthropic, "claude-fable-5-2"),
        sidekick: Some(HAIKU.into()),
        critic: Some(NONE.into()),
        effort: Some(Effort::High),
    };
    save_these(&run, FOR_ME, &in_use).unwrap();
    begin(run).await;
    for (id, expected) in [
        (ids[0], (OPUS, NONE, SONNET)),
        // Without a critic of its own it reads the flag, never the held one.
        (ids[1], (OPUS, HAIKU, HAIKU)),
    ] {
        let store = SessionStore::open(&f.process().paths.fusor_dir).unwrap();
        let run = asked_as(f.process(), &run_args, Some(id), &mut io).await;
        let run = run.unwrap();
        let now = started(&run);
        assert_eq!((&*now.0, &*now.1, &*now.2), expected);
        // Settings give the effort, as for any resume, and the save is in them now.
        assert_eq!(now.3, Effort::High);
        run.cancel.cancel();
        drop(run);
        wait_for_lead_lock(&store, &id).await;
        assert_eq!(sidekick_records(&f, &id).len(), usize::from(id == ids[0]));
    }
    assert_eq!(io.questions.len(), 1);
}

/// With managed policy, which `policy` writes.
fn managed(f: &Fixture, keys: &[ProviderId]) -> Process {
    let mut p = with_keys(f, keys);
    p.paths.managed_dir = Some(f.home.path().join("managed"));
    p
}

fn policy(f: &Fixture, settings: serde_json::Value) {
    let dir = f.home.path().join("managed");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("managed-settings.json"), settings.to_string()).unwrap();
}

/// Managed policy comes first where its model can run. Where it cannot, Fusor asks, and the
/// answer holds as any other does.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_about_a_managed_model_that_cannot_run_is_given_once() {
    let f = Fixture::new();
    policy(&f, json!({"sidekick": {"model": LUNA}}));
    let label = "Use Opus 5.5 \u{2726} Haiku 5.5 for this session";
    let mut io = Screen::new(unexpected_login);
    io.answer = Some(row(managed(&f, ANTHROPIC), &[], label).await);
    io.first = false;
    for (keys, sidekick) in [(ANTHROPIC, HAIKU), (ANTHROPIC, HAIKU), (BOTH, LUNA)] {
        let run = asked_with(managed(&f, keys), &[], None, &mut io).await;
        let run = run.unwrap();
        assert_eq!(started(&run).1, sidekick);
        begin(run).await;
    }
    assert_eq!(io.questions.len(), 1);
    // A session with a choice of its own goes on with that, and is not asked either.
    let mut other = Screen::new(unexpected_login);
    other.keys = ">vv s";
    let old = begin(asked(&f, &[], None, &mut other).await).await;
    let run = asked_with(managed(&f, ANTHROPIC), &[], Some(old), &mut io).await;
    assert_eq!(started(&run.unwrap()).1, NONE);
    assert_eq!(io.questions.len(), 1);

    // No pair starts with OpenAI alone, so this policy names no lead there.
    let f = Fixture::new();
    policy(&f, json!({"lead": {"model": "default"}}));
    let mut io = Screen::new(unexpected_login);
    io.keys = "s";
    for first in [true, false, false] {
        io.first = first;
        let run = asked_with(managed(&f, OPENAI), &[], None, &mut io).await;
        let run = run.unwrap();
        let now = started(&run);
        assert_eq!((&*now.0, &*now.1), (ASTRA, TERRA), "{first}");
        begin(run).await;
    }
    assert_eq!(io.screens.len(), 1);
}

/// The screen left out a saved sidekick that cannot run, which is no None. The chats after it say
/// why it is missing, and a session has it again when it can run.
#[tokio::test(flavor = "multi_thread")]
async fn a_saved_sidekick_that_cannot_run_is_not_answered_with_none() {
    let f = Fixture::new();
    policy(&f, json!({"lead": {"model": "default"}}));
    save(&f, json!({"sidekick": {"model": "haiku"}}));
    let mut io = Screen::new(unexpected_login);
    io.keys = "s";
    let mut last = None;
    for first in [true, false, false] {
        io.first = first;
        let run = asked_with(managed(&f, OPENAI), &[], None, &mut io).await;
        let run = run.unwrap();
        let now = started(&run);
        assert_eq!((&*now.0, &*now.1), (ASTRA, NONE), "{first}");
        assert!(run.delegation.contains("Haiku 5.5"), "{}", run.delegation);
        assert!(!io.models.own_sidekick(NONE).first, "{first}");
        let id = begin(run).await;
        assert_eq!(sidekick_records(&f, &id), [], "{first}");
        last = Some(id);
    }
    assert_eq!((io.screens.len(), io.questions.len()), (1, 0));
    let mut later = Screen::new(unexpected_login);
    let run = asked_with(both_keys(&f), &[], last, &mut later).await;
    assert_eq!(started(&run.unwrap()).1, HAIKU);
}

/// A saved critic that cannot run is asked about once. A session resumed later goes without
/// one, as the answer was for new chats, and its log says nothing about it.
#[tokio::test(flavor = "multi_thread")]
async fn a_resume_does_not_ask_again_about_the_critic() {
    let f = Fixture::new();
    save(
        &f,
        json!({"lead": {"model": "opus"}, "sidekick": {"model": "haiku"}}),
    );
    let old = begin(asked(&f, &[], None, &mut Screen::new(unexpected_login)).await).await;
    save(
        &f,
        json!({
            "lead": {"model": "opus"}, "sidekick": {"model": "haiku"},
            "critic": {"model": ASTRA},
        }),
    );
    let mut io = Screen::new(unexpected_login);
    io.answer = Some(0);
    let run = asked(&f, &[], None, &mut io).await;
    let answered = started(&run).2;
    assert_ne!(answered, NONE);
    begin(run).await;
    io.first = false;
    let run = asked(&f, &[], Some(old), &mut io).await;
    assert_eq!(started(&run).2, NONE);
    let notes = run.first_run.notes.join("\n");
    assert!(notes.contains("This session has no critic"), "{notes}");
    let store = run.store.clone();
    run.cancel.cancel();
    drop(run.sup);
    drop(Session::resume(run.deps, run.cfg).unwrap());
    wait_for_lead_lock(&store, &old).await;
    assert_eq!(critic::recorded(&store.read_log(&old).unwrap()), None);
    // It can run again, so the session has it.
    let run = asked_with(both_keys(&f), &[], Some(old), &mut io).await;
    assert_eq!(started(&run.unwrap()).2, ASTRA);
    let run = asked(&f, &[], None, &mut io).await;
    assert_eq!(started(&run).2, answered);
    assert_eq!(io.questions.len(), 1);
    run.cancel.cancel();
}

/// A save is no answer to a question, so a critic that clashes with a session's lead is asked
/// about there.
#[tokio::test(flavor = "multi_thread")]
async fn a_saved_critic_that_is_a_resumed_sessions_lead_is_asked_about() {
    let f = Fixture::new();
    save(
        &f,
        json!({"lead": {"model": "opus"}, "sidekick": {"model": "haiku"}}),
    );
    let mut io = Screen::new(unexpected_login);
    let old = begin(asked(&f, &[], None, &mut io).await).await;
    io.first = false;
    let run = asked(&f, &[], None, &mut io).await;
    let in_use = fusor_tui::InUse {
        lead: model(ProviderId::Anthropic, "claude-fable-5-2"),
        sidekick: Some(HAIKU.into()),
        critic: Some(OPUS.into()),
        effort: None,
    };
    save_these(&run, FOR_ME, &in_use).unwrap();
    begin(run).await;
    assert!(io.questions.is_empty());
    io.answer = Some(0);
    let run = asked(&f, &[], Some(old), &mut io).await;
    assert_eq!(started(&run).0, OPUS);
    assert_eq!(io.questions.len(), 1);
    assert_ne!(started(&run).2, NONE);
    run.cancel.cancel();
}

#[tokio::test]
async fn a_clear_uses_the_routes_of_the_next_run_including_saved_role_changes() {
    let f = Fixture::new();
    save(&f, earlier());
    let mut io = Screen::new(unexpected_login);
    let mut history = fusor_tui::StartHistory::default();
    for i in 0..4 {
        let mut run = asked_with(both_keys(&f), &[], None, &mut io).await.unwrap();
        let text = run
            .first_run
            .start
            .as_ref()
            .unwrap()
            .disclosure(&Scanner::empty());
        if i < 2 {
            assert!(text.contains("Your code goes to Anthropic."), "{text}");
        } else {
            assert!(
                text.contains("Your code goes to Anthropic and OpenAI."),
                "{text}"
            );
            assert!(text.contains("GPT-6 Luna") && text.contains("OpenAI API key"));
        }
        run.first_run.begin(&mut history, i > 0);
        assert_eq!(run.first_run.start.is_some(), i == 0 || i == 2);
        if i == 0 {
            // An unsaved /model sidekick none ends with this chat.
            run.sup.as_ref().unwrap().choose_no_sidekick().unwrap();
        } else if i == 1 {
            save_these(
                &run,
                FOR_ME,
                &fusor_tui::InUse {
                    lead: run.cfg.model.clone(),
                    sidekick: Some(LUNA.into()),
                    critic: Some(OPUS.into()),
                    effort: None,
                },
            )
            .unwrap();
        }
        io.first = false;
        begin(run).await;
    }
}
