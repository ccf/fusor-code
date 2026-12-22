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
async fn a_pick_takes_effect_with_its_rows_and_no_question() {
    let e = env();
    let mut c = open(&e, TestRoles::default());
    c.send("/model critic");
    press(&mut c, KeyCode::Char('4'));
    press(&mut c, KeyCode::Enter);
    assert!(c.app.menu.is_none() && c.app.warning.is_none());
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
        let write = crate::tests::turn(
            vec![fusor_protocol::ContentBlock::ToolUse {
                id: "w".into(),
                name: "Write".into(),
                input: serde_json::json!({"file_path": e.root.join("new.txt"), "content": "new\n"}),
                extra: Default::default(),
            }],
            fusor_protocol::StopReason::ToolUse,
        );
        let lead = Arc::new(FakeProvider::new(vec![write, end("answer")]));
        let mut l = start(&e, lead, TestRoles::default());
        l.deps.policy = fusor_policy::Policy::new(
            fusor_policy::PermissionMode::AcceptEdits,
            false,
            &e.root,
            &e.base.join("home"),
            &e.base.join("fusor"),
        );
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
