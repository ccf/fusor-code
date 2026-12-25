use super::*;
use crate::FirstRun;
use crate::palette::Background;
use crate::render::row_lines;
use crate::tests::{chat_sized, env, launch};
use fusor_agent::FakeProvider;
use fusor_protocol::ProviderId::{Anthropic, OpenAi, OpenRouter};
use ratatui::style::Style;
use std::sync::Arc;

fn model(provider: ProviderId, id: &str) -> ModelRef {
    ModelRef {
        provider,
        model: id.into(),
    }
}

fn pair() -> Start {
    Start::new(
        [
            Some((&model(Anthropic, "claude-opus-5-5"), Access::Metered)),
            Some((&model(OpenAi, "gpt-6-luna"), Access::Metered)),
            None,
        ],
        Default::default(),
        |_| None,
        true,
        (2, 2),
        &Scanner::empty(),
    )
}

#[tokio::test]
async fn the_start_fits_both_windows_and_reflows_on_resize() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.first_run.start = Some(pair());
    let mut c = chat_sized(l, 100, 14);
    c.draw().unwrap();
    for width in [100, 60] {
        let mut expected = vec![
            "  Lead      Opus 5.5    Anthropic API key",
            "  Sidekick  GPT-6 Luna  OpenAI API key",
            "  Critic    None",
            "",
        ];
        if width == 100 {
            expected.push(
                "  Your code goes to Anthropic and OpenAI. The sidekick edits in a private copy.",
            );
        } else {
            expected.extend([
                "  Your code goes to Anthropic and OpenAI. The sidekick edits",
                "  in a private copy.",
            ]);
        }
        expected.push("  2 skills and 2 commands are on: /extensions");
        if width == 100 {
            assert_eq!(c.committed(), expected);
        } else {
            c.term.backend_mut().resize(width, 14);
            c.draw().unwrap();
            assert!(c.replay_at.is_some());
            c.replay_at = Some(std::time::Instant::now());
            c.draw().unwrap();
            assert!(
                c.committed()
                    .ends_with(&expected.iter().map(|s| s.to_string()).collect::<Vec<_>>())
            );
        }
        for (colour, rgb, bg) in [
            (true, true, Background::Dark),
            (true, true, Background::Light),
            (true, true, Background::Unknown),
            (true, false, Background::Dark),
            (false, false, Background::Unknown),
        ] {
            c.app.background = bg;
            c.app.set_colours(colour, rgb, false);
            let rule = separator(width, c.app.palette());
            assert_eq!(rule.style, c.app.palette().muted());
            assert_eq!(
                rule.to_string(),
                format!("── New chat {}", "─".repeat(usize::from(width) - 12))
            );
            let rows = pair().rows(c.app.palette());
            let lines = row_lines(&rows, width, &c.app);
            assert_eq!(
                lines.iter().map(Line::to_string).collect::<Vec<_>>(),
                expected
            );
            let palette = c.app.palette();
            let style = |r: usize, x: usize| {
                lines[r]
                    .styled_graphemes(Style::new())
                    .nth(x)
                    .unwrap()
                    .style
            };
            assert_eq!(style(0, 2), palette.muted());
            assert_eq!(style(0, 12), palette.plain);
            assert_eq!(style(0, 24), palette.muted());
            assert_eq!(style(2, 12), palette.muted());
            assert_eq!(style(4, 2), palette.plain);
            assert_eq!(style(4, 42), palette.muted());
            assert_eq!(style(lines.len() - 1, 34), palette.act);
        }
    }
    c.quit().await;
}

