use std::time::Duration;

use crossterm::event::Event;
use fusor_provider::models::parse_model_ref;
use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};

use super::*;

const FILE: &str = "~/.fusor/settings.json";

fn model(name: &str) -> ModelRef {
    parse_model_ref(name, &|_| None).unwrap()
}

fn free(name: &str) -> FirstRole {
    FirstRole::Free(Choice::Model(model(name)))
}

/// The same critic beside every lead, with what launch does when that is its lead too.
fn beside<'a>(role: impl Fn() -> FirstRole + 'a, own: Option<Refusal>) -> Box<Critic<'a>> {
    Box::new(move |lead| {
        let role = role();
        let same = matches!(&role, FirstRole::Set { choice: Choice::Model(m), .. } if m == lead);
        FirstCritic {
            role,
            refusal: own.filter(|_| same),
            notes: vec![],
        }
    })
}

fn set(choice: Choice, by: &str) -> FirstRole {
    let by = by.into();
    FirstRole::Set { choice, by }
}

/// Direct models at `payers`, one entry for each provider that has access.
fn first<'a>(
    prices: &'a PriceTable,
    payers: &'static [(ProviderId, Access)],
    lead: FirstRole,
    sidekick: FirstRole,
) -> FirstModels<'a> {
    let usable = |model: &ModelRef| {
        let payer = payers.iter().find(|(id, _)| *id == model.provider);
        payer.map(|(_, access)| *access).ok_or_else(|| Unusable {
            mark: "no key",
            why: format!(
                "cannot run because no {} API key was found. Add one with fusor setup",
                provider_name(model.provider)
            ),
        })
    };
    FirstModels {
        lead,
        sidekick,
        critic: beside(|| FirstRole::Free(Choice::None), None),
        usable: Box::new(usable),
        auto: Box::new(move |lead| {
            let critics = ["astra", "fable"].map(model);
            critics.into_iter().find(|m| m != lead && usable(m).is_ok())
        }),
        efforts: Box::new(|_, sidekick| (Effort::Medium, sidekick.map(|_| Effort::Medium))),
        effort_by: None,
        effort_left: None,
        prices,
        notes: vec![],
        alone: None,
        keeps_sidekick: false,
        file: FILE.into(),
        starts: false,
        setup: false,
    }
}

const OPENAI: &[(ProviderId, Access)] = &[(OpenAi, Access::Metered)];
const BOTH: &[(ProviderId, Access)] = &[(Anthropic, Access::Metered), (OpenAi, Access::Metered)];
const KEY_AND_PLAN: &[(ProviderId, Access)] =
    &[(Anthropic, Access::Metered), (OpenAi, Access::Plan)];

fn prices() -> PriceTable {
    load_price_table(BUILTIN_PRICES, None).unwrap()
}

fn press(screen: &mut FirstScreen<'_>, keys: &[KeyCode]) -> Option<FirstAnswer> {
    let mut answer = None;
    for &code in keys {
        assert_eq!(answer, None, "answered before {code:?}");
        if let Step::Done(done) = screen.on_key(KeyEvent::new(code, KeyModifiers::NONE)) {
            answer = Some(screen.answer(done));
        }
    }
    answer
}

fn shown(screen: &FirstScreen<'_>, width: u16) -> String {
    let lines = screen.lines(width, 40, false);
    let lines = lines.iter().map(|l| l.to_string().trim_end().to_owned());
    lines.collect::<Vec<_>>().join("\n")
}

const SPACE: KeyCode = KeyCode::Char(' ');

