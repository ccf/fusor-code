//! The two status rows as seen below the editor.

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{ContextReading, EffortSwitch, FakeProvider, SpendMeter};
use fusor_policy::PermissionMode;
use fusor_protocol::{Effort, ProviderId};
use fusor_provider::catalogue::MODELS;
use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use rust_decimal::Decimal;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, PromptInput};
use crate::render::{LIVE_HEIGHT, render};
use crate::tests::{app, chat, env, launch, rows};

fn drawn_status(app: &App, width: u16) -> [String; 2] {
    let mut term = ratatui::Terminal::new(TestBackend::new(width, LIVE_HEIGHT)).unwrap();
    term.draw(|frame| render(app, frame)).unwrap();
    let screen = rows(term.backend().buffer());
    let editor = usize::from(term.backend().cursor_position().y);
    assert_eq!(screen[editor + 1], "─".repeat(usize::from(width)));
    screen[editor + 2..].to_vec().try_into().unwrap()
}

#[test]
fn a_whole_state_takes_priority_over_the_spark_and_the_missing_row_marker() {
    let (mut a, _rx) = app(&env());
    let draw = |a: &App, width, height| {
        let mut term = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| render(a, frame)).unwrap();
        let screen = rows(term.backend().buffer());
        screen[if height == 2 { 1 } else { screen.len() - 2 }].clone()
    };
    assert_eq!(draw(&a, 5, 2), "Ready");
    assert_eq!(draw(&a, 6, 2), "Ready…");
    a.busy = true;
    for height in [2, LIVE_HEIGHT] {
        assert_eq!(draw(&a, 7, height), "Working");
        assert_eq!(draw(&a, 9, height), "⋅ Working");
    }
    a.interrupting = true;
    assert_eq!(draw(&a, 12, 2), "Interrupting");
    a.quitting = true;
    assert_eq!(draw(&a, 8, 2), "Quitting");
    a.ending = true;
    a.end_choice = Some(fusor_supervisor::RunEnd::Interrupted);
    assert_eq!(draw(&a, 10, 2), "Cancelling");
    a.end_choice = Some(fusor_supervisor::RunEnd::Quit);
    assert_eq!(draw(&a, 7, 2), "Parking");
}

#[test]
fn approval_hints_keep_the_actions_with_the_keys() {
    let (mut a, _rx) = app(&env());
    let (tx, mut answer) = tokio::sync::oneshot::channel();
    a.on_request(
        fusor_agent::ApprovalRequest {
            details: fusor_agent::ApprovalDetails {
                coverage: fusor_agent::ApprovalCoverage::All,
                ..Default::default()
            },
            tool: "Bash".into(),
            input: serde_json::json!({"command": "cargo test"}),
            cwd: "/repo".into(),
            reason: "check".into(),
            asker: fusor_agent::Asker::Sidekick {
                task: fusor_protocol::task::TaskId(2),
                model: "claude-haiku-5-5".into(),
            },
            class: fusor_protocol::AskClass::Person,
        },
        tx,
    );
    for (prompt, compact, full) in [
        (
            PromptInput::Lasting { session: true },
            "Tab scope · Enter yes · Esc back",
            "Don't ask again: Enter sends · Tab changes the scope · Esc goes back",
        ),
        (
            PromptInput::Choosing,
            "Waiting for your answer",
            "Waiting for your answer",
        ),
        (
            PromptInput::Comment(Default::default()),
            "Enter sends · Esc back",
            "Type why, Enter sends · Esc goes back",
        ),
    ] {
        a.prompt = prompt;
        let mut term = ratatui::Terminal::new(TestBackend::new(32, 24)).unwrap();
        term.draw(|frame| render(&a, frame)).unwrap();
        assert_eq!(rows(term.backend().buffer())[22], compact);
        assert_eq!(a.status_rows(full.width() as u16)[0], full);
    }
    a.prompt = PromptInput::Choosing;
    assert_eq!(a.status_rows(7)[0], "Waiting");
    a.frame_drawn();
    a.on_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE));
    assert_eq!(
        answer.try_recv().unwrap().answer,
        fusor_agent::Answer::No { comment: None }
    );
    assert!(a.status_line().starts_with("Ready"));
}