#[test]
fn the_critic_and_gateways_count_even_when_the_lead_is_on_a_plan() {
    let start = Start::new(
        [
            Some((&model(OpenAi, "gpt-6-luna"), Access::Plan)),
            Some((&model(Anthropic, "claude-opus-5-5"), Access::Metered)),
            Some((&model(OpenRouter, "~openai/gpt-6-luna"), Access::Metered)),
        ],
        [
            "--model".into(),
            "ANTHROPIC_DEFAULT_OPUS_MODEL".into(),
            ".fusor/settings.local.json".into(),
        ],
        |provider| (provider == OpenRouter).then(|| "gateway.local:8080".into()),
        false,
        (1, 0),
        &Scanner::empty(),
    );
    let rows = start.rows(Palette::default());
    assert!(rows[0].text.ends_with("OpenAI ChatGPT plan  --model"));
    assert!(
        rows[1]
            .text
            .ends_with("Anthropic API key  ANTHROPIC_DEFAULT_OPUS_MODEL")
    );
    assert!(
        rows[2]
            .text
            .ends_with("OpenAI through OpenRouter API key  .fusor/settings.local.json")
    );
    assert_eq!(
        rows[4].text,
        "  Your code goes to OpenAI, Anthropic and gateway.local:8080 (configured for OpenAI through OpenRouter)."
    );
    assert_eq!(rows[5].text, "  1 skill is on: /extensions");
}

#[tokio::test]
async fn a_clear_tracks_only_the_last_displayed_block_and_keeps_live_notices() {
    let e = env();
    let mut last = Default::default();
    for (i, (counts, clear, show)) in [
        ((2, 2), false, true),
        ((2, 2), true, false),
        ((1, 2), true, true),
        ((1, 2), true, false),
        ((2, 2), false, true),
        ((2, 2), true, false),
    ]
    .into_iter()
    .enumerate()
    {
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        let mut block = pair();
        block.counts = counts;
        let mut first = FirstRun {
            start: Some(block),
            ..Default::default()
        };
        first.begin(&mut last, clear);
        first.notes.push("Keep this notice".to_string());
        l.first_run = first;
        let width = if i % 2 == 0 { 100 } else { 60 };
        let mut c = chat_sized(l, width, 14);
        c.draw().unwrap();
        let rows = c.committed();
        let all = rows.join("\n");
        assert_eq!(
            all.matches("  Lead ").count(),
            usize::from(show),
            "{rows:?}"
        );
        assert_eq!(all.matches("New chat").count(), usize::from(clear));
        if clear {
            assert_eq!(rows[0], "");
            assert_eq!(
                rows[1],
                format!("── New chat {}", "─".repeat(usize::from(width) - 12))
            );
            assert_eq!(rows[2], "");
        }
        assert_eq!(all.matches("Keep this notice").count(), 1);
        assert!(!all.contains('█'));
        c.quit().await;
    }
}

#[tokio::test]
async fn the_solo_start_preserves_wide_names_and_scans_the_visible_rows() {
    let e = env();
    let scanner = Arc::new(Scanner::empty());
    let build = || {
        Start::new(
            [
                Some((&model(Anthropic, "界Opus"), Access::Metered)),
                None,
                None,
            ],
            [String::new(), "--no-delegate".into(), String::new()],
            |_| None,
            false,
            (0, 2),
            &scanner,
        )
    };
    let mut l = launch(&e, Arc::new(FakeProvider::default()), Some(scanner.clone()));
    l.first_run.start = Some(build());
    let mut c = chat_sized(l, 60, 14);
    c.draw().unwrap();
    let rows = c.recent.clone();
    assert_eq!(rows[0].text, "  Lead      界Opus  Anthropic API key");
    assert_eq!(rows[1].text, "  Sidekick  None    --no-delegate");
    assert_eq!(rows[4].text, "  Your code goes to Anthropic.");
    assert!(rows[5].text.contains("commands are on:"));
    scanner.learn("JOIN", "界Opus  Anthropic");
    scanner.learn("WRAPPED", "commands are on:");
    for width in [1, 2, 3, 5, 9, 11, 12, 16, 23, 26, 60, 100] {
        let lines = row_lines(&rows, width, &c.app);
        for line in &lines {
            assert!(scanner.scan(&line.to_string()).is_empty());
            assert!(words::line_width(line) <= usize::from(width), "{line:?}");
        }
        let text = lines.iter().map(Line::to_string).collect::<String>();
        assert!(!text.contains("界Opus"));
        assert!(text.replace(' ', "").contains("--no-delegate"));
        let rule = separator(width, c.app.palette());
        assert_eq!(words::line_width(&rule), usize::from(width));
    }
    c.quit().await;
}

