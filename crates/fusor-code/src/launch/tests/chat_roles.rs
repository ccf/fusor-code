//! What a running chat can choose and save, through launch's own rules.

use super::*;
use fusor_protocol::critic::Depth;
use fusor_protocol::{Access, LogEvent};
use fusor_provider::models::parse_model_ref;
use fusor_tui::{CriticPick, InUse, ModelRoles};

const SOLO: &[&str] = &["--trust", "--no-delegate"];

fn model(name: &str) -> ModelRef {
    parse_model_ref(name, &|_| None).unwrap()
}

fn with_openai(f: &Fixture) -> Process {
    let mut process = f.process();
    process
        .env
        .insert("OPENAI_API_KEY".into(), SWITCH_KEY.into());
    process
}

async fn chat(process: Process, flags: &[&str]) -> Launch {
    prepare_in(process, &args(flags), LaunchMode::Interactive)
        .await
        .unwrap()
}

fn choice(pick: &CriticPick) -> (&str, Option<&ModelRef>) {
    match &pick.event {
        LogEvent::CriticChanged {
            choice,
            model,
            source,
            ..
        } => {
            assert_eq!(source, "session");
            (choice, model.as_ref())
        }
        _ => unreachable!(),
    }
}

fn refusal(roles: &dyn ModelRoles, name: &str) -> String {
    roles
        .choose(name, &model("opus"), None, None)
        .err()
        .unwrap()
}

