//! `/model critic` and `/model save`, driven by keys against a running session.

use std::sync::{Arc, Mutex};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{FakeProvider, HeldProvider};
use fusor_protocol::{LogEvent, ModelRef, ProviderId};
use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};
use ratatui::backend::TestBackend;

use crate::tests::{Env, TestRoles, chat_sized, end, env, launch};
use crate::{Chat, TuiLaunch};

const NO_KEY: (&str, &str, &str) = (
    "gpt-6.2-sol",
    "no key",
    "cannot run because no OpenAI API key was found. Add one with fusor setup",
);

fn start(e: &Env, lead: Arc<dyn fusor_provider::Provider>, roles: TestRoles) -> TuiLaunch {
    let mut l = launch(e, lead, None);
    l.providers.add_fake(l.deps.provider.clone());
    l.deps.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    l.roles = Arc::new(roles);
    l.text.destinations = |lead, _, _, critic| match critic {
        Some(c) => format!("{lead} and critic {}", c.model),
        None => lead.to_string(),
    };
    l
}

fn open(e: &Env, roles: TestRoles) -> Chat<TestBackend> {
    chat_sized(start(e, Arc::new(FakeProvider::default()), roles), 100, 40)
}

fn press(c: &mut Chat<TestBackend>, code: KeyCode) {
    c.on_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    c.draw().unwrap();
}

/// Answers the question on screen once its keys are alive.
fn confirm(c: &mut Chat<TestBackend>) {
    assert!(c.app.warning.is_some());
    c.app.pause();
    press(c, KeyCode::Enter);
    assert!(c.app.warning.is_none(), "{}", shown(c));
}

fn shown(c: &mut Chat<TestBackend>) -> String {
    let rows = c.live_region();
    rows.lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_owned()
}

/// The transcript as running text, since its rows break anywhere.
fn transcript(c: &mut Chat<TestBackend>) -> String {
    c.committed().join("").split_whitespace().collect()
}

fn squeezed(text: &str) -> String {
    text.split_whitespace().collect()
}

/// A turn that writes a file, so there is work to review.
fn writes(e: &Env) -> Result<fusor_agent::ScriptedTurn, fusor_provider::ProviderError> {
    crate::tests::turn(
        vec![fusor_protocol::ContentBlock::ToolUse {
            id: "w".into(),
            name: "Write".into(),
            input: serde_json::json!({"file_path": e.root.join("new.txt"), "content": "new\n"}),
            extra: Default::default(),
        }],
        fusor_protocol::StopReason::ToolUse,
    )
}

fn accept_edits(e: &Env, l: &mut TuiLaunch) {
    l.deps.policy = fusor_policy::Policy::new(
        fusor_policy::PermissionMode::AcceptEdits,
        false,
        &e.root,
        &e.base.join("home"),
        &e.base.join("fusor"),
    );
}

/// Every critic choice in the log, as recorded.
fn recorded(c: &Chat<TestBackend>, e: &Env) -> Vec<String> {
    let log = e.store.read_log(&c.id).unwrap();
    log.into_iter()
        .filter_map(|r| match r.event {
            LogEvent::CriticChanged { choice, .. } => Some(choice),
            _ => None,
        })
        .collect()
}

fn critic(c: &Chat<TestBackend>) -> Option<String> {
    let ctl = c.app.ctl.as_ref().unwrap();
    let model = ctl.critic_switch.model().map(|m| m.model);
    assert_eq!(ctl.critic.active().map(|r| r.model.model.clone()), model);
    model
}

#[tokio::test]
async fn the_critic_list_offers_none_auto_and_lead_tier_models_without_delegation() {
    let e = env();
    let mut c = open(
        &e,
        TestRoles {
            missing: vec![NO_KEY],
            ..Default::default()
        },
    );
    c.send("/model critic");
    assert!(c.app.menu.is_some() && !c.app.delegating);
    assert_eq!(
        shown(&mut c),
        "\
Select critic
Enter uses your pick for this session only.

❯   1. None ✓           No extra review
    2. Auto             Fusor picks a lead-tier model
    3. Fable 5.2        Most capable                                             $8 in / $40 out
    4. GPT-6.3 Astra    For complex coding work                                  $8 in / $40 out
    5. GPT-6.2 Sol      For everyday coding                                               no key

The lead answers without an extra review.

↑↓ move · 1-9 jump · enter use this session · esc close"
    );
    press(&mut c, KeyCode::Char('2'));
    assert!(
        shown(&mut c).contains("Picks GPT-6.3 Astra now · OpenAI API key · new destination"),
        "{}",
        shown(&mut c)
    );
    press(&mut c, KeyCode::Char('3'));
    let fable = shown(&mut c);
    assert!(
        fable.contains("claude-fable-5-2 · Anthropic API key\n"),
        "{fable}"
    );
    // What is missing, and no way to choose it.
    press(&mut c, KeyCode::Char('5'));
    let sol = shown(&mut c);
    assert!(
        sol.contains(
            "GPT-6.2 Sol cannot run because no OpenAI API key was found. Add one with fusor setup."
        ),
        "{sol}"
    );
    assert!(!sol.contains("enter use"));
    press(&mut c, KeyCode::Enter);
    assert!(c.app.menu.is_some() && critic(&c).is_none());
    press(&mut c, KeyCode::Esc);
    assert!(c.app.menu.is_none() && recorded(&c, &e).is_empty());
    c.quit().await;
}