#[test]
fn the_screen_names_where_every_mark_sends_code_and_who_pays() {
    let prices = prices();
    let mut screen = FirstScreen::new(first(&prices, OPENAI, free("astra"), free("terra")));
    assert_eq!(
        shown(&screen, 80),
        "
Choose models                                     USD per million tokens, in/out
Enter saves your picks to ~/.fusor/settings.json. s uses them for this run only.

Lead                          Sidekick                 Critic
   Fable 5.2      no key         Sonnet 5.5             ✓ None
❯✓ GPT-6.3 Astra  $8/$40       ✓ GPT-6.1 Terra            Auto
   Opus 5.5       no key         Haiku 5.5                Fable 5.2
   GPT-6.2 Sol    $2/$10         GPT-6 Luna               GPT-6.3 Astra
                                 None                     Opus 5.5
                                                          GPT-6.2 Sol

Effort   low ───── [medium] ───── high
Sends code to OpenAI, your API key: lead GPT-6.3 Astra, sidekick GPT-6.1 Terra
Uses     OpenAI, your API key · openai:gpt-6.3-astra

↑↓ move · Tab next · Space pick · Enter save · s just once · Esc quit"
    );
    // One, two and three models are all possible, and the text follows each mark.
    press(
        &mut screen,
        &[KeyCode::Tab, KeyCode::Down, KeyCode::Down, KeyCode::Down],
    );
    assert!(shown(&screen, 80).contains("lead GPT-6.3 Astra, sidekick GPT-6.1 Terra\n"));
    press(&mut screen, &[SPACE]);
    let alone = shown(&screen, 80);
    assert!(
        alone.contains("your API key: lead GPT-6.3 Astra\nNo sidekick: the lead works alone."),
        "{alone}"
    );
    press(&mut screen, &[KeyCode::Up, SPACE, KeyCode::Tab]);
    // Past Auto and three models that cannot review: no key, the lead itself, no key.
    press(&mut screen, &[KeyCode::Down; 4]);
    press(&mut screen, &[SPACE]);
    assert!(!shown(&screen, 100).contains(", critic"));
    press(&mut screen, &[KeyCode::Down, SPACE]);
    let three = shown(&screen, 100).replace('\n', " ");
    let roles = "lead GPT-6.3 Astra, sidekick GPT-6 Luna, critic GPT-6.2 Sol";
    assert!(three.contains(roles), "{three}");
}

#[test]
fn each_payer_has_a_line_of_its_own() {
    let prices = prices();
    let mut models = first(&prices, KEY_AND_PLAN, free("opus"), free("luna"));
    models.starts = true;
    let mut screen = FirstScreen::new(models);
    press(&mut screen, &[KeyCode::BackTab, KeyCode::BackTab]);
    press(&mut screen, &[KeyCode::Down, KeyCode::Down, SPACE]);
    let text = shown(&screen, 100);
    assert!(
        text.contains(
            "Sends code to Anthropic, your API key: lead Opus 5.5, critic Fable 5.2\n\
             Sends code to OpenAI, your ChatGPT plan: sidekick GPT-6 Luna\n"
        ),
        "{text}"
    );
    assert!(
        text.ends_with("Enter save · s just once · Esc start"),
        "{text}"
    );
}

/// A frame that takes an answer shows every fact and the keys, whatever its size.
#[test]
fn every_size_that_takes_an_answer_shows_the_picks_the_places_and_the_payers_whole() {
    let prices = prices();
    let mut models = first(&prices, KEY_AND_PLAN, free("opus"), free("luna"));
    models.notes = vec!["Your ChatGPT plan does not list GPT-6.1 Terra.".into()];
    let mut screen = FirstScreen::new(models);
    let squeezed = |text: &str| text.split_whitespace().collect::<String>();
    for focus in 0..4 {
        for width in 40..=110u16 {
            for height in 5..=30u16 {
                let least = screen.least(width);
                if height < least {
                    continue;
                }
                for waiting in [false, true] {
                    let lines = screen.lines(width, height, waiting);
                    let lines: Vec<_> = lines.iter().map(ToString::to_string).collect();
                    let case = format!("{focus} {width}x{height} {lines:#?}");
                    assert!(lines.len() <= usize::from(height), "{case}");
                    assert!(lines.iter().all(|l| l.width() <= width.into()), "{case}");
                    let text = squeezed(&lines.join(" "));
                    for fact in screen.facts(&screen.columns()) {
                        assert!(text.contains(&squeezed(&fact)), "{fact} {case}");
                    }
                    let keys = lines.last().unwrap();
                    if waiting {
                        assert_eq!(keys, "keys active in a moment", "{case}");
                    } else {
                        assert!(keys.ends_with("Esc quit"), "{case}");
                        assert!(keys.contains("Enter save · s just once"), "{case}");
                    }
                }
            }
            assert!(screen.rows(width) >= screen.least(width));
            let all = screen.lines(width, screen.rows(width), false);
            assert!(all[0].to_string().is_empty());
            let title = all[1].to_string();
            assert!(
                title.starts_with("Choose models") && !title.contains(" of "),
                "{width}: {title}"
            );
        }
        press(&mut screen, &[KeyCode::Tab]);
    }
    assert!(screen.rows(80) <= 24, "{}", screen.rows(80));
}