#[tokio::test]
async fn changed_details_repeat_the_same_fitted_heading_without_the_wordmark() {
    let e = env();
    let scanner = Arc::new(Scanner::empty());
    let mut last = Default::default();
    let mut header = String::new();
    for i in 0..3 {
        let mut l = launch(&e, Arc::new(FakeProvider::default()), Some(scanner.clone()));
        l.deps.cwd = l.deps.policy.home.join("x".repeat(80)).join("界project");
        l.banner = Some(crate::Banner::Static);
        let mut start = pair();
        if i > 0 {
            start.roles[0].detail.push_str("  --model");
        }
        l.first_run.start = Some(start);
        l.first_run.begin(&mut last, i > 0);
        let mut c = chat_sized(l, 60, 35);
        c.draw().unwrap();
        let rows = c.committed();
        if i == 0 {
            assert!(rows[9].starts_with("  Fusor Code vtest  …"));
            // The backend keeps an empty cell under the second half of a wide glyph.
            assert!(rows[9].ends_with("界 project"), "{rows:?}");
            header.clone_from(&rows[9]);
        } else {
            assert_eq!(
                rows.iter().filter(|s| **s == header).count(),
                usize::from(i == 1),
                "{rows:?}"
            );
            assert!(!rows.join("").contains('█'));
        }
        c.quit().await;
    }
}

#[tokio::test]
async fn check_the_fitted_folder_the_quiet_rule_and_the_wrapped_notice() {
    let e = env();
    let scanner = Arc::new(Scanner::empty());
    scanner.learn("FIT", "…xxxxxxxxx");
    scanner.learn("RULE", "New chat");
    scanner.learn("WRAP", "ends here");
    let mut l = launch(&e, Arc::new(FakeProvider::default()), Some(scanner.clone()));
    l.deps.cwd = l.deps.policy.home.join("x".repeat(80));
    l.banner = Some(crate::Banner::Static);
    l.first_run
        .notes
        .push("Check the notice that ends here".into());
    let mut c = chat_sized(l, 60, 35);
    c.draw().unwrap();
    assert!(c.committed()[9].contains("[redacted: FIT]"));
    let rule = Row::new(Kind::NewChat, "New chat");
    for width in [8, 12, 14, 30, 60, 100] {
        let labels = row_lines(std::slice::from_ref(&rule), width, &c.app);
        assert_eq!(labels.len(), 1);
        assert_eq!(words::line_width(&labels[0]), usize::from(width));
        assert!(scanner.scan(&labels[0].to_string()).is_empty());
        let lines = row_lines(&c.recent, width, &c.app);
        for line in lines {
            assert!(scanner.scan(&line.to_string()).is_empty());
        }
    }
    c.quit().await;
}

#[test]
fn narrow_rows_give_up_padding_before_splitting_a_filename_or_flag() {
    let start = Start::new(
        [
            Some((&model(Anthropic, "claude-opus-5-5"), Access::Metered)),
            None,
            None,
        ],
        [
            ".fusor/settings.json".into(),
            "--no-delegate".into(),
            String::new(),
        ],
        |_| None,
        false,
        (2, 2),
        &Scanner::empty(),
    );
    let palette = Palette::default();
    let rows = start.rows(palette);
    for (index, word) in [
        (0, ".fusor/settings.json"),
        (1, "--no-delegate"),
        (5, "/extensions"),
    ] {
        for width in words::width(word) as u16..=60 {
            let lines = lines(&rows[index], width, palette, None);
            assert!(
                lines.iter().any(|l| l.to_string().contains(word)),
                "{word} at {width}: {lines:?}"
            );
            assert!(
                lines
                    .iter()
                    .all(|l| words::line_width(l) <= usize::from(width))
            );
        }
    }
}

