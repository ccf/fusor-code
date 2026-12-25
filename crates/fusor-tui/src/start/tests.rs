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
        "  Your code goes to OpenAI, Anthropic and OpenAI through OpenRouter via gateway.local:8080."
    );
    assert_eq!(rows[5].text, "  1 skill and 0 commands are on: /extensions");
}

#[tokio::test]
async fn a_clear_tracks_only_the_last_displayed_block_and_keeps_live_notices() {
    let e = env();
    let mut last = None;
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
            (0, 0),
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
    let mut last = None;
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
