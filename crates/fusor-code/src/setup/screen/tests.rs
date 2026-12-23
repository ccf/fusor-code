use std::fs;

use fusor_config::{ConfigPaths, StdFs};
use fusor_protocol::ProviderId::{Anthropic, OpenAi, OpenRouter};
use serde_json::{Value, json};

use super::*;
use crate::access::tests::{failed, scripted, signed_in};
use crate::defaults::tests::pressed;

const OPUS: &str = "anthropic:claude-opus-5-5";
const SONNET: &str = "anthropic:claude-sonnet-5-5";
const HAIKU: &str = "anthropic:claude-haiku-5-5";
const LUNA: &str = "openai:gpt-6-luna";
const TERRA: &str = "openai:gpt-6.1-terra";
const ASTRA: &str = "openai:gpt-6.3-astra";

/// A person at `fusor setup` after the key step, in a home of their own.
struct Setup {
    home: tempfile::TempDir,
    launch: Launch,
    prices: Result<PriceTable, String>,
    providers: BTreeMap<ProviderId, KeyStatus>,
    /// The plan's list, or a list that could not be read, for a person who has signed in.
    plan_list: Option<Option<&'static [&'static str]>>,
    /// The answer to the review of the settings that are not models.
    others: bool,
}

/// One setup: the screen as it opened, what it printed after the answer and its exit code.
struct Done {
    screen: String,
    said: String,
    code: u8,
}

impl Setup {
    fn new(keys: &[ProviderId]) -> Self {
        let home = tempfile::tempdir().unwrap();
        let env = BTreeMap::from([("HOME".into(), home.path().display().to_string())]);
        let fs = StdFs::new(&env);
        fs::create_dir(home.path().join("repo")).unwrap();
        let mut paths = ConfigPaths::from_env(&env, &home.path().join("repo"), &fs);
        paths.managed_dir = None;
        let status = |p| match keys.contains(&p) {
            true => KeyStatus::Usable(None),
            false => KeyStatus::NotGiven,
        };
        Self {
            prices: stats::prices(&paths.fusor_dir),
            launch: Launch { env, fs, paths },
            home,
            providers: PROVIDERS.map(|p| (p, status(p))).into(),
            plan_list: None,
            others: true,
        }
    }

    fn file(&self, name: &str, contents: Value) {
        let file = self.home.path().join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, contents.to_string()).unwrap();
    }

    fn own(&self, contents: Value) {
        self.file(".fusor/settings.json", contents);
    }

    fn claude(&self, contents: Value) {
        self.file(".claude/settings.json", contents);
    }

    fn read(&self, name: &str) -> Option<Value> {
        let bytes = fs::read(self.home.path().join(".fusor").join(name)).ok()?;
        Some(serde_json::from_slice(&bytes).unwrap())
    }

    fn saved(&self) -> Value {
        self.read("settings.json").unwrap_or_default()
    }

    /// Open the screen and press `keys`, as [`pressed`] spells them.
    fn run(&self, keys: &str) -> Done {
        let (snapshot, busy) = crate::carry::snapshot_fs(&self.launch).unwrap();
        assert_eq!(busy, None);
        let paths = &self.launch.paths;
        let (settings, _) = load_settings(paths, &snapshot, TrustState::Untrusted, None);
        let working = |status: &KeyStatus| matches!(status, KeyStatus::Usable(_));
        let working = self.providers.iter().filter(|(_, s)| working(s));
        let mut available: BTreeSet<_> = working.map(|(p, _)| *p).collect();
        let key = available.contains(&OpenAi);
        let proposal =
            Proposal::personal(&self.launch, &snapshot, &settings, &available, false).unwrap();
        let selection = match self.plan_list {
            None => scripted(access::Snapshot::missing(), key, &[]),
            Some(None) => failed(signed_in(), key),
            Some(Some(list)) => scripted(signed_in(), key, list),
        };
        if self.plan_list.is_some() {
            available.insert(OpenAi);
        }
        let reach = Reach {
            selection,
            available,
            scanner: Scanner::empty().into(),
        };
        let mut screen = Screen::new(
            &self.launch,
            &settings,
            &self.prices,
            &self.providers,
            reach,
            proposal,
        );
        if !screen.proposal.others().is_empty() {
            screen.others(self.others).unwrap();
        }
        let (opened, answer) = pressed(screen.models().unwrap(), keys);
        let (said, code) = screen.answer(answer);
        Done {
            screen: opened,
            said: said.join("\n"),
            code,
        }
    }

    /// What the next launch of a chat would propose.
    fn launch(&self, ask: bool) -> Proposal {
        let (snapshot, _) = crate::carry::snapshot_fs(&self.launch).unwrap();
        let paths = &self.launch.paths;
        let (settings, _) = load_settings(paths, &snapshot, TrustState::Trusted, None);
        let scanner = Scanner::empty();
        let import = crate::carry::Import {
            launch: &self.launch,
            fs: &snapshot,
            scanner: &scanner,
            trust: TrustState::Trusted,
            args: Some(crate::carry::ImportFlags {
                settings: None,
                model: false,
                effort: false,
                budget: false,
                preview_only: false,
            }),
            resuming: false,
        };
        let available = [Anthropic, OpenAi].into();
        import
            .propose(&settings, &available, ask, |_| Ok(()))
            .unwrap()
    }
}