#[test]
fn a_window_that_hides_a_payer_takes_only_esc() {
    let prices = prices();
    let start = Instant::now();
    let ms = |n| start + Duration::from_millis(n);
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    let screen = FirstScreen::new(first(&prices, OPENAI, free("astra"), free("terra")));
    let least = screen.least(80);
    let mut asking = Asking::over(screen, start);
    for (width, height, how) in [(80, least - 1, "taller"), (39, 40, "wider")] {
        assert!(!asking.fits(width, height));
        let text = asking.lines(false)[0].to_string();
        assert!(text.contains(&format!("Make the window {how}")), "{text}");
        for (i, code) in [KeyCode::Enter, KeyCode::Char('s'), SPACE]
            .into_iter()
            .enumerate()
        {
            let at = 2000 + 200 * i as u64;
            assert_eq!(asking.on_event(&key(code), ms(at)), Step::Wait);
            assert_eq!(asking.on_tick(ms(at + 60)), Step::Wait);
        }
    }
    // In view again it has a pause of its own.
    assert!(asking.fits(80, least));
    asking.lines(true);
    asking.settle(ms(5000));
    assert_eq!(asking.on_event(&key(KeyCode::Enter), ms(5500)), Step::Wait);
    assert_eq!(asking.on_tick(ms(5600)), Step::Wait);
    assert_eq!(asking.on_event(&key(KeyCode::Enter), ms(7000)), Step::Wait);
    assert_eq!(asking.on_tick(ms(7100)), Step::Done(Answer::Row(SAVE)));
    asking.fits(80, least - 1);
    asking.lines(false);
    asking.on_event(&key(KeyCode::Esc), ms(8000));
    assert_eq!(asking.on_tick(ms(8100)), Step::Done(Answer::Esc));
}

/// Enter pressed while the frame still showed the pick before is not an answer.
#[test]
fn enter_waits_for_the_frame_that_shows_the_pick() {
    let prices = prices();
    let start = Instant::now();
    let ms = |n| start + Duration::from_millis(n);
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    for enter in [KeyCode::Enter, KeyCode::Char('s')] {
        let screen = FirstScreen::new(first(&prices, BOTH, free("opus"), free("haiku")));
        let mut asking = Asking::over(screen, start);
        asking.on_event(&key(KeyCode::Up), ms(2000));
        assert_eq!(asking.on_tick(ms(2050)), Step::Redraw);
        asking.shown(ms(2060));
        // Astra moves the code to OpenAI too.
        asking.on_event(&key(SPACE), ms(2200));
        asking.on_event(&key(enter), ms(2255));
        assert_eq!(asking.on_tick(ms(2256)), Step::Redraw);
        assert_eq!(asking.on_tick(ms(2310)), Step::Wait);
        asking.on_event(&key(enter), ms(2400));
        asking.shown(ms(2410));
        assert_eq!(asking.on_tick(ms(2460)), Step::Wait);
        asking.on_event(&key(enter), ms(2600));
        assert!(matches!(
            asking.on_tick(ms(2660)),
            Step::Done(Answer::Row(_))
        ));
    }
}