#[tokio::test]
async fn a_pick_takes_effect_with_its_rows() {
    let e = env();
    let mut c = open(&e, TestRoles::default());
    c.send("/model critic");
    press(&mut c, KeyCode::Char('4'));
    press(&mut c, KeyCode::Enter);
    confirm(&mut c);
    assert!(c.app.menu.is_none());
    assert_eq!(critic(&c).as_deref(), Some("gpt-6.3-astra"));
    let said = c.committed().join("\n");
    assert!(
        said.contains("Critic    GPT-6.3 Astra  session  OpenAI API key"),
        "{said}"
    );
    assert!(
        said.contains("sending code to anthropic:claude-opus-5-5 and critic openai:gpt-6.3-astra"),
        "{said}"
    );
    c.send("/status");
    let status = c.committed().join("\n");
    assert!(
        status.contains("Critic: GPT-6.3 Astra · OpenAI API key · context"),
        "{status}"
    );
    assert!(status.contains("code goes to: anthropic:claude-opus-5-5 and critic"));
    // The list opens on it, and it is no longer a new destination.
    c.send("/model critic");
    let list = shown(&mut c);
    assert!(list.contains("❯   4. GPT-6.3 Astra ✓"), "{list}");
    assert!(!list.contains("new destination"), "{list}");
    press(&mut c, KeyCode::Esc);
    c.send("/model critic none");
    assert_eq!(critic(&c), None);
    c.send("/status");
    let status = c.committed().join("\n");
    assert!(
        status.lines().any(|l| l.trim() == "Critic: Off"),
        "{status}"
    );
    assert_eq!(recorded(&c, &e), ["openai:gpt-6.3-astra", "none"]);
    c.quit().await;
}

#[tokio::test]
async fn typed_names_auto_and_none_use_the_same_rules() {
    let e = env();
    let mut c = open(
        &e,
        TestRoles {
            missing: vec![NO_KEY],
            ..Default::default()
        },
    );
    for (name, why) in [
        (
            "opus",
            "critic not changed: Opus 5.5 must be different from the lead.",
        ),
        (
            "sol",
            "critic not changed: GPT-6.2 Sol cannot run because no OpenAI API key was found. Add one with fusor setup.",
        ),
    ] {
        c.send(&format!("/model critic {name}"));
        assert_eq!(c.app.notice.as_deref(), Some(why));
        assert_eq!(critic(&c), None);
    }
    c.send("/model critic nonsense:model");
    assert!(
        c.app
            .notice
            .as_deref()
            .unwrap()
            .starts_with("critic not changed: ")
    );
    assert!(recorded(&c, &e).is_empty());
    c.send("/model critic auto");
    confirm(&mut c);
    assert_eq!(c.app.notice, None);
    assert_eq!(critic(&c).as_deref(), Some("gpt-6.3-astra"));
    assert!(c.committed().join("\n").contains("Chose it for a reason."));
    // Asking again changes nothing, but naming auto's pick is a different choice.
    c.send("/model critic auto");
    assert!(
        c.committed()
            .join("\n")
            .contains("critic: already GPT-6.3 Astra")
    );
    c.send("/model critic astra");
    c.send("/model critic fable");
    confirm(&mut c);
    assert_eq!(critic(&c).as_deref(), Some("claude-fable-5-2"));
    assert_eq!(
        recorded(&c, &e),
        ["auto", "openai:gpt-6.3-astra", "anthropic:claude-fable-5-2"]
    );
    // The lead stays as it was.
    let ctl = c.app.ctl.as_ref().unwrap();
    assert_eq!(
        (ctl.model.model.as_str(), ctl.waiting()),
        ("claude-opus-5-5", None)
    );
    c.quit().await;
}

#[tokio::test]
async fn a_flag_or_policy_keeps_the_critic_from_chat() {
    let e = env();
    let mut c = open(
        &e,
        TestRoles {
            fixed: Some("--critic-model".into()),
            ..Default::default()
        },
    );
    for command in ["/model critic", "/model critic astra", "/model critic none"] {
        c.send(command);
        assert_eq!(
            c.app.notice.as_deref(),
            Some("critic not changed: --critic-model sets it for this session")
        );
        assert!(c.app.menu.is_none() && critic(&c).is_none());
    }
    assert!(recorded(&c, &e).is_empty());
    c.quit().await;
}