#[track_caller]
fn has(text: &str, parts: &[&str]) {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for part in parts {
        assert!(flat.contains(part), "no {part:?} in\n{text}");
    }
}

#[test]
fn setup_offers_the_screen_and_enter_only_saves() {
    let setup = Setup::new(&[OpenAi]);
    let done = setup.run("s!");
    has(
        &done.screen,
        &[
            "Enter only saves, to ~/.fusor/settings.json. Esc leaves your models as they are.",
            "❯✓ GPT-6.3 Astra $8/$40",
            "✓ GPT-6.1 Terra",
            "Sends code to OpenAI, your API key: lead GPT-6.3 Astra, sidekick GPT-6.1 Terra",
            "Space pick · Enter save · Esc leave as is",
        ],
    );
    assert!(!done.screen.contains("once") && !done.screen.contains("this run"));
    assert_eq!(done.code, exit::OK, "{}", done.said);
    has(
        &done.said,
        &[
            "Saved to ~/.fusor/settings.json: lead.model openai:gpt-6.3-astra, sidekick.model \
             openai:gpt-6.1-terra.",
            "Code goes to: openai (lead gpt-6.3-astra, sidekick gpt-6.1-terra)",
            "Prices: as of",
            NOT_AVAILABLE[0],
        ],
    );
    assert_eq!(
        setup.saved(),
        json!({"lead":{"model":ASTRA}, "sidekick":{"model":TERRA}})
    );
}

#[test]
fn one_two_and_three_models_and_an_effort_can_be_saved() {
    // None in the Sidekick column, then Auto in the Critic column, then a stop.
    let setup = Setup::new(&[Anthropic, OpenAi]);
    let done = setup.run(">v >v >u!");
    assert_eq!(done.code, exit::OK, "{}", done.said);
    let saved = setup.saved();
    assert_eq!(saved["lead"]["model"], OPUS);
    assert_eq!(saved["sidekick"]["model"], "none");
    assert_eq!(saved["critic"]["model"], "auto");
    assert_eq!(saved["pairEffort"], "high");
    has(
        &done.said,
        &[
            "lead claude-opus-5-5",
            "critic",
            "from ~/.fusor/settings.json",
        ],
    );
}

