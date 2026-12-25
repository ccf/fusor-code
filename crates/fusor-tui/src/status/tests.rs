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
            "Don't ask again · Enter sends · Tab changes the scope · Esc goes back",
        ),
        (
            PromptInput::Choosing,
            "Waiting for your answer    $0.00",
            "Waiting for your answer",
        ),
        (
            PromptInput::Comment(Default::default()),
            "Enter sends · Esc back     $0.00",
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
    a.status.model = "Opus 5.5".into();
    a.status.effort = Some(EffortSwitch::new(Effort::Medium));
    a.status.window = Some(1_000_000);
    for (width, right) in [
        (60, "Opus 5.5 · 0% context · $0.00"),
        (100, "Opus 5.5 · medium effort · 0% context · $0.00"),
    ] {
        assert_eq!(
            a.status_rows(width)[0],
            aligned(width, "Waiting for your answer", right)
        );
    }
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
        let mode = if name == "bypassPermissions" {
            display.to_owned()
        } else {
            format!("{display} mode")
        };
        assert_eq!(a.status_rows(100)[1], aligned(100, &mode, "No sidekick"));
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
        assert_eq!(
            first,
            aligned(
                60,
                "Budget reached",
                &format!("Opus 5.5 · medium · Window unknown · ${limit:.2}")
            )
        );
        assert_eq!(a.status_rows(14)[0], "Budget reached");
        assert_eq!(a.status_rows(6)[0], "Budget");
        a.busy = true;
        assert!(a.status_line().starts_with("⋅ Working"));
        a.busy = false;
    }
}

#[test]
fn only_the_key_still_blocked_after_the_picker_closes_is_dim() {
    let (mut a, _rx) = app(&env());
    a.busy = true;
    a.colour_enabled = true;
    let palette = a.palette();
    let active = palette.act.add_modifier(Modifier::BOLD);
    let check = |a: &App, esc, enter| {
        let line = &a.status_lines(100)[0];
        for (key, expected) in [("Esc", esc), ("Enter", enter)] {
            let span = line.spans.iter().find(|s| s.content == key).unwrap();
            assert_eq!(span.style, expected, "{key}");
        }
    };
    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
    a.close_overlay_by(esc);
    check(&a, palette.dim, active);
    a.on_key(esc);
    assert!(!a.interrupting);
    check(&a, palette.dim, active);
    a.pause();
    check(&a, active, active);
    a.wait_out_enter();
    check(&a, active, palette.dim);
    a.on_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
    check(&a, active, active);
}