#[test]
fn enter_and_s_take_the_marks_and_only_what_was_picked_of_the_rest() {
    let prices = prices();
    let open = || FirstScreen::new(first(&prices, OPENAI, free("astra"), free("terra")));
    let marks = FirstPicks {
        lead: Some(model("astra")),
        sidekick: Some(Choice::Model(model("terra"))),
        ..Default::default()
    };
    let mut screen = open();
    assert_eq!(
        press(&mut screen, &[KeyCode::Enter]),
        Some(FirstAnswer::Save(marks.clone()))
    );
    let mut screen = open();
    assert_eq!(
        press(&mut screen, &[KeyCode::Char('s')]),
        Some(FirstAnswer::Once(marks.clone()))
    );
    assert_eq!(press(&mut open(), &[KeyCode::Esc]), Some(FirstAnswer::Esc));

    // The scale's own stop counts once it is picked, and so does the critic's None.
    let mut screen = open();
    press(&mut screen, &[KeyCode::Tab, KeyCode::Tab, SPACE]);
    let answer = press(&mut screen, &[KeyCode::Tab, SPACE, KeyCode::Enter]);
    let picked = FirstPicks {
        critic: Some(Choice::None),
        effort: Some(Effort::Medium),
        ..marks.clone()
    };
    assert_eq!(answer, Some(FirstAnswer::Save(picked)));

    let mut screen = open();
    press(
        &mut screen,
        &[KeyCode::Tab, KeyCode::Tab, KeyCode::Down, SPACE],
    );
    assert!(
        shown(&screen, 100).contains("Auto"),
        "{}",
        shown(&screen, 100)
    );
}

/// A cursor left on another model must not look like a pick of it.
#[test]
fn enter_beside_the_mark_says_what_it_would_take() {
    let prices = prices();
    let mut screen = FirstScreen::new(first(&prices, OPENAI, free("astra"), free("terra")));
    let down = [KeyCode::Down, KeyCode::Down, KeyCode::Enter];
    assert_eq!(press(&mut screen, &down), None);
    let text = shown(&screen, 100);
    assert!(
        text.contains("Enter and s take the models marked ✓. Space picks GPT-6.2 Sol."),
        "{text}"
    );
    assert_eq!(press(&mut screen, &[KeyCode::Char('s')]), None);
    let picked = press(&mut screen, &[SPACE, KeyCode::Enter]);
    let Some(FirstAnswer::Save(picks)) = picked else {
        panic!("{picked:?}");
    };
    assert_eq!(picks.lead, Some(model("sol")));
}

#[test]
fn a_role_without_a_mark_has_to_be_picked() {
    let prices = prices();
    let open = FirstRole::Free(Choice::Open);
    let mut screen = FirstScreen::new(first(&prices, BOTH, free("opus"), open));
    assert_eq!(press(&mut screen, &[KeyCode::Enter]), None);
    let text = shown(&screen, 60);
    assert!(
        text.contains("Pick a sidekick, or None, first, with Space."),
        "{text}"
    );
    assert!(text.contains("Sidekick not picked"), "{text}");
    let none = [
        KeyCode::Tab,
        KeyCode::Down,
        KeyCode::Down,
        KeyCode::Down,
        KeyCode::Down,
        SPACE,
    ];
    press(&mut screen, &none);
    let Some(FirstAnswer::Save(picks)) = press(&mut screen, &[KeyCode::Enter]) else {
        panic!("{}", shown(&screen, 100));
    };
    assert_eq!(picks.sidekick, Some(Choice::None));
}

/// Only a pick answers for an open role. The screen never turns it into None.
#[test]
fn an_open_role_is_never_answered_as_none() {
    assert_eq!(Choice::Open.typed(), None);
    assert_eq!(Choice::None.typed().as_deref(), Some("none"));
    // Nor does the running chat's screen, which shares the choices.
    assert_eq!(sidekick_pick(&Choice::Open), None);
    assert_eq!(sidekick_pick(&Choice::None), Some(None));
    let prices = prices();
    for lead in [true, false] {
        for key in [KeyCode::Enter, KeyCode::Char('s')] {
            let open = FirstRole::Free(Choice::Open);
            let models = if lead {
                first(&prices, BOTH, open, free("luna"))
            } else {
                first(&prices, BOTH, free("opus"), open)
            };
            let mut screen = FirstScreen::new(models);
            assert_eq!(press(&mut screen, &[key, key]), None);
        }
    }
}