#[test]
fn setup_keeps_a_saved_model_that_can_run() {
    let own = json!({
        "lead": {"model":"opus"}, "sidekick": {"model":"haiku"},
        "critic": {"model":ASTRA, "rounds": 2}, "effortLevel": "max", "b": 1
    });
    for keys in ["!", "x", " !"] {
        let setup = Setup::new(&[Anthropic, OpenAi]);
        setup.own(own.clone());
        let done = setup.run(keys);
        assert_eq!(done.code, exit::OK, "{keys}: {}", done.said);
        has(
            &done.screen,
            &[
                "❯✓ Opus 5.5",
                "✓ Haiku 5.5",
                "✓ GPT-6.3 Astra",
                "Lead max · Sidekick medium",
            ],
        );
        assert_eq!(setup.saved(), own, "{keys}");
        has(&done.said, &["lead: opus (anthropic:claude-opus-5-5)."]);
    }
    // A pick replaces that role alone.
    let setup = Setup::new(&[Anthropic, OpenAi]);
    setup.own(own.clone());
    let done = setup.run("^ !");
    assert_eq!(done.code, exit::OK, "{}", done.said);
    let mut expected = own;
    expected["lead"]["model"] = json!(ASTRA);
    assert_eq!(setup.saved(), expected);
    // The saved critic would review its own work, so the screen names what a launch does.
    has(&done.said, &["Keeping your saved sidekick: haiku"]);
    assert!(!done.said.contains("critic"), "{}", done.said);
}

#[test]
fn a_saved_model_that_cannot_run_is_shown_with_its_reason_and_stays_without_a_pick() {
    let setup = Setup::new(&[Anthropic]);
    let own = json!({"lead":{"model":LUNA}, "sidekick":{"model":"haiku"}});
    setup.own(own.clone());
    for keys in ["!", "x"] {
        let done = setup.run(keys);
        has(
            &done.screen,
            &[
                "✓ GPT-6 Luna no key",
                "Your saved lead, GPT-6 Luna, cannot run because no OpenAI API key was found. It \
                 stays unless you pick another.",
            ],
        );
        assert_eq!(done.code, exit::FAILED, "{}", done.said);
        has(
            &done.said,
            &["Kept your saved lead openai:gpt-6-luna, which cannot run"],
        );
        assert!(!done.said.contains("Code goes to"), "{}", done.said);
        assert_eq!(setup.saved(), own);
    }
    // Past Luna, Fable and Astra to Opus.
    let done = setup.run("vvv !");
    assert_eq!(done.code, exit::OK, "{}", done.said);
    assert_eq!(
        setup.saved(),
        json!({"lead":{"model":OPUS}, "sidekick":{"model":"haiku"}})
    );

    // Neither a name that no model has nor `default` is replaced by Enter alone.
    for (keys, name, note, code) in [
        (
            "!x",
            "nosuch:model",
            "Your saved lead nosuch:model cannot run",
            1,
        ),
        (
            "!",
            "default",
            "Your saved lead is default, which is Opus 5.5",
            0,
        ),
    ] {
        let setup = Setup::new(&[Anthropic]);
        let own = json!({"lead":{"model":name}, "sidekick":{"model":"haiku"}});
        setup.own(own.clone());
        let done = setup.run(keys);
        has(&done.screen, &[note]);
        assert_eq!(done.code, code, "{name}: {}", done.said);
        assert_eq!(setup.saved(), own);
    }
}

#[test]
fn a_provider_that_was_not_reached_rules_out_no_saved_model() {
    let mut setup = Setup::new(&[OpenAi]);
    setup.providers.insert(Anthropic, KeyStatus::Unreachable);
    setup.own(json!({"lead":{"model":"opus"}}));
    let done = setup.run("x");
    has(
        &done.screen,
        &[
            "❯✓ Opus 5.5 $4/$20",
            "Fable 5.2 not checked",
            "Your saved lead was not checked, because Anthropic could not be reached.",
        ],
    );
    assert_eq!(done.code, exit::OK, "{}", done.said);
}

#[test]
fn a_model_that_the_key_does_not_offer_is_neither_suggested_nor_picked() {
    let mut setup = Setup::new(&[]);
    let list = ["claude-opus-6-0", "claude-haiku-5-5"].map(str::to_owned);
    let list = KeyStatus::Usable(Some(list.into()));
    setup.providers.insert(Anthropic, list);
    let done = setup.run("!x");
    has(&done.screen, &["Opus 5.5 not offered", "✓ Haiku 5.5"]);
    assert!(!done.screen.contains("✓ Opus"), "{}", done.screen);
    assert_eq!(done.code, exit::FAILED);
    has(&done.said, &["No lead is saved."]);
    assert_eq!(setup.saved(), Value::Null);

    let source = Source::Env("ANTHROPIC_API_KEY");
    setup
        .providers
        .insert(Anthropic, KeyStatus::Refused(source));
    setup.providers.insert(OpenRouter, KeyStatus::Usable(None));
    let done = setup.run("x");
    has(
        &done.screen,
        &["✓ Opus 5.5", "Anthropic through OpenRouter"],
    );
}