#[tokio::test]
async fn a_short_window_shows_the_whole_start_before_typing() {
    for width in [60, 100] {
        let e = env();
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        l.banner = Some(crate::Banner::Animated);
        l.first_run.start = Some(pair());
        let mut c = chat_sized(l, width, 14);
        c.draw().unwrap();
        let screen = crate::tests::rows(c.term.backend().buffer()).join("\n");
        for text in [
            "Lead      Opus 5.5",
            "Sidekick  GPT-6 Luna",
            "Critic    None",
            "Your code goes to Anthropic and OpenAI.",
            "private copy.",
            "/extensions",
            "› Ask for a change, or type / for commands",
            "Ready",
            "Default mode",
        ] {
            assert!(screen.contains(text), "{text}: {screen}");
        }
        assert!(!screen.contains('█'));
        let pos = c.term.backend().cursor_position();
        c.type_str("x");
        c.draw().unwrap();
        assert_eq!(c.term.backend().cursor_position().y, pos.y);
        assert_eq!(c.term.backend().cursor_position().x, pos.x + 1);
        assert_eq!(
            c.committed().join("\n").matches("Lead      Opus").count(),
            1
        );
        assert_eq!(c.height, crate::render::LIVE_HEIGHT);
        c.app.editor.set("");
        c.quit().await;
    }
}

#[test]
fn opening_counts_only_name_what_is_on() {
    let mut start = pair();
    for (counts, expected) in [
        ((0, 0), None),
        ((1, 0), Some("  1 skill is on: /extensions")),
        ((0, 1), Some("  1 command is on: /extensions")),
        ((2, 0), Some("  2 skills are on: /extensions")),
        ((0, 2), Some("  2 commands are on: /extensions")),
        ((1, 1), Some("  1 skill and 1 command are on: /extensions")),
        ((1, 3), Some("  1 skill and 3 commands are on: /extensions")),
    ] {
        start.counts = counts;
        let rows = start.rows(Palette::default());
        assert_eq!(rows.get(5).map(|row| row.text.as_str()), expected);
        assert_eq!(rows.len(), 5 + usize::from(expected.is_some()));
        let flagged = start.clone().with_extension_warning(true);
        let rows = flagged.rows(Palette::default());
        assert_eq!(rows[5].text, expected.unwrap_or("  Check /extensions"));
        assert_eq!(start == flagged, counts != (0, 0));
    }
}

#[test]
fn clear_remembers_each_launch_notice_across_the_run() {
    let mut history = Default::default();
    let unavailable = "The sidekick is unavailable (missing key), so the lead works alone.";
    let changed = "The sidekick is unavailable (no price), so the lead works alone.";
    for (clear, notices, expected) in [
        (false, unavailable.to_owned(), unavailable),
        (true, unavailable.to_owned(), ""),
        (true, format!("{unavailable}\n{changed}"), changed),
        (true, String::new(), ""),
        (true, unavailable.to_owned(), ""),
        (false, changed.to_owned(), changed),
        (true, changed.to_owned(), ""),
    ] {
        let mut first = FirstRun {
            start: Some(pair()),
            role_notes: notices,
            ..Default::default()
        };
        first.begin(&mut history, clear);
        assert_eq!(first.role_notes, expected);
    }
}

#[test]
fn changed_block_does_not_repeat_warnings_or_silence_session_reports() {
    let mut history = Default::default();
    for i in 0..3 {
        let mut start = pair();
        start.counts = (i, 0);
        let mut first = FirstRun {
            start: Some(start),
            ..Default::default()
        };
        first.notes.push("Check the folder's settings".into());
        first.session_note("This session uses your plan.".into());
        first.begin(&mut history, i > 0);
        assert!(first.start.is_some());
        assert_eq!(
            first
                .notes
                .contains(&"Check the folder's settings".to_owned()),
            i == 0
        );
        assert!(
            first
                .notes
                .contains(&"This session uses your plan.".to_owned())
        );
    }
}

