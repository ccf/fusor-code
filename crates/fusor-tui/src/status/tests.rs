//! The two status rows as seen below the editor.

use std::sync::Arc;

use fusor_agent::{FakeProvider, SpendMeter};
use fusor_policy::PermissionMode;
use fusor_protocol::ProviderId;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use rust_decimal::Decimal;
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::render::{LIVE_HEIGHT, render};
use crate::tests::{chat, env, launch, rows};

fn drawn_status(app: &App, width: u16) -> [String; 2] {
    let mut term = ratatui::Terminal::new(TestBackend::new(width, LIVE_HEIGHT)).unwrap();
    term.draw(|frame| render(app, frame)).unwrap();
    let screen = rows(term.backend().buffer());
    let editor = usize::from(term.backend().cursor_position().y);
    assert_eq!(screen[editor + 1], "─".repeat(usize::from(width)));
    screen[editor + 2..].to_vec().try_into().unwrap()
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
                assert_eq!(buf[(x, y)].fg, colour, "{part}, {x}");
            }
        }
        for y in LIVE_HEIGHT - 2..LIVE_HEIGHT {
            for x in 0..100 {
                let cell = &buf[(x, y)];
                assert!(!cell.modifier.contains(Modifier::DIM));
                if !app.colour_enabled {
                    assert_eq!((cell.fg, cell.bg), (Color::Reset, Color::Reset));
                }
            }
        }
    };
    let soft = Color::Rgb(177, 216, 255);
    let text = Color::Rgb(230, 234, 240);
    let deep = Color::Rgb(255, 154, 60);
    let pale = Color::Rgb(255, 243, 176);
    app.status.context = Some(849_999);
    check(
        app,
        &[
            ("Ready", Color::Rgb(255, 209, 102)),
            ("·", Color::Rgb(59, 157, 255)),
            ("Lead:", soft),
            ("Opus 5.5", text),
            ("/help for commands", soft),
            ("84%", text),
            ("$0.00", text),
            ("Mode:", soft),
            ("Default", text),
            ("On", text),
            ("Off", text),
        ],
    );
    app.status.context = Some(850_000);
    app.status.mode = PermissionMode::Plan;
    app.status.delegating = false;
    meter.charge(Decimal::ONE);
    check(
        app,
        &[
            ("85%", deep),
            ("$1.00", deep),
            ("Plan", pale),
            ("Off", pale),
        ],
    );
    meter.charge(Decimal::ONE);
    check(app, &[("$2.00", deep)]);
    app.busy = true;
    check(app, &[("Working", deep)]);
    let (tx, _rx) = tokio::sync::oneshot::channel();
    app.on_request(
        fusor_agent::ApprovalRequest {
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
    app.prompt = crate::app::PromptInput::No;
    check(app, &[("Tab adds a comment", soft)]);
    app.approvals.clear();
    app.true_colour = false;
    check(
        app,
        &[
            ("Working", Color::Yellow),
            ("Lead:", Color::LightCyan),
            ("Opus 5.5", Color::Gray),
            ("·", Color::Blue),
        ],
    );
    app.colour_enabled = false;
    check(app, &[("Working", Color::Reset)]);
    app.busy = false;
    c.quit().await;
}
