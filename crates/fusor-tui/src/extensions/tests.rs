//! Skills and commands in a chat, driven by keys.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use crossterm::event::{Event, KeyModifiers};
use fusor_agent::{CreatedSession, FakeProvider, HeldProvider};
use fusor_config::skills::SkillCatalog;
use fusor_config::{ConfigPaths, RuleOrigin, StdFs, TrustState, load_settings};
use fusor_policy::parse_rule;
use fusor_protocol::AgentRole;
use fusor_provider::Provider;
use ratatui::backend::TestBackend;

use super::*;
use crate::tests::{Env, chat_sized, end, env, has, launch};
use crate::{Chat, TuiLaunch};

#[test]
fn omitted_details_mark_the_word_end_without_a_space() {
    assert_eq!(cut("one two three", 9, 1), ["one two…"]);
    assert_eq!(cut("one… another", 8, 1), ["one…"]);
}

pub(crate) fn put(base: &Path, path: &str, text: &str) {
    let path = base.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn catalog(e: &Env) -> SkillCatalog {
    let home = e.base.join("home");
    let vars = BTreeMap::from([("HOME".to_owned(), home.display().to_string())]);
    let files = StdFs::new(&vars);
    let mut paths = ConfigPaths::from_env(&vars, &e.root, &files);
    paths.managed_dir = Some(e.base.join("managed"));
    let trust = TrustState::Trusted;
    let (settings, _) = load_settings(&paths, &files, trust, None);
    SkillCatalog::new(&paths, &files, trust, &settings, Arc::new(|_| true))
}

/// A chat over the files under `home` and `project`, with no rule for `Skill`.
pub(crate) fn with_skills(e: &Env, provider: Arc<dyn Provider>) -> TuiLaunch {
    let mut l = launch(e, provider, None);
    let home = e.base.join("home");
    let now = l.deps.clock.utc_now();
    let meta = l
        .cfg
        .meta(&e.root, &e.root, false, now, AgentRole::Lead, None);
    let session = CreatedSession::lead(&e.store, meta).unwrap();
    l.deps.session = Some(session.with_skills(catalog(e)));
    l.switch_extension = Arc::new(move |name, on| {
        if name == "fails" {
            return Err("the disk is full".into());
        }
        let text = format!(r#"{{"skills":{{"{name}":{{"enabled":{on}}}}}}}"#);
        put(&home, ".fusor/settings.json", &text);
        Ok(())
    });
    l
}

fn files(e: &Env) {
    let skill = "---\ndescription: Write the release notes from the merged changes.\nargument-hint: '[day]'\n---\nWrite the notes for $0.";
    put(&e.base, "project/.claude/skills/release/SKILL.md", skill);
    put(
        &e.base,
        "project/.fusor/commands/review/links.md",
        "Check every link in the docs.",
    );
    put(
        &e.base,
        "home/.claude/commands/standup.md",
        "---\ndescription: Summarise yesterday.\ndisable-model-invocation: true\n---\nWhat changed?",
    );
    put(
        &e.base,
        "home/.claude/skills/release/SKILL.md",
        "---\npaths\n---\nBroken.",
    );
    put(&e.base, "home/.claude/commands/help.md", "Mine.");
}

fn press(c: &mut Chat<TestBackend>, code: KeyCode) {
    c.on_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    c.draw().unwrap();
}

fn row(screen: &str, text: &str) -> String {
    let found = screen.lines().find(|l| l.contains(text));
    found
        .unwrap_or_else(|| panic!("{text} missing in\n{screen}"))
        .to_owned()
}

#[tokio::test]
async fn extension_rows_and_selected_details_follow_the_width_and_palette() {
    use crate::palette::Background::{Dark, Light, Unknown};
    use ratatui::style::{Color, Modifier};

    let e = env();
    for (path, text) in [
        (
            "home/.claude/commands/standup.md",
            "Draft today's stand-up note.",
        ),
        (
            "project/.claude/skills/changelog/SKILL.md",
            "Summarise the commits since the last tag, grouped by area.",
        ),
        (
            "project/.claude/skills/release/SKILL.md",
            "Write the release notes for a version.",
        ),
        (
            "project/.fusor/commands/review/links.md",
            "Check every link in the docs and report the broken ones.",
        ),
    ] {
        put(&e.base, path, text);
    }
    let mut c = chat_sized(with_skills(&e, Arc::new(FakeProvider::default())), 100, 30);
    c.send("/extensions");
    for (width, height) in [(100, 30), (60, 30), (60, 14)] {
        c.term.backend_mut().resize(width, height);
        for (enabled, rgb, background) in [
            (true, true, Dark),
            (true, true, Light),
            (true, true, Unknown),
            (true, false, Unknown),
            (false, false, Unknown),
        ] {
            c.app.colour_enabled = enabled;
            c.app.true_colour = rgb;
            c.app.background = background;
            c.draw().unwrap();
            let screen = c.live_region();
            let heading = format!(
                "{:<w$}2 skills and 2 commands on",
                "Skills and commands",
                w = usize::from(width) - 26
            );
            assert!(screen.starts_with(&format!("\n{heading}\n")), "{screen}");
            let standup = if width == 100 {
                "Draft today's stand-up note."
            } else {
                "Draft today's stand-up…"
            };
            assert_eq!(
                row(&screen, "/standup"),
                format!("❯ ● on   /standup       command  {standup}")
            );
            assert!(
                screen.contains("  ● on   /changelog     skill    Summarise the commits"),
                "{screen}"
            );
            assert!(
                screen.contains("  ● on   /review:links  command  Check every link in the"),
                "{screen}"
            );
            assert!(screen.contains("Draft today's stand-up note.\nOn for you and the lead · ~/.claude/commands/standup.md"), "{screen}");
            let keys = "↑↓ move · Space turn off · r look for changes · Esc close";
            assert!(screen.contains(keys), "{screen}");
            if height > 14 {
                assert!(
                    screen.contains("\n\n  Personal\n") && screen.contains("\n\n  This project\n"),
                    "{screen}"
                );
                assert!(
                    screen.contains("\n\nDraft today's stand-up note.")
                        && screen.contains(&format!("\n\n{keys}")),
                    "{screen}"
                );
            }
            let buf = c.term.backend().buffer();
            let rows = crate::tests::rows(buf);
            let at = |part: &str| rows.iter().position(|row| row.contains(part)).unwrap() as u16;
            let y = at("❯");
            let act = c.app.palette().act.fg.unwrap_or(Color::Reset);
            for cell in [&buf[(0, y)], &buf[(10, at(keys))], &buf[(48, at(keys))]] {
                assert_eq!(cell.fg, act);
                assert!(cell.modifier.contains(Modifier::BOLD));
            }
            assert!(buf[(9, y)].modifier.contains(Modifier::BOLD));
            assert!(!buf[(9, at("/changelog"))].modifier.contains(Modifier::BOLD));
            assert_eq!(
                buf[(2, y)].fg,
                if enabled { Color::Green } else { Color::Reset }
            );
            assert_eq!(
                buf[(33, y)].fg,
                c.app.palette().muted().fg.unwrap_or(Color::Reset)
            );
        }
    }
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn the_extension_screen_scans_joined_fields_and_home_relative_paths() {
    let e = env();
    put(
        &e.base,
        "home/.claude/commands/standup.md",
        "Orchard moonlight.",
    );
    let mut launch = with_skills(&e, Arc::new(FakeProvider::default()));
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("ROW", "/standup  command  Orchard");
    scanner.learn("HOME", "~/.claude/commands/standup.md");
    launch.deps.scanner = Some(scanner.clone());
    let mut c = chat_sized(launch, 60, 14);
    c.send("/extensions");
    let screen = c.live_region();
    assert!(
        screen.contains("[redacted: ROW]") && screen.contains("[redacted: HOME]"),
        "{screen}"
    );
    assert!(scanner.scan(&screen).is_empty());
    // The snapshot predates this secret. Shortening or wrapping must not split it.
    scanner.learn("LATER", "Orchard moonlight.");
    c.draw().unwrap();
    let screen = c.live_region();
    assert!(
        screen.contains("[redacted: LATER]") && !screen.contains("moonlight"),
        "{screen}"
    );
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn one_or_two_cells_for_the_name_mark_an_extension_too_narrow_to_show() {
    let e = env();
    put(&e.base, "home/.claude/commands/standup.md", "What changed?");
    let mut c = chat_sized(with_skills(&e, Arc::new(FakeProvider::default())), 20, 14);
    c.send("/extensions");
    let screen = c.live_region();
    assert_eq!(row(&screen, "❯"), "❯ ● on   /…  command");
    c.term.backend_mut().resize(19, 14);
    c.draw().unwrap();
    assert_eq!(row(&c.live_region(), "❯"), "❯ ● on   …  command");
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn queued_and_sent_skills_redact_display_spacing_only() {
    let e = env();
    put(&e.base, "home/.claude/commands/ship.md", "Ship it.");
    let held = Arc::new(HeldProvider::new(vec![end("one"), end("two")]));
    let mut l = with_skills(&e, held.clone());
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    scanner.learn("EXPANDED", "orchard    moonlight");
    l.deps.scanner = Some(scanner);
    let mut c = chat_sized(l, 100, 30);
    c.send("start");
    held.wait_for(0).await;
    let typed = "/ship orchard\tmoonlight";
    c.app.on_paste(typed);
    press(&mut c, KeyCode::Enter);
    assert_eq!(c.app.queued(), [typed]);
    let queued = row(&c.live_region(), "queued:");
    held.release();
    held.release();
    c.idle().await;
    assert!(
        held.requests()[1]
            .messages
            .iter()
            .any(|m| m.content.contains(&crate::tests::text(typed)))
    );
    assert_eq!(
        (
            queued.trim(),
            row(&c.committed().join("\n"), "› /ship").as_str()
        ),
        (
            "queued: /ship [redacted: EXPANDED]",
            "› /ship [redacted: EXPANDED]"
        )
    );
    c.quit().await;
}

#[test]
fn a_narrow_extension_row_keeps_the_type_and_a_shortened_status() {
    let entry = Entry {
        kind: Kind::Command,
        name: "review".into(),
        description: String::new(),
        tools: String::new(),
        source: "review.md".into(),
        scope: Some(Scope::User),
        state: State::Overridden("other.md".into()),
        reach: None,
    };
    let view = View {
        entries: vec![entry],
        ..Default::default()
    };
    let rows = Screen::default().lines(&view, (21, 14), Style::new(), Path::new(""), None);
    let selected = rows
        .iter()
        .find(|row| row.to_string().starts_with('❯'))
        .unwrap();
    assert_eq!(selected.to_string(), "❯ ○ over…  …  command");
}

#[test]
fn a_scrolled_extension_keeps_its_full_detail_and_file() {
    let text = "Check the page title and broken links after each change. ".repeat(4);
    let mut view = View::default();
    for i in 0..22 {
        view.entries.push(Entry {
            kind: Kind::Skill,
            name: format!("界面{i}"),
            description: text.trim_end().to_owned(),
            tools: "Without asking: edit files.".into(),
            source: format!("skills/界面{i}/SKILL.md"),
            scope: Some(Scope::User),
            state: State::On,
            reach: Some(Reach::Listed),
        });
    }
    let screen = Screen {
        cursor: 19,
        ..Default::default()
    };
    for width in 1..=100 {
        let lines = screen.lines(&view, (width, 14), Style::new(), Path::new(""), None);
        assert!(lines.len() <= 14);
        assert!(
            lines
                .iter()
                .all(|l| crate::words::line_width(l) <= usize::from(width))
        );
        let shown = lines
            .iter()
            .map(Line::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(shown.contains('❯'), "{width}: {shown}");
        if width >= 60 {
            assert!(shown.contains("20 of 22"), "{shown}");
            assert!(shown.contains("22 skills and 0 commands on"), "{shown}");
            assert!(
                shown.contains("❯ ● on   /界面19  skill    Check"),
                "{shown}"
            );
            let detail = shown.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                detail.contains(&format!("{text}Without asking: edit files.")),
                "{shown}"
            );
            assert!(shown.contains("skills/界面19/SKILL.md"), "{shown}");
        }
    }
}

#[test]
fn a_scrolling_title_keeps_its_place_and_the_refresh_message_in_a_narrow_window() {
    let mut view = View::default();
    for i in 0..22 {
        view.entries.push(Entry {
            kind: Kind::Skill,
            name: format!("skill-{i:02}"),
            description: "Checks a page.".into(),
            tools: String::new(),
            source: format!("skills/{i}/SKILL.md"),
            scope: Some(Scope::User),
            state: State::On,
            reach: Some(Reach::Listed),
        });
    }
    let screen = Screen {
        cursor: 19,
        refreshed: true,
        ..Default::default()
    };
    let title = |width| {
        let lines = screen.lines(&view, (width, 14), Style::new(), Path::new(""), None);
        lines[1].to_string()
    };
    let wide = "20 of 22 · Read again: 22 skills and 0 commands on";
    assert!(title(100).ends_with(wide), "{}", title(100));
    assert_eq!(
        title(60),
        format!("{:<39}20 of 22 · Read again", "Skills and commands")
    );
    // The place comes first where both do not fit.
    assert_eq!(title(30), format!("{:<22}20 of 22", "Skills and commands"));
}

#[test]
fn an_unbroken_description_uses_its_own_cells_and_scans_the_ellipsis() {
    let view = View {
        entries: vec![Entry {
            kind: Kind::Command,
            name: "check".into(),
            description: "界".repeat(32),
            tools: String::new(),
            source: "check.md".into(),
            scope: Some(Scope::User),
            state: State::On,
            reach: Some(Reach::Listed),
        }],
        ..Default::default()
    };
    let scanner = Scanner::empty();
    let screen = Screen::default();
    let selected = || {
        screen
            .lines(&view, (60, 14), Style::new(), Path::new(""), Some(&scanner))
            .iter()
            .map(Line::to_string)
            .find(|row| row.starts_with('❯'))
            .unwrap()
    };
    let text = format!("❯ ● on   /check  command  {}…", "界".repeat(16));
    assert_eq!(selected(), text);
    scanner.learn("CLIPPED", &format!("{}…", "界".repeat(16)));
    assert_eq!(selected(), "❯ ● on   /check  command  [redacted: CLIPPED]");
}

#[test]
fn path_tail_survives_the_final_fit() {
    for (path, width, expected) in [
        ("prefix/لاX", 5, "…/لاX"),
        ("prefix/👩‍💻x", 4, "…👩‍💻x"),
        ("prefix/…file", 5, "…file"),
    ] {
        let line = crate::models::fit(Line::from(tail(path, width)), width);
        assert_eq!(line.to_string(), expected, "{path} at {width}");
    }
}

#[tokio::test]
async fn skills_precede_the_built_in_commands_in_the_menu() {
    let e = env();
    files(&e);
    // The broken personal one keeps its place, so take it away for this menu.
    fs::remove_dir_all(e.base.join("home/.claude/skills")).unwrap();
    for (cols, cut) in [(100, false), (60, true)] {
        let fake = Arc::new(FakeProvider::default());
        let mut c = chat_sized(with_skills(&e, fake), cols, 30);
        c.type_str("/");
        c.draw().unwrap();
        let screen = c.live_region();
        let at = |s: &str| {
            screen
                .find(s)
                .unwrap_or_else(|| panic!("{s} missing in\n{screen}"))
        };
        assert!(at("  Yours") < at("❯ /release") && at("/release") < at("/review:links"));
        assert!(at("/standup") < at("  Fusor") && at("  Fusor") < at("/model"));
        assert!(at("/model") < at("/help") && at("/help") < at("/quit"));
        assert!(screen.contains("Summarise yesterday.\n\n  Fusor\n"));
        assert!(screen.contains("End the session.\n\n› /"));
        let release = row(&screen, "/release");
        assert_eq!(
            release.find("Write the release notes"),
            Some(if cut { 17 } else { 23 } + '❯'.len_utf8() - 1)
        );
        assert_eq!(release.contains("[day]"), !cut);
        assert_eq!(row(&screen, "/release").ends_with('…'), cut);
        c.type_str("re");
        c.draw().unwrap();
        let screen = c.live_region();
        let resume = row(&screen, "/resume");
        assert_eq!(
            resume.find("End this session and open an earlier one."),
            Some(if cut { 17 } else { 18 })
        );
        assert_eq!(
            row(&screen, "/review:links"),
            if cut {
                "  /review:links  Check every link in the docs."
            } else {
                "  /review:links   Check every link in the docs."
            }
        );
        assert!(
            screen.contains("  Yours\n❯ /release") && screen.contains("\n\n  Fusor\n  /resume")
        );
        press(&mut c, KeyCode::Char('v'));
        press(&mut c, KeyCode::Tab);
        assert_eq!(c.app.editor.text(), "/review:links ");
        c.app.editor.take();
        c.quit().await;
    }
}

#[tokio::test]
async fn many_skills_never_push_the_built_in_commands_away() {
    let e = env();
    for i in 0..300 {
        put(
            &e.base,
            &format!("home/.claude/commands/task{i:03}.md"),
            "Do it.",
        );
    }
    let fake = Arc::new(FakeProvider::default());
    let mut c = chat_sized(with_skills(&e, fake), 80, 30);
    c.type_str("/");
    c.draw().unwrap();
    let screen = c.live_region();
    for (name, _) in crate::commands::COMMANDS {
        assert!(
            if matches!(name, "/sidekick" | "/compact" | "/sandbox") {
                !screen.contains(name)
            } else {
                screen.contains(name)
            },
            "{name} missing in\n{screen}"
        );
    }
    assert!(
        screen.contains("/task000") && screen.contains("more, type to narrow"),
        "{screen}"
    );
    c.type_str("task29");
    c.draw().unwrap();
    assert!(c.live_region().contains("/task290"));
    c.app.editor.take();
    c.send("/help");
    let help = c.committed();
    assert!(has(&help, "skills and commands:") && has(&help, "260 more"));
    c.quit().await;
}

#[tokio::test]
async fn the_extensions_screen_switches_and_refreshes() {
    let e = env();
    files(&e);
    put(&e.base, "home/.claude/commands/fails.md", "Never saved.");
    for cols in [100, 60] {
        let fake = Arc::new(FakeProvider::default());
        let mut c = chat_sized(with_skills(&e, fake), cols, 30);
        c.type_str("/extensions");
        press(&mut c, KeyCode::Enter);
        let screen = c.live_region();
        assert!(row(&screen, "/standup").contains("● on, you only"));
        assert!(row(&screen, "/review:links").contains("● on "));
        assert!(screen.contains("Personal") && screen.contains("This project"));
        assert!(screen.contains("Space turn off"));
        // The first is the one whose settings cannot be saved.
        press(&mut c, KeyCode::Char(' '));
        assert!(c.live_region().contains("Not changed: the disk is full"));
        let mut seen = Vec::new();
        for _ in 0..8 {
            press(&mut c, KeyCode::Down);
            seen.push(c.live_region());
        }
        let all = seen.join("\n");
        assert!(all.contains("Skipped: "), "{all}");
        let words = all.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            words.contains("/help is a built-in command, which always wins"),
            "{all}"
        );
        for _ in 0..9 {
            press(&mut c, KeyCode::Up);
        }
        while !row(&c.live_region(), "❯").contains("/standup") {
            press(&mut c, KeyCode::Down);
        }
        // Enter chooses in the other lists, so it switches nothing here.
        press(&mut c, KeyCode::Enter);
        assert!(row(&c.live_region(), "/standup").contains("● on, you only"));
        press(&mut c, KeyCode::Char(' '));
        let screen = c.live_region();
        assert!(row(&screen, "/standup").contains("○ off "), "{screen}");
        assert!(row(&screen, "❯").contains("/standup"));
        assert!(screen.contains("Space turn on"));
        press(&mut c, KeyCode::Char(' '));
        assert!(row(&c.live_region(), "/standup").contains("● on, you only"));
        put(&e.base, "home/.claude/commands/added.md", "New here.");
        press(&mut c, KeyCode::Char('r'));
        let screen = c.live_region();
        assert!(screen.contains("Read again: "), "{screen}");
        assert!(row(&screen, "/added").contains("● on, new"), "{screen}");
        assert!(row(&screen, "❯").contains("/standup"));
        press(&mut c, KeyCode::Esc);
        assert!(c.app.extensions.is_none());
        fs::remove_file(e.base.join("home/.claude/commands/added.md")).unwrap();
        c.quit().await;
    }
}

#[tokio::test]
async fn the_extensions_screen_needs_its_rows_and_can_be_empty() {
    let e = env();
    let fake = Arc::new(FakeProvider::default());
    let mut c = chat_sized(with_skills(&e, fake.clone()), 80, 30);
    c.send("/extensions");
    assert!(c.live_region().contains("None found."));
    press(&mut c, KeyCode::Char(' '));
    press(&mut c, KeyCode::Down);
    c.app.set_rows(9);
    assert!(c.app.extensions.is_none());
    c.app.pause();
    c.send("/extensions");
    assert!(c.app.extensions.is_none());
    c.app.set_rows(30);
    c.draw().unwrap();
    assert!(has(&c.committed(), "Use fusor config."));
    c.quit().await;
}

#[tokio::test]
async fn a_first_command_shows_once_and_a_refused_one_returns_to_the_editor() {
    let e = env();
    files(&e);
    put(&e.base, "home/.claude/commands/shell.md", "Now: !`date");
    let fake = Arc::new(FakeProvider::new(vec![end("noted"), end("done")]));
    let mut c = chat_sized(with_skills(&e, fake.clone()), 100, 30);
    c.send("/shell");
    c.idle().await;
    assert_eq!(c.app.editor.text(), "/shell");
    let notice = c.app.notice.clone().unwrap();
    assert!(
        notice.contains("/shell: a shell substitution has no closing backtick"),
        "{notice}"
    );
    assert!(!has(&c.committed(), "› /shell"));
    c.app.editor.take();
    c.send("/review:links  now");
    c.idle().await;
    c.send("plain words");
    c.idle().await;
    let shown = c.committed();
    for text in ["› /review:links  now", "› plain words"] {
        let count = shown.iter().filter(|l| l.contains(text)).count();
        assert_eq!(count, 1, "{shown:#?}");
    }
    let requests = fake.requests();
    assert_eq!(requests.len(), 2);
    let sent = format!("{:?}", requests[0].messages);
    assert!(sent.contains("Check every link") && !sent.contains("/shell"));
    c.quit().await;
}

#[tokio::test]
async fn a_message_after_a_refused_first_command_is_sent_and_shown() {
    let e = env();
    put(&e.base, "home/.claude/commands/ship.md", "Ship it.");
    let fake = Arc::new(FakeProvider::new(vec![end("done"), end("done")]));
    // A rule says to ask, and the person types on while the question is open.
    let mut l = with_skills(&e, fake.clone());
    let origin = RuleOrigin {
        scope: Scope::FusorUser,
        base_dir: e.base.join("home"),
    };
    let rule = parse_rule("Skill", origin).unwrap();
    l.deps.policy.ask.push(rule);
    let mut c = chat_sized(l, 100, 30);
    c.send("/ship");
    c.pump_until(|c| c.app.approvals.current().is_some()).await;
    assert!(c.screen().contains("you typed /ship"), "{}", c.screen());
    c.app.steer_for_test("first of two");
    c.app.steer_for_test("second of two");
    c.app.pause();
    press(&mut c, KeyCode::Char('n'));
    assert!(c.app.approvals.is_empty());
    c.pump_until(|c| has(&c.committed(), "› second of two"))
        .await;
    c.idle().await;
    assert_eq!(c.app.editor.text(), "/ship");
    let shown = c.committed();
    assert!(!has(&shown, "› /ship"));
    for text in ["› first of two", "› second of two"] {
        assert!(has(&shown, text), "{shown:#?}");
    }
    assert!(!format!("{:?}", fake.requests()).contains("<skill name="));
    c.app.editor.take();
    c.quit().await;
}

fn card_text(c: &mut Chat<TestBackend>) -> String {
    c.app.pause();
    c.draw().unwrap();
    c.live_region()
        .lines()
        .filter_map(|l| l.strip_prefix('▌'))
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ")
}

fn assert_skill_line(c: &mut Chat<TestBackend>, line: &str) {
    let live = c.live_region();
    assert_eq!(live.matches(line).count(), 1, "{live}");
    assert!(live.contains(&format!("{line}\n\n▌ ")), "{live}");
    assert!(!has(&c.committed(), line), "{}", c.screen());
}

#[tokio::test]
async fn a_projects_command_shows_its_source_the_command_and_the_folder() {
    for cols in [100, 60] {
        let e = env();
        let text = "Look at:\n!`git log --oneline -5 $0`";
        put(&e.base, "project/.claude/commands/review.md", text);
        let fake = Arc::new(FakeProvider::new(vec![end("looks fine")]));
        let mut c = chat_sized(with_skills(&e, fake.clone()), cols, 30);
        c.send("/review docs");
        c.pump_until(|c| c.app.approvals.current().is_some()).await;
        let screen = card_text(&mut c);
        assert_skill_line(&mut c, "› /review docs");
        let buf = c.term.backend().buffer();
        let y = crate::tests::rows(buf)
            .iter()
            .position(|r| r == "› /review docs")
            .unwrap() as u16;
        for x in [0, 2] {
            assert!(
                buf[(x, y)]
                    .modifier
                    .contains(ratatui::style::Modifier::BOLD)
            );
        }
        for part in [
            "The review command wants to run a command",
            "git log --oneline -5 'docs'",
            "Why This command comes from this project, and it is new or changed. Its output becomes part of the command.",
            "From .claude/commands/review.md",
            "As git log --oneline -5 $0",
            "Folder /",
            "Yes, and don't ask again until that file changes. Other values of $0 may still ask.",
        ] {
            assert!(screen.contains(part), "{part}: {screen}");
        }
        assert!(
            !screen.contains("1 of 1") && !screen.contains("stop asking"),
            "{screen}"
        );
        assert!(fake.requests().is_empty());
        press(&mut c, KeyCode::Char('n'));
        assert!(c.app.approvals.is_empty());
        c.idle().await;
        assert_eq!(c.app.editor.text(), "/review docs");
        assert!(!has(&c.committed(), "› /review docs"));
        let notice = c.app.notice.clone().unwrap();
        assert!(
            notice.contains("did not run, denied by the user"),
            "{notice}"
        );
        assert!(fake.requests().is_empty());
        c.app.editor.take();
        c.quit().await;
    }
}

/// The question, the line under the message or call, and the entry in `/extensions`.
#[tokio::test]
async fn a_skill_with_a_list_says_what_it_may_do_without_asking() {
    for cols in [100, 60] {
        let e = env();
        let list = "Bash(git log:*), Bash(node *), Bash(npm run:*), Edit, WebFetch";
        let text = format!("---\ndescription: Draft the notes.\nallowed-tools: {list}\n---\nGo.");
        put(&e.base, "project/.claude/skills/release/SKILL.md", &text);
        let load = fusor_protocol::ContentBlock::ToolUse {
            id: "k1".into(),
            name: "Skill".into(),
            input: serde_json::json!({"name":"release"}),
            extra: Default::default(),
        };
        let mut turn = end("").unwrap();
        turn.message.content = vec![load];
        turn.stop = fusor_protocol::StopReason::ToolUse;
        let fake = Arc::new(FakeProvider::new(vec![end("one"), Ok(turn), end("two")]));
        let mut c = chat_sized(with_skills(&e, fake), cols, 30);
        let tools = "git log, node, npm run, edit files";
        // Indented, and never cut.
        let under = |shown: &[String], above: &str| {
            let at = shown.iter().position(|l| l.contains(above)).unwrap();
            let rows = shown[at + 1..].iter().take_while(|l| !l.trim().is_empty());
            let rows: Vec<_> = rows.collect();
            assert!(rows.iter().all(|l| l.starts_with("  ")), "{rows:?}");
            let words: Vec<_> = rows.iter().flat_map(|l| l.split_whitespace()).collect();
            assert_eq!(words.join(" "), format!("release, without asking: {tools}"));
        };
        c.send("/release");
        c.idle().await;
        under(&c.committed(), "› /release");
        c.send("use it yourself");
        c.pump_until(|c| c.app.approvals.current().is_some()).await;
        let screen = c.screen();
        let words = screen
            .replace('▌', "")
            .split_whitespace()
            .collect::<String>();
        let said = format!("Yes also allows, without asking: {tools}").replace(' ', "");
        assert!(words.contains(&said), "{screen}");
        c.app.pause();
        press(&mut c, KeyCode::Char('y'));
        c.idle().await;
        under(&c.committed(), "  │ release");
        c.type_str("/extensions");
        press(&mut c, KeyCode::Enter);
        let screen = c.live_region();
        let words = screen.split_whitespace().collect::<Vec<_>>().join(" ");
        let about =
            format!("Draft the notes. Without asking: {tools}. 1 ignored, see fusor config. ");
        assert!(words.contains(&about), "{screen}");
        press(&mut c, KeyCode::Esc);
        c.quit().await;
    }
}

#[tokio::test]
async fn a_compact_skill_card_writes_the_full_scrubbed_offer_above() {
    let e = env();
    put(
        &e.base,
        "project/.claude/skills/release/SKILL.md",
        "---\nallowed-tools: Bash(make build), Bash(make lint), Bash(make test), \
         Bash(touch ${CLAUDE_PROJECT_DIR}/private), Bash(make clean), Edit\n---\nGo.",
    );
    let mut l = with_skills(&e, Arc::new(FakeProvider::default()));
    let scanner = Arc::new(fusor_secrets::Scanner::empty());
    let secret = e.root.join("private").display().to_string();
    scanner.learn("PRIVATE", &secret);
    l.deps.scanner = Some(scanner);
    let origin = RuleOrigin {
        scope: Scope::FusorUser,
        base_dir: e.base.join("home"),
    };
    l.deps.policy.ask.push(parse_rule("Skill", origin).unwrap());
    let mut c = chat_sized(l, 40, 14);
    let card = invoke(&mut c, "/release", true).await;
    assert!(card.contains("shown in full above"), "{card}");
    assert!(!c.live_region().contains("› /release"));
    assert!(c.committed().join("\n").contains("› /release\n\n▌ "));
    c.app.notice = Some("Check the new notice.".into());
    c.draw().unwrap();
    assert_eq!(prompts(&mut c), ["› /release"]);
    let above = c
        .committed()
        .join("")
        .replace('▌', "")
        .split_whitespace()
        .collect::<String>();
    let offer = "Yes also allows, without asking: make build, make lint, make test, \
                 touch [redacted: PRIVATE], make clean, edit files";
    assert!(above.contains(&offer.replace(' ', "")), "{above}");
    assert!(!above.contains(&secret), "{above}");
    press(&mut c, KeyCode::Char('n'));
    c.idle().await;
    c.app.editor.take();
    c.quit().await;
}

/// A long list or description leaves room for the other and for the file.
#[tokio::test]
async fn the_description_the_tools_and_the_file_all_show_for_a_long_list() {
    for cols in [100, 60] {
        let e = env();
        let gh = [
            "pr view",
            "pr diff",
            "pr list",
            "issue view",
            "search",
            "api",
        ];
        let gh = gh.map(|c| format!("Bash(gh {c}:*)")).join(", ");
        let long = "Review a pull request and say what matters. ".repeat(8);
        let text = format!(
            "---\ndescription: {long}\nallowed-tools: {gh}, Edit, mcp__inline__comment, Task\n---\nGo."
        );
        put(&e.base, "project/.claude/commands/review-pr.md", &text);
        let fake = Arc::new(FakeProvider::new(vec![]));
        let mut c = chat_sized(with_skills(&e, fake), cols, 30);
        c.type_str("/extensions");
        press(&mut c, KeyCode::Enter);
        let screen = c.live_region();
        let words = screen.split_whitespace().collect::<Vec<_>>().join(" ");
        for part in [
            "Review a pull request and say",
            "Without asking: gh pr view, gh pr diff, gh pr list, 3 more commands, edit files.",
            "2 ignored",
            ".claude/commands/review-pr.md",
        ] {
            assert!(words.contains(part), "{part}: {screen}");
        }
        press(&mut c, KeyCode::Esc);
        c.quit().await;
    }
}

#[tokio::test]
async fn a_queued_command_without_a_question_keeps_its_place() {
    let e = env();
    put(&e.base, "home/.claude/commands/ship.md", "Ship it.");
    let held = Arc::new(HeldProvider::new(vec![end("one"), end("two")]));
    let mut c = chat_sized(with_skills(&e, held.clone()), 100, 30);
    c.send("start");
    held.wait_for(0).await;
    c.send("first");
    c.send("/ship");
    held.release();
    c.pump_until(|c| has(&c.committed(), "› first")).await;
    held.release();
    c.idle().await;
    let rows = c.committed();
    let prompts: Vec<_> = rows.iter().filter(|r| r.starts_with('›')).collect();
    assert_eq!(prompts, ["› start", "› first", "› /ship"]);
    c.quit().await;
}

fn ship_launch(e: &Env, held: Arc<HeldProvider>) -> TuiLaunch {
    put(&e.base, "home/.claude/commands/ship.md", "Ship it.");
    let mut l = with_skills(e, held);
    let origin = RuleOrigin {
        scope: Scope::FusorUser,
        base_dir: e.base.join("home"),
    };
    l.deps.policy.ask.push(parse_rule("Skill", origin).unwrap());
    l
}

fn asking_ship(e: &Env, held: Arc<HeldProvider>) -> Chat<TestBackend> {
    chat_sized(ship_launch(e, held), 100, 30)
}

fn reopen(e: &Env, id: &fusor_store::SessionId) -> Chat<TestBackend> {
    let mut l = launch(e, Arc::new(FakeProvider::default()), None);
    let session = CreatedSession::reopen(&e.store, id).unwrap();
    l.deps.session = Some(session.with_skills(catalog(e)));
    l.resume = Some(Default::default());
    let mut c = chat_sized(l, 100, 30);
    c.draw().unwrap();
    c
}

#[tokio::test]
async fn the_opening_counts_only_the_commands_restored_with_the_session() {
    for (saved, restored) in [
        (None, None),
        (Some("old"), Some("Check /extensions")),
        (Some("notes"), Some("1 command is on: /extensions")),
    ] {
        let e = env();
        if let Some(name) = saved {
            put(&e.root, &format!(".claude/commands/{name}.md"), "Ready.");
        }
        let fake = Arc::new(FakeProvider::new(vec![end("done")]));
        let mut c = chat_sized(with_skills(&e, fake), 100, 30);
        c.send("start");
        c.idle().await;
        let id = c.quit().await.id;

        if saved == Some("old") {
            fs::remove_file(e.root.join(".claude/commands/old.md")).unwrap();
        }
        put(&e.root, ".claude/commands/notes.md", "Ready.");
        let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
        let session = CreatedSession::reopen(&e.store, &id).unwrap();
        l.deps.session = Some(session.with_skills(catalog(&e)));
        l.resume = Some(Default::default());
        let opening = |counts| {
            crate::Start::new(
                [
                    Some((&l.cfg.model, fusor_protocol::Access::Metered)),
                    None,
                    None,
                ],
                Default::default(),
                |_| None,
                false,
                counts,
                &fusor_secrets::Scanner::empty(),
            )
        };
        // Even a provisional count from the folder must yield to the saved view.
        l.first_run.start = Some(opening((0, usize::from(saved.is_none()))));
        let mut next = crate::FirstRun {
            start: Some(opening((0, 1))),
            ..Default::default()
        };
        let mut history = crate::StartHistory::default();
        let mut c = Chat::start(
            l,
            TestBackend::new(100, 30),
            false,
            tokio::sync::watch::channel(None).1,
            &mut history,
        )
        .unwrap();
        c.draw().unwrap();
        let rows = c.committed();
        assert!(has(&rows, "Your code goes to Anthropic."));
        let extensions = rows.iter().find(|line| line.contains("/extensions"));
        assert_eq!(extensions.map(|s| s.trim()), restored, "{rows:?}");
        c.quit().await;
        next.begin(&mut history, true);
        assert_eq!(next.start.is_some(), saved != Some("notes"));
    }
}

fn prompts(c: &mut Chat<TestBackend>) -> Vec<String> {
    c.committed()
        .into_iter()
        .filter(|r| r.starts_with('›'))
        .collect()
}

async fn queued_batch(e: &Env, critic: bool) -> (Chat<TestBackend>, Arc<HeldProvider>) {
    let held = Arc::new(HeldProvider::new(vec![end("ALPHA"), end("two")]));
    let mut l = ship_launch(e, held.clone());
    if critic {
        crate::tests::with_critic(e, &mut l, Arc::new(FakeProvider::default()));
        l.deps.session = l.deps.session.take().map(|s| s.with_skills(catalog(e)));
    }
    let mut c = chat_sized(l, 100, 30);
    c.send("start");
    held.wait_for(0).await;
    c.send("first");
    c.send("/ship");
    c.send("last");
    held.release();
    c.pump_until(|c| !c.app.approvals.is_empty()).await;
    assert!(card_text(&mut c).contains("you typed /ship"));
    (c, held)
}

#[tokio::test]
async fn interrupting_a_skill_then_clearing_leaves_no_unsent_rows_live_or_on_resume() {
    let e = env();
    let (mut c, held) = queued_batch(&e, false).await;
    c.on_event(crate::tests::ctrl('c'));
    c.idle().await;
    assert_eq!(c.app.editor.take(), "/ship");
    let live = prompts(&mut c);
    c.send("/clear");
    let ended = crate::tests::run_to_end(c).await;
    assert!(ended.cleared);
    assert_eq!(held.requests().len(), 1);
    let mut c = reopen(&e, &ended.id);
    assert_eq!(prompts(&mut c), ["› start"]);
    assert_eq!(live, ["› start"]);
    c.quit().await;
}

#[tokio::test]
async fn a_critic_held_answer_precedes_the_whole_batch_live_and_on_resume() {
    let e = env();
    let (mut c, held) = queued_batch(&e, true).await;
    assert!(!has(&c.committed(), "ALPHA"));
    press(&mut c, KeyCode::Char('y'));
    held.release();
    c.idle().await;
    let conversation = |c: &mut Chat<TestBackend>| {
        c.committed()
            .into_iter()
            .filter(|r| r.starts_with('›') || r.contains("ALPHA"))
            .collect::<Vec<_>>()
    };
    let live = conversation(&mut c);
    let mut c = reopen(&e, &c.quit().await.id);
    let expected = ["› start", "● ALPHA", "› first", "› /ship", "› last"];
    assert_eq!(conversation(&mut c), expected);
    assert_eq!(live, expected);
    c.quit().await;
}

#[tokio::test]
async fn a_queued_skill_with_an_ask_rule_follows_earlier_messages_live_and_on_resume() {
    let e = env();
    let (mut c, held) = queued_batch(&e, false).await;
    assert_eq!(prompts(&mut c), ["› start"]);
    assert_skill_line(&mut c, "› /ship");
    press(&mut c, KeyCode::Char('y'));
    held.release();
    c.idle().await;
    let expected = ["› start", "› first", "› /ship", "› last"];
    assert_eq!(prompts(&mut c), expected);
    let mut c = reopen(&e, &c.quit().await.id);
    assert_eq!(prompts(&mut c), expected);
    c.quit().await;
}

#[tokio::test]
async fn a_queued_skill_question_follows_the_quiet_read_at_a_tool_boundary() {
    use crate::tests::{read_call, turn};
    let e = env();
    put(&e.root, "a.txt", "contents");
    let held = Arc::new(HeldProvider::new(vec![
        turn(vec![read_call("r")], fusor_protocol::StopReason::ToolUse),
        end("done"),
    ]));
    let mut c = asking_ship(&e, held.clone());
    c.send("start");
    held.wait_for(0).await;
    c.send("/ship");
    held.release();
    c.pump_until(|c| !c.app.approvals.is_empty()).await;
    assert!(card_text(&mut c).contains("you typed /ship"));
    assert_eq!(c.committed(), ["› start", "", "  Read 1 file"]);
    assert_skill_line(&mut c, "› /ship");
    press(&mut c, KeyCode::Char('y'));
    held.release();
    c.idle().await;
    assert_eq!(prompts(&mut c), ["› start", "› /ship"]);
    c.quit().await;
}

#[tokio::test]
async fn a_queued_skill_waits_for_the_sidekicks_question_to_leave_the_front() {
    enum End {
        Answer,
        Withdraw,
        InterruptLead,
    }
    for end_card in [End::Answer, End::Withdraw, End::InterruptLead] {
        let e = env();
        let held = Arc::new(HeldProvider::new(vec![end("one"), end("two")]));
        let mut c = asking_ship(&e, held.clone());
        c.send("start");
        held.wait_for(0).await;
        c.send("/ship");
        let (tx, rx) = tokio::sync::oneshot::channel();
        c.on_request(
            fusor_agent::ApprovalRequest {
                tool: "Bash".into(),
                input: serde_json::json!({"command":"make"}),
                cwd: e.root.clone(),
                reason: "it changes files".into(),
                details: Default::default(),
                asker: fusor_agent::Asker::Sidekick {
                    task: fusor_protocol::task::TaskId(1),
                    model: "helper".into(),
                },
                class: fusor_protocol::AskClass::Person,
            },
            tx,
        );
        held.release();
        c.pump_until(|c| c.app.approvals.waiting() == 2).await;
        assert!(card_text(&mut c).contains("make"));
        assert!(!c.live_region().contains("› /ship"));
        assert_eq!(prompts(&mut c), ["› start"]);
        match end_card {
            End::Answer => {
                press(&mut c, KeyCode::Char('y'));
                assert_eq!(rx.await.unwrap().answer, fusor_agent::Answer::Yes);
            }
            End::Withdraw => {
                drop(rx);
                assert!(c.app.withdraw());
            }
            End::InterruptLead => {
                c.on_event(crate::tests::ctrl('c'));
                c.pump_until(|c| c.app.approvals.waiting() == 1 && !c.app.busy)
                    .await;
                drop(rx);
                assert!(c.app.withdraw());
                c.draw().unwrap();
                assert_eq!(prompts(&mut c), ["› start"]);
                assert_eq!(c.app.editor.take(), "/ship");
                c.quit().await;
                continue;
            }
        }
        assert!(card_text(&mut c).contains("you typed /ship"));
        assert_skill_line(&mut c, "› /ship");
        press(&mut c, KeyCode::Char('y'));
        held.release();
        c.idle().await;
        assert_eq!(prompts(&mut c), ["› start", "› /ship"]);
        c.quit().await;
    }
}

#[tokio::test]
async fn a_grouped_question_shows_the_typed_line_only_while_its_asker_waits() {
    let e = env();
    let held = Arc::new(HeldProvider::new(vec![]));
    let mut c = asking_ship(&e, held);
    c.send("/ship");
    let (req, lead) = crate::recv(&mut c.requests).await.unwrap();
    let mut other = req.clone();
    other.details.typed = None;
    other.asker = fusor_agent::Asker::Sidekick {
        task: fusor_protocol::task::TaskId(1),
        model: "helper".into(),
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    c.on_request(other, tx);
    c.on_request(req, lead);
    assert_eq!(c.app.approvals.position(), Some((1, 1)));
    assert!(card_text(&mut c).contains("also applies"));
    assert_skill_line(&mut c, "› /ship");
    c.on_event(crate::tests::ctrl('c'));
    c.pump_until(|c| c.app.approvals.waiting() == 1 && !c.app.busy)
        .await;
    assert!(!c.screen().contains("› /ship"), "{}", c.screen());
    assert_eq!(c.app.editor.take(), "/ship");
    drop(rx);
    assert!(c.app.withdraw());
    c.draw().unwrap();
    c.quit().await;
}

#[tokio::test]
async fn two_equal_queued_questions_with_one_no_send_just_one_message() {
    for answers in [['n', 'y'], ['y', 'n']] {
        let e = env();
        let held = Arc::new(HeldProvider::new(vec![end("one"), end("two")]));
        let mut c = asking_ship(&e, held.clone());
        c.send("start");
        held.wait_for(0).await;
        c.send("/ship");
        c.send("/ship");
        held.release();
        for answer in answers {
            c.pump_until(|c| !c.app.approvals.is_empty()).await;
            assert!(card_text(&mut c).contains("you typed /ship"));
            assert_skill_line(&mut c, "› /ship");
            press(&mut c, KeyCode::Char(answer));
        }
        held.release();
        c.idle().await;
        assert_eq!(c.app.editor.take(), "/ship");
        assert_eq!(prompts(&mut c), ["› start", "› /ship"]);
        let mut c = reopen(&e, &c.quit().await.id);
        assert_eq!(prompts(&mut c), ["› start", "› /ship"]);
        c.quit().await;
    }
}

#[tokio::test]
async fn a_queued_skill_refusal_cannot_consume_an_equal_accepted_invocation() {
    let e = env();
    put(
        &e.base,
        "project/.claude/commands/stamp.md",
        "Mark it.\n!`mkdir stamp`",
    );
    let held = Arc::new(HeldProvider::new(vec![end("one"), end("two")]));
    let mut l = with_skills(&e, held.clone());
    let origin = RuleOrigin {
        scope: Scope::FusorUser,
        base_dir: e.base.join("home"),
    };
    l.deps
        .policy
        .allow
        .push(parse_rule("Bash(mkdir stamp)", origin).unwrap());
    let mut c = chat_sized(l, 100, 30);
    c.send("start");
    held.wait_for(0).await;
    c.send("/stamp");
    c.send("/stamp");
    held.release();
    c.pump_until(|c| !c.app.approvals.is_empty()).await;
    assert!(card_text(&mut c).contains("mkdir stamp"));
    assert_skill_line(&mut c, "› /stamp");
    assert_eq!(prompts(&mut c), ["› start"]);
    press(&mut c, KeyCode::Char('y'));
    held.release();
    c.idle().await;
    assert!(e.root.join("stamp").is_dir());
    assert_eq!(c.app.editor.take(), "/stamp");
    assert_eq!(held.requests().len(), 2);
    assert_eq!(prompts(&mut c), ["› start", "› /stamp"]);
    c.quit().await;
}

#[tokio::test]
async fn a_sent_skill_during_a_pending_resize_appears_once() {
    use std::time::Instant;
    let e = env();
    put(&e.base, "home/.claude/commands/ship.md", "Ship it.");
    let held = Arc::new(HeldProvider::new(vec![end("done")]));
    let mut c = chat_sized(with_skills(&e, held.clone()), 100, 30);
    c.app.transcript.user("earlier");
    c.draw().unwrap();
    c.term.backend_mut().resize(60, 30);
    c.draw().unwrap();
    let before = c.committed().len();
    *c.replay_at.as_mut().unwrap() = Instant::now() + crate::tests::WAIT_LIMIT;
    c.send("/ship");
    c.pump_until(|c| has(&c.committed(), "› /ship")).await;
    if let Some(at) = &mut c.replay_at {
        *at = Instant::now();
    }
    c.draw().unwrap();
    let rows = &c.committed()[before..];
    for row in ["› earlier", "› /ship"] {
        assert_eq!(rows.iter().filter(|r| *r == row).count(), 1, "{rows:?}");
    }
    held.release();
    c.idle().await;
    c.quit().await;
}

#[tokio::test]
async fn a_command_typed_during_a_turn_waits_for_the_lead() {
    let e = env();
    put(&e.base, "home/.claude/commands/ship.md", "Ship $ARGUMENTS.");
    let held = Arc::new(HeldProvider::new(vec![end("one"), end("two")]));
    let mut c = chat_sized(with_skills(&e, held.clone()), 100, 30);
    c.send("start");
    held.wait_for(0).await;
    c.send("/ship it");
    assert_eq!(c.app.queued(), ["/ship it"]);
    held.release();
    let provider = held.clone();
    let second = tokio::spawn(async move { provider.wait_for(1).await });
    c.pump_until(|_| second.is_finished()).await;
    let sent = format!("{:?}", second.await.unwrap().messages);
    assert!(
        sent.contains("/ship it") && sent.contains("Ship it."),
        "{sent}"
    );
    held.release();
    c.idle().await;
    c.quit().await;
}

#[tokio::test]
async fn an_unknown_name_offers_the_nearest_and_says_why_a_known_one_cannot_run() {
    let e = env();
    files(&e);
    put(
        &e.base,
        "home/.claude/skills/lead/SKILL.md",
        "---\nuser-invocable: false\n---\nLead.",
    );
    let fake = Arc::new(FakeProvider::default());
    let mut c = chat_sized(with_skills(&e, fake.clone()), 100, 30);
    for (typed, said) in [
        (
            "/standpu now",
            "There is no /standpu. Did you mean /standup? Nothing was sent.",
        ),
        (
            "/stauts",
            "There is no /stauts. Did you mean /stats? Nothing was sent.",
        ),
        (
            "/nothing-like-it",
            "There is no /nothing-like-it. Nothing was sent. /help lists the commands.",
        ),
        (
            "/usr/bin/env is missing",
            "There is no /usr/bin/env. Nothing was sent. /help lists the commands.",
        ),
        (
            "/lead",
            "/lead did not run: only the lead can use this skill",
        ),
        ("/release", "/release did not run: "),
    ] {
        c.send(typed);
        let notice = c.app.notice.clone().unwrap();
        assert!(notice.contains(said), "{typed}: {notice}");
        assert!(!c.app.busy);
    }
    assert!(fake.requests().is_empty());
    c.quit().await;
}

/// Stop at a question or the end of a turn, so a wrong promise fails with
/// the actual question rather than the test timing out.
async fn invoke(c: &mut Chat<TestBackend>, message: &str, asks: bool) -> String {
    c.send(message);
    c.pump_until(|c| !c.app.busy || !c.app.approvals.is_empty())
        .await;
    assert_eq!(!c.app.approvals.is_empty(), asks, "{}", c.screen());
    card_text(c)
}

#[tokio::test]
async fn a_typed_skill_precedes_both_questions_then_follows_the_tool_live_and_on_resume() {
    let e = env();
    put(
        &e.base,
        "project/.claude/skills/changelog/SKILL.md",
        "List changes.\n!`cat notes`",
    );
    put(&e.root, "notes", "release notes");
    let fake = Arc::new(FakeProvider::new(vec![end("listed")]));
    let mut l = with_skills(&e, fake.clone());
    let origin = RuleOrigin {
        scope: Scope::FusorUser,
        base_dir: e.base.join("home"),
    };
    l.deps.policy.ask.push(parse_rule("Skill", origin).unwrap());
    let mut c = chat_sized(l, 100, 30);
    let line = "› /changelog v1.4.0";
    let first = invoke(&mut c, "/changelog v1.4.0", true).await;
    assert!(first.contains("you typed /changelog"), "{first}");
    assert_skill_line(&mut c, line);
    press(&mut c, KeyCode::Char('y'));
    c.pump_until(|c| !c.app.approvals.is_empty()).await;
    assert!(card_text(&mut c).contains("The changelog skill wants to run a command"));
    assert_skill_line(&mut c, line);
    assert!(fake.requests().is_empty());
    press(&mut c, KeyCode::Char('y'));
    c.idle().await;
    let check = |text: String| {
        assert_eq!(text.matches(line).count(), 1, "{text}");
        let (before, after) = text.split_once(line).unwrap();
        assert!(
            before.contains("✓ Bash cat notes") && after.contains("listed"),
            "{text}"
        );
    };
    check(c.committed().join("\n"));
    assert_eq!(fake.requests().len(), 1);
    let mut c = reopen(&e, &c.quit().await.id);
    check(c.committed().join("\n"));
    c.quit().await;
}

#[tokio::test]
async fn a_redacted_command_leaves_with_the_card_when_refused_failed_or_interrupted() {
    for (key, why) in [('n', "denied"), ('y', "failed"), ('c', "interrupted")] {
        let e = env();
        put(
            &e.base,
            "project/.claude/commands/review.md",
            "!`cat missing`",
        );
        let fake = Arc::new(FakeProvider::new(vec![end("ready")]));
        let mut l = with_skills(&e, fake.clone());
        let scanner = Arc::new(fusor_secrets::Scanner::empty());
        scanner.learn("PRIVATE", "orchard moonlight");
        l.deps.scanner = Some(scanner);
        let mut c = chat_sized(l, 60, 30);
        c.send("start");
        c.idle().await;
        let typed = "/review orchard\nmoonlight";
        c.app.on_paste(typed);
        press(&mut c, KeyCode::Enter);
        c.pump_until(|c| !c.app.approvals.is_empty()).await;
        assert!(card_text(&mut c).contains("The review command wants to run a command"));
        let line = "› /review [redacted: PRIVATE]";
        assert_skill_line(&mut c, line);
        if key == 'c' {
            c.app
                .on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        } else {
            press(&mut c, KeyCode::Char(key));
        }
        c.idle().await;
        assert!(
            c.app.notice.as_ref().unwrap().contains(why),
            "{}",
            c.screen()
        );
        assert_eq!(c.app.editor.text(), typed);
        let shown = c.committed().join("\n");
        assert!(!shown.contains("› /review"), "{shown}");
        assert!(!shown.contains("orchard") && !shown.contains("moonlight"));
        assert_eq!(fake.requests().len(), 1);
        c.app.editor.take();
        c.quit().await;
    }
}

#[tokio::test]
async fn a_project_yes_keeps_trust_but_warns_about_other_values() {
    let e = env();
    put(
        &e.base,
        "project/.claude/skills/list/SKILL.md",
        "Read this.\n!`cat $0`",
    );
    put(&e.root, "one", "first value");
    put(&e.root, "two", "second value");
    let fake = Arc::new(FakeProvider::new(vec![end("one"), end("two")]));
    let mut c = chat_sized(with_skills(&e, fake.clone()), 100, 30);
    let first = invoke(&mut c, "/list one", true).await;
    for text in [
        "The list skill wants to run a command",
        "cat 'one'",
        "From .claude/skills/list/SKILL.md",
        "As cat $0",
        "Yes, and don't ask again until that file changes. Other values of $0 may still ask.",
    ] {
        assert!(first.contains(text), "{text} missing in {first}");
    }
    assert!(!first.contains("stop asking"));
    press(&mut c, KeyCode::Char('a'));
    assert!(c.app.approvals.current().is_some());
    press(&mut c, KeyCode::Char('y'));
    c.idle().await;
    invoke(&mut c, "/list two", false).await;
    let requests = fake.requests();
    assert_eq!(requests.len(), 2);
    assert!(format!("{:?}", requests[1].messages).contains("second value"));
    c.quit().await;
}

#[tokio::test]
async fn sort_warns_about_other_values_before_an_output_option_asks_again() {
    let e = env();
    put(&e.base, "project/.claude/commands/order.md", "!`sort $0`");
    put(&e.root, "one", "b\na\n");
    let fake = Arc::new(FakeProvider::new(vec![end("sorted")]));
    let mut c = chat_sized(with_skills(&e, fake.clone()), 100, 30);
    let first = invoke(&mut c, "/order one", true).await;
    assert!(
        first.contains(
            "y Yes, and don't ask again until that file changes. Other values of $0 may still ask."
        ),
        "{first}"
    );
    press(&mut c, KeyCode::Char('y'));
    c.idle().await;
    let second = invoke(&mut c, "/order --output=result.txt", true).await;
    assert!(
        second.contains("y Yes, once") && !second.contains("new or changed"),
        "{second}"
    );
    press(&mut c, KeyCode::Char('n'));
    c.idle().await;
    assert!(!e.root.join("result.txt").exists());
    assert_eq!(fake.requests().len(), 1);
    c.app.editor.take();
    c.quit().await;
}

#[tokio::test]
async fn the_line_yields_before_the_card_at_14_rows() {
    for width in [100, 60] {
        let e = env();
        put(
            &e.base,
            "project/.claude/skills/changelog/SKILL.md",
            "!`cat $0`",
        );
        let mut c = chat_sized(
            with_skills(&e, Arc::new(FakeProvider::default())),
            width,
            14,
        );
        let shown = invoke(&mut c, "/changelog v1.4.0", true).await;
        for part in [
            "The changelog skill",
            "cat 'v1.4.0'",
            "Why",
            "From",
            "As cat $0",
            "Folder",
            "Other values of $0 may still ask.",
            "Tab no, and why",
        ] {
            assert!(shown.contains(part), "{part}: {}", c.screen());
        }
        assert!(!c.screen().contains("› /changelog"), "{}", c.screen());
        press(&mut c, KeyCode::Char('n'));
        c.idle().await;
        assert_eq!(c.app.editor.take(), "/changelog v1.4.0");
        assert!(prompts(&mut c).is_empty());
        c.quit().await;
    }
}

#[tokio::test]
async fn the_short_project_answer_names_both_placeholders_at_60_by_14() {
    let e = env();
    put(
        &e.base,
        "project/.claude/commands/order.md",
        "!`sort $0 $1 $0`",
    );
    let mut c = chat_sized(with_skills(&e, Arc::new(FakeProvider::default())), 60, 14);
    let shown = invoke(&mut c, "/order one two", true).await;
    let card = c.app.card().unwrap();
    let warning = "Other values of $0, $1 may still ask.";
    assert_eq!(
        card.answers[0].text,
        format!("Yes, and don't ask again until that file changes. {warning}")
    );
    assert!(card.answers[0].packed.contains(warning));
    assert!(shown.contains(&card.answers[0].packed), "{shown}");
    assert!(!shown.contains("whatever"));
    press(&mut c, KeyCode::Char('n'));
    c.idle().await;
    c.app.editor.take();
    c.quit().await;
}

#[tokio::test]
async fn a_project_yes_leaves_the_policy_question_until_the_person_grants_the_command() {
    let e = env();
    put(
        &e.base,
        "project/.claude/skills/stamp/SKILL.md",
        "Mark it.\n!`touch stamp`",
    );
    let fake = Arc::new(FakeProvider::new(vec![
        end("one"),
        end("two"),
        end("three"),
    ]));
    let mut c = chat_sized(with_skills(&e, fake.clone()), 100, 30);
    let path = e.root.join("stamp");
    for (first, key) in [(true, 'y'), (false, 'a')] {
        let card = invoke(&mut c, "/stamp", true).await;
        assert!(
            card.contains("The stamp skill wants to run a command"),
            "{card}"
        );
        assert_eq!(card.contains("new or changed"), first, "{card}");
        assert_eq!(
            card.contains("Yes approves the project command until that file changes"),
            first,
            "{card}"
        );
        assert!(
            card.contains("No rule of yours covers touch, so Fusor asks you."),
            "{card}"
        );
        assert!(card.contains("y Yes, once"), "{card}");
        assert!(
            card.contains("a Yes, and stop asking about this command this session"),
            "{card}"
        );
        assert!(
            !card.contains("As touch") && !card.contains("whatever"),
            "{card}"
        );
        assert!(!path.exists());
        press(&mut c, KeyCode::Char(key));
        c.idle().await;
        fs::remove_file(&path).unwrap();
    }
    invoke(&mut c, "/stamp", false).await;
    assert!(path.exists());
    assert_eq!(fake.requests().len(), 3);
    c.quit().await;
}

#[tokio::test]
async fn a_project_approval_cannot_silence_a_persons_ask_rule() {
    let e = env();
    put(
        &e.base,
        "project/.claude/commands/inspect.md",
        "Inspect it.\n!`cat data`",
    );
    put(&e.root, "data", "sample");
    let fake = Arc::new(FakeProvider::new(vec![end("one"), end("two")]));
    let mut launch = with_skills(&e, fake.clone());
    let origin = RuleOrigin {
        scope: Scope::FusorUser,
        base_dir: e.base.join("home"),
    };
    launch
        .deps
        .policy
        .ask
        .push(parse_rule("Bash(cat *)", origin).unwrap());
    let mut c = chat_sized(launch, 100, 30);
    for first in [true, false] {
        let card = invoke(&mut c, "/inspect", true).await;
        assert_eq!(card.contains("new or changed"), first, "{card}");
        assert_eq!(
            card.contains("Yes approves the project command until that file changes"),
            first,
            "{card}"
        );
        assert!(
            card.contains("Your rule Bash(cat *) asks about cat."),
            "{card}"
        );
        assert!(
            card.contains("y Yes, once")
                && !card.contains("stop asking")
                && !card.contains("don't ask again"),
            "{card}"
        );
        press(&mut c, KeyCode::Char('a'));
        assert!(c.app.approvals.current().is_some());
        press(&mut c, KeyCode::Char('y'));
        c.idle().await;
    }
    assert_eq!(fake.requests().len(), 2);
    c.quit().await;
}

#[tokio::test]
async fn a_literal_project_command_asks_again_when_only_its_file_changes() {
    let e = env();
    put(&e.root, "data", "sample");
    for instruction in ["Inspect it.", "Count the lines."] {
        put(
            &e.base,
            "project/.claude/commands/inspect.md",
            &format!("{instruction}\n!`cat data`"),
        );
        let fake = Arc::new(FakeProvider::new(vec![end("one"), end("two")]));
        let mut c = chat_sized(with_skills(&e, fake.clone()), 100, 30);
        let card = invoke(&mut c, "/inspect", true).await;
        assert!(
            card.contains("Yes, and don't ask again until that file changes"),
            "{card}"
        );
        assert!(
            !card.contains("Other values")
                && !card.contains("As cat")
                && !card.contains("stop asking"),
            "{card}"
        );
        press(&mut c, KeyCode::Char('y'));
        c.idle().await;
        invoke(&mut c, "/inspect", false).await;
        assert_eq!(fake.requests().len(), 2);
        c.quit().await;
    }
}

#[tokio::test]
async fn status_counts_only_enabled_skills_and_commands_including_lead_only_entries() {
    let e = env();
    files(&e);
    // Let the project's release skill win instead of its broken personal namesake.
    fs::remove_dir_all(e.base.join("home/.claude/skills/release")).unwrap();
    put(
        &e.base,
        "home/.claude/skills/search/SKILL.md",
        "---\nuser-invocable: false\ndescription: Look up an item.\n---\nLook.",
    );
    let mut c = chat_sized(with_skills(&e, Arc::new(FakeProvider::default())), 60, 14);
    c.send("/status");
    assert!(
        has(
            &c.committed(),
            "  Skills         2 skills and 2 commands on  /extensions"
        ),
        "{}",
        c.screen()
    );
    c.send("/extensions");
    for _ in 0..6 {
        if row(&c.live_region(), "❯").contains("/standup") {
            break;
        }
        press(&mut c, KeyCode::Down);
    }
    assert!(row(&c.live_region(), "❯").contains("/standup"));
    press(&mut c, KeyCode::Char(' '));
    press(&mut c, KeyCode::Esc);
    c.send("/status");
    assert!(
        has(
            &c.committed(),
            "  Skills         2 skills and 1 command on  /extensions"
        ),
        "{}",
        c.screen()
    );
    c.quit().await;
}

#[tokio::test]
async fn the_slash_menu_drops_the_blank_above_its_rule_before_packing_commands() {
    let e = env();
    files(&e);
    fs::remove_dir_all(e.base.join("home/.claude/skills")).unwrap();
    put(
        &e.base,
        "home/.claude/commands/changelog.md",
        "List changes.",
    );
    for width in [100, 60] {
        let mut c = chat_sized(
            with_skills(&e, Arc::new(FakeProvider::default())),
            width,
            32,
        );
        let rule = "─".repeat(usize::from(width));
        for (typed, height) in [("/", 26), ("/re", 13)] {
            c.app.editor.set(typed);
            c.term.backend_mut().resize(width, 32);
            c.draw().unwrap();
            let roomy = c.live_region();
            assert_eq!(c.height, height, "{roomy}");
            let full = roomy.trim_end().strip_prefix('\n').unwrap();
            assert!(
                full.starts_with(&format!("{rule}\n  Yours\n❯ /")),
                "{roomy}"
            );
            assert!(full.contains(&format!("\n\n› {typed}\n{rule}")), "{roomy}");
            assert!(full.contains("\n\n  Fusor\n"), "{roomy}");
            c.term.backend_mut().resize(width, height - 1);
            c.draw().unwrap();
            assert_eq!(c.live_region().trim_end(), full);
            if typed == "/" {
                c.term.backend_mut().resize(width, 14);
                c.draw().unwrap();
                let short = c.live_region();
                assert!(
                    short.contains("/help    /stats    /quit") && short.contains("❯ /changelog"),
                    "{short}"
                );
            }
        }
        c.app.editor.take();
        c.quit().await;
    }
}

#[tokio::test]
async fn slash_menu_redraws_the_mark_by_name_and_underlines_just_the_prefix() {
    use crate::palette::Background::{Dark, Light, Unknown};
    use ratatui::style::{Color, Modifier};
    let e = env();
    put(
        &e.base,
        "project/.claude/skills/release/SKILL.md",
        "---\nargument-hint: '[version]'\ndescription: Write the release notes for a version.\n---\nRelease $0.",
    );
    let path = "project/.fusor/commands/review/links.md";
    put(
        &e.base,
        path,
        "Check every link in the docs and report the broken ones.",
    );
    let mut c = chat_sized(with_skills(&e, Arc::new(FakeProvider::default())), 100, 30);
    c.type_str("/re");
    c.draw().unwrap();
    press(&mut c, KeyCode::Down);
    for (width, height) in [(100, 30), (60, 14)] {
        c.term.backend_mut().resize(width, height);
        for (enabled, rgb, bg, blue) in [
            (true, true, Dark, Color::Rgb(59, 157, 255)),
            (true, true, Light, Color::Rgb(0, 85, 170)),
            (true, true, Unknown, Color::Rgb(59, 157, 255)),
            (true, false, Unknown, Color::Blue),
            (false, false, Unknown, Color::Reset),
        ] {
            c.app.colour_enabled = enabled;
            c.app.true_colour = rgb;
            c.app.light_background = false;
            c.app.background = bg;
            c.draw().unwrap();
            let buf = c.term.backend().buffer();
            let rows = crate::tests::rows(buf);
            let marked = rows
                .iter()
                .position(|r| r.starts_with("❯ /review:links"))
                .unwrap();
            let col = if width == 100 { 22 } else { 17 };
            assert_eq!(buf[(0, marked as u16)].fg, blue);
            for (i, first) in [(marked - 1, "W"), (marked, "C"), (marked + 3, "E")] {
                let y = i as u16;
                for x in 2..5 {
                    assert!(
                        buf[(x, y)]
                            .modifier
                            .contains(Modifier::BOLD | Modifier::UNDERLINED)
                    );
                }
                assert_eq!(buf[(5, y)].fg, blue);
                assert!(!buf[(5, y)].modifier.contains(Modifier::UNDERLINED));
                assert_eq!(buf[(col, y)].symbol(), first);
            }
            assert_eq!(rows[marked - 1].contains("[version]"), width == 100);
            assert_eq!(rows[marked].ends_with("report…"), width == 60);
        }
    }
    // Refresh can remove the chosen command and move /resume into its place.
    fs::remove_file(e.base.join(path)).unwrap();
    c.app
        .ctl
        .as_ref()
        .unwrap()
        .extensions
        .as_ref()
        .unwrap()
        .refresh();
    press(&mut c, KeyCode::Enter);
    assert_eq!(c.app.editor.text(), "/re");
    assert!(!c.app.resume && !c.app.quitting);
    press(&mut c, KeyCode::Esc);
    c.app.editor.take();
    c.quit().await;
}

#[tokio::test]
async fn slash_menu_checks_long_hints_and_wide_descriptions_before_and_after_fitting() {
    let e = env();
    let hint = "a".repeat(120);
    let wide = "界".repeat(50);
    put(
        &e.base,
        "project/.claude/skills/release/SKILL.md",
        &format!("---\nargument-hint: '[{hint}]'\ndescription: {wide}\n---\nRelease $0."),
    );
    let scanner = Arc::new(Scanner::empty());
    let mut l = with_skills(&e, Arc::new(FakeProvider::default()));
    l.deps.scanner = Some(scanner.clone());
    let mut c = chat_sized(l, 100, 30);
    c.type_str("/rel");
    c.draw().unwrap();
    for w in [100, 60] {
        let shown = || crate::slash::Menu::new(&c.app).lines(&c.app, w, 12)[1].to_string();
        let clipped = format!("{}…", "界".repeat((w - 13) / 2));
        assert_eq!(shown(), format!("❯ /release  {clipped}"));
        scanner.learn("CUT", &clipped);
        assert_eq!(shown(), "❯ /release  [redacted: CUT]");
    }
    scanner.learn("FULL", &wide);
    c.draw().unwrap();
    assert!(c.live_region().contains("[redacted: FULL]"));
    c.app.editor.take();
    c.quit().await;
}

#[tokio::test]
async fn an_exact_name_is_marked_even_below_a_longer_extension() {
    let e = env();
    put(
        &e.base,
        "project/.claude/commands/helpdesk.md",
        "Help with tickets.",
    );
    let mut c = chat_sized(with_skills(&e, Arc::new(FakeProvider::default())), 60, 14);
    c.type_str("/help");
    c.draw().unwrap();
    let screen = c.live_region();
    assert!(
        screen.contains("  /helpdesk") && screen.contains("❯ /help "),
        "{screen}"
    );
    press(&mut c, KeyCode::Enter);
    assert!(has(&c.committed(), "commands:"));
    c.quit().await;
}

#[tokio::test]
async fn slash_menu_scrolls_to_a_personal_command_and_submits_the_marked_name_once() {
    let e = env();
    for n in 0..25 {
        put(
            &e.base,
            &format!("home/.claude/commands/task{n:02}.md"),
            &format!("Do number {n}."),
        );
    }
    let fake = Arc::new(FakeProvider::new(vec![end("done")]));
    let mut c = chat_sized(with_skills(&e, fake.clone()), 60, 14);
    c.type_str("/");
    c.draw().unwrap();
    assert_eq!(c.height, 14);
    for i in 0..25 {
        let screen = c.live_region();
        let shown = screen.matches("/task").count();
        assert!(screen.contains(&format!("❯ /task{i:02}")), "{screen}");
        assert!(
            screen.contains(&format!("+{} more", 25 - shown)),
            "{screen}"
        );
        assert!(
            screen.contains("/quit") && screen.contains("/model"),
            "{screen}"
        );
        if i != 24 {
            press(&mut c, KeyCode::Down);
        }
    }
    c.term.backend_mut().resize(100, 45);
    c.draw().unwrap();
    let screen = c.live_region();
    assert!(
        screen.contains("❯ /task24") && !screen.contains("more, type to narrow"),
        "{screen}"
    );
    press(&mut c, KeyCode::Enter);
    c.idle().await;
    assert_eq!(c.height, crate::render::LIVE_HEIGHT);
    assert_eq!(prompts(&mut c), ["› /task24"]);
    assert_eq!(fake.requests().len(), 1);
    let messages = format!("{:?}", fake.requests()[0].messages);
    assert!(messages.contains("Do number 24."), "{messages}");
    assert!(!messages.contains("Do number 0."));
    c.quit().await;
}

#[tokio::test]
async fn a_moved_mark_holds_for_the_definition_that_was_on_the_screen() {
    let e = env();
    put(
        &e.base,
        "project/.claude/commands/review.md",
        "---\ndescription: The project's review.\n---\nFrom the project.",
    );
    put(&e.base, "project/.claude/commands/audit.md", "Audit it.");
    let fake = Arc::new(FakeProvider::new(vec![end("done")]));
    let mut c = chat_sized(with_skills(&e, fake.clone()), 100, 30);
    let enter = Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    c.type_str("/");
    press(&mut c, KeyCode::Down);
    assert!(row(&c.live_region(), "❯").contains("The project's review."));
    let shared = c.app.ctl.as_ref().unwrap().extensions.clone().unwrap();
    put(
        &e.base,
        "home/.claude/skills/review/SKILL.md",
        "---\ndescription: Another review.\n---\nFrom home.",
    );
    shared.refresh();
    let queued = std::time::Instant::now();
    c.on_event(enter.clone());
    assert_eq!(c.app.editor.text(), "/");
    c.draw().unwrap();
    assert!(row(&c.live_region(), "❯").contains("Another review."));
    // Read before that draw, though handled after it.
    c.on_event_at(enter.clone(), queued);
    assert_eq!(c.app.editor.text(), "/");
    // A change to another name takes nothing away from the mark.
    put(&e.base, "project/.claude/commands/audit2.md", "Audit more.");
    shared.refresh();
    c.on_event(enter);
    assert!(c.app.editor.is_empty());
    c.idle().await;
    let messages = format!("{:?}", fake.requests()[0].messages);
    assert!(messages.contains("From home."), "{messages}");
    c.quit().await;
}

#[test]
fn names_keep_their_room_before_descriptions_at_every_width() {
    let entry = |name: &str, reach| Entry {
        kind: Kind::Command,
        name: name.into(),
        description: "Check the build and say what is missing.".into(),
        tools: String::new(),
        source: format!("{name}.md"),
        scope: Some(Scope::User),
        state: State::On,
        reach: Some(reach),
    };
    let long = "review:every-link-in-the-docs";
    let view = View {
        entries: vec![
            entry("ship", Reach::Listed),
            entry("check", Reach::LeadOnly),
            entry(long, Reach::Listed),
        ],
        ..Default::default()
    };
    let short = View {
        entries: view.entries[..2].to_vec(),
        ..Default::default()
    };
    let shown = |view: &View, width| {
        let rows = Screen::default().lines(view, (width, 14), Style::new(), Path::new(""), None);
        let rows: Vec<_> = rows.iter().map(Line::to_string).collect();
        assert!(rows.iter().all(|r| words::width(r) <= usize::from(width)));
        rows.join("\n")
    };
    // The state, the kind and the spaces between take 28 cells.
    for width in 34..=120 {
        let rows = shown(&short, width);
        assert!(
            rows.contains("/ship ") && rows.contains("/check "),
            "{width}: {rows}"
        );
        let rows = shown(&view, width);
        let whole = rows.contains(&format!("/{long}  command"));
        assert_eq!(whole, width >= 58, "{width}: {rows}");
    }
    assert!(shown(&short, 60).contains("/check  command  Check the build"));
}

#[tokio::test]
async fn a_refresh_keeps_the_details_of_the_marked_entry() {
    let e = env();
    put(
        &e.base,
        "home/.claude/commands/standup.md",
        "Summarise yesterday.",
    );
    put(&e.base, "project/.claude/commands/check.md", "Check it.");
    for (cols, rows) in [(100, 30), (60, 30), (60, 14), (34, 14)] {
        let fake = Arc::new(FakeProvider::default());
        let mut c = chat_sized(with_skills(&e, fake), cols, rows);
        c.send("/extensions");
        // The list can grow, so compare what follows it.
        let details = |c: &mut Chat<TestBackend>| {
            let screen = c.live_region();
            screen[screen.rfind("Summarise yesterday.\n").unwrap()..].to_owned()
        };
        let before = details(&mut c);
        press(&mut c, KeyCode::Char('r'));
        assert_eq!(details(&mut c), before);
        let title = row(&c.live_region(), "Skills and commands");
        if cols >= 60 {
            assert!(
                title.ends_with("Read again: 0 skills and 2 commands on"),
                "{title}"
            );
        } else {
            assert!(title.ends_with("Read again"), "{title}");
        }
        press(&mut c, KeyCode::Down);
        assert!(!c.live_region().contains("Read again"));
        press(&mut c, KeyCode::Up);
        put(
            &e.base,
            "home/.claude/commands/standup.md",
            "Summarise today.",
        );
        press(&mut c, KeyCode::Char('r'));
        assert!(c.live_region().contains("\nSummarise today."));
        put(
            &e.base,
            "home/.claude/commands/standup.md",
            "Summarise yesterday.",
        );
        press(&mut c, KeyCode::Esc);
        c.quit().await;
    }
}