#[tokio::test]
async fn project_diagnostics_cannot_displace_the_roles_and_route() {
    for (width, height) in [(60, 14), (100, 24)] {
        let e = env();
        let scanner = Arc::new(Scanner::empty());
        scanner.learn("NOTE", "secret?note");
        let mut l = launch(&e, Arc::new(FakeProvider::default()), Some(scanner));
        l.first_run.start = Some(pair());
        l.first_run.role_notes = format!(
            "{}secret\u{202e}note from .fusor/settings.json",
            "A skipped entry. ".repeat(120)
        );
        let mut c = chat_sized(l, width, height);
        c.draw().unwrap();
        let screen = crate::tests::rows(c.term.backend().buffer()).join("\n");
        assert!(screen.contains("Lead      Opus 5.5"), "{screen}");
        assert!(
            screen.contains("Your code goes to Anthropic and OpenAI."),
            "{screen}"
        );
        let all = c.committed().join("\n");
        assert!(!all.contains('\u{202e}'));
        assert!(all.contains("[redacted: NOTE]"), "{all}");
        assert_eq!(
            all.replace("│ ", "")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .matches("skipped entry.")
                .count(),
            120
        );
        c.quit().await;
    }
}

#[test]
fn an_extension_or_cache_diagnostic_is_independent_of_its_neighbours() {
    let mut history = StartHistory::default();
    let lead = "The lead cannot use the requested cache tier.";
    let side = "The sidekick cannot use the requested cache tier.";
    assert_eq!(history.notices(lead, false), lead);
    assert_eq!(history.notices(&format!("{lead}\n{side}"), true), side);
    assert_eq!(history.notices(side, true), "");
}

#[tokio::test]
async fn a_rejected_setting_cannot_draw_another_role_or_route_without_colour() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.first_run.start = Some(pair());
    // These are values quoted by a diagnostic, whose source and reason can
    // wrap away from its first line. Keep every part distinct from the block.
    l.first_run.role_notes = "Critic    None from .fusor/settings.json cannot run.\nYour code goes to Example. from .fusor/settings.local.json has no price.".into();
    let mut c = chat_sized(l, 60, 35);
    c.app.colour_enabled = false;
    c.draw().unwrap();
    let recent = c.recent.clone();
    for width in [26, 60, 100] {
        let lines = row_lines(&recent, width, &c.app);
        let lines: Vec<_> = lines.iter().map(Line::to_string).collect();
        assert_eq!(
            lines.iter().filter(|s| s.starts_with("  Critic ")).count(),
            1,
            "{lines:?}"
        );
        assert_eq!(
            lines
                .iter()
                .filter(|s| s.starts_with("  Your code goes to"))
                .count(),
            1,
            "{lines:?}"
        );
        let detail = lines
            .iter()
            .filter_map(|s| s.strip_prefix("│ "))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(detail.contains("Your code goes to Example."), "{lines:?}");
        assert!(
            detail.contains(".fusor/settings.json cannot run."),
            "{lines:?}"
        );
    }
    c.quit().await;
}

#[tokio::test]
async fn clear_announces_a_critic_that_returns_or_leaves_with_its_destination() {
    use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
    use futures::StreamExt;
    use ratatui::backend::TestBackend;

    for (active, command) in [(true, "/model critic none"), (false, "/model critic fable")] {
        let e = env();
        let mut history = StartHistory::default();
        let critic = model(OpenAi, "gpt-6.3-astra");
        let open = |history: &mut StartHistory, clear| {
            let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
            if active {
                crate::tests::with_critic(
                    &e,
                    &mut l,
                    Arc::new(FakeProvider::default().with_id(OpenAi)),
                );
            }
            l.first_run.start = Some(Start::new(
                [
                    Some((&l.cfg.model, Access::Metered)),
                    None,
                    active.then_some((&critic, Access::Metered)),
                ],
                [String::new(), "--no-delegate".into(), String::new()],
                |_| None,
                false,
                (0, 0),
                &Scanner::empty(),
            ));
            l.first_run.after_clear = clear;
            crate::Chat::start(
                l,
                TestBackend::new(100, 24),
                false,
                tokio::sync::watch::channel(None).1,
                history,
            )
            .unwrap()
        };
        let mut c = open(&mut history, false);
        c.draw().unwrap();
        let id = c.id;
        let keys = format!("{command}\n/clear\n");
        let events = futures::stream::iter(keys.chars().map(|ch| {
            let key = if ch == '\n' {
                KeyCode::Enter
            } else {
                KeyCode::Char(ch)
            };
            (
                std::time::Instant::now(),
                Ok(Event::Key(KeyEvent::new(key, KeyModifiers::NONE))),
            )
        }))
        .chain(futures::stream::pending());
        let end = tokio::time::timeout(
            crate::tests::WAIT_LIMIT,
            c.run_with_history(events, &mut history),
        )
        .await
        .unwrap();
        assert!(end.cleared);
        assert!(
            e.store
                .read_log(&id)
                .unwrap()
                .iter()
                .any(|r| matches!(r.event, fusor_protocol::LogEvent::CriticChanged { .. }))
        );
        let mut c = open(&mut history, true);
        c.draw().unwrap();
        let rows = c.committed().join("\n");
        let expected = if active {
            "Your code goes to Anthropic and OpenAI."
        } else {
            "Your code goes to Anthropic."
        };
        assert!(rows.contains(expected), "{rows}");
        assert!(rows.contains(if active {
            "GPT-6.3 Astra"
        } else {
            "Critic    None"
        }));
        c.quit().await;
        let mut c = open(&mut history, true);
        c.draw().unwrap();
        assert!(!c.committed().join("\n").contains("Your code goes to"));
        c.quit().await;
    }
}