#[tokio::test]
async fn a_repository_choice_can_be_changed_and_keeps_its_row() {
    let e = env();
    let model = ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".into(),
    };
    let mut l = start(
        &e,
        Arc::new(FakeProvider::default()),
        TestRoles {
            chosen: Some(model.to_string()),
            ..Default::default()
        },
    );
    l.critic = crate::CriticChoice::Active(crate::CriticRole {
        model,
        source: ".fusor/settings.json".into(),
        access: fusor_protocol::Access::Metered,
        depth: Default::default(),
    });
    let mut c = chat_sized(l, 100, 40);
    c.send("/model critic");
    // Outside the lead tier, but in use.
    assert!(
        shown(&mut c).contains("❯   6. GPT-6 Luna ✓"),
        "{}",
        shown(&mut c)
    );
    press(&mut c, KeyCode::Up);
    press(&mut c, KeyCode::Enter);
    assert_eq!(critic(&c).as_deref(), Some("gpt-6.2-sol"));
    c.send("/model critic");
    assert!(!shown(&mut c).contains("Luna"));
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn every_width_and_height_keeps_the_focused_name_and_the_keys() {
    let e = env();
    let mut c = open(
        &e,
        TestRoles {
            missing: vec![NO_KEY],
            ..Default::default()
        },
    );
    c.send("/model critic");
    for row in ['1', '2', '3', '4', '5'] {
        press(&mut c, KeyCode::Char(row));
        let ctl = c.app.ctl.as_ref().unwrap();
        let menu = c.app.menu.as_ref().unwrap();
        for width in 24..=110 {
            for height in super::PICKER_FLOOR..=super::PICKER_CAP {
                let lines: Vec<_> = menu
                    .lines(ctl, (width, height), Default::default())
                    .iter()
                    .map(ToString::to_string)
                    .collect();
                assert!(
                    lines.len() <= usize::from(height),
                    "{width}x{height} {lines:#?}"
                );
                for line in &lines {
                    assert!(
                        unicode_width::UnicodeWidthStr::width(line.as_str()) <= usize::from(width),
                        "{width}: {line}"
                    );
                }
                let focused = lines.iter().find(|l| l.starts_with('❯')).unwrap();
                assert!(!focused.contains('…'), "{width}: {focused}");
                assert!(lines.last().unwrap().contains("esc"), "{width}");
                if row == '5' {
                    // The reason and the remedy survive the narrowest screen.
                    let text = lines.join(" ");
                    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
                    assert!(text.contains("OpenAI API key"), "{width}x{height}: {text}");
                }
            }
        }
    }
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn a_small_terminal_names_the_typed_form() {
    let e = env();
    let l = start(&e, Arc::new(FakeProvider::default()), TestRoles::default());
    let mut c = chat_sized(l, 100, 9);
    c.send("/model critic");
    assert!(c.app.menu.is_none());
    let said = c.screen();
    assert!(said.contains("Use /model critic NAME."), "{said}");
    c.quit().await;
}

#[tokio::test]
async fn a_choice_during_a_request_says_when_it_starts() {
    let e = env();
    let lead = Arc::new(HeldProvider::new(vec![end("answer")]));
    let mut c = chat_sized(start(&e, lead.clone(), TestRoles::default()), 100, 40);
    c.send("go");
    lead.wait_for(0).await;
    c.send("/model critic astra");
    confirm(&mut c);
    let said = c.committed().join("\n");
    assert!(
        said.contains(
            "The critic reviews the lead's own work from your next request, so it sees every"
        ),
        "{said}"
    );
    // No review was sent, whatever the lead is doing.
    c.send("/model critic none");
    assert!(!c.committed().join("\n").contains("already sent"));
    lead.release();
    c.idle().await;
    c.quit().await;
}

#[tokio::test]
async fn a_lead_change_to_the_critic_turns_it_off_and_says_why() {
    let e = env();
    let lead = Arc::new(FakeProvider::new(vec![end("one"), end("two")]));
    let mut c = chat_sized(start(&e, lead.clone(), TestRoles::default()), 100, 40);
    c.send("hello");
    c.idle().await;
    c.send("/model critic fable");
    c.send("/model fable");
    let said = transcript(&mut c);
    assert!(
        said.contains(&squeezed(
            "It is also your critic, so the critic turns off then."
        )),
        "{said}"
    );
    // Neither the model in use nor the one that waits can be the critic.
    assert_eq!(critic(&c).as_deref(), Some("claude-fable-5-2"));
    c.send("/model critic opus");
    assert!(
        c.app
            .notice
            .as_deref()
            .unwrap()
            .contains("must be different")
    );
    c.send("/model critic none");
    c.send("/model critic fable");
    assert_eq!(
        c.app.notice.as_deref(),
        Some(
            "critic not changed: Fable 5.2 becomes the lead from the next request, and a model cannot review its own work"
        )
    );
    assert_eq!(critic(&c), None);
    // Cancel, choose it again, and let the change happen this time.
    c.send("/model opus");
    c.send("/model critic fable");
    c.send("/model fable");
    c.send("again");
    c.idle().await;
    c.pump_until(|c| c.app.ctl.as_ref().unwrap().critic.active().is_none())
        .await;
    let said = transcript(&mut c);
    assert!(
        said.contains(&squeezed(
            "Critic off. Fable 5.2 is the lead now, and a model cannot review its own work. Choose another with /model critic."
        )),
        "{said}"
    );
    assert_eq!(recorded(&c, &e).last().unwrap(), "none");
    c.send("/model critic");
    let list = shown(&mut c);
    assert!(
        !list.contains("Fable") && list.contains("Opus 5.5"),
        "{list}"
    );
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn an_older_event_does_not_hide_a_newer_choice() {
    let e = env();
    let mut c = open(&e, TestRoles::default());
    c.send("/model critic astra");
    confirm(&mut c);
    let fable = ModelRef {
        provider: ProviderId::Anthropic,
        model: "claude-fable-5-2".into(),
    };
    c.on_live(fusor_agent::LiveEvent::CriticCleared {
        critic: fable.clone(),
        lead: fable,
    });
    assert_eq!(critic(&c).as_deref(), Some("gpt-6.3-astra"));
    c.draw().unwrap();
    assert!(
        c.committed()
            .join("\n")
            .contains("The critic is GPT-6.3 Astra.")
    );
    c.quit().await;
}

#[tokio::test]
async fn save_shows_the_models_in_use_then_writes_only_the_chosen_place() {
    let e = env();
    let saved: Arc<Mutex<Vec<String>>> = Arc::default();
    let mut c = open(
        &e,
        TestRoles {
            saves: vec!["~/.fusor/settings.json", ".fusor/settings.json"],
            saved: saved.clone(),
            ..Default::default()
        },
    );
    c.send("/model critic auto");
    confirm(&mut c);
    // A change that waits is left out.
    c.send("/model fable");
    c.send("/model save");
    let said = c.committed().join("\n");
    assert!(
        said.contains("Save for me · ~/.fusor/settings.json")
            && said.contains("Save for this repository · .fusor/settings.json"),
        "{said}"
    );
    assert!(said.contains("The change to Fable 5.2 has not happened yet, so it is not included."));
    assert_eq!(
        shown(&mut c),
        "\
Save these models
New sessions start with them.

❯   1. Save for me                                                        ~/.fusor/settings.json
    2. Save for this repository                                             .fusor/settings.json

Writes the changes listed above to ~/.fusor/settings.json.

↑↓ move · 1-9 jump · enter save · esc close"
    );
    press(&mut c, KeyCode::Esc);
    assert!(saved.lock().unwrap().is_empty());
    c.send("/model save");
    press(&mut c, KeyCode::Down);
    press(&mut c, KeyCode::Enter);
    assert!(c.app.menu.is_none());
    assert_eq!(
        *saved.lock().unwrap(),
        [".fusor/settings.json: anthropic:claude-opus-5-5 / None / Some(\"auto\")"]
    );
    assert!(
        c.committed()
            .join("\n")
            .contains("Saved .fusor/settings.json.")
    );
    c.quit().await;
}

#[tokio::test]
async fn a_review_already_sent_is_named_even_while_the_lead_is_idle() {
    for busy in [true, false] {
        let e = env();
        std::fs::remove_dir(e.root.join(".git")).unwrap();
        let sent = Arc::new(
            HeldProvider::new(vec![end(r#"{"findings":[]}"#)]).with_id(ProviderId::OpenAi),
        );
        let lead = Arc::new(FakeProvider::new(vec![writes(&e), end("answer")]));
        let mut l = start(&e, lead, TestRoles::default());
        accept_edits(&e, &mut l);
        crate::tests::with_critic(&e, &mut l, sent.clone());
        let mut c = chat_sized(l, 100, 40);
        c.send("go");
        c.pump_until(|_| !sent.requests().is_empty()).await;
        // As when only a task's review is on its way.
        c.app.busy = busy;
        c.send("/model critic none");
        let said = c.committed().join("\n");
        assert!(
            said.contains("A review already sent finishes on GPT-6.3 Astra."),
            "{said}"
        );
        c.app.busy = true;
        sent.release();
        c.idle().await;
        c.quit().await;
    }
}

#[tokio::test]
async fn auto_leaves_out_a_lead_change_that_waits() {
    let e = env();
    let astra = Arc::new(FakeProvider::default().with_id(ProviderId::OpenAi));
    let mut l = start(&e, Arc::new(FakeProvider::default()), TestRoles::default());
    l.providers.add_fake(astra);
    let mut c = chat_sized(l, 100, 40);
    c.send("/model astra");
    press(&mut c, KeyCode::Enter);
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    let ctl = c.app.ctl.as_ref().unwrap();
    assert_eq!(ctl.waiting().unwrap().model, "gpt-6.3-astra");
    c.send("/model critic");
    c.app.pause();
    press(&mut c, KeyCode::Char('2'));
    let list = shown(&mut c);
    assert!(list.contains("Picks Fable 5.2 now"), "{list}");
    press(&mut c, KeyCode::Enter);
    assert_eq!(critic(&c).as_deref(), Some("claude-fable-5-2"));
    assert_eq!(c.app.notice, None);
    c.quit().await;
}

const ASTRA_QUESTION: &str = "\
Change the critic to GPT-6.3 Astra?
  Sent to    OpenAI, using your API key
  It sees    your goal, the redacted changes with surrounding code, commands with their results,
             including text from files they read, and the draft answer
Enter change · Esc keep None";

fn waits(c: &mut Chat<TestBackend>) -> String {
    let rows = shown(c);
    assert!(rows.contains("keys active in a moment"), "{rows}");
    c.app.pause();
    c.draw().unwrap();
    shown(c)
}

#[tokio::test]
async fn a_critic_at_a_new_destination_is_asked_about_typed_or_picked() {
    // `None` picks the row from the list.
    for typed in [Some("astra"), Some("auto"), None] {
        let e = env();
        let mut c = open(&e, TestRoles::default());
        // A sidekick sees briefs and the files they name, so its destination is not known.
        c.app.ctl.as_mut().unwrap().sidekick = Some(ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6-luna".into(),
        });
        if let Some(name) = typed {
            c.send(&format!("/model critic {name}"));
        } else {
            c.send("/model critic");
            press(&mut c, KeyCode::Char('4'));
            let list = shown(&mut c);
            assert!(list.contains("OpenAI API key · new destination"), "{list}");
            press(&mut c, KeyCode::Enter);
        }
        assert_eq!(waits(&mut c), ASTRA_QUESTION);
        assert!(critic(&c).is_none() && recorded(&c, &e).is_empty());
        // There is no conversation to compact.
        press(&mut c, KeyCode::Char('c'));
        assert!(c.app.warning.is_some() && critic(&c).is_none());
        confirm(&mut c);
        assert!(c.app.menu.is_none());
        assert_eq!(critic(&c).as_deref(), Some("gpt-6.3-astra"));
        let choice = typed.filter(|t| *t == "auto");
        assert_eq!(recorded(&c, &e), [choice.unwrap_or("openai:gpt-6.3-astra")]);
        c.quit().await;
    }
}

#[tokio::test]
async fn the_critic_question_names_what_its_depth_sends() {
    use fusor_protocol::critic::Depth;
    for (depth, plan, rows) in [
        (
            Depth::Context,
            false,
            [
                "Sent to OpenAI, using your API key",
                "It sees your goal, the redacted changes with surrounding code, commands with their results, including text from files they read, and the draft answer",
            ],
        ),
        (
            Depth::Diff,
            true,
            [
                "Sent to OpenAI, using your ChatGPT plan",
                "It sees your goal and the redacted changes",
            ],
        ),
    ] {
        let e = env();
        let client = FakeProvider::default().with_id(ProviderId::OpenAi);
        let roles = TestRoles {
            depth,
            client: Arc::new(if plan { client.on_plan() } else { client }),
            ..Default::default()
        };
        let mut c = open(&e, roles);
        c.send("/model critic astra");
        let question = squeezed(&shown(&mut c));
        for row in rows {
            assert!(question.contains(&squeezed(row)), "{question}");
        }
        if depth == Depth::Diff {
            for unsent in ["surrounding", "commands", "draft"] {
                assert!(!question.contains(unsent), "{question}");
            }
        }
        press(&mut c, KeyCode::Esc);
        c.quit().await;
    }
}

#[tokio::test]
async fn the_critic_question_names_the_command_output_a_review_sends() {
    let e = env();
    std::fs::remove_dir(e.root.join(".git")).unwrap();
    std::fs::write(e.root.join("billing.txt"), "an unchanged ledger\n").unwrap();
    let review = vec![end(r#"{"findings":[]}"#)];
    let astra = Arc::new(FakeProvider::new(review).with_id(ProviderId::OpenAi));
    let reads = crate::tests::turn(
        vec![fusor_protocol::ContentBlock::ToolUse {
            id: "r".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "cat billing.txt"}),
            extra: Default::default(),
        }],
        fusor_protocol::StopReason::ToolUse,
    );
    let lead = Arc::new(FakeProvider::new(vec![
        reads,
        writes(&e),
        end("answer"),
        end("checked"),
    ]));
    let roles = TestRoles {
        client: astra.clone(),
        ignore: Some(crate::tests::ignore_in(&e.root, &e.base.join("fusor"))),
        ..Default::default()
    };
    let mut l = start(&e, lead, roles);
    accept_edits(&e, &mut l);
    crate::tests::with_snapshots(&e, &mut l);
    let mut c = chat_sized(l, 100, 40);
    c.send("/model critic astra");
    let question = squeezed(&shown(&mut c));
    confirm(&mut c);
    c.send("go");
    c.idle().await;
    let sent = astra.requests();
    assert_eq!(sent.len(), 1);
    let sent = serde_json::to_string(&sent[0].messages).unwrap();
    assert!(
        sent.contains("/commands/1") && sent.contains("an unchanged ledger"),
        "{sent}"
    );
    let named = "commands with their results, including text from files they read";
    assert!(question.contains(&squeezed(named)), "{question}");
    c.quit().await;
}

#[tokio::test]
async fn declining_the_critic_question_keeps_the_critic_and_sends_nothing() {
    let ctrl_c = || Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    for ctrl in [false, true] {
        let e = env();
        std::fs::remove_dir(e.root.join(".git")).unwrap();
        let astra = Arc::new(FakeProvider::default().with_id(ProviderId::OpenAi));
        let lead = Arc::new(FakeProvider::new(vec![writes(&e), end("answer")]));
        let roles = TestRoles {
            client: astra.clone(),
            ..Default::default()
        };
        let mut l = start(&e, lead, roles);
        accept_edits(&e, &mut l);
        crate::tests::with_snapshots(&e, &mut l);
        let mut c = chat_sized(l, 100, 40);
        c.send("/model critic astra");
        if ctrl {
            c.on_event(ctrl_c());
        } else {
            press(&mut c, KeyCode::Esc);
        }
        assert!(c.app.warning.is_none() && c.app.menu.is_none());
        assert!(critic(&c).is_none() && recorded(&c, &e).is_empty());

        // Esc over the list goes back to it.
        c.app.pause();
        c.send("/model critic");
        press(&mut c, KeyCode::Char('4'));
        press(&mut c, KeyCode::Enter);
        assert!(c.app.warning.is_some());
        press(&mut c, KeyCode::Esc);
        assert!(shown(&mut c).contains("❯   4. GPT-6.3 Astra"));
        c.app.pause();
        press(&mut c, KeyCode::Esc);
        assert!(critic(&c).is_none() && recorded(&c, &e).is_empty());

        c.app.pause();
        c.send("go");
        c.idle().await;
        assert!(astra.requests().is_empty());
        c.quit().await;
    }
}

#[tokio::test]
async fn a_critic_question_that_cannot_be_shown_takes_no_answer() {
    let e = env();
    for (width, height) in [(100, 4), (100, 2), (30, 6)] {
        let l = start(&e, Arc::new(FakeProvider::default()), TestRoles::default());
        let mut c = chat_sized(l, width, height);
        c.send("/model critic astra");
        for _ in 0..2 {
            c.app.pause();
            press(&mut c, KeyCode::Enter);
        }
        let rows = shown(&mut c);
        assert!(rows.contains("too small"), "{width}x{height}: {rows}");
        assert!(!rows.contains("Enter"), "{rows}");
        assert!(critic(&c).is_none() && recorded(&c, &e).is_empty());
        // A window large enough to show both rows takes the answer.
        c.term.backend_mut().resize(100, 5);
        c.on_event(Event::Resize(100, 5));
        c.draw().unwrap();
        assert!(squeezed(&shown(&mut c)).contains(&squeezed("Sent to OpenAI, using your API key")));
        confirm(&mut c);
        assert_eq!(critic(&c).as_deref(), Some("gpt-6.3-astra"));
        c.quit().await;
    }
}

#[tokio::test]
async fn a_critic_question_takes_an_answer_only_with_the_whole_title_on_screen() {
    let needed = [
        "Change the critic to GPT-6.3 Astra?",
        "Sent to OpenAI, using your API key",
        "It sees your goal and the redacted changes",
    ];
    let mut answered = 0;
    for height in 2..=10 {
        let e = env();
        let roles = TestRoles {
            depth: fusor_protocol::critic::Depth::Diff,
            ..Default::default()
        };
        let l = start(&e, Arc::new(FakeProvider::default()), roles);
        let mut c = chat_sized(l, 24, height);
        c.send("/model critic astra");
        c.app.pause();
        c.draw().unwrap();
        let rows = shown(&mut c);
        let seen = needed
            .iter()
            .all(|row| squeezed(&rows).contains(&squeezed(row)));
        press(&mut c, KeyCode::Enter);
        assert_eq!(critic(&c).is_some(), seen, "24x{height}: {rows}");
        answered += u32::from(seen);
        press(&mut c, KeyCode::Esc);
        c.quit().await;
    }
    assert!(answered > 0);
}

#[tokio::test]
async fn the_wait_line_is_never_cut() {
    for width in [24, 30, 40, 46, 60, 100] {
        let e = env();
        let roles = TestRoles {
            depth: fusor_protocol::critic::Depth::Diff,
            ..Default::default()
        };
        let l = start(&e, Arc::new(FakeProvider::default()), roles);
        let mut c = chat_sized(l, width, 40);
        let ctl = c.app.ctl.as_ref().unwrap();
        let pick = ctl.roles.choose("astra", &ctl.model, None, None).unwrap();
        crate::commands::use_critic(&mut c.app, pick).unwrap();
        c.send("/model critic fable");
        c.draw().unwrap();
        let waiting = shown(&mut c);
        let whole = [
            "keys active in a moment · Esc keep GPT-6.3 Astra",
            "wait · esc",
        ];
        assert!(
            whole
                .iter()
                .any(|w| squeezed(&waiting).ends_with(&squeezed(w))),
            "{width}: {waiting}"
        );
        c.app.pause();
        c.draw().unwrap();
        // Nothing moves when the keys come alive.
        let title = |rows: &str| rows.lines().next().unwrap().to_owned();
        assert_eq!(title(&waiting), title(&shown(&mut c)), "{width}");
        press(&mut c, KeyCode::Esc);
        c.quit().await;
    }
}

#[tokio::test]
async fn a_critic_at_the_same_destination_changes_without_a_question() {
    let e = env();
    let mut c = open(&e, TestRoles::default());
    // The lead's destination, with no critic in use.
    c.send("/model critic fable");
    assert!(c.app.warning.is_none());
    assert_eq!(critic(&c).as_deref(), Some("claude-fable-5-2"));
    c.send("/model critic astra");
    assert!(waits(&mut c).contains("Esc keep Fable 5.2"));
    confirm(&mut c);
    // The critic's own destination.
    c.send("/model critic sol");
    assert!(c.app.warning.is_none());
    assert_eq!(critic(&c).as_deref(), Some("gpt-6.2-sol"));
    // Turning it off sends nothing anywhere.
    c.send("/model critic none");
    assert!(c.app.warning.is_none() && critic(&c).is_none());
    // Then only the lead's destination is known.
    c.send("/model critic sol");
    assert!(c.app.warning.is_some() && critic(&c).is_none());
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn the_critic_is_resolved_again_at_the_answer() {
    let e = env();
    let plan = FakeProvider::default()
        .with_id(ProviderId::OpenAi)
        .on_plan();
    let roles = TestRoles {
        client: Arc::new(plan),
        ..Default::default()
    };
    let mut c = open(&e, roles);
    c.send("/model critic astra");
    assert!(shown(&mut c).contains("using your ChatGPT plan"));
    // OpenAI moves to the API key behind the question, so another payer is asked about.
    let key = FakeProvider::default().with_id(ProviderId::OpenAi);
    c.app.ctl.as_mut().unwrap().openai_key = Some(Arc::new(key));
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(critic(&c).is_none() && recorded(&c, &e).is_empty());
    assert_eq!(waits(&mut c), ASTRA_QUESTION);
    // A model that can no longer run is refused.
    let gone = ("gpt-6.3-astra", "no key", "cannot run any more");
    let without = Arc::new(TestRoles {
        missing: vec![gone],
        ..Default::default()
    });
    let roles = std::mem::replace(&mut c.app.ctl.as_mut().unwrap().roles, without);
    confirm(&mut c);
    assert_eq!(
        c.app.notice.as_deref(),
        Some("critic not changed: GPT-6.3 Astra cannot run any more.")
    );
    assert!(critic(&c).is_none() && recorded(&c, &e).is_empty());

    // `auto` picks another model by then, which is asked about in turn.
    c.app.ctl.as_mut().unwrap().roles = roles;
    c.send("/model critic auto");
    assert!(shown(&mut c).contains("Change the critic to GPT-6.3 Astra?"));
    c.app.ctl.as_mut().unwrap().roles = Arc::new(TestRoles {
        missing: vec![gone],
        ..Default::default()
    });
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(shown(&mut c).contains("Change the critic to Fable 5.2?"));
    assert!(critic(&c).is_none() && recorded(&c, &e).is_empty());
    confirm(&mut c);
    assert_eq!(critic(&c).as_deref(), Some("claude-fable-5-2"));
    assert_eq!(recorded(&c, &e), ["auto"]);

    // It picks none by then, which is not what the question named.
    c.app.ctl.as_mut().unwrap().roles = Arc::new(TestRoles::default());
    c.send("/model critic auto");
    assert!(shown(&mut c).contains("Change the critic to GPT-6.3 Astra?"));
    c.app.ctl.as_mut().unwrap().roles = Arc::new(TestRoles {
        missing: vec![gone, ("claude-fable-5-2", "no key", "cannot run any more")],
        ..Default::default()
    });
    confirm(&mut c);
    assert_eq!(
        c.app.notice.as_deref(),
        Some("critic not changed: no model can be the critic now")
    );
    assert_eq!(critic(&c).as_deref(), Some("claude-fable-5-2"));
    assert_eq!(recorded(&c, &e), ["auto"]);
    c.quit().await;
}

#[tokio::test]
async fn a_repository_critic_still_starts_without_a_question() {
    let e = env();
    std::fs::remove_dir(e.root.join(".git")).unwrap();
    let astra = FakeProvider::new(vec![end(r#"{"findings":[]}"#)]).with_id(ProviderId::OpenAi);
    let astra = Arc::new(astra);
    let lead = Arc::new(FakeProvider::new(vec![writes(&e), end("answer")]));
    let mut l = start(&e, lead, TestRoles::default());
    accept_edits(&e, &mut l);
    crate::tests::with_critic(&e, &mut l, astra.clone());
    if let crate::CriticChoice::Active(role) = &mut l.critic {
        role.source = ".fusor/settings.json".into();
    }
    let mut c = chat_sized(l, 100, 40);
    c.draw().unwrap();
    assert!(c.app.warning.is_none());
    assert_eq!(critic(&c).as_deref(), Some("gpt-6.3-astra"));
    c.send("go");
    c.idle().await;
    assert!(c.app.warning.is_none());
    assert_eq!(astra.requests().len(), 1);
    c.quit().await;
}

/// A question about Luna as the lead and Astra as the critic, at two new destinations.
fn ask_both(c: &mut Chat<TestBackend>) {
    let ctl = c.app.ctl.as_ref().unwrap();
    let pick = ctl.roles.choose("astra", &ctl.model, None, None).unwrap();
    c.app.warning = Some(crate::models::Warning::new(crate::models::RoleChanges {
        lead: Some(ModelRef {
            provider: ProviderId::OpenRouter,
            model: "openai/gpt-6-luna".into(),
        }),
        critic: Some(crate::models::CriticChange {
            choice: "astra".into(),
            role: pick.choice.active().unwrap().clone(),
        }),
    }));
    c.draw().unwrap();
}

fn both(e: &Env) -> TuiLaunch {
    let mut l = start(e, Arc::new(FakeProvider::default()), TestRoles::default());
    let routed = FakeProvider::default().with_id(ProviderId::OpenRouter);
    l.providers.add_fake(Arc::new(routed));
    l
}

#[tokio::test]
async fn a_question_for_two_roles_shows_both_destinations_before_it_can_be_answered() {
    let needed = [
        "Change the lead to GPT-6 Luna?",
        "Sent to OpenAI through OpenRouter as well, from the next turn",
        "Change the critic to GPT-6.3 Astra?",
        "Sent to OpenAI, using your API key",
        "It sees your goal, the redacted changes with surrounding code, commands with their results, including text from files they read, and the draft answer",
    ];
    let mut answered = 0;
    for width in [24, 40, 60, 80, 100] {
        for height in 2..=20 {
            let e = env();
            let mut c = chat_sized(both(&e), width, height);
            ask_both(&mut c);
            c.app.pause();
            c.draw().unwrap();
            let rows = shown(&mut c);
            let seen = needed
                .iter()
                .all(|row| squeezed(&rows).contains(&squeezed(row)));
            let drawn = c.app.warning.as_ref().unwrap().drawn;
            assert_eq!(drawn, seen, "{width}x{height}: {rows}");
            press(&mut c, KeyCode::Enter);
            let ctl = c.app.ctl.as_ref().unwrap();
            assert_eq!(ctl.waiting().is_some(), drawn, "{width}x{height}");
            assert_eq!(critic(&c).is_some(), drawn, "{width}x{height}");
            answered += u32::from(drawn);
            press(&mut c, KeyCode::Esc);
            c.quit().await;
        }
    }
    assert!(answered > 0);

    // Esc leaves both.
    let e = env();
    let mut c = chat_sized(both(&e), 100, 40);
    ask_both(&mut c);
    assert!(waits(&mut c).ends_with("then change · esc change nothing"));
    press(&mut c, KeyCode::Esc);
    let ctl = c.app.ctl.as_ref().unwrap();
    assert!(ctl.waiting().is_none() && critic(&c).is_none() && c.app.warning.is_none());
    c.quit().await;
}

#[tokio::test]
async fn a_refusal_stops_a_question_for_two_roles_and_says_what_changed() {
    let e = env();
    // The critic is applied first, and the lead's client is gone by then.
    let mut c = open(&e, TestRoles::default());
    ask_both(&mut c);
    confirm(&mut c);
    assert_eq!(critic(&c).as_deref(), Some("gpt-6.3-astra"));
    assert!(c.app.ctl.as_ref().unwrap().waiting().is_none());
    let notice = c.app.notice.clone().unwrap();
    assert!(
        notice.starts_with("not switched: ")
            && notice.ends_with(". The critic did change, to GPT-6.3 Astra"),
        "{notice}"
    );
    c.quit().await;

    let e = env();
    let mut c = chat_sized(both(&e), 100, 40);
    ask_both(&mut c);
    c.app.ctl.as_mut().unwrap().roles = Arc::new(TestRoles {
        missing: vec![("gpt-6.3-astra", "no key", "cannot run any more")],
        ..Default::default()
    });
    confirm(&mut c);
    assert!(critic(&c).is_none() && c.app.ctl.as_ref().unwrap().waiting().is_none());
    let notice = c.app.notice.as_deref().unwrap();
    assert!(notice.starts_with("critic not changed: "), "{notice}");
    c.quit().await;
}

#[tokio::test]
async fn a_lead_that_arrives_leaves_the_question_about_the_critic() {
    let e = env();
    let mut c = chat_sized(both(&e), 100, 40);
    ask_both(&mut c);
    c.app.ctl.as_mut().unwrap().model = ModelRef {
        provider: ProviderId::OpenRouter,
        model: "openai/gpt-6-luna".into(),
    };
    crate::models::close_answered(&mut c.app);
    c.draw().unwrap();
    let rows = shown(&mut c);
    assert!(
        rows.starts_with("Change the critic to GPT-6.3 Astra?"),
        "{rows}"
    );
    assert_eq!(waits(&mut c), ASTRA_QUESTION);
    press(&mut c, KeyCode::Esc);
    assert!(critic(&c).is_none());
    c.quit().await;
}
