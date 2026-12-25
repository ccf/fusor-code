//! One effort for both roles, from the scale and from `/effort`.

use std::sync::Arc;

use crossterm::event::KeyCode;
use fusor_agent::{FakeProvider, HeldProvider};
use fusor_protocol::Effort;
use fusor_protocol::task::TaskKind;
use ratatui::backend::TestBackend;

use crate::models::{PICKER_CAP, PICKER_FLOOR};
use crate::panel::tests::{brief, call, delegate, fixture, report};
use crate::sidekick::tests::{
    Said, TestChat, attempts, confirm, haiku, idle_chat, launched, luna, openai, press, question,
    said,
};
use crate::tests::{TestRoles, chat_sized, end, env, has, launch, pick, rows};

const MEDIUM: &str = "low ───── [medium] ───── high";
const REREADS: &str = "that request may re-read the whole conversation";

fn screen(c: &mut TestChat) -> String {
    c.draw().unwrap();
    let live = c.live_region();
    let rows: Vec<_> = live.lines().map(str::trim_end).collect();
    rows.join("\n").trim_end().to_owned()
}

fn drawn(c: &TestChat, width: u16) -> Vec<String> {
    let mut term = ratatui::Terminal::new(TestBackend::new(width, PICKER_CAP)).unwrap();
    term.draw(|f| crate::render(&c.app, f)).unwrap();
    rows(term.backend().buffer())
}

fn lead(c: &TestChat) -> Effort {
    c.app.ctl.as_ref().unwrap().effort.get()
}

fn chosen(c: &TestChat) -> Option<Effort> {
    c.app.ctl.as_ref().unwrap().chosen_effort
}