#[test]
fn a_plan_offers_only_what_it_lists_and_a_failed_list_enables_no_plan_row() {
    let mut setup = Setup::new(&[OpenAi]);
    setup.plan_list = Some(Some(&["gpt-6.2-sol", "gpt-6-luna"]));
    let done = setup.run("!");
    has(
        &done.screen,
        &[
            "GPT-6.3 Astra not on plan",
            "OpenAI, your ChatGPT plan: lead GPT-6.2 Sol, sidekick GPT-6 Luna",
        ],
    );
    assert!(!done.screen.contains("your API key"), "{}", done.screen);
    has(
        &done.said,
        &["openai (lead gpt-6.2-sol, sidekick gpt-6-luna, ChatGPT plan)"],
    );

    // The key beside the plan pays for nothing in its place.
    let mut setup = Setup::new(&[Anthropic, OpenAi]);
    setup.plan_list = Some(None);
    let done = setup.run("!>^ !");
    has(
        &done.screen,
        &[
            "Could not check the ChatGPT plan model list. Try again later.",
            "GPT-6.3 Astra unavailable",
            "✓ Opus 5.5",
        ],
    );
    assert_eq!(done.code, exit::OK, "{}", done.said);
    let saved = setup.saved();
    assert_eq!(saved["lead"]["model"], OPUS);
    assert!(!saved.to_string().contains("openai:"), "{saved}");
}

#[test]
fn setup_marks_a_claude_code_suggestion_and_names_its_source() {
    let claude = json!({"model":"sonnet[1m]", "effortLevel":"high"});
    let setup = Setup::new(&[Anthropic, OpenAi]);
    setup.claude(claude.clone());
    let done = setup.run("!");
    has(
        &done.screen,
        &[
            "❯✓ Sonnet 5.5",
            "Suggested by Claude Code, from ~/.claude/settings.json: lead Sonnet 5.5, effort high \
             for the lead alone.",
            "Lead high · Sidekick medium",
        ],
    );
    assert_eq!(done.code, exit::OK, "{}", done.said);
    has(
        &done.said,
        &[
            "lead.model anthropic:claude-sonnet-5-5[1m]",
            "effortLevel high",
        ],
    );
    assert_eq!(
        setup.saved(),
        json!({
            "lead":{"model":format!("{SONNET}[1m]")}, "sidekick":{"model":LUNA},
            "effortLevel":"high"
        })
    );
    // It is done with: nothing asks or carries over again.
    assert!(setup.launch(true).is_empty());
    let done = setup.run("!");
    assert!(!done.screen.contains("Claude Code"), "{}", done.screen);

    // Other picks win, and a stop is for both roles.
    let setup = Setup::new(&[Anthropic, OpenAi]);
    setup.claude(claude);
    let done = setup.run("v >>>^uu!");
    assert_eq!(done.code, exit::OK, "{}", done.said);
    let saved = setup.saved();
    assert_ne!(saved["lead"]["model"], format!("{SONNET}[1m]"));
    assert!(setup.launch(true).is_empty() && setup.launch(false).is_empty());
}

#[test]
fn a_stop_replaces_the_suggested_effort_for_both_roles() {
    let setup = Setup::new(&[Anthropic, OpenAi]);
    setup.claude(json!({"effortLevel":"xhigh"}));
    let done = setup.run(">>>u!");
    has(&done.screen, &["effort xhigh for the lead alone"]);
    assert_eq!(done.code, exit::OK, "{}", done.said);
    let saved = setup.saved();
    assert_eq!(saved["pairEffort"], "high");
    assert!(saved.get("effortLevel").is_none());
}