#[tokio::test]
async fn a_clear_keeps_the_returning_critic_and_route_in_view_across_resizes() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.first_run.after_clear = true;
    l.first_run.start = Some(Start::new(
        [
            Some((&l.cfg.model, Access::Metered)),
            None,
            Some((&model(OpenAi, "gpt-6.3-astra"), Access::Plan)),
        ],
        [String::new(), "--no-delegate".into(), String::new()],
        |_| None,
        false,
        (0, 0),
        &Scanner::empty(),
    ));
    l.first_run.session_note(
        "Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. \
         Set a limit at https://chatgpt.com/settings/usage.\n\
         Your dollar budget does not count ChatGPT plan turns."
            .into(),
    );
    l.first_run.session_note(
        "permission mode acceptEdits comes from .claude/settings.json in this folder.".into(),
    );
    let mut c = chat_sized(l, 60, 14);
    for (width, height) in [(60, 14), (100, 24), (60, 14), (60, 24), (60, 14)] {
        c.term.backend_mut().resize(width, height);
        c.draw().unwrap();
        if let Some(at) = &mut c.replay_at {
            *at = std::time::Instant::now();
            c.draw().unwrap();
        }
        let visible = crate::tests::rows(c.term.backend().buffer()).join("\n");
        for text in [
            "Lead      Opus 5.5",
            "Sidekick  None",
            "Critic    GPT-6.3 Astra  OpenAI ChatGPT plan",
            "Your code goes to Anthropic and OpenAI.",
        ] {
            assert!(visible.contains(text), "{width}×{height}: {visible}");
        }
        let all = c.committed().join("\n");
        let (_, opening) = all.rsplit_once("New chat").unwrap();
        // They went above the roles in the first window, and a larger one leaves them there.
        let (notices, _) = opening.split_once("  Lead ").unwrap();
        assert!(notices.contains("Fusor uses your plan"), "{opening}");
        assert!(notices.contains("Your dollar budget"), "{opening}");
        assert!(notices.contains("permission mode acceptEdits"), "{opening}");
    }
    c.quit().await;
}

#[tokio::test]
async fn only_overflow_moves_notices_above_the_roles() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    let mut start = pair();
    for role in &mut start.roles[..2] {
        role.detail.push_str("  .fusor/settings.local.json");
    }
    l.first_run.start = Some(start);
    l.cache_note = Some("Cache notice".into());
    l.first_run.session_warnings = "Session warning".into();
    // Eight wrapped rows of roles and destinations, a count and two spaced notices.
    let mut c = chat_sized(l, 60, 19);
    c.draw().unwrap();
    let opening = c.committed();
    assert_eq!(opening.len(), 13, "{opening:?}");
    assert!(opening[0].contains("Lead"));
    assert!(opening[8].contains("/extensions"));
    assert_eq!(
        opening[9..],
        ["", "  Cache notice", "", "│ Session warning"]
    );
    for height in [18, 16, 14] {
        c.term.backend_mut().resize(60, height);
        c.draw().unwrap();
        if let Some(at) = &mut c.replay_at {
            *at = std::time::Instant::now();
            c.draw().unwrap();
        }
        let visible = crate::tests::rows(c.term.backend().buffer());
        let input = usize::from(height - crate::render::START_FOOTER);
        assert_eq!(visible[input - 8..input], opening[..8], "{visible:?}");
        let rows = c.committed();
        assert!(rows.ends_with(&opening[..8]), "{rows:?}");
        let notes = &rows[rows.len() - 14..rows.len() - 8];
        assert_eq!(notes[..5], opening[8..]);
        assert!(notes[5].is_empty());
    }
    c.quit().await;
}