/// What the chat says after `command`.
fn after(c: &mut TestChat, command: &str) -> Said {
    c.send(command);
    said(c)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_effort_change_starts_at_the_next_request_and_the_next_attempt() {
    let fx = fixture();
    let mut script = delegate(&brief(TaskKind::Query, "find the readme", &[]));
    script.extend([end("t1 is looking"), end("t1 found it")]);
    let side = Arc::new(FakeProvider::new(vec![call(
        "k1",
        "Report",
        report("found"),
    )]));
    let (l, sup) = launched(&fx, script, side.clone(), openai(vec![])).await;
    let mut c = chat_sized(l, 100, 40);
    assert!(c.app.status_line().contains(" · medium effort · "));
    let text = after(&mut c, "/effort high");
    let note = "effort: high from the lead's next request and the sidekick's next attempt.";
    assert!(text.contains(note), "{}", text.0);
    // Nothing is cached before the first answer.
    assert!(!text.contains(REREADS), "{}", text.0);
    assert!(c.app.picker.is_none() && c.app.warning.is_none());
    assert_eq!(
        (lead(&c), sup.sidekick_effort()),
        (Effort::High, Effort::High)
    );
    // Every line that names an effort names the one in use.
    assert!(c.app.status_line().contains(" · high effort · "));
    let text = c.report("/status");
    assert!(
        text.contains("Lead Opus 5.5 high effort Anthropic API key"),
        "{text}"
    );
    assert!(
        text.contains("Sidekick Haiku 5.5 high effort Anthropic API key"),
        "{text}"
    );
    assert!(
        text.contains("Anthropic the lead claude-opus-5-5"),
        "{text}"
    );
    assert!(
        text.contains("Anthropic the sidekick claude-haiku-5-5"),
        "{text}"
    );
    let cost = c.cost_report().await;
    assert!(cost.contains("Sidekick Haiku 5.5 $0.00"), "{cost}");
    assert!(!cost.contains("effort"), "{cost}");

    c.send("where is the readme?");
    c.pump_until(|c| has(&c.committed(), "t1 found it") && !c.app.busy)
        .await;
    let ran = attempts(&fx, &c);
    assert_eq!(ran.len(), 1);
    assert_eq!((&ran[0].model, ran[0].effort), (&haiku(), Effort::High));
    assert!(side.requests().iter().all(|r| r.effort == Effort::High));

    // Now there is a conversation to read again, and the lead alone would read it.
    let text = after(&mut c, "/effort low");
    assert!(text.contains(REREADS), "{}", text.0);
    // The one in use is no change, so it costs nothing.
    let text = after(&mut c, "/effort low");
    assert!(text.contains("effort: already low"), "{}", text.0);
    assert_eq!(text.times(REREADS), 1);
    c.quit().await;
}

#[tokio::test]
async fn an_effort_typed_during_a_turn_leaves_the_request_that_was_sent() {
    let e = env();
    let held = Arc::new(HeldProvider::new(vec![end("one"), end("two")]));
    let mut c = chat_sized(launch(&e, held.clone(), None), 100, 40);
    c.send("first");
    held.wait_for(0).await;
    c.send("/effort low");
    assert!(c.app.busy);
    assert!(said(&mut c).contains("effort: low from the lead's next request."));
    held.release();
    c.idle().await;
    c.send("second");
    held.wait_for(1).await;
    held.release();
    c.idle().await;
    let sent: Vec<_> = held.requests().iter().map(|r| r.effort).collect();
    assert_eq!(sent, [Effort::Medium, Effort::Low]);
    c.quit().await;
}

#[tokio::test]
async fn effort_works_without_a_sidekick() {
    let e = env();
    let fake = Arc::new(FakeProvider::new(vec![end("one")]));
    let mut c = chat_sized(launch(&e, fake.clone(), None), 100, 40);
    c.send("/effort");
    let shown = screen(&mut c);
    assert!(shown.contains(&format!(
        "Effort   ❯ {MEDIUM}\nFrom the lead's next request."
    )));
    press(&mut c, KeyCode::Right);
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    let text = said(&mut c);
    assert!(
        text.contains("effort: high from the lead's next request."),
        "{}",
        text.0
    );
    assert!(!text.contains("sidekick's"), "{}", text.0);
    c.send("go");
    c.idle().await;
    assert_eq!(fake.requests()[0].effort, Effort::High);
    c.send("/effort");
    let shown = screen(&mut c);
    assert!(shown.contains("\nA change may make the lead re-read the whole conversation.\n"));
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_scale_moves_by_one_stop_and_only_enter_uses_it() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    c.send("/effort");
    let shown = screen(&mut c);
    assert!(shown.contains(&format!("Effort   ❯ {MEDIUM}")), "{shown}");
    // The scale has the only cursor.
    assert_eq!(shown.matches('❯').count(), 1);
    assert!(
        shown.ends_with("←→ effort · Tab next · Space pick · Esc cancel"),
        "{shown}"
    );
    for (code, marked) in [
        (KeyCode::Down, "[medium]"),
        (KeyCode::Right, "[high]"),
        (KeyCode::Right, "[high]"),
        (KeyCode::Left, "[medium]"),
        (KeyCode::Left, "[low]"),
        (KeyCode::Left, "[low]"),
    ] {
        press(&mut c, code);
        assert!(screen(&mut c).contains(marked), "{marked}");
        assert_eq!(lead(&c), Effort::Medium);
    }
    assert!(screen(&mut c).ends_with("←→ effort · Tab next · Enter use · Esc cancel"));
    // Up goes to the columns with the draft kept, and Esc drops it.
    press(&mut c, KeyCode::Up);
    let shown = screen(&mut c);
    assert!(
        shown.contains("❯✓ Opus 5.5") && shown.contains("[low]"),
        "{shown}"
    );
    press(&mut c, KeyCode::Esc);
    assert_eq!((lead(&c), chosen(&c)), (Effort::Medium, None));

    // Back at the stop in force is no change.
    let before = c.committed();
    c.send("/effort");
    press(&mut c, KeyCode::Right);
    press(&mut c, KeyCode::Left);
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    assert_eq!((c.committed(), chosen(&c)), (before, None));

    c.app.pause();
    c.send("/effort");
    press(&mut c, KeyCode::Left);
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none() && c.app.warning.is_none());
    assert_eq!(
        (lead(&c), sup.sidekick_effort()),
        (Effort::Low, Effort::Low)
    );
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn space_keeps_the_effort_in_force_for_a_later_sidekick() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    c.send("/effort");
    press(&mut c, KeyCode::Char(' '));
    assert!(screen(&mut c).ends_with("←→ effort · Tab next · Enter use · Esc cancel"));
    press(&mut c, KeyCode::Enter);
    assert!(said(&mut c).contains("effort: already medium"));
    assert_eq!(chosen(&c), Some(Effort::Medium));
    // Its pair's would be high.
    c.send("/model sidekick sonnet");
    assert_eq!(sup.sidekick_effort(), Effort::Medium);
    c.app.pause();
    c.send("/effort");
    assert!(!screen(&mut c).contains("Space"));
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chosen_effort_outlives_a_change_of_the_sidekick() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    // An untouched scale leaves the pair's own effort, also beside a new model.
    c.send("/model sidekick");
    pick(&mut c, "Sonnet 5.5");
    press(&mut c, KeyCode::Enter);
    assert_eq!(
        (lead(&c), sup.sidekick_effort()),
        (Effort::Medium, Effort::High)
    );
    assert_eq!(chosen(&c), None);
    assert!(!said(&mut c).contains("effort:"));
    // Different efforts mark no stop, and the first press takes the lead's.
    c.app.pause();
    c.send("/effort");
    let shown = screen(&mut c);
    let values = "low ───── medium ───── high   Lead medium · Sidekick high";
    assert!(shown.contains(values), "{shown}");
    assert!(!shown.contains("Space"), "{shown}");
    press(&mut c, KeyCode::Right);
    assert!(screen(&mut c).contains(MEDIUM));
    press(&mut c, KeyCode::Left);
    press(&mut c, KeyCode::Enter);
    assert_eq!(
        (lead(&c), sup.sidekick_effort()),
        (Effort::Low, Effort::Low)
    );
    c.send("/model sidekick luna");
    confirm(&mut c);
    assert_eq!(
        (sup.sidekick_model(), sup.sidekick_effort()),
        (luna(), Effort::Low)
    );
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_answer_covers_a_model_and_the_effort() {
    for accept in [false, true] {
        let fx = fixture();
        let (mut c, sup) = idle_chat(&fx).await;
        c.send("/model sidekick");
        pick(&mut c, "GPT-6 Luna");
        press(&mut c, KeyCode::Tab);
        press(&mut c, KeyCode::Tab);
        press(&mut c, KeyCode::Left);
        press(&mut c, KeyCode::Enter);
        let asked = question(&mut c);
        assert!(asked.starts_with("Change the sidekick to GPT-6 Luna?"));
        assert!(
            asked.contains("\n  Effort     low for the lead and sidekick\n"),
            "{asked}"
        );
        assert_eq!(
            (lead(&c), sup.sidekick_effort()),
            (Effort::Medium, Effort::Medium)
        );
        if accept {
            press(&mut c, KeyCode::Enter);
            assert_eq!(
                (sup.sidekick_model(), sup.sidekick_effort()),
                (luna(), Effort::Low)
            );
            assert_eq!(lead(&c), Effort::Low);
            let note = "effort: low from the lead's next request and the sidekick's next attempt.";
            assert!(said(&mut c).contains(note));
        } else {
            press(&mut c, KeyCode::Esc);
            // The draft is still there.
            assert!(screen(&mut c).contains("❯ [low]"));
            c.app.pause();
            press(&mut c, KeyCode::Esc);
            assert_eq!((sup.sidekick_model(), lead(&c)), (haiku(), Effort::Medium));
        }
        c.quit().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_sidekick_says_when_its_default_effort_is_another() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    // Not asked about, so the note says it.
    c.send("/model sidekick sonnet");
    let note = "sidekick: anthropic:claude-sonnet-5-5 from the next attempt. Its effort is high, \
                its default here. It was medium.";
    let text = said(&mut c);
    assert!(text.contains(note), "{}", text.0);
    // The same effort again is no news.
    c.send("/model sidekick luna");
    assert!(!question(&mut c).contains("Effort"));
    confirm(&mut c);
    assert_eq!(said(&mut c).times("Its effort is"), 1);
    // Nor is one the person chose.
    c.send("/effort low");
    c.send("/model sidekick haiku");
    assert!(!question(&mut c).contains("Effort"));
    confirm(&mut c);
    assert_eq!(
        (sup.sidekick_model(), sup.sidekick_effort()),
        (haiku(), Effort::Low)
    );
    assert_eq!(said(&mut c).times("Its effort is"), 1);
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_says_whose_effort_changes_and_what_the_lead_may_re_read() {
    let policy = || Some("managed policy".to_owned());
    let low = "low for the lead and sidekick";
    let rereads = "the lead's next request may re-read the whole conversation";
    for (answered, fixed, row) in [
        (false, (None, None), low.to_owned()),
        (true, (None, None), format!("{low}; {rereads}")),
        (true, (policy(), None), "low for the sidekick".to_owned()),
        (
            true,
            (None, policy()),
            format!("low for the lead; {rereads}"),
        ),
    ] {
        let fx = fixture();
        let (mut c, _) = idle_chat(&fx).await;
        c.app.has_answered = answered;
        let ctl = c.app.ctl.as_mut().unwrap();
        (ctl.fixed.lead_effort, ctl.fixed.sidekick_effort) = fixed;
        c.send("/effort");
        press(&mut c, KeyCode::Left);
        press(&mut c, KeyCode::Up);
        press(&mut c, KeyCode::Tab);
        pick(&mut c, "GPT-6 Luna");
        press(&mut c, KeyCode::Enter);
        let asked = question(&mut c);
        let words = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(words(&asked).contains(&format!("Effort {row} ")), "{asked}");
        press(&mut c, KeyCode::Esc);
        c.app.pause();
        press(&mut c, KeyCode::Esc);
        c.quit().await;
    }
}

/// A lead at another destination waits for the next turn, while the effort applies at once to
/// the one still at work, which can then re-read everything first.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_about_a_later_lead_says_what_the_one_at_work_may_re_read() {
    for busy in [false, true] {
        let fx = fixture();
        let (mut c, _) = idle_chat(&fx).await;
        c.app.has_answered = true;
        c.app.busy = busy;
        c.send("/model");
        pick(&mut c, "GPT-6.3 Astra");
        (0..3).for_each(|_| press(&mut c, KeyCode::Tab));
        press(&mut c, KeyCode::Left);
        press(&mut c, KeyCode::Enter);
        let asked = question(&mut c);
        let asked = asked.split_whitespace().collect::<Vec<_>>().join(" ");
        let rereads = "Opus 5.5's next request may re-read the whole conversation";
        assert!(asked.contains("low for the lead and sidekick"), "{asked}");
        assert_eq!(asked.contains(rereads), busy, "{asked}");
        press(&mut c, KeyCode::Esc);
        c.app.pause();
        press(&mut c, KeyCode::Esc);
        c.app.busy = false;
        c.quit().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_waiting_lead_goes_on_waiting_through_an_effort_change() {
    let fx = fixture();
    let (mut c, _) = idle_chat(&fx).await;
    c.send("/model astra");
    confirm(&mut c);
    let waiting = |c: &TestChat| c.app.ctl.as_ref().unwrap().waiting().map(|m| m.model);
    assert_eq!(waiting(&c).as_deref(), Some("gpt-6.3-astra"));
    c.send("/effort high");
    assert_eq!(waiting(&c).as_deref(), Some("gpt-6.3-astra"));
    assert_eq!(lead(&c), Effort::High);
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn effort_max_in_settings_is_shown_and_never_rounded() {
    let fx = fixture();
    let (mut l, sup) = launched(
        &fx,
        vec![],
        Arc::new(FakeProvider::default()),
        openai(vec![]),
    )
    .await;
    l.cfg.effort = Effort::Max;
    let saved: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    l.roles = Arc::new(TestRoles {
        saved: saved.clone(),
        ..Default::default()
    });
    let mut c = chat_sized(l, 100, 40);
    c.send("/effort");
    let shown = screen(&mut c);
    let scale = "Effort   ❯ low ───── medium ───── high   Lead max · Sidekick medium";
    assert!(shown.contains(scale), "{shown}");
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(c.app.picker.is_none());
    // Nor does a change of another role in the same visit round it.
    c.app.pause();
    c.send("/effort");
    press(&mut c, KeyCode::Up);
    pick(&mut c, "Fable 5.2");
    press(&mut c, KeyCode::Enter);
    assert_eq!(
        (lead(&c), sup.sidekick_effort()),
        (Effort::Max, Effort::Medium)
    );
    assert!(c.app.status_line().contains(" · max effort · "));
    assert!(c.report("/status").contains("Lead Opus 5.5 max effort"));
    c.app.pause();
    c.send("/model save");
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    assert!(!saved.lock().unwrap()[0].contains("effort"));
    // The first press goes to the nearest stop.
    c.app.pause();
    c.send("/effort");
    press(&mut c, KeyCode::Left);
    assert!(screen(&mut c).contains("medium ───── [high]"));
    press(&mut c, KeyCode::Enter);
    assert_eq!(
        (lead(&c), sup.sidekick_effort()),
        (Effort::High, Effort::High)
    );
    c.app.pause();
    c.send("/model save");
    c.app.pause();
    press(&mut c, KeyCode::Enter);
    let last = saved.lock().unwrap().last().unwrap().clone();
    assert!(last.ends_with(" / effort high"), "{last}");
    c.quit().await;
}

#[tokio::test]
async fn typed_effort_max_names_the_flag_and_the_setting() {
    let e = env();
    let mut c = chat_sized(launch(&e, Arc::new(FakeProvider::default()), None), 100, 40);
    for value in ["max", "xhigh", "enormous"] {
        c.send(&format!("/effort {value}"));
        let why = "effort not changed: choose low, medium or high. For xhigh or max, start Fusor \
                   with --effort for the lead, or set pairEffort in settings for both";
        assert_eq!(c.app.notice.as_deref(), Some(why));
        assert_eq!((lead(&c), chosen(&c)), (Effort::Medium, None));
    }
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn managed_policy_alone_fixes_an_effort() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    let policy = || Some("managed policy".to_owned());
    // The lead's alone: the sidekick's still changes.
    c.app.ctl.as_mut().unwrap().fixed.lead_effort = policy();
    c.send("/effort");
    assert!(
        screen(&mut c).contains("The sidekick alone. The lead's stays: managed policy sets it.")
    );
    press(&mut c, KeyCode::Right);
    press(&mut c, KeyCode::Enter);
    assert_eq!(
        (lead(&c), sup.sidekick_effort()),
        (Effort::Medium, Effort::High)
    );
    let note = "effort: high from the sidekick's next attempt. The lead keeps medium: managed \
                policy sets it for this session.";
    assert!(said(&mut c).contains(note));
    // Both.
    c.app.ctl.as_mut().unwrap().fixed.sidekick_effort = policy();
    c.send("/effort low");
    let why = "This chat keeps effort medium for the lead and high for the sidekick: managed \
               policy sets it for this session.";
    let notice = c.app.notice.clone().unwrap();
    assert_eq!(notice, format!("effort not changed: {why}"));
    c.send("/effort");
    let shown = screen(&mut c);
    assert!(shown.contains(why) || shown.replace('\n', " ").contains(why));
    assert!(shown.ends_with("\nTab next · Esc cancel"), "{shown}");
    for code in [KeyCode::Left, KeyCode::Right, KeyCode::Char(' ')] {
        press(&mut c, code);
        assert_eq!(screen(&mut c), shown);
    }
    press(&mut c, KeyCode::Esc);
    // The sidekick's alone. A new one gets policy's effort through its pair.
    c.app.ctl.as_mut().unwrap().fixed.lead_effort = None;
    c.send("/effort low");
    assert_eq!(
        (lead(&c), sup.sidekick_effort()),
        (Effort::Low, Effort::High)
    );
    let note = "effort: low from the lead's next request. The sidekick keeps high: managed \
                policy sets it for this session.";
    assert!(said(&mut c).contains(note));
    c.send("/model sidekick sonnet");
    assert_eq!(sup.sidekick_effort(), Effort::High);
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_supervisor_that_has_stopped_keeps_its_effort_and_the_lead_changes() {
    let fx = fixture();
    let (mut c, sup) = idle_chat(&fx).await;
    sup.stop_for_tests("test");
    let text = after(&mut c, "/effort high");
    let note = "effort: high from the lead's next request. The sidekick keeps medium: the \
                supervisor stopped (test)";
    assert!(text.contains(note), "{}", text.0);
    assert_eq!(
        (lead(&c), sup.sidekick_effort()),
        (Effort::High, Effort::Medium)
    );
    c.quit().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_scale_fits_every_width_and_height() {
    let fx = fixture();
    let (mut c, _) = idle_chat(&fx).await;
    let efforts = [Effort::Medium, Effort::XHigh];
    for effort in efforts {
        c.app.ctl.as_ref().unwrap().effort.set(effort);
        c.send("/effort");
        for answered in [false, true] {
            c.app.has_answered = answered;
            for width in 24..=100 {
                for height in PICKER_FLOOR..=PICKER_CAP {
                    let backend = TestBackend::new(width, height);
                    let mut term = ratatui::Terminal::new(backend).unwrap();
                    term.draw(|f| crate::render(&c.app, f)).unwrap();
                    let lines = rows(term.backend().buffer());
                    let case = format!("{effort:?} {width}x{height} {lines:#?}");
                    let scale = lines.iter().find(|l| l.contains('❯')).expect(&case);
                    let value = if effort == Effort::Medium {
                        vec!["low", "[medium]", "high"]
                    } else {
                        vec!["xhigh", "medium"]
                    };
                    assert!(value.iter().all(|v| scale.contains(v)), "{case}");
                    assert!(!scale.contains('…'), "{case}");
                    if answered {
                        let text = lines.join(" ").split_whitespace().collect::<String>();
                        assert!(text.contains("re-readthewholeconversation."), "{case}");
                    }
                    let keys = lines.iter().rfind(|l| !l.is_empty()).unwrap();
                    assert!(keys.contains("Esc"), "{case}");
                }
            }
        }
        press(&mut c, KeyCode::Esc);
        c.app.pause();
    }
    c.quit().await;
}

/// Prints the screens a person sees. Run it with `--nocapture`.
#[tokio::test(flavor = "multi_thread")]
async fn the_scale_stays_under_the_columns() {
    let fx = fixture();
    let (mut c, _) = idle_chat(&fx).await;
    c.app.has_answered = true;
    c.send("/effort");
    for width in [100, 80, 66, 60] {
        let lines = drawn(&c, width);
        println!("{width} columns\n{}\n", lines.join("\n"));
        let at = |text: &str| lines.iter().position(|l| l.contains(text)).unwrap();
        assert!(at("Opus 5.5") < at("❯"));
        assert!(lines[at("❯")].contains(MEDIUM));
        assert!(lines[at("❯") + 1].starts_with("Lead and sidekick."));
    }
    press(&mut c, KeyCode::Esc);
    c.quit().await;
}