#[test]
fn a_suggested_lead_that_cannot_run_is_explained_and_not_marked() {
    let setup = Setup::new(&[OpenAi]);
    setup.claude(json!({"model":"sonnet"}));
    let done = setup.run("!");
    has(
        &done.screen,
        &[
            "Claude Code suggests the lead Sonnet 5.5 from ~/.claude/settings.json, which cannot \
             run because no Anthropic API key was found. It is not marked.",
            "❯✓ GPT-6.3 Astra",
        ],
    );
    assert_eq!(setup.saved()["lead"]["model"], ASTRA);
}

#[test]
fn a_default_claude_lead_stays_unset_without_a_pick() {
    for name in ["default", "opusplan"] {
        let setup = Setup::new(&[Anthropic, OpenAi]);
        setup.claude(json!({"model":name}));
        for first in [true, false] {
            let done = setup.run("!");
            has(
                &done.screen,
                &["Only a pick saves a lead or a sidekick.", "✓ Opus 5.5"],
            );
            assert_eq!(done.screen.contains(name), first, "{}", done.screen);
            assert_eq!(done.code, exit::OK, "{}", done.said);
            assert_eq!(setup.saved(), Value::Null);
        }
        let done = setup.run(" !");
        assert_eq!(done.code, exit::OK, "{}", done.said);
        assert_eq!(setup.saved(), json!({"lead":{"model":OPUS}}));
    }
}

#[test]
fn esc_leaves_a_suggestion_to_the_next_setup_and_keeps_the_other_settings() {
    let claude = json!({"model":"sonnet", "effortLevel":"high", "maxBudgetUsd":7});
    for others in [true, false] {
        let mut setup = Setup::new(&[Anthropic, OpenAi]);
        setup.others = others;
        setup.claude(claude.clone());
        let done = setup.run("x");
        assert_eq!(done.code, exit::FAILED);
        has(
            &done.said,
            &[
                "Your models stay as they are.",
                "What ~/.claude/settings.json suggests was not saved. fusor setup shows it again.",
            ],
        );
        let kept = if others {
            json!({"maxBudgetUsd":7})
        } else {
            Value::Null
        };
        assert_eq!(setup.saved(), kept);
        // A chat neither asks about it nor saves it, whether it can ask or not.
        for ask in [true, false] {
            let next = setup.launch(ask);
            assert!(next.is_empty() && !next.asks() && !next.skip_defaults());
            let (lines, _) = next.upgrade(&Scanner::empty());
            assert!(lines.is_empty(), "{lines:?}");
            assert_eq!(setup.saved(), kept);
        }
        setup.others = true;
        let done = setup.run("!");
        has(
            &done.screen,
            &["Suggested by Claude Code", "lead Sonnet 5.5, effort high"],
        );
        assert_eq!(done.code, exit::OK, "{}", done.said);
        let saved = setup.saved();
        assert_eq!(saved["lead"]["model"], SONNET);
        assert_eq!(saved["maxBudgetUsd"], 7);
        assert!(setup.launch(true).is_empty() && setup.launch(false).is_empty());
        let state = setup.read("settings-import.json").unwrap();
        assert!(state.get("left_in_setup").is_none(), "{state}");
    }
    // Declined settings wait on their own while the models are done with.
    let mut setup = Setup::new(&[Anthropic, OpenAi]);
    setup.others = false;
    setup.claude(claude);
    assert_eq!(setup.run("!").code, exit::OK);
    assert!(setup.saved().get("maxBudgetUsd").is_none());
    assert!(setup.launch(true).is_empty() && setup.launch(false).is_empty());
    setup.others = true;
    let done = setup.run("x");
    assert!(!done.screen.contains("Claude Code"), "{}", done.screen);
    assert_eq!(setup.saved()["maxBudgetUsd"], 7);
}

#[test]
fn ctrl_c_and_esc_without_a_suggestion_write_nothing() {
    let setup = Setup::new(&[Anthropic]);
    setup.claude(json!({"model":"sonnet"}));
    let done = setup.run("c");
    assert_eq!((done.code, done.said.as_str()), (exit::INTERRUPTED, ""));
    assert!(!setup.launch.paths.fusor_dir.exists());
    assert!(setup.launch(true).asks());

    let setup = Setup::new(&[Anthropic]);
    assert_eq!(setup.run("x").code, exit::FAILED);
    assert!(!setup.launch.paths.fusor_dir.exists());
}