#[tokio::test]
async fn a_height_change_does_not_repeat_an_opening_already_ending_in_the_route() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    let mut start = pair();
    start.counts = (0, 0);
    l.first_run.start = Some(start);
    l.first_run.role_notes = "One problem\nAnother problem".into();
    let mut c = chat_sized(l, 60, 14);
    c.draw().unwrap();
    c.term.backend_mut().resize(60, 16);
    c.draw().unwrap();
    assert!(c.replay_at.is_none());
    c.quit().await;
}

#[tokio::test]
async fn only_a_shorter_window_that_would_hide_the_recipients_replays_the_opening() {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.first_run.start = Some(pair());
    for i in 0..6 {
        l.first_run.session_note(format!("notice {i}"));
    }
    let mut c = chat_sized(l, 60, 30);
    c.draw().unwrap();
    // Everything fits at 30 rows. At 26 the roles and recipients would still be on the screen.
    for (height, copies) in [
        (26, 1),
        (30, 1),
        (14, 2),
        (30, 2),
        (26, 2),
        (14, 2),
        (12, 2),
        (30, 2),
    ] {
        c.term.backend_mut().resize(60, height);
        c.draw().unwrap();
        if let Some(at) = &mut c.replay_at {
            *at = std::time::Instant::now();
            c.draw().unwrap();
        }
        let all = c.committed();
        if height == 26 && copies == 1 {
            let screen = crate::tests::rows(c.term.backend().buffer()).join("\n");
            for text in [
                "  Lead ",
                "  Sidekick ",
                "  Critic ",
                "Your code goes to",
                "in a private copy.",
            ] {
                assert!(screen.contains(text), "{text}: {screen}");
            }
        }
        for text in ["  Lead ", "Your code goes to"] {
            let shown = all.iter().filter(|row| row.contains(text)).count();
            assert_eq!(shown, copies, "{text} at {height}: {all:?}");
        }
        assert!(c.replay_at.is_none(), "{height}");
        assert!(all.iter().any(|row| row.contains("notice 5")), "{all:?}");
        if copies == 2 {
            assert!(
                all.last().unwrap().contains("in a private copy."),
                "{all:?}"
            );
        }
    }
    c.quit().await;
}

#[tokio::test]
async fn status_lists_only_current_file_problems_even_after_quiet_clears() {
    let e = env();
    let mut history = StartHistory::default();
    let rules =
        ["one", "two", "three", "four"].map(|name| format!("ignoring permission rule Read({name}"));
    for (clear, current) in [
        (false, &rules[..0]),
        (true, &rules[..]),
        (true, &rules[2..]),
        (false, &rules[..1]),
        (true, &rules[4..]),
    ] {
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        l.first_run.after_clear = clear;
        l.first_run.role_notes = current.join("\n");
        let mut c = crate::Chat::start(
            l,
            ratatui::backend::TestBackend::new(100, 24),
            false,
            tokio::sync::watch::channel(None).1,
            &mut history,
        )
        .unwrap();
        c.draw().unwrap();
        let opening = c.committed().join("\n");
        if current.len() == 4 {
            assert!(opening.contains("2 more"), "{opening}");
            assert!(!opening.contains(&rules[2]), "{opening}");
        } else if current.len() == 2 {
            assert!(!opening.contains("ignoring permission rule"), "{opening}");
        } else if current.len() == 1 {
            assert!(opening.contains(&rules[0]), "{opening}");
        }
        let status = c.report("/status");
        assert_eq!(status.contains("Startup warnings"), !current.is_empty());
        for rule in &rules {
            assert_eq!(status.contains(rule), current.contains(rule), "{status}");
        }
        c.quit().await;
    }
}