#[test]
fn working_keeps_each_complete_hint_ahead_of_the_facts() {
    let (mut a, _rx) = app(&env());
    a.status.model = "Opus 5.5".into();
    a.busy = true;
    for width in 9..=100 {
        let first = &a.status_rows(width)[0];
        let w = usize::from(width);
        let full = "⋅ Working · Esc stops · Enter queues";
        let short = "⋅ Working · Esc stops";
        let left = if w >= full.width() {
            full
        } else if w >= short.width() {
            short
        } else {
            "⋅ Working"
        };
        let expected = [
            "Opus 5.5 · Window unknown · $0.00",
            "Opus 5.5 · $0.00",
            "$0.00",
        ]
        .into_iter()
        .find(|right| right.width() + left.width() + 2 <= w)
        .map_or_else(|| left.to_owned(), |right| aligned(width, left, right));
        assert_eq!(first, &expected, "{width}");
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
            assert!(first.starts_with("Budget reached  "), "{first}");
            assert!(first.contains(&format!("{} · ", row.name)), "{first}");
            assert!(first.ends_with(&format!(" · ${cost:.2}")), "{first}");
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

/// Both groups keep their own edge of the window.
fn aligned(width: u16, left: &str, right: &str) -> String {
    let gap = usize::from(width) - left.width() - right.width();
    assert!(gap >= 2);
    format!("{left}{}{right}", " ".repeat(gap))
}

#[tokio::test]
async fn status_fits_each_row_independently() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.stand_in = Some(fusor_protocol::ModelRef {
        provider: ProviderId::OpenAi,
        model: "gpt-6-luna".into(),
    });
    let mut c = chat(l);
    c.app.status.delegating = true;
    for width in [100, 80, 60] {
        let effort = if width == 60 {
            "medium"
        } else {
            "medium effort"
        };
        let right = format!("Opus 5.5 · {effort} · 0% context · $0.00");
        let second = aligned(width, "Default mode", "Sidekick GPT-6 Luna");
        assert_eq!(
            drawn_status(&c.app, width),
            [aligned(width, "Ready", &right), second.clone()],
        );
        c.app.busy = true;
        let working = "⋅ Working · Esc stops · Enter queues";
        let right = match width {
            60 => "Opus 5.5 · $0.00",
            80 => "Opus 5.5 · medium · 0% context · $0.00",
            _ => &right,
        };
        assert_eq!(
            drawn_status(&c.app, width),
            [aligned(width, working, right), second],
        );
        c.app.busy = false;
    }
    c.quit().await;
}

fn check_lead(app: &App, expected: [&str; 3], modes: [&str; 3]) {
    for ((width, lead), mode) in [100, 80, 60].into_iter().zip(expected).zip(modes) {
        assert_eq!(
            drawn_status(app, width),
            [
                aligned(width, "Ready", lead),
                aligned(width, mode, "No sidekick")
            ],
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
            "OpenRouter/very-long-model-name-for-testing · medium effort · 0% context · $0.00",
            "OpenRouter/very-long-model-name-for-testing · medium · 0% context · $0.00",
            "OpenRouter/very-long-model-name-for-testing · $0.00",
        ],
        ["Default mode"; 3],
    );
    c.quit().await;
}

#[tokio::test]
async fn a_pending_change_stays_visible_below_the_current_lead() {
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
    let modes = [
        "Default mode · Next lead Sonnet 5.5 next request",
        "Default mode · Next lead Sonnet 5.5 next request",
        "Default mode · Lead Sonnet 5.5 next request",
    ];
    check_lead(
        &c.app,
        [
            "Opus 5.5 · medium effort · 0% context · $0.00",
            "Opus 5.5 · medium effort · 0% context · $0.00",
            "Opus 5.5 · medium · 0% context · $0.00",
        ],
        modes,
    );
    c.app.busy = true;
    for (width, mode) in [80, 60].into_iter().zip(&modes[1..]) {
        let [first, second] = drawn_status(&c.app, width);
        assert!(
            first.starts_with("⋅ Working · Esc stops · Enter queues"),
            "{first}"
        );
        assert!(first.contains("Opus 5.5 · "), "{first}");
        assert_eq!(second, aligned(width, mode, "No sidekick"));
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
            "GPT-6 Luna · medium effort · 0% context · $0.00",
            "GPT-6 Luna · medium effort · 0% context · $0.00",
            "GPT-6 Luna · medium · 0% context · $0.00",
        ],
        ["Default mode · Using ChatGPT plan"; 3],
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
            let [first, second] = drawn_status(&c.app, 60);
            assert!(first.contains("GPT-6 Luna · "), "{first}");
            assert_eq!(
                second,
                aligned(
                    60,
                    "Default mode · Using plan · Next lead Opus 5.5",
                    "No sidekick"
                )
            );
            assert!(!first.contains("Opus"), "{first}");
            assert!(c.app.status_line().contains("Next lead Opus 5.5 next turn"));
            c.app.ctl.as_mut().unwrap().stand_in = Some(fusor_protocol::ModelRef {
                provider: ProviderId::Anthropic,
                model: "claude-haiku-5-5".into(),
            });
            c.app.status.delegating = true;
            for (width, left) in [
                (
                    100,
                    "Default mode · Using ChatGPT plan · Next lead Opus 5.5 next turn",
                ),
                (74, "Default mode · ChatGPT plan · Lead Opus 5.5 next turn"),
                (73, "Default mode · ChatGPT plan · Lead Opus 5.5 next turn"),
                (60, "Default mode · Lead Opus 5.5 next turn"),
                (56, "Default mode · Next lead Opus 5.5"),
                (40, "Default mode"),
            ] {
                assert_eq!(
                    drawn_status(&c.app, width)[1],
                    aligned(width, left, "Sidekick Haiku 5.5")
                );
            }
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
async fn facts_drop_at_their_exact_cell_widths() {
    let e = env();
    let c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    for width in 5..=100 {
        let first = if width > 60 {
            aligned(
                width,
                "Ready",
                "Opus 5.5 · medium effort · 0% context · $0.00",
            )
        } else {
            [
                "Opus 5.5 · medium · 0% context · $0.00",
                "Opus 5.5 · 0% context · $0.00",
                "Opus 5.5 · $0.00",
                "$0.00",
            ]
            .into_iter()
            .find(|s| 7 + s.width() <= usize::from(width))
            .map_or_else(|| "Ready".into(), |s| aligned(width, "Ready", s))
        };
        let rendered = drawn_status(&c.app, width);
        assert_eq!(rendered[0], first, "{width}");
        let second = match width {
            25.. => aligned(width, "Default mode", "No sidekick"),
            12.. => "Default mode".into(),
            7.. => "Default".into(),
            _ => format!("{}…", &"Default"[..usize::from(width) - 1]),
        };
        assert_eq!(rendered[1], second, "{width}");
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
                // Keep active keys brighter than their words.
                assert_eq!(
                    cell.modifier.contains(Modifier::DIM),
                    app.colour_enabled
                        && matches!(
                            part,
                            "·" | "medium effort"
                                | "context"
                                | "Default mode"
                                | "Sidekick on"
                                | "No sidekick"
                                | "Type why,"
                                | "sends"
                                | "goes back"
                                | "stops"
                                | "queues"
                        ),
                    "{part}, {x}"
                );
                if matches!(
                    part,
                    "Ready"
                        | "Working"
                        | "Budget reached"
                        | "85%"
                        | "Enter"
                        | "Esc"
                        | "Tab"
                        | "Bypass permissions"
                ) {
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
            ("medium effort", text),
            ("Opus 5.5", text),
            ("context", text),
            ("84%", text),
            ("$0.00", text),
            ("Default mode", text),
            ("Sidekick on", text),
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
            ("No sidekick", text),
        ],
    );
    meter.charge(Decimal::ONE);
    check(app, &[("$2.00", deep)]);
    app.busy = true;
    check(
        app,
        &[
            ("Working", text),
            ("Esc", sky),
            ("stops", text),
            ("Enter", sky),
            ("queues", text),
        ],
    );
    app.light_background = true;
    let amber = Color::Rgb(140, 72, 0);
    check(
        app,
        &[
            ("⋅", text),
            ("Working", text),
            ("85%", text),
            ("Opus 5.5", text),
            ("medium effort", text),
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
    check(
        app,
        &[
            ("Type why,", text),
            ("Enter", sky),
            ("sends", text),
            ("Esc", sky),
            ("goes back", text),
        ],
    );
    app.prompt = PromptInput::Choosing;
    app.approvals.clear();
    app.true_colour = false;
    app.status.mode = PermissionMode::BypassPermissions;
    check(
        app,
        &[
            ("Working", text),
            ("medium effort", text),
            ("Opus 5.5", Color::Reset),
            ("Esc", Color::Blue),
            ("Bypass permissions", text),
            ("·", text),
        ],
    );
    app.colour_enabled = false;
    check(
        app,
        &[
            ("Working", text),
            ("Esc", text),
            ("Enter", text),
            ("Bypass permissions", text),
        ],
    );
    app.busy = false;
    c.quit().await;
}

#[test]
fn picker_hints_style_only_the_keys_in_every_variant() {
    let (mut a, _rx) = app(&env());
    a.colour_enabled = true;
    a.files.paths.push("src/main.rs".into());
    let palette = a.palette();
    let key = palette.act.add_modifier(Modifier::BOLD);
    for (text, keys) in [
        (
            "↑↓ select · Tab or Enter inserts · Esc closes",
            &["↑↓", "Tab", "Enter", "Esc"][..],
        ),
        (
            "↑↓ pick Tab/Enter add Esc back",
            &["↑↓", "Tab", "Enter", "Esc"],
        ),
        ("Tab/Enter insert · Esc close", &["Tab", "Enter", "Esc"]),
        ("Tab add · Esc close", &["Tab", "Esc"]),
        ("Esc close", &["Esc"]),
    ] {
        let line = &a.status_lines(text.width() as u16)[0];
        assert_eq!(line.to_string(), text);
        let mut seen = Vec::new();
        for span in &line.spans {
            if span.style == key {
                seen.push(span.content.as_ref());
            } else {
                assert_eq!(span.style, palette.dim, "{span:?}");
            }
        }
        assert_eq!(seen, keys, "{text}");
    }
}

#[test]
fn working_in_a_low_window_uses_the_background_and_the_whole_width() {
    use crate::palette::Background::{Dark, Light};
    let (mut a, _rx) = app(&env());
    a.busy = true;
    a.status.model = "Opus 5.5".into();
    a.status.window = Some(1_000_000);
    a.status.effort = Some(EffortSwitch::new(Effort::Medium));
    a.status.mode = PermissionMode::BypassPermissions;
    a.panel.scouts = 2;
    a.colour_enabled = true;
    a.true_colour = true;
    for (background, grey, blue) in [
        (Light, Color::Rgb(89, 99, 110), Color::Rgb(0, 85, 170)),
        (Dark, Color::Rgb(139, 148, 158), Color::Rgb(59, 157, 255)),
    ] {
        a.background = background;
        for width in [60, 100] {
            let mut term = ratatui::Terminal::new(TestBackend::new(width, 14)).unwrap();
            term.draw(|frame| render(&a, frame)).unwrap();
            let buf = term.backend().buffer();
            let screen = rows(buf);
            assert_eq!(screen[12].width(), usize::from(width));
            assert_eq!(
                screen[13],
                aligned(width, "Bypass permissions · 2 scouts", "No sidekick")
            );
            for x in [12, 13, 14, 24, 25, 26, 27, 28] {
                let key = &buf[(x, 12)];
                assert_eq!(key.fg, blue);
                assert!(key.modifier.contains(Modifier::BOLD));
            }
            for x in [
                10,
                16,
                17,
                18,
                19,
                20,
                22,
                30,
                31,
                32,
                33,
                34,
                35,
                width - 7,
            ] {
                assert_eq!(buf[(x, 12)].fg, grey, "{width} {x}");
            }
            assert_eq!(buf[(width - 1, 12)].fg, Color::Reset);
            assert_eq!(buf[(width - 1, 13)].fg, grey);
            assert_eq!(buf[(0, 13)].fg, Color::Reset);
            assert!(buf[(0, 13)].modifier.contains(Modifier::BOLD));
        }
    }
}

#[tokio::test]
async fn a_short_pending_lead_keeps_its_timing_as_long_as_it_fits() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    let price = l.deps.prices.models[&l.cfg.model.model].clone();
    l.deps.prices.models.insert("openai:x".into(), price);
    let c = chat(l);
    let ctl = c.app.ctl.as_ref().unwrap();
    let next = fusor_protocol::ModelRef {
        provider: ProviderId::OpenAi,
        model: "x".into(),
    };
    ctl.switch
        .set(next, fusor_protocol::CacheIntent::Long)
        .unwrap();
    for (width, left) in [
        (49, "Default mode · Next lead x next turn"),
        (48, "Default mode · Lead x next turn"),
        (44, "Default mode · Lead x next turn"),
        (43, "Default mode · Next lead x"),
        (39, "Default mode · Next lead x"),
        (38, "Default mode"),
        (30, "Default mode"),
    ] {
        assert_eq!(
            drawn_status(&c.app, width)[1],
            aligned(width, left, "No sidekick")
        );
    }
    c.quit().await;
}

#[test]
fn a_joining_model_name_cannot_clip_the_last_cent() {
    let (mut a, _rx) = app(&env());
    a.status.model = "claude-لا".into();
    let meter = Arc::new(SpendMeter::new(None, None));
    meter.charge(Decimal::new(19, 2));
    a.status.meter = Some(meter);
    let [first, _] = drawn_status(&a, 100);
    assert!(first.contains("claude-لا"), "{first}");
    assert!(first.ends_with("$0.19"), "{first}");
    for width in 12..=100 {
        let [first, _] = drawn_status(&a, width);
        assert!(first.ends_with("$0.19"), "{width} {first}");
        assert_eq!(crate::words::width(&first), usize::from(width));
    }
}

#[tokio::test]
async fn incomplete_spend_is_qualified_in_both_places_even_after_plan_use() {
    let e = env();
    let l = launch(&e, Arc::new(FakeProvider::default()), None);
    let meter = l.deps.meter.clone();
    let mut c = chat(l);
    meter.mark_partial();
    for expected in ["$0.00 partial", "$0.25 partial", "$0.25 metered partial"] {
        let [first, _] = drawn_status(&c.app, 100);
        assert!(first.ends_with(expected), "{first}");
        let status = c.report("/status");
        assert!(
            status.contains(&format!("Cost {expected} Mode")),
            "{status}"
        );
        let width = (7 + expected.len()) as u16;
        assert_eq!(drawn_status(&c.app, width)[0], format!("Ready  {expected}"));
        assert_eq!(drawn_status(&c.app, width - 1)[0], "Ready");
        if meter.spent().is_zero() {
            meter.charge(Decimal::new(25, 2));
        } else {
            meter.mark_plan();
        }
    }
    c.quit().await;
}