fn write(file: &Path, text: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

#[tokio::test]
async fn a_chat_resolves_names_auto_and_none_and_builds_the_checked_client() {
    let f = Fixture::new();
    let process = with_openai(&f);
    let settings = process.paths.fusor_dir.join("settings.json");
    write(
        &settings,
        r#"{"modelAliases":{"fable":"claude-haiku-5-5"},"critic":{"rounds":2,"timeoutSeconds":20}}"#,
    );
    let run = chat(process, SOLO).await;
    let lead = &run.cfg.model;
    let roles = &run.roles;
    assert_eq!((roles.fixed(), roles.chosen()), (None, None));

    let pick = roles.choose("astra", lead, None, None).unwrap();
    assert_eq!(
        choice(&pick),
        ("openai:gpt-6.3-astra", Some(&model("astra")))
    );
    let role = pick.choice.active().unwrap();
    assert_eq!((role.access, role.depth), (Access::Metered, Depth::Context));
    assert_eq!(role.source, "session");
    let client = pick.client.unwrap();
    assert_eq!(client.provider.id(), ProviderId::OpenAi);
    assert_eq!(client.limits.timeout_seconds, 20);
    assert_eq!(client.depth, Depth::Context);
    assert!(pick.note.is_none());
    // The chat shares launch's one client per provider.
    let shared = (run.providers.build)(ProviderId::OpenAi).unwrap();
    assert!(Arc::ptr_eq(&client.provider, &shared));

    let pick = roles.choose("auto", lead, None, None).unwrap();
    assert_eq!(choice(&pick), ("auto", Some(&model("astra"))));
    assert_eq!(
        pick.note.as_deref(),
        Some(
            "Chose GPT-6.3 Astra because it’s available from OpenAI and your lead uses Anthropic."
        )
    );
    assert_eq!(roles.auto(lead, None, false), Some(model("astra")));
    // A lead change that waits counts as the lead. Neither lead can be the critic.
    let next = model("astra");
    let picked = roles.auto(lead, Some(&next), false).unwrap();
    assert_eq!(picked, model("fable"));
    let pick = roles.choose("auto", lead, Some(&next), None).unwrap();
    assert_eq!(choice(&pick), ("auto", Some(&picked)));
    assert_eq!(
        pick.note.as_deref(),
        Some("Chose Fable 5.2 because it’s available from Anthropic and your lead uses OpenAI.")
    );
    // A personal alias applies here as it does at launch.
    let pick = roles.choose("fable", lead, None, None).unwrap();
    assert_eq!(choice(&pick).0, "anthropic:claude-haiku-5-5");

    let pick = roles.choose("none", lead, None, None).unwrap();
    assert_eq!(choice(&pick), ("none", None));
    assert!(pick.client.is_none() && pick.choice.active().is_none());
}

#[tokio::test]
async fn a_refusal_names_what_is_missing() {
    let f = Fixture::new();
    let run = chat(f.process(), SOLO).await;
    let roles = run.roles.as_ref();
    assert_eq!(
        refusal(roles, "astra"),
        "GPT-6.3 Astra cannot run because no OpenAI API key was found. Add one with fusor setup."
    );
    assert_eq!(
        refusal(roles, "anthropic:claude-unpriced"),
        "claude-unpriced has no price. Add it to ~/.fusor/prices.json first."
    );
    assert_eq!(
        refusal(roles, "opus"),
        "Opus 5.5 must be different from the lead."
    );
    let marks = ["astra", "claude-unpriced"].map(|name| {
        let model = model(name);
        roles.usable(&model, false).err().unwrap().mark
    });
    assert_eq!(marks, ["no key", "no price"]);
    // Only the lead's own provider is left, and then nothing is.
    assert_eq!(
        roles.auto(&model("opus"), None, false),
        Some(model("fable"))
    );
    assert!(roles.usable(&model("fable"), false).is_ok());
}

#[tokio::test]
async fn the_plan_list_limits_the_choice_until_the_person_moves_to_their_key() {
    let f = Fixture::new();
    let run = super::super::prepare_access(
        f.process(),
        &args(SOLO),
        LaunchMode::Interactive,
        None,
        None::<Asker<'_>>,
        |_, _, _, _| Ok(scripted(signed_in(), false, &["gpt-6.2-sol"])),
        None,
    )
    .await
    .unwrap();
    let roles = &run.roles;
    let lead = &run.cfg.model;
    let missing = roles.usable(&model("astra"), false).err().unwrap();
    assert_eq!(
        (missing.mark, missing.why.as_str()),
        ("not on plan", "is absent from your plan")
    );
    assert_eq!(
        roles.choose("astra", lead, None, None).err().unwrap(),
        "GPT-6.3 Astra is absent from your plan."
    );
    assert_eq!(roles.usable(&model("sol"), false).ok(), Some(Access::Plan));
    assert_eq!(roles.auto(lead, None, false), Some(model("sol")));
    // The confirmed key client is used as it is, never a second one.
    let key: Arc<dyn Provider> = fake_lead_at(ProviderId::OpenAi, 0);
    let pick = roles
        .choose("astra", lead, None, Some(key.clone()))
        .unwrap();
    assert!(Arc::ptr_eq(&pick.client.unwrap().provider, &key));
    assert_eq!(pick.choice.active().unwrap().access, Access::Metered);
}

#[tokio::test]
async fn only_managed_policy_fixes_a_role() {
    let f = Fixture::new();
    let policy = f.repo_path().join("policy");
    write(
        &policy.join("managed-settings.json"),
        r#"{"lead":{"model":"opus"},"sidekick":{"model":"haiku"},"critic":{"model":"none"}}"#,
    );
    write(
        &f.repo_path().join("extra.json"),
        r#"{"lead":{"model":"sol"},"critic":{"model":"fable"}}"#,
    );
    write(
        &f.repo_path().join(".fusor/settings.json"),
        r#"{"critic":{"model":"astra"}}"#,
    );
    for (more, managed, fixed, chosen) in [
        (&[][..], false, None, "openai:gpt-6.3-astra"),
        (&["--critic-model", "auto"], false, None, "auto"),
        (&["--critic-model", "none"], false, None, "none"),
        (
            &["--settings", "extra.json"],
            false,
            None,
            "anthropic:claude-fable-5-2",
        ),
        (&[], true, Some("managed policy"), "none"),
    ] {
        let mut process = with_openai(&f);
        process.paths.managed_dir = managed.then(|| policy.clone());
        let run = chat(process, &[&["--trust"], more].concat()).await;
        assert_eq!(run.roles.fixed().as_deref(), fixed);
        assert_eq!(run.fixed.lead.as_deref(), fixed);
        assert_eq!(run.fixed.sidekick.as_deref(), fixed);
        assert_eq!(run.roles.chosen().as_deref(), Some(chosen));
    }
}

#[tokio::test]
async fn a_resume_restores_the_critic_chosen_in_chat() {
    let f = Fixture::new();
    let mode = LaunchMode::Interactive;
    let run = chat(with_openai(&f), SOLO).await;
    let (store, roles, lead) = (run.store.clone(), run.roles.clone(), run.cfg.model.clone());
    let session = Session::new(run.deps, run.cfg).unwrap();
    let id = *session.id();
    let pick = roles.choose("astra", &lead, None, None).unwrap();
    session
        .critic_switch()
        .set(pick.client, pick.event)
        .unwrap();
    drop(session);
    // The session outranks the folder's file, and a new flag outranks the session.
    write(
        &f.repo_path().join(".fusor/settings.json"),
        r#"{"critic":{"model":"fable"}}"#,
    );
    for (more, expected, source) in [
        (&[][..], Some("gpt-6.3-astra"), "session"),
        (&["--critic-model", "none"], None, "--critic-model"),
    ] {
        wait_for_lead_lock(&store, &id).await;
        let flags = args(&[SOLO, more].concat());
        let run = prepare_resuming(with_openai(&f), &flags, mode, Some(id))
            .await
            .unwrap();
        let shown = run.critic.active().map(|c| c.model.model.as_str());
        assert_eq!(shown, expected);
        assert!(run.role_lines.contains(source), "{}", run.role_lines);
        assert_eq!(run.roles.fixed(), None);
        let resumed = Session::resume(run.deps, run.cfg).unwrap();
        assert_eq!(
            resumed.critic_switch().model().is_some(),
            expected.is_some()
        );
    }
}

#[tokio::test]
async fn a_critic_turned_off_by_a_lead_change_stays_off_on_resume() {
    let f = Fixture::new();
    let mode = LaunchMode::Interactive;
    let mut run = chat(with_openai(&f), SOLO).await;
    run.deps.provider = fake_lead(1);
    let (store, roles, lead) = (run.store.clone(), run.roles.clone(), run.cfg.model.clone());
    let mut session = Session::new(run.deps, run.cfg).unwrap();
    let id = *session.id();
    let pick = roles.choose("fable", &lead, None, None).unwrap();
    let critic = session.critic_switch();
    critic.set(pick.client, pick.event).unwrap();
    let request =
        fusor_agent::SwitchRequest::new(model("fable"), fusor_protocol::CacheIntent::Long, None);
    session.model_switch().request(request).unwrap();
    session.run("go".into(), run.cancel).await;
    assert_eq!(critic.model(), None);
    drop((session, critic));
    write(
        &f.repo_path().join(".fusor/settings.json"),
        r#"{"critic":{"model":"astra"}}"#,
    );
    wait_for_lead_lock(&store, &id).await;
    let run = prepare_resuming(with_openai(&f), &args(SOLO), mode, Some(id))
        .await
        .unwrap();
    assert!(run.critic.active().is_none(), "{}", run.role_lines);
    assert_eq!(run.roles.chosen().as_deref(), Some("none"));
    let resumed = Session::resume(run.deps, run.cfg).unwrap();
    assert!(resumed.critic_switch().model().is_none());
}

fn in_use(critic: Option<&str>) -> InUse {
    InUse {
        lead: model("opus"),
        sidekick: None,
        critic: critic.map(str::to_owned),
        effort: None,
    }
}

#[tokio::test]
async fn saving_for_me_writes_only_the_models_in_use() {
    let f = Fixture::new();
    let process = with_openai(&f);
    let file = process.paths.fusor_dir.join("settings.json");
    write(
        &file,
        r#"{"sidekick":{"model":"openai:gpt-6-luna"},"critic":{"model":"none","rounds":2},"updateCheck":false}"#,
    );
    write(
        &f.repo_path().join(".fusor/settings.local.json"),
        r#"{"critic":{"model":"fable"}}"#,
    );
    // Trust for this run alone never offers the shared file.
    let run = chat(process, SOLO).await;
    let offers = run.roles.save(&in_use(Some("openai:gpt-6.3-astra")));
    let [offer] = &offers[..] else {
        panic!("{}", offers.len())
    };
    assert_eq!(
        (offer.label, offer.file.as_str()),
        ("Save for me", "~/.fusor/settings.json")
    );
    assert_eq!(
        offer.lines.as_ref().unwrap(),
        &[
            r#"lead.model: "anthropic:claude-opus-5-5""#,
            r#"critic.model: "none" -> "openai:gpt-6.3-astra""#,
            "After this run, .fusor/settings.local.json still sets critic.model to fable here.",
        ]
    );
    let before = fs::read_to_string(&file).unwrap();
    assert!(before.contains(r#""model":"none""#));
    for _ in 0..2 {
        assert_eq!((offer.save)().unwrap(), ["Saved ~/.fusor/settings.json."]);
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            saved,
            json!({
                "sidekick":{"model":"openai:gpt-6-luna"},
                "critic":{"model":"openai:gpt-6.3-astra","rounds":2},
                "updateCheck":false,
                "lead":{"model":"anthropic:claude-opus-5-5"}
            })
        );
    }
    // Nothing chose a critic, so none is written.
    let offers = run.roles.save(&in_use(None));
    assert!(
        offers[0]
            .lines
            .as_ref()
            .unwrap()
            .iter()
            .all(|l| !l.starts_with("critic.model"))
    );
    fs::write(&file, "not json").unwrap();
    let offers = run.roles.save(&in_use(Some("none")));
    assert!(
        offers[0]
            .lines
            .as_ref()
            .unwrap_err()
            .contains("is not a JSON object")
    );
    assert!((offers[0].save)().is_err());
    assert_eq!(fs::read_to_string(&file).unwrap(), "not json");
}

#[tokio::test]
async fn saving_for_a_trusted_repository_uses_the_shared_file() {
    let f = Fixture::new();
    let process = with_openai(&f);
    let root = f.repo_path();
    let mut store = first_run::load_store(&process.paths).unwrap();
    store.remember(&root, &Default::default()).unwrap();
    let trust = process.paths.fusor_dir.join("trust.json");
    let file = root.join(".fusor/settings.json");
    write(&file, r#"{"critic":{"model":"fable"},"z":1}"#);
    let run = chat(process, SOLO).await;
    let save = |critic| run.roles.save(&in_use(Some(critic)));
    let offers = save("auto");
    let offer = &offers[1];
    assert_eq!(
        (offer.label, offer.file.as_str()),
        ("Save for this repository", ".fusor/settings.json")
    );
    let lines = offer.lines.as_ref().unwrap().join("\n");
    assert!(
        lines.contains(r#"critic.model: "fable" -> "auto""#)
            && lines.contains(r#"lead.model: "anthropic:claude-opus-5-5""#),
        "{lines}"
    );
    // Opening the list writes nothing.
    assert!(!root.join(".gitignore").exists());
    assert!(fs::read_to_string(&file).unwrap().contains("fable"));
    let said = (offer.save)().unwrap().join("\n");
    assert!(
        said.contains("Saved .fusor/settings.json. Updated .gitignore."),
        "{said}"
    );
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved["critic"], json!({"model":"auto"}));
    assert_eq!(saved["z"], 1);
    let ignore = fs::read_to_string(root.join(".gitignore")).unwrap();
    assert_eq!(ignore.matches("settings.local.json").count(), 1);
    // The shared critic can never be the shared lead.
    let lines = save("anthropic:claude-opus-5-5")[1]
        .lines
        .as_ref()
        .unwrap()
        .join("\n");
    assert!(lines.contains("must be different from the shared lead"));
    // A preview that is out of date, or trust that is gone, stops the write.
    let stale = save("none");
    write(&file, r#"{"critic":{"model":"astra"}}"#);
    assert!(
        (stale[1].save)()
            .unwrap_err()
            .contains("changed since the preview")
    );
    let late = save("none");
    fs::remove_file(trust).unwrap();
    assert!(
        (late[1].save)()
            .unwrap_err()
            .contains("Folder trust changed")
    );
    assert!(fs::read_to_string(&file).unwrap().contains("astra"));
    assert_eq!(save("none").len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_managed_policy_fixes_an_effort() {
    let f = Fixture::new();
    let managed = f.repo_path().join("managed");
    let policy = managed.join("managed-settings.json");
    let fixed = Some("managed policy".to_owned());
    for (settings, lead, sidekick) in [
        (r#"{"pairEffort":"high"}"#, fixed.clone(), fixed.clone()),
        (r#"{"effortLevel":"high"}"#, fixed.clone(), None),
        (r#"{"profile":{"level":"max"}}"#, None, None),
    ] {
        write(&policy, settings);
        let mut process = f.process();
        process.paths.managed_dir = Some(managed.clone());
        let run = chat(process, &["--trust"]).await;
        assert_eq!(
            (run.fixed.lead_effort, run.fixed.sidekick_effort),
            (lead, sidekick),
            "{settings}"
        );
    }
    // A flag and a `--settings` file set only where a chat starts.
    let file = f.repo_path().join("team.json");
    write(&file, r#"{"pairEffort":"low"}"#);
    let flags = [
        "--trust",
        "--effort",
        "max",
        "--settings",
        file.to_str().unwrap(),
    ];
    let run = chat(f.process(), &flags).await;
    assert_eq!(run.cfg.effort, fusor_protocol::Effort::Max);
    assert_eq!(
        (run.fixed.lead_effort, run.fixed.sidekick_effort),
        (None, None)
    );
}

#[tokio::test]
async fn saving_writes_a_chosen_none_for_the_sidekick_and_leaves_out_one_not_chosen() {
    let f = Fixture::new();
    let process = with_openai(&f);
    let root = f.repo_path();
    let mut store = first_run::load_store(&process.paths).unwrap();
    store.remember(&root, &Default::default()).unwrap();
    let mine = process.paths.fusor_dir.join("settings.json");
    let shared = root.join(".fusor/settings.json");
    write(&mine, r#"{"sidekick":{"model":"openai:gpt-6-luna"}}"#);
    let run = chat(process, SOLO).await;
    let read =
        |file| -> serde_json::Value { serde_json::from_slice(&fs::read(file).unwrap()).unwrap() };
    // Forced solo by the flag: nothing was chosen, so the saved sidekick stays.
    assert!(!run.none_chosen);
    for offer in run.roles.save(&in_use(None)) {
        (offer.save)().unwrap();
    }
    assert_eq!(read(&mine)["sidekick"]["model"], "openai:gpt-6-luna");
    assert_eq!(read(&shared).get("sidekick"), None);

    let none = InUse {
        sidekick: Some("none".into()),
        ..in_use(None)
    };
    let offers = run.roles.save(&none);
    assert_eq!(offers.len(), 2);
    for (offer, line) in offers.iter().zip([
        r#"sidekick.model: "openai:gpt-6-luna" -> "none""#,
        r#"sidekick.model: "none""#,
    ]) {
        let lines = offer.lines.as_ref().unwrap();
        assert!(lines.iter().any(|l| l.contains(line)), "{lines:?}");
        (offer.save)().unwrap();
    }
    assert_eq!(read(&mine)["sidekick"]["model"], "none");
    assert_eq!(read(&shared)["sidekick"]["model"], "none");
}

#[tokio::test]
async fn saving_writes_the_effort_a_person_set_and_no_other() {
    use fusor_protocol::Effort;

    let f = Fixture::new();
    let process = with_openai(&f);
    let root = f.repo_path();
    let mut store = first_run::load_store(&process.paths).unwrap();
    store.remember(&root, &Default::default()).unwrap();
    let mine = process.paths.fusor_dir.join("settings.json");
    let shared = root.join(".fusor/settings.json");
    write(&mine, r#"{"pairEffort":"medium"}"#);
    write(&shared, r#"{"effortLevel":"max"}"#);
    write(
        &root.join(".fusor/settings.local.json"),
        r#"{"pairEffort":"low"}"#,
    );
    let run = chat(process, &["--trust", "--no-delegate", "--effort", "high"]).await;
    let read =
        |file| -> serde_json::Value { serde_json::from_slice(&fs::read(file).unwrap()).unwrap() };
    // The launch had an effort, and the person set none.
    let offers = run.roles.save(&in_use(None));
    for offer in &offers {
        let lines = offer.lines.as_ref().unwrap().join("\n");
        assert!(!lines.contains("ffort"), "{lines}");
        (offer.save)().unwrap();
    }
    assert_eq!(read(&mine)["pairEffort"], "medium");
    assert_eq!(read(&shared).get("pairEffort"), None);

    let set = InUse {
        effort: Some(Effort::High),
        ..in_use(None)
    };
    let offers = run.roles.save(&set);
    let still = "After this run, .fusor/settings.local.json still sets pairEffort to low here.";
    for (offer, line) in offers
        .iter()
        .zip([r#"pairEffort: "medium" -> "high""#, r#"pairEffort: "high""#])
    {
        let lines = offer.lines.as_ref().unwrap();
        assert!(lines.iter().any(|l| l.contains(line)), "{lines:?}");
        assert_eq!(lines.iter().filter(|l| *l == still).count(), 1, "{lines:?}");
        (offer.save)().unwrap();
    }
    assert_eq!(offers.len(), 2);
    assert_eq!(read(&mine)["pairEffort"], "high");
    let saved = read(&shared);
    assert_eq!(
        (&saved["pairEffort"], &saved["effortLevel"]),
        (&json!("high"), &json!("max"))
    );
}

#[tokio::test]
async fn a_save_names_what_an_import_or_a_file_under_a_flag_still_sets() {
    use fusor_protocol::Effort;

    let f = Fixture::new();
    let process = with_openai(&f);
    let root = f.repo_path();
    let mine = process.paths.fusor_dir.join("settings.json");
    let imported = json!({"effortLevel":"max","lead":{"model":"fable"}});
    let settings = json!({
        "pairEffort":"medium",
        "lead":{"model":"opus"},
        "importedFolders":{(root.to_str().unwrap()):imported}
    });
    write(&mine, &settings.to_string());
    let lines = |run: &Launch, effort| {
        let set = InUse {
            effort: Some(effort),
            ..in_use(None)
        };
        run.roles.save(&set)[0].lines.clone().unwrap()
    };
    let run = chat(process, SOLO).await;
    let effort = "After this run, ~/.fusor/settings.json still sets effortLevel to max here, under importedFolders.";
    let lead = "After this run, ~/.fusor/settings.json still sets lead.model to fable here, under importedFolders.";
    let shown = lines(&run, Effort::Low);
    assert_eq!(shown[shown.len() - 2..], [lead, effort], "{shown:?}");
    assert!(!lines(&run, Effort::Max).contains(&effort.to_owned()));

    // The flag's file is this run's alone. The next chat reads the one under it.
    write(
        &root.join(".fusor/settings.local.json"),
        r#"{"pairEffort":"high","lead":{"model":"astra"}}"#,
    );
    let team = root.join("team.json");
    write(&team, r#"{"pairEffort":"low","lead":{"model":"opus"}}"#);
    let flags = [SOLO, &["--settings", team.to_str().unwrap()]].concat();
    let run = chat(with_openai(&f), &flags).await;
    let shown = lines(&run, Effort::Low);
    let local = "After this run, .fusor/settings.local.json still sets";
    let expected = [
        format!("{local} lead.model to astra here."),
        format!("{local} pairEffort to high here."),
    ];
    assert_eq!(shown[shown.len() - 2..], expected, "{shown:?}");
}

/// Policy comes before a save in this run too.
#[tokio::test]
async fn a_save_does_not_say_that_it_holds_before_managed_policy() {
    let f = Fixture::new();
    let mut process = with_openai(&f);
    let dir = f.home.path().join("managed");
    write(
        &dir.join("managed-settings.json"),
        r#"{"critic":{"model":"fable"}}"#,
    );
    process.paths.managed_dir = Some(dir);
    let run = chat(process, SOLO).await;
    let lines = run.roles.save(&in_use(Some("none")))[0].lines.clone();
    let lines = lines.unwrap();
    let line = lines.last().unwrap();
    assert!(!line.contains("After this run"), "{line}");
    assert!(
        line.ends_with("still sets critic.model to fable here."),
        "{line}"
    );
}

#[tokio::test]
async fn status_sources_match_the_opening_roles_and_the_resumed_session() {
    let f = Fixture::new();
    let process = f.process();
    write(
        &process.paths.project_root.join(".fusor/settings.json"),
        r#"{"lead":{"model":"opus"}}"#,
    );
    let first = chat(process, SOLO).await;
    let source = ".fusor/settings.json";
    assert!(lead_row(&first).contains(source), "{}", first.role_lines);
    assert_eq!(first.first_run.lead_source.as_deref(), Some(source));
    assert_eq!(
        first.first_run.sidekick_source.as_deref(),
        Some("--no-delegate")
    );
    drop(first);

    let (id, store) = started(&f, "--trust").await;
    let run = continued(&f, &store, &[], None).await.unwrap();
    assert_eq!(run.cfg.model, store.meta(&id).unwrap().model);
    assert_eq!(run.first_run.lead_source.as_deref(), Some("session"));
    assert_eq!(
        run.first_run.sidekick_source.as_deref(),
        Some("--no-delegate")
    );
}