#[tokio::test]
async fn project_problems_stay_above_the_roles_and_session_notice_after_resize() {
    let e = env();
    let scanner = Arc::new(Scanner::empty());
    scanner.learn("CUT", "truncation-canary…");
    scanner.learn("FULL", "secret?note");
    let mut l = launch(&e, Arc::new(FakeProvider::default()), Some(scanner));
    l.first_run.start = Some(Start::new(
        [Some((&l.cfg.model, Access::Metered)), None, None],
        Default::default(),
        |_| None,
        false,
        (0, 0),
        &Scanner::empty(),
    ));
    l.first_run.session_note(
        "permission mode acceptEdits comes from .claude/settings.json in this folder.".into(),
    );
    let path = "界".repeat(60);
    l.first_run.role_notes = (1..=10)
        .map(|i| {
            format!(
                "ignoring malformed permission rule {i} truncation-canary {path} secret\u{202e}note"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut c = chat_sized(l, 100, 24);
    c.draw().unwrap();
    for width in [100, 60] {
        if width == 60 {
            c.term.backend_mut().resize(width, 14);
            c.draw().unwrap();
            c.replay_at = Some(std::time::Instant::now());
            c.draw().unwrap();
        }
        let visible = crate::tests::rows(c.term.backend().buffer()).join("\n");
        for text in [
            "Lead      Opus 5.5",
            "Your code goes to Anthropic.",
            "permission mode acceptEdits",
            ".claude/settings.json",
        ] {
            assert!(visible.contains(text), "{visible}");
        }
        let rows = row_lines(&c.recent, width, &c.app)
            .iter()
            .map(Line::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let (earlier, later) = rows.split_once("  Lead ").unwrap();
        assert_eq!(earlier.matches("│ ignoring").count(), 2, "{rows}");
        assert_eq!(earlier.matches("│ ").count(), 3, "{rows}");
        assert_eq!(earlier.matches("[redacted: CUT]").count(), 2, "{rows}");
        assert!(
            earlier.contains("8 more") && earlier.contains("/status"),
            "{rows}"
        );
        assert!(!later.contains("│ ignoring"), "{rows}");
    }
    let status = c.report("/status");
    assert_eq!(status.matches("[redacted: FULL]").count(), 10, "{status}");
    assert!(!status.contains("secret") && !status.contains('\u{202e}'));
    assert!(
        status.contains("ignoring malformed permission rule 10"),
        "{status}"
    );
    c.quit().await;
}

#[tokio::test]
async fn a_critic_stopped_for_the_run_is_no_longer_a_code_recipient() {
    use crate::tests::{end, limit, with_critic};
    use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};

    let e = env();
    std::fs::remove_dir(e.root.join(".git")).unwrap();
    let mut l = launch(&e, Arc::new(FakeProvider::new(vec![end("done")])), None);
    l.deps.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    let critic = FakeProvider::new(vec![limit()]).with_id(OpenAi).on_plan();
    with_critic(&e, &mut l, Arc::new(critic));
    let mut c = chat_sized(l, 100, 24);
    let opened = c.app.live_start();
    c.send("go");
    c.idle().await;
    let switch = &c.app.ctl.as_ref().unwrap().critic_switch;
    assert_eq!(switch.stopped(), Some("plan limit reached"));
    assert!(c.app.live_start() != opened);
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_sidekick_no_longer_matches_the_opening() {
    use crate::panel::tests::{delegating, fixture};

    let fx = fixture();
    let fake = Arc::new(FakeProvider::default());
    let (l, sup) = delegating(&fx, fake.clone(), fake, None).await;
    let c = chat_sized(l, 100, 24);
    let opened = c.app.live_start();
    sup.stop_for_tests("journal failed");
    assert!(!sup.accepting_tasks() && sup.sidekick().is_some());
    assert!(c.app.live_start() != opened);
    c.quit().await;
}