#[test]
fn file_picker_keys_fit_together_on_a_narrow_terminal() {
    let (mut a, _rx) = app(&env());
    a.files.paths.push("src/main.rs".into());
    assert_eq!(a.status_rows(30)[0], "↑↓ pick Tab/Enter add Esc back");
    assert!(
        a.status_line()
            .starts_with("↑↓ select · Tab or Enter inserts · Esc closes")
    );
}

#[test]
fn mode_names_are_readable_even_when_only_the_value_fits() {
    let (mut a, _rx) = app(&env());
    for (name, display) in [
        ("default", "Default"),
        ("manual", "Default"),
        ("acceptEdits", "Accept edits"),
        ("plan", "Plan"),
        ("auto", "Auto"),
        ("dontAsk", "Don't ask"),
        ("bypassPermissions", "Bypass permissions"),
    ] {
        a.status.mode = PermissionMode::parse(name).unwrap();
        assert!(a.status_rows(100)[1].starts_with(&format!("Mode: {display} · ")));
        assert_eq!(a.status_rows(display.width() as u16)[1], display);
        if let Some((word, _)) = display.split_once(' ') {
            assert_eq!(a.status_rows(word.width() as u16)[1], word);
        }
    }
}

#[test]
fn an_exhausted_budget_replaces_only_the_idle_state_even_when_cost_is_hidden() {
    let (mut a, _rx) = app(&env());
    a.status.model = "Opus 5.5".into();
    a.status.effort = Some(EffortSwitch::new(Effort::Medium));
    for limit in [Decimal::ZERO, Decimal::ONE] {
        let meter = Arc::new(SpendMeter::new(Some(limit), None));
        meter.charge(limit);
        a.status.meter = Some(meter);
        let [first, _] = drawn_status(&a, 60);
        assert!(
            first.starts_with("Budget reached · Lead: Opus 5.5"),
            "{first}"
        );
        assert!(!first.contains("Cost:"), "{first}");
        assert_eq!(a.status_rows(14)[0], "Budget reached");
        assert_eq!(a.status_rows(6)[0], "Budget");
        a.busy = true;
        assert!(a.status_line().starts_with("⋅ Working"));
        a.busy = false;
    }
}

#[test]
fn the_working_hint_uses_only_the_space_left_after_the_lead() {
    let (mut a, _rx) = app(&env());
    a.status.model = "Opus 5.5".into();
    a.busy = true;
    for width in 26..=100 {
        let first = &a.status_rows(width)[0];
        assert!(first.contains("Lead: Opus 5.5"), "{width}: {first}");
        assert_eq!(
            first.contains("Enter queues"),
            width >= 53,
            "{width}: {first}"
        );
        assert_eq!(first.contains("Ctrl+C"), width >= 68, "{width}: {first}");
    }
}

#[tokio::test]
async fn every_listed_model_displays_its_cost_and_stops_at_the_budget() {
    let prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    for row in MODELS {
        for (provider, id) in row.references() {
            let e = env();
            // A tenth of a million input tokens, still at base rates on every route.
            let mut turn = crate::tests::end("done").unwrap();
            turn.usage.input = 100_000;
            turn.usage.output = 0;
            let fake = Arc::new(FakeProvider::new(vec![Ok(turn)]).with_id(provider));
            let mut l = launch(&e, fake.clone(), None);
            l.cfg.model = fusor_protocol::ModelRef {
                provider,
                model: id.into(),
            };
            l.deps.prices = prices.clone();
            let cost = prices.require_ref(&l.cfg.model).unwrap().base.input / Decimal::TEN;
            l.cfg.budget_usd = Some(cost);
            l.deps.meter = Arc::new(SpendMeter::new(Some(cost), None));
            let mut c = chat(l);
            c.send("go");
            c.idle().await;
            let [first, _] = drawn_status(&c.app, 120);
            assert!(
                first.starts_with(&format!("Budget reached · Lead: {}", row.name)),
                "{first}"
            );
            assert!(first.contains(&format!("Cost: ${cost:.2}")), "{first}");
            c.send("again");
            let ended = c.run_loop(futures::stream::pending()).await;
            assert_eq!(
                ended.outcome,
                Some(fusor_agent::TurnOutcome::BudgetReached),
                "{id}"
            );
            assert_eq!(fake.requests().len(), 1);
        }
    }
}