#[test]
fn a_role_that_is_set_is_fixed_and_names_its_source() {
    let prices = prices();
    let fable = set(Choice::Model(model("fable")), FILE);
    let mut models = first(&prices, BOTH, fable, free("luna"));
    models.critic = beside(|| set(Choice::Auto, "--critic-model"), None);
    models.effort_by = Some("--effort".into());
    let mut screen = FirstScreen::new(models);
    // It opens where there is something to pick.
    assert!(
        shown(&screen, 100).contains("❯✓ GPT-6 Luna"),
        "{}",
        shown(&screen, 100)
    );
    press(&mut screen, &[KeyCode::BackTab, KeyCode::Down, SPACE]);
    let text = shown(&screen, 100);
    assert!(text.contains(" ✓ Fable 5.2"), "{text}");
    assert!(
        text.contains("~/.fusor/settings.json sets the lead."),
        "{text}"
    );
    assert!(
        text.contains("lead Fable 5.2\n") && text.contains("critic GPT-6.3 Astra"),
        "{text}"
    );
    press(&mut screen, &[KeyCode::BackTab, KeyCode::Right, SPACE]);
    assert!(shown(&screen, 100).contains("--effort sets the effort."));
    let Some(FirstAnswer::Save(picks)) = press(&mut screen, &[KeyCode::Enter]) else {
        panic!("{}", shown(&screen, 100));
    };
    let only = FirstPicks {
        sidekick: Some(Choice::Model(model("luna"))),
        ..Default::default()
    };
    assert_eq!(picks, only);
}

/// Launch would stop on it, so the screen never lets it be picked.
#[test]
fn a_critic_that_launch_cannot_replace_cannot_be_picked_as_the_lead() {
    let prices = prices();
    let mut models = first(&prices, OPENAI, free("astra"), free("terra"));
    let astra = || set(Choice::Model(model("astra")), "--critic-model");
    models.critic = beside(astra, Some(Refusal::Stops));
    let screen = FirstScreen::new(models);
    let text = shown(&screen, 100);
    assert!(text.contains("❯✓ GPT-6.2 Sol"), "{text}");
    let roles = "lead GPT-6.2 Sol, sidekick GPT-6.1 Terra, critic GPT-6.3 Astra";
    assert!(text.replace('\n', " ").contains(roles), "{text}");
    assert!(text.contains("GPT-6.3 Astra  critic"), "{text}");
}

#[test]
fn a_solo_lead_from_outside_the_column_has_a_row_of_its_own() {
    let prices = prices();
    let none = FirstRole::Free(Choice::None);
    let mut screen = FirstScreen::new(first(&prices, OPENAI, free("luna"), none));
    assert!(shown(&screen, 100).contains("❯✓ GPT-6 Luna"));
    // It keeps the row when another is picked.
    press(&mut screen, &[KeyCode::Down, KeyCode::Down, SPACE]);
    let text = shown(&screen, 100);
    assert!(text.contains("❯✓ GPT-6.3 Astra") && text.contains("   GPT-6 Luna     $0.10"));
}

/// Launch asks for another critic, so the lead stays free and nothing says that this one
/// is sent code.
#[test]
fn a_critic_that_launch_replaces_leaves_the_lead_to_pick() {
    let prices = prices();
    let mut models = first(&prices, OPENAI, free("astra"), free("terra"));
    let astra = || set(Choice::Model(model("astra")), FILE);
    models.critic = beside(astra, Some(Refusal::Asks));
    let mut screen = FirstScreen::new(models);
    let text = shown(&screen, 100);
    assert!(text.contains("❯✓ GPT-6.3 Astra  $8/$40"), "{text}");
    assert!(!text.contains(", critic"), "{text}");
    // Beside another lead it reviews.
    press(&mut screen, &[KeyCode::Down, KeyCode::Down, SPACE]);
    let text = shown(&screen, 100).replace('\n', " ");
    let roles = "lead GPT-6.2 Sol, sidekick GPT-6.1 Terra, critic GPT-6.3 Astra";
    assert!(text.contains(roles), "{text}");
}

