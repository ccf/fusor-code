use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use fusor_agent::{FakeProvider, LiveEvent};
use fusor_protocol::ProviderId::{Anthropic, OpenAi, OpenRouter};
use fusor_protocol::{ModelRef, ProviderId};
use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use unicode_width::UnicodeWidthStr;

use crate::models::{PICKER_CAP, PICKER_FLOOR};
use crate::tests::{Env, TestRoles, chat_sized, end, env, go_to, launch, pick, rows};
use crate::{Chat, TuiLaunch};

#[test]
fn omitted_detail_rows_mark_the_last_word_end_once() {
    let rows = vec!["one two".into(), "three".into()];
    assert_eq!(super::limit_rows(rows, 1, 7), ["one…"]);
    let rows = vec!["one…".into(), "three".into()];
    assert_eq!(super::limit_rows(rows, 1, 9), ["one…"]);
}

const NO_KEY: (&str, &str, &str) = (
    "gpt-6.2-sol",
    "no key",
    "cannot run because no OpenAI API key was found. Add one with fusor setup",
);

fn model(provider: ProviderId, id: &str) -> ModelRef {
    ModelRef {
        provider,
        model: id.into(),
    }
}

fn luna() -> ModelRef {
    model(OpenAi, "gpt-6-luna")
}

/// Opus leads and Luna is the sidekick, with clients for all three providers.
fn started(e: &Env, lead: Arc<FakeProvider>, roles: TestRoles) -> TuiLaunch {
    let mut l = launch(e, lead, None);
    l.deps.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    l.providers.add_fake(l.deps.provider.clone());
    for id in [OpenAi, OpenRouter] {
        let fake = FakeProvider::new(vec![end("hello")]).with_id(id);
        l.providers.add_fake(Arc::new(fake));
    }
    l.stand_in = Some(luna());
    l.roles = Arc::new(roles);
    l
}

fn sized(e: &Env, width: u16, height: u16) -> Chat<TestBackend> {
    chat_sized(
        started(e, Arc::default(), TestRoles::default()),
        width,
        height,
    )
}

fn press(c: &mut Chat<TestBackend>, code: KeyCode) {
    c.on_event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    c.draw().unwrap();
}

/// Tab, or Shift+Tab, between the lead and the critic, over the scale between them.
fn across(c: &mut Chat<TestBackend>, code: KeyCode) {
    press(c, code);
    press(c, code);
}

fn shown(c: &mut Chat<TestBackend>) -> String {
    let live = c.live_region();
    let rows: Vec<_> = live.lines().map(str::trim_end).collect();
    rows.join("\n").trim_end().to_owned()
}

fn drawn(c: &Chat<TestBackend>, width: u16, height: u16) -> Vec<String> {
    let mut term = ratatui::Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| crate::render(&c.app, f)).unwrap();
    rows(term.backend().buffer())
}

fn squeezed(text: &str) -> String {
    text.split_whitespace().collect()
}

fn waiting(c: &Chat<TestBackend>) -> Option<String> {
    let ctl = c.app.ctl.as_ref().unwrap();
    ctl.waiting().map(|m| m.model)
}

fn critic(c: &Chat<TestBackend>) -> Option<String> {
    let ctl = c.app.ctl.as_ref().unwrap();
    ctl.critic_switch.model().map(|m| m.model)
}

fn confirm(c: &mut Chat<TestBackend>) {
    assert!(c.app.warning.is_some(), "{}", shown(c));
    c.app.pause();
    press(c, KeyCode::Enter);
    assert!(c.app.warning.is_none(), "{}", shown(c));
}