#[tokio::test]
async fn status_fits_each_row_independently() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.app.status.delegating = true;
    let lead = "Ready · Lead: Opus 5.5 · Effort: Medium · Context: 0%";
    let modes = "Mode: Default · Delegation: On · Sandbox: Off";
    assert_eq!(
        drawn_status(&c.app, 100),
        [
            format!("{lead} · Cost: $0.00 · /help for commands"),
            format!("{modes} · Auto reviewer: Off"),
        ]
    );
    assert_eq!(
        drawn_status(&c.app, 80),
        [
            format!("{lead} · Cost: $0.00"),
            format!("{modes} · Auto reviewer: Off"),
        ]
    );
    assert_eq!(drawn_status(&c.app, 60), [lead, modes]);
    c.quit().await;
}

fn check_lead(app: &App, expected: [&str; 3]) {
    let modes = "Mode: Default · Delegation: Off · Sandbox: Off";
    for (width, lead) in [100, 80, 60].into_iter().zip(expected) {
        let settings = if width == 60 {
            modes.to_owned()
        } else {
            format!("{modes} · Auto reviewer: Off")
        };
        assert_eq!(
            drawn_status(app, width),
            [lead.to_owned(), settings],
            "{width}"
        );
    }
}

#[tokio::test]
async fn a_long_openrouter_name_leaves_less_room_for_facts() {
    let e = env();
    let mut l = launch(
        &e,
        Arc::new(FakeProvider::default().with_id(ProviderId::OpenRouter)),
        None,
    );
    let price = l.deps.prices.models.remove(&l.cfg.model.model).unwrap();
    l.cfg.model.provider = ProviderId::OpenRouter;
    l.cfg.model.model = "OpenRouter/very-long-model-name-for-testing".into();
    l.deps.prices.models.insert(l.cfg.model.to_string(), price);
    let c = chat(l);
    check_lead(
        &c.app,
        [
            "Ready · Lead: OpenRouter/very-long-model-name-for-testing · Effort: Medium · Context: 0%",
            "Ready · Lead: OpenRouter/very-long-model-name-for-testing · Effort: Medium",
            "Ready · Lead: OpenRouter/very-long-model-name-for-testing",
        ],
    );
    c.quit().await;
}