#[test]
fn setup_reports_a_write_that_fails() {
    let setup = Setup::new(&[Anthropic, OpenAi]);
    let text = json!({"b":1});
    setup.own(text.clone());
    let dir = &setup.launch.paths.fusor_dir;
    // The writer's temporary name is taken, even for root.
    let id = std::process::id();
    let taken = dir.join(format!(".settings.json.{id}"));
    fs::create_dir(&taken).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o600);
    fs::set_permissions(dir.join("settings.json"), mode).unwrap();
    let done = setup.run(">^ !");
    assert_eq!(done.code, exit::FAILED, "{}", done.said);
    has(
        &done.said,
        &[
            "Could not save the pairing:",
            "Your picks were not saved: lead anthropic:claude-opus-5-5, sidekick \
             anthropic:claude-haiku-5-5. Run fusor setup again to pick them.",
        ],
    );
    assert!(!done.said.contains("Saved to") && !done.said.contains("Code goes to"));
    assert_eq!(setup.saved(), text);
    fs::remove_dir(taken).unwrap();
    assert_eq!(setup.run(">^ !").code, exit::OK);
    assert_eq!(setup.saved()["sidekick"]["model"], HAIKU);
}

#[test]
fn a_role_that_policy_sets_is_there_to_read() {
    let mut setup = Setup::new(&[Anthropic, OpenAi]);
    setup.file("policy/managed-settings.json", json!({"model":"fable"}));
    setup.launch.paths.managed_dir = Some(setup.home.path().join("policy"));
    let done = setup.run("!");
    has(&done.screen, &["✓ Fable 5.2"]);
    assert_eq!(done.code, exit::OK, "{}", done.said);
    assert_eq!(setup.saved(), json!({"sidekick":{"model":LUNA}}));
}

#[test]
fn a_declined_alias_changes_no_saved_model() {
    for (others, lead) in [(true, "✓ Fable 5.2"), (false, "✓ Opus 5.5")] {
        let mut setup = Setup::new(&[Anthropic]);
        setup.others = others;
        let own = json!({"lead":{"model":"opus"}});
        setup.own(own.clone());
        let env = json!({"ANTHROPIC_DEFAULT_OPUS_MODEL":"claude-fable-5-2"});
        setup.claude(json!({"env":env}));
        let done = setup.run("!");
        has(&done.screen, &[lead]);
        let shown = done.said.lines().find(|l| l.starts_with("Code goes to"));
        let id = if others {
            "claude-fable-5-2"
        } else {
            "claude-opus-5-5"
        };
        assert!(shown.unwrap().contains(id), "{}", done.said);
        assert_eq!(setup.saved()["lead"], own["lead"]);
    }
}

#[test]
fn a_launch_still_refuses_an_alias_while_setup_holds_what_was_left() {
    let key = "sk-ant-api03-FAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKE";
    for (id, others, keys) in [("a bad id", true, "x"), (key, true, "x"), (key, false, "!")] {
        let mut setup = Setup::new(&[Anthropic, OpenAi]);
        setup.others = others;
        setup.own(json!({"lead":{"model":"opus"}}));
        let env = json!({"ANTHROPIC_DEFAULT_OPUS_MODEL":id});
        // Esc leaves the effort, and the declined cap is left on its own.
        let left = if others {
            "effortLevel"
        } else {
            "maxBudgetUsd"
        };
        let value = if others { json!("high") } else { json!(7) };
        setup.claude(json!({"env":env, left:value}));
        setup.run(keys);
        let state = setup.read("settings-import.json").unwrap();
        assert_eq!(state["left_in_setup"], true, "{state}");
        for ask in [true, false] {
            let next = setup.launch(ask);
            assert!(next.is_empty() && !next.asks());
            // Only Enter has settled the models.
            assert_eq!(next.skip_defaults(), keys == "!", "{state}");
            for name in ["opus", "best", "opus[1m]"] {
                let why = next.refused_alias(name).unwrap();
                assert!(why.contains("cannot use alias opus"), "{why}");
                assert!(next.refusals()(name).is_some());
            }
            assert_eq!(next.refused_alias("fable"), None);
            let flags = (None, None);
            let ids = [Anthropic, OpenAi].into();
            let check = |_: &ModelRef| Ok(());
            let refused = next.check_role_aliases(&setup.launch, flags, false, true, &ids, check);
            assert_eq!(refused.err().unwrap().role, AgentRole::Lead);
            next.upgrade(&Scanner::empty());
            // Nothing that was left is done with.
            let after = setup.read("settings-import.json").unwrap();
            assert_eq!(after["left_in_setup"], true);
            assert_eq!(after["personal"], state["personal"]);
        }
    }
}