#[tokio::test]
async fn the_chat_board_separates_the_price_note_focus_and_picks_after_a_resize() {
    use crate::palette::Background::{Dark, Light, Unknown};

    let e = env();
    let mut c = sized(&e, 100, 14);
    c.send("/model");
    for (enabled, rgb, background, blue) in [
        (true, true, Dark, Color::Rgb(59, 157, 255)),
        (true, true, Light, Color::Rgb(0, 85, 170)),
        (true, true, Unknown, Color::Rgb(59, 157, 255)),
        (true, false, Unknown, Color::Blue),
        (false, false, Unknown, Color::Reset),
    ] {
        c.app.colour_enabled = enabled;
        c.app.true_colour = rgb;
        c.app.background = background;
        c.app.light_background = false;
        c.draw().unwrap();
        let buffer = c.term.backend().buffer();
        let text = rows(buffer);
        assert!(text[0].is_empty(), "{text:?}");
        assert_eq!(
            text[1],
            format!("{:<70}USD per million tokens, in/out", "Choose models")
        );
        assert!(buffer[(0, 1)].modifier.contains(Modifier::BOLD));
        assert!(!buffer[(70, 1)].modifier.contains(Modifier::BOLD));
        let y = text.iter().position(|l| l.starts_with("Lead")).unwrap() as u16;
        assert_eq!(buffer[(0, y)].fg, blue);
        assert!(buffer[(0, y)].modifier.contains(Modifier::BOLD));
        assert!(!buffer[(31, y)].modifier.contains(Modifier::BOLD));
        assert!(buffer[(3, y + 3)].modifier.contains(Modifier::BOLD));
        assert!(buffer[(34, y + 4)].modifier.contains(Modifier::BOLD));
        assert!(buffer[(67, y + 1)].modifier.contains(Modifier::BOLD));
        assert!(!buffer[(18, y + 3)].modifier.contains(Modifier::BOLD));
        assert!(!buffer[(3, y + 1)].modifier.contains(Modifier::BOLD));
    }
    c.app.colour_enabled = true;
    press(&mut c, KeyCode::Tab);
    press(&mut c, KeyCode::Up);
    c.term.backend_mut().resize(60, 14);
    c.draw().unwrap();
    let buffer = c.term.backend().buffer();
    let text = rows(buffer);
    assert!(text[0].is_empty(), "{text:?}");
    assert_eq!(
        text[1],
        "Choose models                 USD per million tokens, in/out"
    );
    let y = text.iter().position(|l| l == "Sidekick").unwrap() as u16;
    assert_eq!(buffer[(0, y)].fg, Color::Blue);
    assert!(!buffer[(3, y + 3)].modifier.contains(Modifier::BOLD));
    assert!(buffer[(3, y + 4)].modifier.contains(Modifier::BOLD));
    assert_eq!(text[usize::from(y + 2)], "   GPT-6.1 Terra  $1/$5");
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn chat_board_checks_whole_names_and_the_text_joined_across_prices() {
    let e = env();
    let mut c = sized(&e, 100, 14);
    c.send("/model");
    let secret = "私の長いモデル名-abcdefghijklmnopqrstuv";
    c.app.ctl.as_mut().unwrap().model = model(Anthropic, secret);
    let scanner = fusor_secrets::Scanner::empty();
    scanner.learn("NAME", secret);
    scanner.learn("JOINED", "GPT-6.1 Terra  $1/$5");
    c.app.scanner = Some(Arc::new(scanner));
    let screen = drawn(&c, 100, 14).join("\n");
    assert!(!screen.contains('私'), "{screen}");
    assert!(screen.contains("[redacted: NAME]"), "{screen}");
    assert!(!screen.contains("GPT-6.1 Terra  $1/$5"), "{screen}");
    assert!(screen.contains("[redacted: JOINED]"), "{screen}");
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn one_cell_for_the_name_marks_a_model_too_narrow_to_show() {
    let e = env();
    let mut c = sized(&e, 80, 30);
    c.send("/model");
    let lines = drawn(&c, 4, 14);
    assert!(lines.iter().any(|row| row == "❯✓ …"), "{lines:?}");
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn three_columns_fit_at_96_and_at_80() {
    let e = env();
    let mut c = sized(&e, 96, 40);
    c.send("/model critic");
    pick(&mut c, "GPT-6.3 Astra");
    assert_eq!(
        shown(&mut c),
        "
Choose models                                                     USD per million tokens, in/out
Enter uses your picks in this chat. /model save keeps them for new chats.

Lead                           Sidekick                       Critic
   Fable 5.2      $8/$40          Sonnet 5.5     $2/$10          None
   GPT-6.3 Astra  $8/$40          GPT-6.1 Terra  $1/$5           Auto
 ✓ Opus 5.5       $4/$20          Haiku 5.5      $0.10/$0.50     Fable 5.2      $8/$40
   GPT-6.2 Sol    $2/$10        ✓ GPT-6 Luna     $0.10/$0.50  ❯✓ GPT-6.3 Astra  $8/$40
                                  None                           Opus 5.5       lead
                                                                 GPT-6.2 Sol    $2/$10

Effort   low ───── [medium] ───── high
Uses     OpenAI, your API key · openai:gpt-6.3-astra · new destination

↑↓ move · ←→ column · Tab next · Space pick · Enter use · Esc cancel"
    );
    press(&mut c, KeyCode::Esc);
    c.quit().await;

    let mut c = sized(&e, 80, 40);
    c.send("/model");
    assert_eq!(
        shown(&mut c),
        "
Choose models                                     USD per million tokens, in/out
Enter: this chat. /model save: new chats. Type /model NAME for others.

Lead                          Sidekick                 Critic
   Fable 5.2      $8/$40         Sonnet 5.5             ✓ None
   GPT-6.3 Astra  $8/$40         GPT-6.1 Terra            Auto
❯✓ Opus 5.5       $4/$20         Haiku 5.5                Fable 5.2
   GPT-6.2 Sol    $2/$10       ✓ GPT-6 Luna               GPT-6.3 Astra
                                 None                     Opus 5.5
                                                          GPT-6.2 Sol

Effort   low ───── [medium] ───── high
Uses     Anthropic, your API key · anthropic:claude-opus-5-5

↑↓ move · ←→ column · Tab next · Space pick · Enter use · Esc cancel"
    );
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn under_66_columns_one_column_shows_with_the_other_two_picks() {
    let e = env();
    let mut c = sized(&e, 60, 40);
    c.send("/model");
    assert_eq!(
        shown(&mut c),
        "
Choose models                 USD per million tokens, in/out
Enter: this chat. /model save: new chats.

Lead
   Fable 5.2      $8/$40
   GPT-6.3 Astra  $8/$40
❯✓ Opus 5.5       $4/$20
   GPT-6.2 Sol    $2/$10
Sidekick GPT-6 Luna · Critic None · Tab opens them

Effort   low ───── [medium] ───── high
Uses     Anthropic, your API key · anthropic:claude-opus-5-5

↑↓ move · Tab next · Space pick · Enter use · Esc cancel"
    );
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

/// Every row of every column at every size, with each kind of long name in use.
#[tokio::test]
async fn every_width_and_height_keeps_the_focused_name_and_the_keys() {
    let e = env();
    let long = model(OpenRouter, &format!("someone/{}", "long-".repeat(12)));
    for outside in [false, true] {
        let roles = TestRoles {
            missing: vec![NO_KEY],
            ..Default::default()
        };
        let mut l = started(&e, Arc::default(), roles);
        if outside {
            let price = l.deps.prices.models["claude-opus-5-5"].clone();
            l.deps.prices.models.insert(long.to_string(), price);
            l.cfg.model = long.clone();
            l.stand_in = Some(long.clone());
        }
        let mut c = chat_sized(l, 100, 40);
        c.send("/model critic auto");
        confirm(&mut c);
        c.send("/model");
        let ctl = c.app.ctl.as_ref().unwrap();
        for role in super::Role::ALL {
            let mut board = super::Board::open(role);
            let columns = crate::models::columns(ctl, &board, None);
            let scale = crate::effort::scale(ctl, true);
            for row in &columns[role as usize].rows {
                board.cursors[role as usize] = Some(row.choice.clone());
                for width in 24..=100u16 {
                    for height in PICKER_FLOOR..=PICKER_CAP {
                        let (w, h) = (usize::from(width.min(96)), usize::from(height));
                        let lines =
                            board.lines(&columns, &scale, vec![], (w, h), Default::default(), None);
                        let lines: Vec<_> = lines.iter().map(ToString::to_string).collect();
                        let case = format!("{role:?} {} {width}x{height}", row.name);
                        assert!(lines.len() <= h, "{case} {lines:#?}");
                        assert!(lines.iter().all(|l| l.width() <= w), "{case} {lines:#?}");
                        // The row itself, up to the next column's marks.
                        let focused = lines.iter().find_map(|l| Some(l.split_once('❯')?.1));
                        let focused = focused.unwrap_or_else(|| panic!("{case} {lines:#?}"));
                        let whole = focused.contains(&row.name);
                        let screen = squeezed(&lines.join(""));
                        assert!(
                            whole || screen.contains(&squeezed(&row.name)),
                            "{case} {lines:#?}"
                        );
                        // A price is on screen whole, in the row or in the detail.
                        if row.usable && row.reason.is_empty() && !row.price.is_empty() {
                            // Only an id of 70 letters leaves it no room in a narrow window.
                            let price = lines.join(" ").contains(&row.price)
                                || outside && width < 40 && lines.join("").contains('…');
                            assert!(price, "{case} {lines:#?}");
                        }
                        if row.name == "GPT-6.2 Sol" && role != super::Role::Sidekick {
                            assert!(screen.contains("OpenAIAPIkey"), "{case} {lines:#?}");
                            assert!(screen.contains("fusorsetup"), "{case} {lines:#?}");
                        }
                        let keys = lines.last().unwrap();
                        assert!(keys.contains("Esc"), "{case} {lines:#?}");
                        assert_eq!(keys.contains("Space"), row.usable, "{case} {lines:#?}");
                    }
                }
            }
        }
        press(&mut c, KeyCode::Esc);
        c.quit().await;
    }
}

#[tokio::test]
async fn a_short_window_drops_blank_rows_then_the_subtitle_then_scrolls() {
    let e = env();
    let mut c = sized(&e, 96, 40);
    c.send("/model critic");
    let blank = |rows: &[String]| rows.iter().filter(|r| r.is_empty()).count();
    let subtitle =
        |rows: &[String]| rows[usize::from(rows[0].is_empty()) + 1].starts_with("Enter uses");
    let tall = drawn(&c, 96, 14);
    assert!(subtitle(&tall) && blank(&tall) >= 2);
    let low = drawn(&c, 96, 12);
    assert!(subtitle(&low), "{low:#?}");
    let lowest = drawn(&c, 96, 11);
    assert!(!subtitle(&lowest) && blank(&lowest) == 0, "{lowest:#?}");
    // Every row still shows there, so nothing says it scrolls.
    assert!(lowest[7].contains("GPT-6.2 Sol"), "{lowest:#?}");
    let short = drawn(&c, 96, 10);
    assert!(short[0].ends_with("1-5 of 6"), "{short:#?}");
    // The mark of a column that scrolls stays in sight.
    go_to(&mut c, "GPT-6.2 Sol");
    let short = drawn(&c, 96, 8);
    assert!(short[0].ends_with("4-6 of 6"), "{short:#?}");
    assert!(short.iter().any(|r| r.contains("✓ GPT-6 Luna")));
    assert!(short.iter().any(|r| r.contains("✓ Opus 5.5")));
    // The scale stays until the reason under it would be cut.
    for (height, scaled) in [(8, true), (6, true), (5, false)] {
        let rows = drawn(&c, 96, height).join("\n");
        assert_eq!(rows.contains("[medium]"), scaled, "{height}: {rows}");
        assert!(rows.contains("OpenAI, your API key"), "{height}: {rows}");
    }
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn marks_do_not_need_colour_and_a_dim_row_is_dim() {
    let e = env();
    let roles = TestRoles {
        missing: vec![NO_KEY],
        ..Default::default()
    };
    let mut c = chat_sized(started(&e, Arc::default(), roles), 96, 40);
    c.send("/model");
    let top = c.term.get_frame().area().y;
    let at = |c: &Chat<TestBackend>, x, y| c.term.backend().buffer()[(x, top + y)].clone();
    c.app.colour_enabled = true;
    c.app.true_colour = false;
    c.draw().unwrap();
    assert_eq!(at(&c, 0, 7).symbol(), "❯");
    assert_eq!(at(&c, 0, 7).fg, Color::Blue);
    assert!(at(&c, 0, 4).modifier.contains(Modifier::BOLD));
    assert!(!at(&c, 3, 7).modifier.contains(Modifier::DIM));
    // Sol has no key.
    assert!(at(&c, 3, 8).modifier.contains(Modifier::DIM));
    assert!(!at(&c, 34, 9).modifier.contains(Modifier::DIM));
    assert!(!at(&c, 34, 5).modifier.contains(Modifier::DIM));
    assert!(!at(&c, 34, 8).modifier.contains(Modifier::DIM));
    c.app.colour_enabled = false;
    c.draw().unwrap();
    assert_eq!(at(&c, 0, 7).symbol(), "❯");
    assert_eq!(at(&c, 0, 7).fg, Color::Reset);
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn moving_the_cursor_changes_nothing_and_sends_nothing() {
    let e = env();
    let fake: Arc<FakeProvider> = Arc::default();
    let mut c = chat_sized(started(&e, fake.clone(), TestRoles::default()), 96, 40);
    c.draw().unwrap();
    let before = c.committed();
    c.send("/model");
    let marks = |c: &mut Chat<TestBackend>| -> Vec<String> {
        let rows = shown(c);
        let marked = rows.lines().filter(|r| r.contains('✓'));
        marked.map(|r| r.replace('❯', " ")).collect()
    };
    let first = marks(&mut c);
    let back = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    for _ in 0..3 {
        for code in [KeyCode::Down, KeyCode::Up, KeyCode::Down, KeyCode::Down] {
            press(&mut c, code);
            assert_eq!(marks(&mut c), first);
        }
        press(&mut c, KeyCode::Tab);
    }
    // The fourth stop is the scale.
    press(&mut c, KeyCode::Tab);
    for (code, focus) in [
        (KeyCode::Left, super::Role::Lead.into()),
        (KeyCode::Right, super::Role::Sidekick.into()),
        (KeyCode::Right, super::Role::Critic.into()),
        (KeyCode::Right, super::Role::Critic.into()),
        (KeyCode::Tab, super::Focus::Effort),
        (KeyCode::Tab, super::Role::Lead.into()),
    ] {
        press(&mut c, code);
        assert_eq!(c.app.picker.as_ref().unwrap().focus(), focus);
    }
    c.on_event(Event::Key(back));
    let focus = c.app.picker.as_ref().unwrap().focus();
    assert_eq!(focus, super::Focus::Effort);
    c.on_event(Event::Key(back));
    assert_eq!(
        c.app.picker.as_ref().unwrap().focus(),
        super::Role::Critic.into()
    );
    // Each column kept its own cursor. Enter over a row that was only visited picks nothing.
    across(&mut c, KeyCode::Tab);
    assert!(shown(&mut c).contains("❯  GPT-6.2 Sol"));
    press(&mut c, KeyCode::Enter);
    let said = "Nothing is picked yet. Space picks GPT-6.2 Sol, then Enter uses it.";
    assert!(shown(&mut c).contains(said));
    assert_eq!(c.app.status.mode, fusor_policy::PermissionMode::Default);
    press(&mut c, KeyCode::Esc);
    assert!(c.app.picker.is_none() && c.app.warning.is_none());
    assert!(waiting(&c).is_none() && critic(&c).is_none());
    assert_eq!(c.committed(), before);
    assert!(fake.requests().is_empty());
    c.quit().await;
}

#[tokio::test]
async fn enter_applies_only_the_roles_that_changed() {
    let e = env();
    // The lead alone, inside its destination: at once.
    let mut c = sized(&e, 96, 40);
    c.send("/model");
    pick(&mut c, "Fable 5.2");
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none() && c.app.warning.is_none());
    assert_eq!(waiting(&c).as_deref(), Some("claude-fable-5-2"));
    assert_eq!(critic(&c), None);
    assert!(!c.committed().join("\n").contains("Critic "));
    // The critic alone leaves the change that waits.
    c.send("/model critic");
    pick(&mut c, "GPT-6.3 Astra");
    press(&mut c, KeyCode::Enter);
    let question = shown(&mut c);
    assert!(question.starts_with("Change the critic to GPT-6.3 Astra?"));
    assert!(!question.contains("Change the lead"));
    confirm(&mut c);
    assert_eq!(critic(&c).as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(waiting(&c).as_deref(), Some("claude-fable-5-2"));
    // A pick put back is no change.
    c.send("/model critic");
    let before = c.committed();
    pick(&mut c, "None");
    pick(&mut c, "GPT-6.3 Astra");
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none() && c.app.warning.is_none());
    assert_eq!(c.committed(), before);
    // Picking the model in use cancels the change that waits.
    c.send("/model");
    assert!(shown(&mut c).contains("❯✓ Fable 5.2"));
    pick(&mut c, "Opus 5.5");
    press(&mut c, KeyCode::Enter);
    assert_eq!(waiting(&c), None);
    let said = squeezed(&c.committed().join(""));
    assert!(said.contains("thechangetoanthropic:claude-fable-5-2iscancelled"));
    c.quit().await;
}

#[tokio::test]
async fn one_answer_covers_a_lead_and_a_critic() {
    for accept in [false, true] {
        let e = env();
        let mut c = sized(&e, 96, 40);
        c.send("/model");
        pick(&mut c, "GPT-6.3 Astra");
        press(&mut c, KeyCode::Right);
        press(&mut c, KeyCode::Right);
        pick(&mut c, "Fable 5.2");
        press(&mut c, KeyCode::Enter);
        let question = shown(&mut c);
        // The critic stays at the lead's destination, and is named all the same.
        assert!(question.contains("Change the lead to GPT-6.3 Astra?"));
        assert!(question.contains("Change the critic to Fable 5.2?"));
        assert!(waiting(&c).is_none() && critic(&c).is_none());
        if accept {
            confirm(&mut c);
            assert!(c.app.picker.is_none());
            assert_eq!(waiting(&c).as_deref(), Some("gpt-6.3-astra"));
            assert_eq!(critic(&c).as_deref(), Some("claude-fable-5-2"));
        } else {
            press(&mut c, KeyCode::Esc);
            // Back to the same picks.
            let screen = shown(&mut c);
            assert!(screen.contains("✓ GPT-6.3 Astra") && screen.contains("❯✓ Fable 5.2"));
            c.app.pause();
            press(&mut c, KeyCode::Esc);
            assert!(waiting(&c).is_none() && critic(&c).is_none());
        }
        c.quit().await;
    }
}

#[tokio::test]
async fn a_question_that_turns_the_critic_off_says_so_before_it_can_be_answered() {
    let e = env();
    let mut answered = 0;
    for height in 10..=16 {
        let mut c = sized(&e, 60, height);
        c.send("/model critic fable");
        assert_eq!(critic(&c).as_deref(), Some("claude-fable-5-2"));
        c.send("/model critic");
        pick(&mut c, "None");
        across(&mut c, KeyCode::Tab);
        pick(&mut c, "GPT-6.3 Astra");
        press(&mut c, KeyCode::Enter);
        c.app.pause();
        c.draw().unwrap();
        let question = squeezed(&shown(&mut c));
        let seen = question.contains("Turnthecriticoff?")
            && question.contains("ChangetheleadtoGPT-6.3Astra?")
            && question.contains("SenttoOpenAI");
        press(&mut c, KeyCode::Enter);
        assert_eq!(critic(&c).is_none(), seen, "{height}: {question}");
        assert_eq!(waiting(&c).is_some(), seen, "{height}");
        answered += u32::from(seen);
        press(&mut c, KeyCode::Esc);
        c.quit().await;
    }
    assert!(answered > 0);
}

#[tokio::test]
async fn the_critic_column_dims_the_lead_in_use_and_the_lead_picked() {
    let e = env();
    let mut c = sized(&e, 96, 40);
    c.send("/model critic");
    go_to(&mut c, "Opus 5.5       lead");
    let screen = shown(&mut c);
    let why = "Opus 5.5 is the lead, and a model cannot review its own work.";
    assert!(screen.contains(why), "{screen}");
    assert!(!screen.contains("Space"), "{screen}");
    pick(&mut c, "GPT-6.3 Astra");
    across(&mut c, KeyCode::Tab);
    pick(&mut c, "GPT-6.3 Astra");
    // The pick for the critic lapses, and its mark goes back to what stays in effect.
    let screen = shown(&mut c);
    assert!(screen.contains("✓ None"), "{screen}");
    across(&mut c, KeyCode::BackTab);
    go_to(&mut c, "GPT-6.3 Astra  lead");
    let why = "GPT-6.3 Astra is your pick for the lead, and a model cannot review its own work.";
    let screen = shown(&mut c);
    assert!(screen.contains(why), "{screen}");
    // Opus still leads until the change.
    go_to(&mut c, "Opus 5.5       lead");
    // Auto leaves both out.
    go_to(&mut c, "Auto");
    assert!(shown(&mut c).contains("Picks Fable 5.2 now · Anthropic, your API key"));
    press(&mut c, KeyCode::Esc);

    // A change that waits is named as one.
    c.send("/model fable");
    c.send("/model critic");
    go_to(&mut c, "Fable 5.2      lead");
    assert!(shown(&mut c).contains("Fable 5.2 becomes the lead from the next request, and"));
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn a_lead_that_is_the_critic_turns_it_off_and_the_screen_says_so_first() {
    let e = env();
    let mut c = sized(&e, 96, 40);
    c.send("/model critic astra");
    confirm(&mut c);
    c.send("/model");
    go_to(&mut c, "GPT-6.3 Astra");
    let screen = shown(&mut c);
    assert!(
        squeezed(&screen).contains("yourcriticturnsoffwhenitleads"),
        "{screen}"
    );
    pick(&mut c, "GPT-6.3 Astra");
    assert!(shown(&mut c).contains("✓ None"));
    press(&mut c, KeyCode::Enter);
    let question = shown(&mut c);
    let off = "Critic     turns off then, as a model cannot review its own work";
    assert!(question.contains(off), "{question}");
    assert!(!question.contains("Turn the critic off?"), "{question}");
    confirm(&mut c);
    // It turns off when the lead changes, and not before.
    assert_eq!(critic(&c).as_deref(), Some("gpt-6.3-astra"));
    c.quit().await;
}

#[tokio::test]
async fn the_sidekick_column_marks_the_one_in_use_and_offers_the_others() {
    let e = env();
    let roles = TestRoles {
        missing: vec![("gpt-6.1-terra", "not on plan", "is absent from your plan")],
        ..Default::default()
    };
    let mut c = chat_sized(started(&e, Arc::default(), roles), 96, 40);
    c.send("/model sidekick");
    assert!(shown(&mut c).contains("❯✓ GPT-6 Luna"));
    for (name, detail) in [
        (
            "Sonnet 5.5",
            "Uses     Anthropic, your API key · anthropic:claude-sonnet-5-5 · new destination",
        ),
        (
            "GPT-6 Luna",
            "Uses     OpenAI, your API key · openai:gpt-6-luna",
        ),
    ] {
        pick(&mut c, name);
        let screen = shown(&mut c);
        assert!(screen.contains(&format!("❯✓ {name}")), "{screen}");
        assert!(screen.contains(&format!("\n{detail}\n")), "{screen}");
        assert!(screen.contains("Space pick"), "{screen}");
    }
    go_to(&mut c, "GPT-6.1 Terra");
    let screen = shown(&mut c);
    assert!(
        screen.contains("not on plan")
            && screen.contains("GPT-6.1 Terra is absent from your plan."),
        "{screen}"
    );
    press(&mut c, KeyCode::Char(' '));
    assert_eq!(shown(&mut c), screen);
    pick(&mut c, "None");
    let screen = shown(&mut c);
    let alone = "The lead does the work itself. New tasks are refused until you pick a sidekick.";
    assert!(
        screen.contains("❯✓ None") && screen.contains(alone),
        "{screen}"
    );
    press(&mut c, KeyCode::Esc);
    // Managed policy alone keeps it.
    const STAYS: &str = "This chat keeps GPT-6 Luna: managed policy sets it for this session.";
    c.app.ctl.as_mut().unwrap().fixed.sidekick = Some("managed policy".into());
    c.send("/model sidekick");
    for name in ["Sonnet 5.5", "GPT-6 Luna", "None"] {
        go_to(&mut c, name);
        let screen = shown(&mut c);
        assert!(screen.contains(STAYS), "{screen}");
        assert!(screen.ends_with("↑↓ move · ←→ column · Tab next · Esc cancel"));
        for code in [KeyCode::Char(' '), KeyCode::Enter] {
            press(&mut c, code);
            assert_eq!(shown(&mut c), screen);
        }
    }
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn a_chat_without_a_sidekick_marks_none_and_gives_the_reason() {
    let e = env();
    let mut l = started(&e, Arc::default(), TestRoles::default());
    l.stand_in = None;
    l.delegation_off = Some("--no-delegate".into());
    let mut c = chat_sized(l, 96, 40);
    c.send("/model sidekick");
    let screen = shown(&mut c);
    assert!(screen.contains("❯✓ None"), "{screen}");
    let why = "This chat started without a sidekick and cannot add one. Delegation is off: \
               --no-delegate.";
    assert!(screen.contains(why), "{screen}");
    press(&mut c, KeyCode::Esc);
    c.send("/model sidekick haiku");
    let refused = format!("sidekick not changed: {why}");
    assert_eq!(c.app.notice, Some(refused));
    c.quit().await;
}

#[tokio::test]
async fn a_model_outside_its_column_keeps_a_row_while_in_use() {
    let e = env();
    let mut l = started(&e, Arc::default(), TestRoles::default());
    // One in a personal price file, and an earlier version.
    let price = l.deps.prices.models["claude-opus-5-5"].clone();
    for id in ["claude-own", "claude-other"] {
        l.deps.prices.models.insert(id.into(), price.clone());
    }
    l.cfg.model = model(Anthropic, "claude-own");
    l.stand_in = Some(model(Anthropic, "claude-opus-5-5"));
    let mut c = chat_sized(l, 96, 40);
    c.send("/model");
    let screen = shown(&mut c);
    let first = screen.lines().nth(5).unwrap();
    assert!(first.starts_with("❯✓ claude-own     $4/$20"), "{screen}");
    assert!(first.contains("✓ Opus 5.5       $4/$20"), "{screen}");
    assert!(!screen.contains("claude-other"), "{screen}");
    // Moving on picks from the list. The one in use still has its row.
    pick(&mut c, "Fable 5.2");
    assert!(shown(&mut c).contains("   claude-own "));
    press(&mut c, KeyCode::Esc);
    // The other can still be typed, and has a row while it waits.
    c.send("/model claude-other");
    assert_eq!(waiting(&c).as_deref(), Some("claude-other"));
    c.send("/model");
    let screen = shown(&mut c);
    assert!(screen.contains("❯✓ claude-other") && screen.contains("   claude-own"));
    assert!(screen.contains("waits for the next request"), "{screen}");
    // It takes effect under the open screen, and the row of the one it replaced goes.
    c.on_live(LiveEvent::ModelSwitched {
        from: model(Anthropic, "claude-own"),
        to: model(Anthropic, "claude-other"),
        undone: None,
    });
    c.draw().unwrap();
    let screen = shown(&mut c);
    assert!(!screen.contains("claude-own"), "{screen}");
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn a_row_uses_the_route_in_use_or_the_first_that_works() {
    let e = env();
    let roles = TestRoles {
        missing: vec![("claude-opus-5-5", "no key", "cannot run")],
        ..Default::default()
    };
    let mut l = started(&e, Arc::default(), roles);
    l.cfg.model = model(Anthropic, "claude-fable-5-2");
    let mut c = chat_sized(l, 96, 40);
    c.send("/model");
    go_to(&mut c, "Opus 5.5");
    let routed = "Uses     Anthropic through OpenRouter, your API key · openrouter:anthropic/claude-opus-5.5";
    assert!(shown(&mut c).contains(routed), "{}", shown(&mut c));
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn an_approval_takes_the_keys_and_the_draft_returns() {
    let e = env();
    let mut c = sized(&e, 96, 40);
    c.send("/model");
    pick(&mut c, "Fable 5.2");
    let before = shown(&mut c);
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    c.app.on_request(
        fusor_agent::ApprovalRequest {
            details: Default::default(),
            tool: "Bash".into(),
            input: serde_json::json!({"command": "ls"}),
            cwd: "/repo".into(),
            reason: "check".into(),
            asker: fusor_agent::Asker::Lead,
            class: fusor_protocol::AskClass::Person,
        },
        tx,
    );
    c.app.pause();
    c.draw().unwrap();
    let asked = shown(&mut c);
    assert!(
        asked.contains("▌ The lead wants to run a command") && !asked.contains("Choose models")
    );
    press(&mut c, KeyCode::Char('y'));
    assert_eq!(rx.try_recv().unwrap().answer, fusor_agent::Answer::Yes);
    assert_eq!(shown(&mut c), before);
    assert!(waiting(&c).is_none());
    press(&mut c, KeyCode::Enter);
    assert_eq!(waiting(&c).as_deref(), Some("claude-fable-5-2"));
    c.quit().await;
}

#[tokio::test]
async fn a_plan_question_takes_the_keys_and_the_draft_returns() {
    use fusor_protocol::{journal::PlanCause::PlanLimit, task::TaskId};
    for (key, asked_still) in [(KeyCode::Char('n'), false), (KeyCode::Up, true)] {
        let e = env();
        let mut c = sized(&e, 96, 40);
        c.send("/model");
        pick(&mut c, "Fable 5.2");
        let before = shown(&mut c);
        c.app.on_plan_stops(fusor_supervisor::PlanStops {
            seq: 1,
            stops: vec![(TaskId(1), PlanLimit)],
            ..Default::default()
        });
        c.draw().unwrap();
        let asked = shown(&mut c);
        assert!(asked.contains("ChatGPT plan limit reached."), "{asked}");
        assert!(asked.contains("[n]ot now") && !asked.contains("Choose models"));
        // A key that was on its way to the screen answers nothing.
        press(&mut c, KeyCode::Enter);
        assert_eq!(shown(&mut c), asked);
        c.app.pause();
        press(&mut c, key);
        assert_eq!(shown(&mut c), before);
        assert!(waiting(&c).is_none() && c.app.editor.is_empty());
        press(&mut c, KeyCode::Esc);
        let chat = shown(&mut c);
        assert_eq!(chat.contains("[n]ot now"), asked_still, "{chat}");
        c.quit().await;
    }
}

#[tokio::test]
async fn a_held_enter_neither_answers_as_the_screen_opens_nor_sends_a_draft_after_it() {
    let e = env();
    let fake: Arc<FakeProvider> = Arc::default();
    let mut c = chat_sized(started(&e, fake.clone(), TestRoles::default()), 96, 40);
    c.send("/model");
    for _ in 0..2 {
        press(&mut c, KeyCode::Enter);
        assert!(c.app.picker.is_some());
    }
    pick(&mut c, "Fable 5.2");
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    c.app.editor.set("draft");
    press(&mut c, KeyCode::Enter);
    assert_eq!(c.app.editor.text(), "draft");
    assert!(fake.requests().is_empty() && !c.app.busy);
    c.on_event(Event::Key(KeyEvent::new(
        KeyCode::Char('u'),
        KeyModifiers::CONTROL,
    )));
    c.quit().await;
}

#[tokio::test]
async fn a_window_too_short_for_the_screen_names_what_to_type() {
    let e = env();
    for (command, said) in [
        ("/model", "Use /model NAME."),
        ("/model critic", "Use /model critic NAME."),
        ("/model sidekick", "Use /model sidekick NAME."),
        ("/effort", "Use /effort low, medium or high."),
    ] {
        let mut c = sized(&e, 100, 9);
        c.send(command);
        assert!(c.app.picker.is_none());
        assert!(c.screen().contains(said), "{}", c.screen());
        c.quit().await;
        // The same when the window shrinks under it.
        let mut c = sized(&e, 100, 30);
        c.send(command);
        c.app.set_rows(9);
        c.draw().unwrap();
        assert!(c.app.picker.is_none());
        assert!(c.committed().join("\n").contains(said));
        c.quit().await;
    }
}

fn chosen(c: &Chat<TestBackend>) -> Option<String> {
    c.app.ctl.as_ref().unwrap().critic_choice.clone()
}

/// The lead changes under the chat, as when a waiting change takes effect.
fn leads_now(c: &mut Chat<TestBackend>, from: ModelRef, to: ModelRef) {
    c.on_live(LiveEvent::ModelSwitched {
        from,
        to,
        undone: None,
    });
    c.draw().unwrap();
}

#[tokio::test]
async fn the_auto_row_names_the_critic_in_use_after_the_lead_changes() {
    let e = env();
    let mut c = sized(&e, 96, 40);
    c.send("/model critic auto");
    confirm(&mut c);
    assert_eq!(critic(&c).as_deref(), Some("gpt-6.3-astra"));
    c.send("/model critic");
    let screen = shown(&mut c);
    assert!(screen.contains("❯✓ Auto (GPT-6.3 Astra)"), "{screen}");
    let chose = "Auto chose GPT-6.3 Astra · OpenAI, your API key";
    assert!(screen.lines().any(|l| l == chose), "{screen}");
    // With nothing else to choose, picking it again is no change.
    let before = c.committed();
    pick(&mut c, "Auto");
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none() && c.app.warning.is_none());
    assert_eq!(c.committed(), before);

    // A lead that is only picked does not choose again, and Enter leaves the critic.
    c.send("/model");
    pick(&mut c, "GPT-6.2 Sol");
    across(&mut c, KeyCode::BackTab);
    let screen = shown(&mut c);
    assert!(screen.contains("❯✓ Auto (GPT-6.3 Astra)"), "{screen}");
    assert!(screen.contains(chose), "{screen}");
    press(&mut c, KeyCode::Enter);
    let question = shown(&mut c);
    assert!(question.contains("Change the lead to GPT-6.2 Sol?"));
    assert!(!question.contains("Change the critic"), "{question}");
    confirm(&mut c);
    assert_eq!(critic(&c).as_deref(), Some("gpt-6.3-astra"));
    let opus = model(Anthropic, "claude-opus-5-5");
    leads_now(&mut c, opus, model(OpenAi, "gpt-6.2-sol"));

    // The test's rules now choose Fable, once Astra cannot run.
    c.app.ctl.as_mut().unwrap().roles = Arc::new(TestRoles {
        missing: vec![("gpt-6.3-astra", "no key", "cannot run")],
        ..Default::default()
    });
    c.send("/model critic");
    let screen = shown(&mut c);
    assert!(screen.contains("❯✓ Auto (GPT-6.3 Astra)"), "{screen}");
    assert!(screen.contains(chose), "{screen}");
    assert!(
        squeezed(&screen).contains("pickAutoagainforFable5.2·Anthropic,yourAPIkey·newdestination"),
        "{screen}"
    );
    pick(&mut c, "Auto");
    let screen = shown(&mut c);
    assert!(screen.contains("❯✓ Auto (Fable 5.2)"), "{screen}");
    assert!(screen.contains("Picks Fable 5.2 now · Anthropic, your API key · new destination"));
    press(&mut c, KeyCode::Enter);
    let question = shown(&mut c);
    assert!(
        question.starts_with("Change the critic to Fable 5.2?"),
        "{question}"
    );
    confirm(&mut c);
    assert_eq!(critic(&c).as_deref(), Some("claude-fable-5-2"));
    assert_eq!(chosen(&c).as_deref(), Some("auto"));
    c.quit().await;
}

#[tokio::test]
async fn an_auto_critic_that_cannot_be_chosen_again_is_still_named() {
    let e = env();
    let mut c = sized(&e, 60, 40);
    c.send("/model critic auto");
    confirm(&mut c);
    c.app.ctl.as_mut().unwrap().roles = Arc::new(TestRoles {
        missing: vec![
            ("gpt-6.3-astra", "no key", "cannot run"),
            ("claude-fable-5-2", "no key", "cannot run"),
        ],
        ..Default::default()
    });
    c.send("/model critic");
    let screen = shown(&mut c);
    assert!(screen.contains("❯✓ Auto (GPT-6.3 Astra)"), "{screen}");
    assert!(screen.contains("Auto chose GPT-6.3 Astra · OpenAI, your API key"));
    assert!(!screen.contains("Space"), "{screen}");
    // The line under one column names it too.
    across(&mut c, KeyCode::Tab);
    assert!(shown(&mut c).contains("Critic Auto (GPT-6.3 Astra)"));
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn none_turns_off_a_critic_that_has_stopped() {
    let e = env();
    std::fs::remove_dir(e.root.join(".git")).unwrap();
    let lead = Arc::new(FakeProvider::new(vec![end("hello")]));
    let mut l = started(&e, lead, TestRoles::default());
    let limited = FakeProvider::new(vec![crate::tests::limit()]);
    let limited = limited.with_id(OpenAi).on_plan();
    crate::tests::with_critic(&e, &mut l, Arc::new(limited));
    let mut c = chat_sized(l, 96, 40);
    c.send("go");
    c.idle().await;
    let switch = c.app.ctl.as_ref().unwrap().critic_switch.clone();
    assert_eq!(switch.stopped(), Some("plan limit reached"));
    c.send("/model critic");
    let screen = shown(&mut c);
    assert!(screen.contains("❯✓ None"), "{screen}");
    assert!(
        squeezed(&screen).contains("GPT-6.3Astrahasstopped.PickNonetoremoveit."),
        "{screen}"
    );
    go_to(&mut c, "GPT-6.3 Astra");
    let screen = shown(&mut c);
    assert!(
        screen.contains("your critic, stopped: plan limit reached"),
        "{screen}"
    );
    // Only a pick turns it off.
    go_to(&mut c, "None");
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none() && critic(&c).is_some());
    c.app.pause();
    c.send("/model critic");
    pick(&mut c, "None");
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none() && c.app.warning.is_none());
    assert_eq!(critic(&c), None);
    assert_eq!(chosen(&c).as_deref(), Some("none"));
    c.quit().await;
}

#[tokio::test]
async fn none_turns_off_a_critic_that_waits_to_lead() {
    let e = env();
    let mut c = sized(&e, 96, 40);
    c.send("/model critic astra");
    confirm(&mut c);
    c.send("/model astra");
    confirm(&mut c);
    assert_eq!(critic(&c).as_deref(), Some("gpt-6.3-astra"));
    c.send("/model critic");
    let screen = shown(&mut c);
    assert!(
        squeezed(&screen).contains("GPT-6.3Astrareviewsuntilitleads.PickNonetoturnitoffnow."),
        "{screen}"
    );
    go_to(&mut c, "GPT-6.3 Astra  lead");
    assert!(squeezed(&shown(&mut c)).contains("Itisyourcriticuntilthen."));
    pick(&mut c, "None");
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none() && c.app.warning.is_none());
    assert_eq!(critic(&c), None);
    // The change of the lead still waits.
    assert_eq!(waiting(&c).as_deref(), Some("gpt-6.3-astra"));
    c.quit().await;
}

#[tokio::test]
async fn enter_uses_the_picks_from_a_row_that_cannot_be_picked() {
    let e = env();
    let roles = TestRoles {
        missing: vec![("gpt-6.1-terra", "not on plan", "is absent from your plan")],
        ..Default::default()
    };
    let mut c = chat_sized(started(&e, Arc::default(), roles), 96, 40);
    c.send("/model");
    pick(&mut c, "Fable 5.2");
    press(&mut c, KeyCode::Tab);
    press(&mut c, KeyCode::Up);
    press(&mut c, KeyCode::Up);
    let screen = shown(&mut c);
    assert!(
        screen.ends_with("↑↓ move · ←→ column · Tab next · Enter use · Esc cancel"),
        "{screen}"
    );
    press(&mut c, KeyCode::Char(' '));
    assert_eq!(shown(&mut c), screen);
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    assert_eq!(waiting(&c).as_deref(), Some("claude-fable-5-2"));
    c.quit().await;
}

#[tokio::test]
async fn a_lead_that_waits_is_not_shown_as_the_one_in_use() {
    let e = env();
    let mut c = sized(&e, 96, 40);
    c.send("/model astra");
    confirm(&mut c);
    c.send("/model critic");
    let wide = drawn(&c, 96, 14).join("\n");
    assert!(wide.contains(" ✓ GPT-6.3 Astra  $8/$40"), "{wide}");
    assert!(wide.contains("   Opus 5.5       in use"), "{wide}");
    let middle = drawn(&c, 80, 14).join("\n");
    assert!(middle.contains("   Opus 5.5 in use"), "{middle}");
    let narrow = drawn(&c, 60, 14).join("\n");
    let picks = "Lead GPT-6.3 Astra (next turn) · Sidekick GPT-6 Luna";
    assert!(narrow.contains(picks), "{narrow}");
    // Its price moves to the detail.
    across(&mut c, KeyCode::Tab);
    go_to(&mut c, "Opus 5.5");
    let screen = shown(&mut c);
    assert!(
        screen.contains("in use now · $4/$20 per million"),
        "{screen}"
    );
    // A new pick is a draft, and waits for nothing.
    pick(&mut c, "Fable 5.2");
    let narrow = {
        across(&mut c, KeyCode::BackTab);
        drawn(&c, 60, 14).join("\n")
    };
    assert!(narrow.contains("Lead Fable 5.2 · Sidekick"), "{narrow}");
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn a_question_under_a_plan_prompt_is_not_written_above_it() {
    use fusor_protocol::{journal::PlanCause::PlanLimit, task::TaskId};
    let e = env();
    let mut c = sized(&e, 80, 24);
    c.send("/model");
    pick(&mut c, "GPT-6.3 Astra");
    across(&mut c, KeyCode::BackTab);
    pick(&mut c, "Fable 5.2");
    press(&mut c, KeyCode::Enter);
    let question = shown(&mut c);
    assert!(question.contains("Change the critic to Fable 5.2?"));
    assert!(!question.contains("shown in full above"), "{question}");
    c.app.on_plan_stops(fusor_supervisor::PlanStops {
        seq: 1,
        stops: vec![(TaskId(1), PlanLimit)],
        ..Default::default()
    });
    c.draw().unwrap();
    assert!(shown(&mut c).contains("ChatGPT plan limit reached."));
    c.app.pause();
    press(&mut c, KeyCode::Char('n'));
    assert_eq!(shown(&mut c).lines().next(), question.lines().next());
    let above = c.committed().join("\n");
    assert!(!above.contains("Change the critic"), "{above}");
    press(&mut c, KeyCode::Esc);
    c.app.pause();
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn the_lead_column_says_that_other_models_can_be_typed() {
    let e = env();
    let mut c = sized(&e, 96, 40);
    c.send("/model");
    let hint = "Type /model NAME for others.";
    for width in [96, 80] {
        let rows = drawn(&c, width, 14);
        assert!(rows[2].contains("/model save") && rows[2].ends_with(hint));
    }
    // That form changes the lead, so the other columns do not name it.
    press(&mut c, KeyCode::Tab);
    assert!(!shown(&mut c).contains(hint));
    press(&mut c, KeyCode::Esc);
    // Under managed policy the typed form is refused too.
    c.app.ctl.as_mut().unwrap().fixed.lead = Some("managed policy".into());
    c.send("/model");
    let screen = shown(&mut c);
    assert!(
        screen.contains("managed policy") && !screen.contains(hint),
        "{screen}"
    );
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn full_board_matches_the_wide_and_single_column_layouts() {
    let e = env();
    let mut c = sized(&e, 100, 24);
    c.send("/model");
    let wide = "
Choose models                                                         USD per million tokens, in/out
Enter uses your picks in this chat. /model save keeps them. Type /model NAME for others.

Lead                           Sidekick                         Critic
   Fable 5.2      $8/$40          Sonnet 5.5     $2/$10          ✓ None
   GPT-6.3 Astra  $8/$40          GPT-6.1 Terra  $1/$5             Auto
❯✓ Opus 5.5       $4/$20          Haiku 5.5      $0.10/$0.50       Fable 5.2      $8/$40
   GPT-6.2 Sol    $2/$10        ✓ GPT-6 Luna     $0.10/$0.50       GPT-6.3 Astra  $8/$40
                                  None                             Opus 5.5       lead
                                                                   GPT-6.2 Sol    $2/$10

Effort   low ───── [medium] ───── high
Uses     Anthropic, your API key · anthropic:claude-opus-5-5

↑↓ move · ←→ column · Tab next · Space pick · Enter use · Esc cancel";
    let narrow = "
Choose models                 USD per million tokens, in/out
Enter: this chat. /model save: new chats.

Lead
   Fable 5.2      $8/$40
   GPT-6.3 Astra  $8/$40
❯✓ Opus 5.5       $4/$20
   GPT-6.2 Sol    $2/$10
Sidekick GPT-6 Luna · Critic None · Tab opens them

Effort   low ───── [medium] ───── high
Uses     Anthropic, your API key · anthropic:claude-opus-5-5

↑↓ move · Tab next · Space pick · Enter use · Esc cancel";
    for (width, expected) in [(100, wide), (60, narrow)] {
        c.term.backend_mut().resize(width, 24);
        c.draw().unwrap();
        assert_eq!(shown(&mut c), expected);
        assert_eq!(
            usize::from(c.height),
            expected.lines().count(),
            "{width} columns"
        );
        let content = |s: &str| {
            s.lines()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        };
        for height in 14..=expected.lines().count() as u16 {
            c.term.backend_mut().resize(width, height);
            c.draw().unwrap();
            let text = shown(&mut c);
            assert_eq!(content(&text), content(expected), "{width}x{height}");
            assert_eq!(
                text.lines().count(),
                usize::from(height),
                "{width}x{height}"
            );
        }
    }
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn full_board_marks_the_effort_keys_and_account_on_actual_cells() {
    use crate::palette::Background::{Dark, Light, Unknown};
    let e = env();
    let mut c = sized(&e, 100, 24);
    c.send("/model");
    for width in [100, 60] {
        c.term.backend_mut().resize(width, 24);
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
            let palette = c.app.palette();
            let buf = c.term.backend().buffer();
            let text = rows(buf);
            let y = |s: &str| text.iter().position(|l| l.starts_with(s)).unwrap() as u16;
            let action = |x, y| {
                let cell = &buf[(x, y)];
                assert_eq!(
                    cell.fg,
                    palette.act.fg.unwrap_or(Color::Reset),
                    "{x},{y}: {text:?}"
                );
                assert!(cell.modifier.contains(Modifier::BOLD), "{x},{y}: {text:?}");
            };
            let quiet = |x, y| {
                let cell = &buf[(x, y)];
                assert_eq!(cell.fg, palette.muted().fg.unwrap_or(Color::Reset));
                assert_eq!(cell.modifier, palette.muted().add_modifier);
            };
            for x in 19..27 {
                action(x, y("Effort"));
            }
            quiet(0, y("Effort"));
            quiet(0, y("Uses"));
            quiet(35, y("Uses"));
            assert_eq!(buf[(9, y("Uses"))].fg, Color::Reset);
            assert!(!buf[(9, y("Uses"))].modifier.contains(Modifier::DIM));
            let keys = y("↑↓");
            let mut x = 0;
            for part in text[keys as usize].split(" · ") {
                let (key, _) = part.split_once(' ').unwrap();
                for offset in 0..key.width() {
                    action(x + offset as u16, keys);
                }
                quiet(x + key.width() as u16 + 1, keys);
                x += part.width() as u16 + 3;
            }
            if width == 60 {
                let other = y("Sidekick");
                quiet(0, other);
                action(36, other);
                for x in [9, 29] {
                    assert_eq!(buf[(x, other)].fg, Color::Reset);
                    assert!(!buf[(x, other)].modifier.contains(Modifier::DIM));
                }
            } else {
                action(0, y("❯"));
                assert_eq!(buf[(1, y("❯"))].fg, palette.act.fg.unwrap_or(Color::Reset));
                quiet(18, y("❯"));
            }
        }
    }
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test]
async fn full_board_scans_across_uses_and_the_role_hint() {
    let e = env();
    let mut c = sized(&e, 60, 24);
    c.send("/model");
    let scanner = fusor_secrets::Scanner::empty();
    scanner.learn("USES", "your API key · anthropic:claude");
    scanner.learn("HINT", "None · Tab opens");
    c.app.scanner = Some(Arc::new(scanner.clone()));
    c.draw().unwrap();
    let text = shown(&mut c);
    assert!(
        text.contains("[redacted: USES]") && text.contains("[redacted: HINT]"),
        "{text}"
    );
    assert!(scanner.scan(&text).is_empty());
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

// Tab goes on from the critic to the effort scale, and from the scale to the lead.
#[tokio::test]
async fn the_narrow_board_offers_tab_only_where_it_opens_a_named_role() {
    let e = env();
    let mut c = sized(&e, 60, 24);
    let offers = |c: &mut Chat<TestBackend>| shown(c).contains("Tab opens them");
    c.send("/model");
    let named = [
        ("Sidekick GPT-6 Luna · Critic None", true),
        ("Lead Opus 5.5 · Critic None", true),
        ("Lead Opus 5.5 · Sidekick GPT-6 Luna", false),
        // The scale keeps the critic's column open, and Tab opens the lead next.
        ("Lead Opus 5.5 · Sidekick GPT-6 Luna", true),
    ];
    for (picks, offered) in named {
        let screen = shown(&mut c);
        assert!(screen.contains(picks), "{screen}");
        assert_eq!(offers(&mut c), offered, "{screen}");
        press(&mut c, KeyCode::Tab);
    }
    press(&mut c, KeyCode::Esc);
    c.send("/effort");
    let screen = shown(&mut c);
    assert!(screen.contains(named[0].0), "{screen}");
    assert!(!offers(&mut c), "{screen}");
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

// The first row and the keys stay where they are while the mark moves.
#[tokio::test]
async fn the_board_stays_still_between_details_of_one_and_two_rows() {
    let e = env();
    let mut c = sized(&e, 80, 24);
    c.send("/model");
    for (width, height) in [(80, 40), (80, 24), (80, 18), (70, 24), (60, 24), (100, 24)] {
        c.term.backend_mut().resize(width, height);
        c.draw().unwrap();
        for _ in 0..3 {
            let mut places = Vec::new();
            let mut details = Vec::new();
            for _ in 0..8 {
                press(&mut c, KeyCode::Up);
            }
            for _ in 0..8 {
                let live = c.live_region();
                let at = |text: &str| live.lines().position(|l| l.contains(text));
                let (effort, keys) = (at("Effort ").unwrap(), at("Esc cancel").unwrap());
                places.push((c.height, at("Choose models"), effort, keys));
                let detail = live.lines().skip(effort + 1).take(keys - effort - 1);
                details.push(detail.filter(|l| !l.trim().is_empty()).count());
                press(&mut c, KeyCode::Down);
            }
            assert!(
                places.iter().all(|p| *p == places[0]),
                "{width}x{height}: {places:?} {details:?}"
            );
            if (width, height) == (80, 24)
                && c.app.picker.as_ref().unwrap().column == super::Role::Lead
            {
                assert!(details.contains(&1) && details.contains(&2), "{details:?}");
            }
            press(&mut c, KeyCode::Tab);
        }
        press(&mut c, KeyCode::Tab);
    }
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}