#[tokio::test]
async fn a_pending_change_stays_with_the_lead() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    let price = l.deps.prices.models[&l.cfg.model.model].clone();
    l.deps
        .prices
        .models
        .insert("claude-sonnet-5-5".into(), price);
    l.providers.add_fake(l.deps.provider.clone());
    let mut c = chat(l);
    c.send("/model claude-sonnet-5-5");
    check_lead(
        &c.app,
        [
            "Ready · Lead: Opus 5.5 (Sonnet 5.5 next request) · Effort: Medium · Context: 0% · Cost: $0.00",
            "Ready · Lead: Opus 5.5 (Sonnet 5.5 next request) · Effort: Medium · Context: 0%",
            "Ready · Lead: Opus 5.5 (Sonnet 5.5 next request)",
        ],
    );
    c.app.busy = true;
    for width in [80, 60] {
        let [first, _] = drawn_status(&c.app, width);
        assert!(first.starts_with("⋅ Working"), "{first}");
        assert!(
            first.contains("Lead: Opus 5.5 (Sonnet 5.5 next request)"),
            "{first}"
        );
    }
    c.app.busy = false;
    c.quit().await;
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn plan_access_is_visible_even_before_the_first_request() {
    let e = env();
    let mut l = launch(
        &e,
        Arc::new(
            FakeProvider::default()
                .with_id(ProviderId::OpenAi)
                .on_plan(),
        ),
        None,
    );
    let price = l.deps.prices.models.remove(&l.cfg.model.model).unwrap();
    l.cfg.model.provider = ProviderId::OpenAi;
    l.cfg.model.model = "gpt-6-luna".into();
    l.deps.prices.models.insert(l.cfg.model.to_string(), price);
    let c = chat(l);
    check_lead(
        &c.app,
        [
            "Ready · Lead: GPT-6 Luna Using ChatGPT plan · Effort: Medium · Context: 0% · Cost: $0.00",
            "Ready · Lead: GPT-6 Luna Using ChatGPT plan · Effort: Medium · Context: 0%",
            "Ready · Lead: GPT-6 Luna Using ChatGPT plan · Effort: Medium",
        ],
    );
    c.quit().await;
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn plan_access_follows_the_current_lead_not_the_spend_history() {
    use crate::tests::end;
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};

    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::new(vec![end("opus")])), None);
    l.providers.add_fake(l.deps.provider.clone());
    l.providers.add_fake(Arc::new(
        FakeProvider::new(vec![end("luna")])
            .with_id(ProviderId::OpenAi)
            .on_plan(),
    ));
    let price = l.deps.prices.models[&l.cfg.model.model].clone();
    l.deps
        .prices
        .models
        .insert("openai:gpt-6-luna".into(), price);
    // The meter already includes an earlier plan request, e.g. a sidekick's.
    l.deps.meter.mark_plan();
    let mut c = chat(l);
    for (model, on_plan) in [
        ("openai:gpt-6-luna", true),
        ("anthropic:claude-opus-5-5", false),
    ] {
        c.send(&format!("/model {model}"));
        c.app.pause();
        c.on_event(Event::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )));
        assert_eq!(c.app.status_line().contains("Using ChatGPT plan"), !on_plan);
        if !on_plan {
            let [first, _] = drawn_status(&c.app, 60);
            assert!(
                first.starts_with("Ready · Lead: GPT-6 Luna Using ChatGPT plan"),
                "{first}"
            );
            assert!(!first.contains("Opus"), "{first}");
            assert!(c.app.status_line().contains("(Opus 5.5 next turn)"));
        }
        c.send("reply");
        c.idle().await;
        let line = c.app.status_line();
        assert_eq!(line.contains("Using ChatGPT plan"), on_plan, "{line}");
        assert!(line.contains("metered"), "{line}");
    }
    c.quit().await;
}

#[tokio::test]
async fn facts_drop_from_the_right_at_their_exact_cell_widths() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    c.app.status.delegating = true;
    let full = drawn_status(&c.app, 100);
    for (row, last) in [(0, "Ready"), (1, "Mode: Default")] {
        let mut expected = full[row].as_str();
        while expected != last {
            let width = expected.width() as u16;
            assert_eq!(drawn_status(&c.app, width)[row], expected);
            expected = expected.rsplit_once(" · ").unwrap().0;
            let suffix = if expected == "Mode: Default" {
                "…"
            } else {
                ""
            };
            assert_eq!(
                drawn_status(&c.app, width - 1)[row],
                format!("{expected}{suffix}")
            );
        }
    }
    c.quit().await;
}