#[test]
fn a_default_claude_lead_without_a_default_pairing_leaves_the_suggestion_to_save() {
    for name in ["default", "opusplan"] {
        for keys in ["!", " !", "x"] {
            let setup = Setup::new(&[OpenAi]);
            setup.claude(json!({"model":name}));
            let done = setup.run(keys);
            has(
                &done.screen,
                &[
                    "❯✓ GPT-6.3 Astra",
                    "✓ GPT-6.1 Terra",
                    "There is no default pairing with this access, so Enter saves the models \
                     marked here.",
                ],
            );
            assert!(!done.screen.contains("Only a pick"), "{}", done.screen);
            if keys == "x" {
                assert_eq!(done.code, exit::FAILED, "{}", done.said);
                assert!(setup.saved().get("lead").is_none());
                continue;
            }
            assert_eq!(done.code, exit::OK, "{}", done.said);
            let expected = json!({"lead":{"model":ASTRA}, "sidekick":{"model":TERRA}});
            assert_eq!(setup.saved(), expected);
        }
    }
}

#[test]
fn enter_fails_while_no_lead_that_can_run_is_in_force() {
    // The key lists no Opus, which the default pairing would lead with.
    let mut setup = Setup::new(&[]);
    let list = ["claude-sonnet-5-5", "claude-haiku-5-5"].map(str::to_owned);
    let list = KeyStatus::Usable(Some(list.into()));
    setup.providers.insert(Anthropic, list);
    setup.claude(json!({"model":"default"}));
    let done = setup.run("> !");
    assert_eq!(done.code, exit::FAILED, "{}", done.said);
    has(&done.said, &["No lead is saved. A new chat asks for one."]);
    assert!(setup.saved().get("lead").is_none());

    let mut setup = Setup::new(&[OpenAi]);
    setup.file("policy/managed-settings.json", json!({"model":"opus"}));
    setup.launch.paths.managed_dir = Some(setup.home.path().join("policy"));
    for keys in ["!", "x"] {
        let done = setup.run(keys);
        assert_eq!(done.code, exit::FAILED, "{}", done.said);
        has(
            &done.said,
            &["The lead that managed policy sets cannot run."],
        );
    }
}

#[test]
fn setup_does_not_suggest_the_saved_critic_as_the_lead() {
    let setup = Setup::new(&[Anthropic]);
    setup.own(json!({"critic":{"model":"opus"}}));
    let done = setup.run("!");
    assert!(!done.screen.contains("❯✓ Opus 5.5"), "{}", done.screen);
    assert!(!done.screen.contains("asks for another"), "{}", done.screen);
    assert_eq!(done.code, exit::OK, "{}", done.said);
    let saved = setup.saved();
    let lead = saved["lead"]["model"].as_str().unwrap();
    assert!(lead.starts_with("anthropic:") && lead != OPUS, "{lead}");
    assert_eq!(saved["critic"]["model"], "opus");
    has(&done.said, &["critic claude-opus-5-5"]);

    // One that Claude Code names is still the person's.
    let setup = Setup::new(&[Anthropic]);
    setup.own(json!({"critic":{"model":"opus"}}));
    setup.claude(json!({"model":"opus"}));
    let done = setup.run("!");
    has(&done.screen, &["❯✓ Opus 5.5", "asks for another"]);
    assert_eq!(setup.saved()["lead"]["model"], OPUS);
}