#[test]
fn enter_and_s_on_a_row_that_cannot_run_say_what_they_take() {
    let prices = prices();
    for enter in [KeyCode::Enter, KeyCode::Char('s')] {
        let mut screen = FirstScreen::new(first(&prices, OPENAI, free("astra"), free("terra")));
        press(&mut screen, &[KeyCode::Up]);
        let text = shown(&screen, 100);
        assert!(text.contains("❯  Fable 5.2      no key"), "{text}");
        assert!(text.contains("Enter save · s just once"), "{text}");
        assert_eq!(press(&mut screen, &[enter]), None);
        let text = shown(&screen, 100);
        let said = "Enter and s take the models marked ✓. Move to one first.";
        assert!(text.contains(said), "{text}");
        assert!(press(&mut screen, &[KeyCode::Down, enter]).is_some());
    }
}

/// Enter saves the stop, so the smallest window that takes Enter shows it.
#[test]
fn a_picked_effort_stays_in_view_beside_a_long_reason() {
    let prices = prices();
    let mut models = first(&prices, OPENAI, free("astra"), free("terra"));
    let runs = models.usable;
    models.usable = Box::new(move |model| {
        runs(model).map_err(|no| Unusable {
            why: format!("{}, {}", no.why, "or name another model ".repeat(8)),
            ..no
        })
    });
    let mut screen = FirstScreen::new(models);
    press(&mut screen, &[KeyCode::BackTab, KeyCode::Right]);
    press(&mut screen, &[KeyCode::Tab, KeyCode::Up]);
    for width in 40..=110 {
        let lines = screen.lines(width, screen.least(width), false);
        assert!(lines.len() <= usize::from(screen.least(width)));
        let lines: Vec<_> = lines.iter().map(ToString::to_string).collect();
        assert!(lines.iter().any(|l| l.contains("[high]")), "{lines:#?}");
    }
}

#[test]
fn a_sidekick_for_other_chats_is_not_said_to_be_sent_code_here() {
    let prices = prices();
    let mut models = first(&prices, BOTH, free("opus"), free("luna"));
    models.alone = Some("This folder runs the lead alone.".into());
    let screen = FirstScreen::new(models);
    let text = shown(&screen, 100);
    assert!(
        text.contains(
            "Sends code to Anthropic, your API key: lead Opus 5.5\n\
             This folder runs the lead alone.\n\
             For other chats only: sidekick GPT-6 Luna · OpenAI, your API key\n"
        ),
        "{text}"
    );
}

#[test]
fn a_none_that_fusor_marked_says_that_enter_saves_it() {
    let prices = prices();
    let said = "Enter saves None, so new chats start without a sidekick.";
    let models = || {
        first(
            &prices,
            OPENAI,
            free("astra"),
            FirstRole::Free(Choice::None),
        )
    };
    let mut screen = FirstScreen::new(models());
    assert!(shown(&screen, 100).contains(said));
    // Picked with Space, it is the person's own.
    press(&mut screen, &[KeyCode::Tab, SPACE]);
    assert!(!shown(&screen, 100).contains(said));
    let mut kept = models();
    kept.keeps_sidekick = true;
    assert!(!shown(&FirstScreen::new(kept), 100).contains(said));
}

fn setup<'a>(prices: &'a PriceTable, lead: FirstRole, sidekick: FirstRole) -> FirstModels<'a> {
    let payers = &[(Anthropic, Access::Metered)];
    FirstModels {
        setup: true,
        ..first(prices, payers, lead, sidekick)
    }
}

#[test]
fn setup_says_that_enter_only_saves_and_has_no_key_for_one_run() {
    let prices = prices();
    let mut screen = FirstScreen::new(setup(&prices, free("opus"), free("haiku")));
    for width in 40..=120 {
        let shown = shown(&screen, width);
        assert!(shown.contains("Enter only saves"), "{width}:\n{shown}");
        assert!(shown.contains("Enter save"), "{width}:\n{shown}");
        for other in ["just once", "s once", "Esc quit", "Esc start"] {
            assert!(!shown.contains(other), "{width}: {other}\n{shown}");
        }
    }
    let wide = shown(&screen, 100);
    assert!(wide.contains("Enter only saves, to ~/.fusor/settings.json. Esc leaves your models"));
    assert!(wide.contains("Enter save · Esc leave as is"), "{wide}");
    let s = [KeyCode::Char('s'), KeyCode::Char('S')];
    assert_eq!(press(&mut screen, &s), None);
    let answer = press(&mut screen, &[KeyCode::Enter]);
    assert!(matches!(answer, Some(FirstAnswer::Save(_))), "{answer:?}");
}