#[tokio::test]
async fn status_colours_distinguish_labels_values_and_attention() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let app = &mut c.app;
    app.colour_enabled = true;
    app.true_colour = true;
    app.light_background = false;
    app.status.delegating = true;
    let meter = Arc::new(SpendMeter::new(Some(Decimal::ONE), None));
    app.status.meter = Some(meter.clone());
    let mut term = ratatui::Terminal::new(TestBackend::new(100, LIVE_HEIGHT)).unwrap();
    let mut check = |app: &App, cells: &[(&str, Color)]| {
        term.draw(|frame| render(app, frame)).unwrap();
        let buf = term.backend().buffer();
        let screen = rows(buf);
        for &(part, colour) in cells {
            let (y, x) = screen
                .iter()
                .enumerate()
                .find_map(|(y, line)| {
                    line.find(part)
                        .map(|i| (y as u16, line[..i].width() as u16))
                })
                .unwrap_or_else(|| panic!("missing {part} in {screen:?}"));
            for x in x..x + part.width() as u16 {
                let cell = &buf[(x, y)];
                assert_eq!(cell.fg, colour, "{part}, {x}");
                // The names of facts recede, and the facts do not.
                assert_eq!(
                    cell.modifier.contains(Modifier::DIM),
                    app.colour_enabled && (part.ends_with(':') || part == "·"),
                    "{part}, {x}"
                );
                if matches!(part, "Ready" | "Working" | "Budget reached" | "85%") {
                    assert!(cell.modifier.contains(Modifier::BOLD), "{part}, {x}");
                }
            }
        }
        for y in LIVE_HEIGHT - 2..LIVE_HEIGHT {
            for x in 0..100 {
                let cell = &buf[(x, y)];
                if cell.symbol() == "·" && app.colour_enabled {
                    assert!(cell.modifier.contains(Modifier::DIM));
                }
                if !app.colour_enabled {
                    assert_eq!((cell.fg, cell.bg), (Color::Reset, Color::Reset));
                }
            }
        }
    };
    let sky = Color::Rgb(59, 157, 255);
    let text = Color::Reset;
    let deep = Color::Rgb(255, 154, 60);
    app.status.context = Some(ContextReading {
        tokens: 849_999,
        estimated: false,
    });
    check(
        app,
        &[
            ("Ready", text),
            ("·", text),
            ("Lead:", text),
            ("Opus 5.5", text),
            ("/help for commands", sky),
            ("84%", text),
            ("$0.00", text),
            ("Mode:", text),
            ("Default", text),
            ("On", text),
            ("Off", text),
        ],
    );
    app.status.context = Some(ContextReading {
        tokens: 850_000,
        estimated: false,
    });
    app.status.mode = PermissionMode::Plan;
    app.status.delegating = false;
    meter.charge(Decimal::ONE);
    check(
        app,
        &[
            ("85%", text),
            ("$1.00", deep),
            ("Budget reached", deep),
            ("Plan", text),
            ("Off", text),
        ],
    );
    meter.charge(Decimal::ONE);
    check(app, &[("$2.00", deep)]);
    app.busy = true;
    check(app, &[("Working", text)]);
    app.light_background = true;
    let amber = Color::Rgb(140, 72, 0);
    check(
        app,
        &[
            ("⋅", text),
            ("Working", text),
            ("85%", text),
            ("Opus 5.5", text),
            ("Lead:", text),
        ],
    );
    app.busy = false;
    check(app, &[("Budget reached", amber), ("$2.00", amber)]);
    app.busy = true;
    app.light_background = false;
    let (tx, _rx) = tokio::sync::oneshot::channel();
    app.on_request(
        fusor_agent::ApprovalRequest {
            details: Default::default(),
            tool: "Bash".into(),
            input: serde_json::json!({"command": "pwd"}),
            cwd: "/repo".into(),
            reason: "check".into(),
            asker: fusor_agent::Asker::Lead,
            class: fusor_protocol::AskClass::Person,
        },
        tx,
    );
    check(app, &[("Waiting for your answer", deep)]);
    // Tab opens the refusal field directly from the question.
    check(app, &[("Tab", sky)]);
    app.prompt = PromptInput::Comment(Default::default());
    check(app, &[("Type why, Enter sends", sky)]);
    app.prompt = PromptInput::Choosing;
    app.approvals.clear();
    app.true_colour = false;
    check(
        app,
        &[
            ("Working", text),
            ("Lead:", text),
            ("Opus 5.5", Color::Reset),
            ("·", text),
        ],
    );
    app.colour_enabled = false;
    check(app, &[("Working", Color::Reset)]);
    app.busy = false;
    c.quit().await;
}