#[test]
fn a_saved_model_that_cannot_run_is_reported_once() {
    let mut setup = Setup::new(&[]);
    let list = ["claude-sonnet-5-5", "claude-haiku-5-5"].map(str::to_owned);
    let list = KeyStatus::Usable(Some(list.into()));
    setup.providers.insert(Anthropic, list);
    setup.own(json!({"lead":{"model":"opus"}, "sidekick":{"model":"haiku"}}));
    for keys in ["!", "x"] {
        let done = setup.run(keys);
        assert_eq!(done.code, exit::FAILED, "{}", done.said);
        assert_eq!(done.said.matches("saved lead").count(), 1, "{}", done.said);
        assert!(!done.said.contains("Saved lead"), "{}", done.said);
        has(
            &done.said,
            &[
                "Kept your saved lead opus, which is not offered to this Anthropic key",
                "sidekick: haiku",
            ],
        );
    }
}

#[test]
fn setup_names_each_role_that_enter_leaves_unset_for_the_default_pairing() {
    let setup = Setup::new(&[Anthropic, OpenAi]);
    setup.claude(json!({"model":"default"}));
    has(
        &setup.run(" !").screen,
        &["Only a pick saves a lead or a sidekick."],
    );
    let done = setup.run("!");
    has(
        &done.screen,
        &["✓ GPT-6 Luna", "Only a pick saves a sidekick."],
    );
    has(&done.said, &["Nothing to save: no model was changed."]);
    setup.run(">^ !");
    let done = setup.run("!");
    assert!(!done.screen.contains("Only a pick"), "{}", done.screen);

    let setup = Setup::new(&[Anthropic, OpenAi]);
    setup.claude(json!({"model":"default"}));
    setup.own(json!({"sidekick":{"model":"haiku"}}));
    has(&setup.run("x").screen, &["Only a pick saves a lead."]);
}

#[test]
fn setup_says_when_only_the_import_record_could_not_be_written() {
    let setup = Setup::new(&[Anthropic, OpenAi]);
    setup.claude(json!({"effortLevel":"high"}));
    setup.run("x");
    let before = setup.read("settings-import.json").unwrap();
    // The writer's temporary name for the record alone is taken, even for root.
    let dir = &setup.launch.paths.fusor_dir;
    let taken = dir.join(format!(".settings-import.json.{}", std::process::id()));
    fs::create_dir(&taken).unwrap();
    let done = setup.run("!");
    assert_eq!(done.code, exit::FAILED, "{}", done.said);
    has(
        &done.said,
        &[
            "Saved to ~/.fusor/settings.json: lead.model anthropic:claude-opus-5-5, effortLevel \
             high, sidekick.model openai:gpt-6-luna.",
            "Could not update the import record:",
            "settings-import.json",
            "Your settings were saved.",
        ],
    );
    assert!(!done.said.contains("not saved"), "{}", done.said);
    assert!(!done.said.contains("Could not save"), "{}", done.said);
    let saved = setup.saved();
    assert_eq!(saved["lead"]["model"], OPUS);
    assert_eq!(saved["effortLevel"], "high");
    assert_eq!(setup.read("settings-import.json").unwrap(), before);
    fs::remove_dir(taken).unwrap();
    assert_eq!(setup.run("!").code, exit::OK);
    assert_eq!(setup.saved(), saved);
}

#[test]
fn a_lead_offered_without_a_sidekick_is_saved_to_work_alone() {
    let setup = Setup::new(&[OpenAi]);
    setup.claude(json!({"maxBudgetUsd":7}));
    let (settings, _) = load_settings(
        &setup.launch.paths,
        &setup.launch.fs,
        TrustState::Untrusted,
        None,
    );
    let available = [OpenAi].into();
    let mut proposal = Proposal::personal(
        &setup.launch,
        &setup.launch.fs,
        &settings,
        &available,
        false,
    )
    .unwrap();
    proposal.lead_alone();
    let (provider, id) = ASTRA.split_once(':').unwrap();
    assert_eq!(provider, "openai");
    let lead = ModelRef {
        provider: OpenAi,
        model: id.into(),
    };
    proposal.save(Some(&lead), None, None).unwrap();
    assert_eq!(
        setup.saved(),
        json!({"lead":{"model":ASTRA}, "sidekick":{"model":"none"}, "maxBudgetUsd":7})
    );
}