#[test]
fn only_a_pick_replaces_a_saved_role_even_one_that_cannot_run() {
    let prices = prices();
    let saved = |name| FirstRole::Saved(Choice::Model(model(name)));
    for lead in ["opus", "gpt-6-luna"] {
        let mut screen = FirstScreen::new(setup(&prices, saved(lead), saved("haiku")));
        let Some(FirstAnswer::Save(picks)) = press(&mut screen, &[KeyCode::Enter]) else {
            panic!("no answer: {}", shown(&screen, 100));
        };
        assert_eq!(picks, FirstPicks::default(), "{lead}");
    }
    let screen = FirstScreen::new(setup(&prices, saved("gpt-6-luna"), saved("haiku")));
    let text = shown(&screen, 100);
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat.contains("Your saved lead, GPT-6 Luna, cannot run"),
        "{text}"
    );
    assert!(flat.contains("It stays unless you pick another."), "{text}");
    assert!(!flat.contains("Sends code to OpenAI"), "{text}");
}

#[test]
fn full_board_keeps_first_run_facts_and_keys_with_the_shared_layout() {
    use ratatui::style::Modifier;
    let prices = prices();
    for models in [
        first(&prices, BOTH, free("opus"), free("haiku")),
        setup(&prices, free("opus"), free("haiku")),
    ] {
        let setup = models.setup;
        let screen = FirstScreen::new(models);
        for width in [100, 60] {
            let lines = screen.lines(width, screen.rows(width), false);
            let text = lines
                .iter()
                .map(Line::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(text.starts_with("\nChoose models"), "{text}");
            assert!(
                text.contains("Uses     Anthropic, your API key · anthropic:claude-opus-5-5\n\n"),
                "{text}"
            );
            assert_eq!(text.contains("Tab opens them"), width == 60);
            for key in ["Tab", "Space", "Enter", "Esc"]
                .into_iter()
                .chain((!setup).then_some("s"))
            {
                assert!(
                    lines
                        .last()
                        .unwrap()
                        .spans
                        .iter()
                        .any(|span| span.content == key
                            && span.style.add_modifier.contains(Modifier::BOLD)),
                    "{key}: {text}"
                );
            }
            let waiting = screen.lines(width, screen.rows(width), true);
            assert_eq!(
                waiting.last().unwrap().to_string(),
                "keys active in a moment"
            );
        }
    }
}

#[test]
fn first_run_scans_the_joined_account_and_keys_without_changing_a_pick() {
    let prices = prices();
    let models = first(&prices, BOTH, free("opus"), free("haiku"));
    let scanner = fusor_secrets::Scanner::empty();
    scanner.learn("JOINED", "your API key · anthropic:");
    scanner.learn("KEYS", "Enter save · s just once");
    scanner.learn("WAIT", "keys active");
    let mut screen = FirstScreen::new(models).with_scanner(&scanner);
    let waiting = screen.lines(100, screen.rows(100), true);
    assert_eq!(
        waiting.last().unwrap().to_string(),
        "[redacted: WAIT] in a moment"
    );
    let rows = shown(&screen, 100);
    for kind in ["JOINED", "KEYS"] {
        assert!(rows.contains(&format!("[redacted: {kind}]")), "{rows}");
    }
    let Some(FirstAnswer::Once(picks)) = press(&mut screen, &[KeyCode::Char('s')]) else {
        panic!("expected a one-run pick")
    };
    assert_eq!(picks.lead, Some(model("opus")));
}

#[test]
fn first_run_counts_the_terminal_cells_of_every_fact_before_accepting() {
    let prices = prices();
    let mut models = first(&prices, BOTH, free("opus"), free("haiku"));
    let word = "x".repeat(38);
    models.notes.push(format!("{word} لا"));
    let screen = FirstScreen::new(models);
    let least = screen.least(40);
    let lines = screen.lines(40, least, false);
    assert!(lines.len() <= usize::from(least));
    let text = lines
        .iter()
        .map(Line::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains(&format!("{word}\nلا")), "{text}");
}
