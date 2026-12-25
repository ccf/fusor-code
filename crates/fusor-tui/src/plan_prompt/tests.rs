use super::*;
use crate::Chat;
use crate::tests::{Env, chat, ctrl, end, env, last_texts, launch, read_call, turn};
use crossterm::event::KeyCode::{Char, Enter, Esc, Tab};
use fusor_agent::{ApprovalRequest, Asker, FakeProvider, HeldProvider};
use fusor_protocol::journal::{HoldReason, LandingId, LandingKind};
use fusor_protocol::task::GitSha;
use fusor_supervisor::landing::{LandingInfo, LandingState};
use ratatui::backend::TestBackend;

type TestChat = Chat<TestBackend>;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, crossterm::event::KeyModifiers::NONE)
}

fn press(c: &mut TestChat, code: KeyCode) {
    c.app.pause();
    c.app.on_key(key(code));
}

fn held(c: &mut TestChat) {
    c.app.on_landings(vec![LandingInfo {
        id: LandingId(1),
        kind: LandingKind::Merge {
            task: TaskId(1),
            commit: GitSha::try_from("ab".repeat(20)).unwrap(),
        },
        state: LandingState::Held(HoldReason::Requested),
        flags: vec![],
        landed: vec![],
    }]);
}

fn complete(c: &mut TestChat) {
    c.type_str("/he");
    press(c, Tab);
    assert_eq!(c.app.editor.take(), "/help ");
}

#[tokio::test]
async fn a_key_session_never_shows_the_row() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    complete(&mut c);
    c.send("/sidekick");
    assert_eq!(
        c.app.notice.as_deref(),
        Some("There is no /sidekick. Nothing was sent. /help lists the commands.")
    );
    held(&mut c);
    press(&mut c, Tab);
    c.draw().unwrap();
    assert!(c.live_region().contains("▌ l    Later."));
    assert!(c.live_region().contains("▌ Esc  Back to typing"));
    assert!(!c.screen().contains("ChatGPT"));
    press(&mut c, Esc);
    c.draw().unwrap();
    assert!(!c.app.landings.open());
    c.quit().await;
}

fn stops(causes: &[PlanCause]) -> PlanStops {
    PlanStops {
        seq: causes.len() as u64,
        stops: (1..).map(TaskId).zip(causes.iter().copied()).collect(),
        ..Default::default()
    }
}

fn pending() -> PlanPrompt {
    let mut p = PlanPrompt::default();
    p.on_stops(&stops(&[PlanLimit]), None);
    p
}

fn hit(p: &mut PlanPrompt, code: KeyCode) -> (bool, Option<Act>) {
    p.on_key(key(code), true, false)
}

#[test]
fn a_stop_raises_its_prompt_once_per_cause() {
    let mut p = PlanPrompt::default();
    let mut view = PlanStops::default();
    let mut next = |p: &mut PlanPrompt, cause, why| {
        view.seq += 1;
        view.closed = vec![cause];
        view.stops.push((TaskId(view.seq as u32), cause));
        p.on_stops(&view, why)
    };
    assert_eq!(next(&mut p, PlanLimit, None).len(), 1);
    assert!(next(&mut p, PlanLimit, None).is_empty());
    hit(&mut p, Tab);
    hit(&mut p, Char('n'));
    assert!(next(&mut p, PlanLimit, None).is_empty());
    assert!(p.row().is_none());
    p.answered(PlanLimit);
    assert_eq!(next(&mut p, PlanLimit, None).len(), 1);
    let mut next = |p: &mut PlanPrompt, why| next(p, SignInEnded, why);
    assert_eq!(next(&mut p, None).len(), 1);
    assert!(p.row().unwrap().contains("limit reached"));
    p.answered(PlanLimit);
    // The last limit stop happened before the answer, but missed the preceding poll.
    let mut late = pending();
    late.answered(PlanLimit);
    assert!(late.on_stops(&stops(&[PlanLimit; 2]), None).is_empty());
    let change = next(&mut p, Some(SignInCause::OtherAccount));
    assert_eq!(change.len(), 1);
    assert!(note(&change[0], true, false).starts_with("ChatGPT is now"));
    assert!(next(&mut p, None).is_empty());
    assert!(p.row().unwrap().contains("another account"));
    hit(&mut p, Tab);
    hit(&mut p, Char('n'));
    assert!(next(&mut p, Some(SignInCause::PlanUsageWithdrawn)).is_empty());
    assert!(p.bring_back());
    assert!(p.row().unwrap().contains("--reconsent"));
}

#[test]
fn the_row_takes_no_key_until_tab() {
    let p = pending();
    for code in ('a'..='z').map(Char).chain([Enter, Esc]) {
        assert!(!p.takes_key(&key(code), false));
    }
    assert!(p.takes_key(&key(Tab), false));
    assert!(!p.takes_key(&key(Tab), true));
}

#[test]
fn a_tab_or_a_letter_pressed_too_soon_answers_nothing() {
    let mut p = pending();
    for code in [Tab, Char('b'), Char('t')] {
        let before = p.row();
        assert_eq!(p.on_key(key(code), false, false), (true, None));
        assert_eq!(p.row(), before);
        hit(&mut p, code);
    }
    assert!(p.row().unwrap().contains("https://"));
}

fn front(usage: bool) -> PlanPrompt {
    let mut p = pending();
    hit(&mut p, Tab);
    if usage {
        hit(&mut p, Char('b'));
    }
    p
}

#[test]
fn enter_esc_and_n_are_not_now_at_every_step() {
    for usage in [false, true] {
        for code in [Enter, Esc, Char('n')] {
            let mut p = front(usage);
            let before = p.row();
            assert_eq!(p.on_key(key(code), false, false), (true, None));
            assert_eq!(p.row(), before);
            assert_eq!(hit(&mut p, code), (true, Some(Act::NotNow(PlanLimit))));
            assert!(p.row().is_none());
            assert!(p.bring_back());
        }
    }
}

#[test]
fn a_stray_key_leaves_the_front_and_is_not_taken() {
    for ch in ['x', '3', 's', 'k'] {
        let mut p = front(false);
        assert_eq!(hit(&mut p, Char(ch)), (false, None));
        assert!(!p.in_front());
        assert_eq!(p.row(), pending().row());
    }
}

#[test]
fn leaving_the_front_drops_the_usage_step() {
    let mut p = front(true);
    p.leave_front();
    for _ in 0..2 {
        assert_eq!(hit(&mut p, Char('t')), (false, None));
        assert_eq!(p.row(), pending().row());
        hit(&mut p, Tab);
    }
}

#[test]
fn the_sign_in_ended_prompt_offers_not_now_and_names_fusor_login_until_the_chat_can_sign_in() {
    use SignInCause::*;
    let plain = [NotSignedIn, Refused, ClientDropped, Unreadable];
    let all = plain.into_iter().chain([PlanUsageWithdrawn, OtherAccount]);
    for why in [None].into_iter().chain(all.map(Some)) {
        let line = match why {
            Some(OtherAccount) => {
                "ChatGPT is now signed in to another account. Start a new session to use it."
            }
            Some(PlanUsageWithdrawn) => "Run fusor login --reconsent in another terminal.",
            _ => "Run fusor login in another terminal.",
        };
        let mut p = PlanPrompt::default();
        assert!(note(&p.on_stops(&stops(&[SignInEnded]), why)[0], true, false).contains(line));
        assert_eq!(
            p.row().unwrap(),
            format!("ChatGPT sign-in ended. {line}  Tab: [n]ot now")
        );
        for ch in ['s', 'b', 'k', 't'] {
            hit(&mut p, Tab);
            assert_eq!(hit(&mut p, Char(ch)), (false, None));
        }
        hit(&mut p, Tab);
        assert_eq!(hit(&mut p, Enter).1, Some(Act::NotNow(SignInEnded)));
    }
}

#[test]
fn a_paused_lead_changes_the_second_sentence() {
    for cause in [SignInEnded, PlanLimit] {
        let text = note(
            &PlanPrompt::default().on_lead_stop(cause, None).unwrap(),
            true,
            false,
        );
        assert!(text.contains("The lead is paused."));
        assert!(!text.contains("carrying on"));
    }
}

use crate::{PlanHooks, commands};
use fusor_protocol::{AskClass, ProviderId, StopReason};
use fusor_provider::pricing::{BUILTIN_PRICES, load_price_table};

fn with_prompt() -> (Env, TestChat) {
    let e = env();
    let mut l = launch(&e, Arc::new(FakeProvider::default()), None);
    l.deps.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
    l.providers.add_fake(Arc::new(
        FakeProvider::default().with_id(ProviderId::OpenAi),
    ));
    let mut c = chat(l);
    c.app.on_plan_stops(stops(&[PlanLimit]));
    (e, c)
}

fn usage(c: &mut TestChat) {
    press(c, Tab);
    press(c, Char('b'));
    let row = c.app.plan_prompt.row().unwrap();
    assert!(row.contains("https://chatgpt.com/settings/usage"));
}

#[tokio::test]
async fn a_retry_after_a_queued_message_cannot_release_the_next_limit_wait() {
    use fusor_agent::{Inbox, LeadEvent, LiveEvent, Pause};
    use fusor_protocol::ErrorClass;
    use futures::FutureExt;

    const STOP: Pause = Pause::PlanStopped(ErrorClass::PlanLimit);
    for already_waiting in [false, true] {
        let e = env();
        let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
        // Drive this inbox ourselves so the chat can lag behind the session.
        let (inbox, _tx) = crate::ChatInbox::new(None, None);
        c.app.plan_prompt.go = inbox.plan_go();
        inbox.steering().push("queued".into());
        if !already_waiting {
            c.on_live(LiveEvent::Paused(STOP));
            usage(&mut c);
        }
        let first = inbox.wait(STOP, &c.cancel).now_or_never();
        assert_eq!(first, Some(Some(vec![LeadEvent::human("queued")])));

        let cancel = c.cancel.clone();
        let mut second = inbox.wait(STOP, &cancel);
        if already_waiting {
            assert!((&mut second).now_or_never().is_none());
            c.on_live(LiveEvent::Paused(STOP));
            usage(&mut c);
        }
        // The first wait has ended, but its Resumed event is still in transit.
        press(&mut c, Char('t'));
        assert!(c.app.plan_prompt.row().is_none());
        let kept = inbox.plan_go().is_given();
        c.on_live(LiveEvent::Resumed);
        c.on_live(LiveEvent::Paused(STOP));
        assert!((&mut second).now_or_never().is_none());
        assert!(!kept);
        usage(&mut c);
        press(&mut c, Char('t'));
        assert_eq!(second.now_or_never(), Some(Some(vec![])));
    }
}

#[tokio::test]
async fn a_go_ahead_before_the_wait_survives_even_after_an_earlier_stop() {
    use fusor_agent::{Inbox, LiveEvent, Pause};
    use fusor_protocol::ErrorClass;
    use futures::FutureExt;

    const STOP: Pause = Pause::PlanStopped(ErrorClass::PlanLimit);
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    let (inbox, _tx) = crate::ChatInbox::new(None, None);
    c.app.plan_prompt.go = inbox.plan_go();
    c.on_live(LiveEvent::Paused(STOP));
    usage(&mut c);
    press(&mut c, Char('t'));
    assert_eq!(
        inbox.wait(STOP, &c.cancel).now_or_never(),
        Some(Some(vec![]))
    );
    c.on_live(LiveEvent::Resumed);
    c.on_live(LiveEvent::Paused(Pause::EndTurn));

    // A task's row can supply a go-ahead after the lead checked for a pending
    // key but before the chat sees the lead's pause or the inbox starts waiting.
    c.app.on_plan_stops(PlanStops {
        closed: vec![PlanLimit],
        ..stops(&[PlanLimit])
    });
    assert!(c.app.plan_prompt.row().is_some());
    assert_eq!(c.app.plan_prompt.lead_paused(), None);
    inbox.plan_go().give(PlanLimit);
    // Even the resume that started this turn can still be in the event queue.
    c.on_live(LiveEvent::Resumed);
    c.on_live(LiveEvent::Paused(STOP));
    assert_eq!(
        inbox.wait(STOP, &c.cancel).now_or_never(),
        Some(Some(vec![]))
    );
}

fn plain(c: &mut TestChat) {
    assert_eq!(c.app.plan_prompt.row(), pending().row());
    press(c, Char('t'));
    assert_eq!(c.app.editor.take(), "t");
}

#[tokio::test]
async fn the_lead_keeps_working_while_a_prompt_is_pending() {
    let e = env();
    std::fs::write(e.root.join("a.txt"), "hi").unwrap();
    let read = turn(vec![read_call("r")], StopReason::ToolUse);
    let lead = Arc::new(HeldProvider::new(vec![read, end("finished")]));
    let mut c = chat(launch(&e, lead.clone(), None));
    c.send("read");
    c.app.on_plan_stops(stops(&[PlanLimit]));
    c.send("also check b");
    assert!(c.live_region().contains("Tab: [b]"));
    c.type_str("draft");
    lead.release();
    lead.release();
    c.idle().await;
    assert_eq!(last_texts(&lead.requests(), 1), ["also check b"]);
    assert_eq!(c.app.editor.take(), "draft");
    assert!(c.live_region().contains("Tab: [b]"));
    let log = c.committed().join("\n");
    assert_eq!(log.matches("carrying on").count(), 1);
    assert!(log.contains("finished"));
    c.quit().await;
}

#[tokio::test]
async fn a_letter_pressed_too_early_does_not_reach_the_draft() {
    let (_env, mut c) = with_prompt();
    press(&mut c, Tab);
    c.type_str("b");
    assert!(c.app.editor.is_empty());
    assert_eq!(c.app.plan_prompt.row(), front(false).row());
    usage(&mut c);
}

#[tokio::test]
async fn a_quick_n_after_tab_restarts_the_pause_before_not_now() {
    let (e, mut c) = with_prompt();
    press(&mut c, Tab);
    for _ in 0..3 {
        c.app.on_key(key(Char('n')));
        assert!(c.app.plan_prompt.in_front());
        c.app.age(crate::approvals::PAUSE * 2 / 3);
    }
    assert!(c.app.editor.is_empty());
    press(&mut c, Char('n'));
    assert!(c.app.plan_prompt.row().is_none());
    let log = e.store.read_journal(&c.id).unwrap();
    let (cause, answer) = (PlanLimit, PlanAnswer::NotNow);
    assert_eq!(log.len(), 1);
    assert_eq!(
        log[0].entry,
        JournalEntry::PlanAccessAnswer { cause, answer }
    );
}

#[tokio::test]
async fn interrupting_a_busy_lead_drops_the_usage_step() {
    let e = env();
    let lead = Arc::new(HeldProvider::new(vec![end("working now\nfinished")]));
    let mut c = chat(launch(&e, lead, None));
    c.send("work");
    c.pump_until(|c| c.screen().contains("working now")).await;
    c.app.on_plan_stops(stops(&[PlanLimit]));
    usage(&mut c);
    c.on_event(ctrl('c'));
    assert!(c.app.interrupting);
    press(&mut c, Char('t'));
    assert_eq!(c.app.editor.take(), "t");
    assert_eq!(c.app.plan_prompt.row(), pending().row());
    assert!(e.store.read_journal(&c.id).unwrap().is_empty());
}

#[tokio::test]
async fn opening_the_quit_dialog_drops_the_usage_step_before_any_dialog_key() {
    let (_env, mut c) = with_prompt();
    held(&mut c);
    c.app.delegating = true;
    usage(&mut c);
    crate::quit::request(&mut c.app, crate::quit::After::Quit);
    assert!(c.app.quit_dialog.is_some());
    assert_eq!(c.app.plan_prompt.row(), pending().row());
    press(&mut c, Esc);
    plain(&mut c);
}

#[tokio::test]
async fn the_file_popup_drops_the_usage_step_when_it_takes_tab() {
    let (e, mut c) = with_prompt();
    std::fs::write(e.root.join("demo.rs"), "").unwrap();
    usage(&mut c);
    press(&mut c, Char('@'));
    c.pump_until(|c| c.live_region().contains("demo.rs")).await;
    assert_eq!(c.app.plan_prompt.row(), pending().row());
    // Isolate the popup's own key path from the focus reset on typing '@'.
    hit(&mut c.app.plan_prompt, Tab);
    hit(&mut c.app.plan_prompt, Char('b'));
    assert!(c.app.plan_prompt.in_front());
    press(&mut c, Tab);
    assert_eq!(c.app.editor.take(), "@demo.rs");
    plain(&mut c);
}

// The draws wait while the window changes size: what the key would answer may not be on
// screen yet.
#[tokio::test]
async fn a_key_while_the_draws_wait_answers_nothing() {
    use crossterm::event::Event;

    let (_env, mut c) = with_prompt();
    press(&mut c, Tab);
    c.draw().unwrap();
    c.app.pause();
    c.on_event(Event::Resize(80, 30));
    assert!(c.redraw(&mut 0));
    c.on_event(Event::Key(key(Char('n'))));
    assert!(c.app.plan_prompt.in_front());
    c.draw().unwrap();
    c.app.pause();
    press(&mut c, Char('n'));
    assert!(!c.app.plan_prompt.in_front());
}

#[tokio::test]
async fn an_approval_takes_the_row_out_of_front() {
    use crate::app::PromptInput;
    let (e, mut c) = with_prompt();
    usage(&mut c);
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    c.app.on_request(
        ApprovalRequest {
            details: Default::default(),
            tool: "Bash".into(),
            input: serde_json::json!({"command":"cargo doc"}),
            cwd: e.root.clone(),
            reason: "docs".into(),
            asker: Asker::Lead,
            class: AskClass::Person,
        },
        tx,
    );
    assert!(!c.app.plan_prompt.in_front());
    c.draw().unwrap();
    assert!(!c.live_region().contains("ChatGPT"));
    press(&mut c, Tab);
    assert!(matches!(c.app.prompt, PromptInput::Comment(_)));
    press(&mut c, Esc);
    press(&mut c, Char('y'));
    assert!(rx.try_recv().is_ok());
    c.draw().unwrap();
    assert!(c.live_region().contains("Tab: [b]"));
    plain(&mut c);
    press(&mut c, Tab);
    assert!(c.app.plan_prompt.in_front());
}

#[tokio::test]
async fn a_paste_the_picker_and_the_quit_dialog_take_the_row_out_of_front() {
    let (_env, mut c) = with_prompt();
    usage(&mut c);
    c.app.on_paste("t");
    assert_eq!(c.app.editor.take(), "t");
    plain(&mut c);
    for cmd in ["/model", "/model gpt-6-luna"] {
        usage(&mut c);
        commands::run(&mut c.app, cmd);
        assert!(c.app.picker.is_some() || c.app.warning.is_some());
        assert!(!c.app.plan_prompt.in_front());
        press(&mut c, Esc);
        plain(&mut c);
    }
    held(&mut c);
    c.app.delegating = true;
    usage(&mut c);
    c.on_event(ctrl('d'));
    assert!(c.app.quit_dialog.is_some());
    press(&mut c, Esc);
    plain(&mut c);
}

#[tokio::test]
async fn the_plan_row_has_the_tab_before_a_held_landing() {
    let (_env, mut c) = with_prompt();
    held(&mut c);
    press(&mut c, Tab);
    assert!(c.app.plan_prompt.in_front());
    press(&mut c, Esc);
    press(&mut c, Tab);
    c.draw().unwrap();
    assert!(c.live_region().contains("▌ Esc  Back to typing"));
}

#[tokio::test]
async fn an_open_revert_confirmation_keeps_tab_and_n_when_a_plan_stop_arrives() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    held(&mut c);
    press(&mut c, Tab);
    c.draw().unwrap();
    press(&mut c, Char('r'));
    c.draw().unwrap();
    assert!(c.live_region().contains("▌ y    Yes, revert it"));
    assert!(c.live_region().contains("▌ n    No. Esc does the same."));
    c.app.on_plan_stops(stops(&[PlanLimit]));
    press(&mut c, Tab);
    press(&mut c, Char('n'));
    assert!(c.app.folder_reminder(80).iter().any(|line| {
        line.to_string()
            .contains("Tab to answer: view, apply, revert or later")
    }));
    assert!(e.store.read_journal(&c.id).unwrap().is_empty());
    assert_eq!(c.app.plan_prompt.row(), pending().row());
    press(&mut c, Tab);
    assert!(c.app.plan_prompt.in_front());
}

#[tokio::test]
async fn tab_still_completes_a_command_name() {
    let (_env, mut c) = with_prompt();
    complete(&mut c);
    assert!(!c.app.plan_prompt.in_front());
}

fn hooks(c: &mut TestChat) {
    c.app.ctl.as_mut().unwrap().plan_hooks = Some(PlanHooks::new(Arc::new(|| None), None));
}

#[tokio::test]
async fn status_names_the_stop_and_the_answer() {
    let (_env, mut c) = with_prompt();
    assert!(!c.report("/status").contains("ChatGPT plan limit"));
    hooks(&mut c);
    let unanswered = "ChatGPT plan limit reached, not answered";
    assert!(c.report("/status").contains(unanswered));
    usage(&mut c);
    press(&mut c, Esc);
    assert!(
        c.report("/status")
            .contains("ChatGPT plan limit reached, not now")
    );
}

#[tokio::test]
async fn sidekick_brings_back_a_dismissed_prompt_only_with_plan_hooks() {
    let (_env, mut c) = with_prompt();
    usage(&mut c);
    press(&mut c, Esc);
    c.send("/sidekick");
    assert_eq!(
        c.app.notice.as_deref(),
        Some("There is no /sidekick. Nothing was sent. /help lists the commands.")
    );
    hooks(&mut c);
    c.send("/help");
    let entry = ("/sidekick", "bring back the ChatGPT plan prompt");
    assert!(c.screen().contains(&format!("{:<13} {}", entry.0, entry.1)));
    for name in ["/login", "/logout"] {
        c.send(name);
        assert_eq!(
            c.app.notice,
            Some(format!(
                "There is no {name}. Nothing was sent. /help lists the commands."
            ))
        );
    }
    c.type_str("/si");
    assert_eq!(c.app.popup(), [entry]);
    press(&mut c, Tab);
    assert_eq!(c.app.editor.take(), "/sidekick ");
    c.send("/sidekick");
    plain(&mut c);
    usage(&mut c);
    press(&mut c, Char('t'));
    c.send("/sidekick");
    let empty = "No ChatGPT plan prompt is waiting. /model changes the lead's model.";
    assert!(c.screen().contains(empty));
}

#[tokio::test]
async fn the_plan_stop_names_the_sidekick_command() {
    let task = PlanPrompt::default().on_stops(&stops(&[PlanLimit]), None);
    let lead = PlanPrompt::default().on_lead_stop(PlanLimit, None).unwrap();
    let words = note(&task[0], true, false);
    assert!(words.contains("type /model sidekick NAME. It changes this chat"));
    assert!(words.contains("/model save keeps it for new ones."));
    assert!(
        note(&lead, true, false).contains("/model NAME for another lead and /model sidekick NAME")
    );
    // Where the sidekick cannot be changed, nothing offers to.
    for raised in [&task[0], &lead] {
        assert!(!note(raised, false, false).contains("sidekick NAME"));
    }
    assert_eq!(
        pending().row().unwrap(),
        "ChatGPT plan limit reached.  Tab: [b]uy more usage [n]ot now"
    );
    let (e, mut c) = with_prompt();
    hooks(&mut c);
    for answer in ['n', 't'] {
        c.send("/sidekick");
        usage(&mut c);
        press(&mut c, Char(answer));
        for dir in ["fusor", "home/.fusor", "project/.fusor", "project/.claude"] {
            assert!(!e.base.join(dir).join("settings.json").exists());
        }
    }
}

#[test]
fn a_sidekick_off_the_plan_ends_the_stop_until_it_goes_back() {
    let mut p = pending();
    p.sidekick_moved(false);
    assert!(p.row().is_none() && !p.takes_key(&key(Tab), false));
    assert!(!p.bring_back());
    // A task that was still on the plan closes nothing.
    let late = p.on_stops(&stops(&[PlanLimit; 2]), None);
    assert!(matches!(late[..], [Raised::Left(..)]));
    let words = note(&late[0], true, false);
    assert!(words.contains("New tasks run on the sidekick you chose since."));
    // With None chosen there is no sidekick for them, and none to use the API key.
    for late in [&late[0], &Raised::Late(TaskId(2), PlanLimit)] {
        assert_eq!(
            note(late, false, true),
            "Task t2 stopped on your ChatGPT plan before you chose no sidekick (ChatGPT plan \
             limit reached). New tasks are refused until you pick a sidekick."
        );
    }
    assert!(p.row().is_none());
    // The lead's own stop is still asked about.
    let lead = p.on_lead_stop(PlanLimit, None);
    assert!(matches!(lead, Some(Raised::New(PlanLimit, ..))));
    assert!(p.row().is_some());

    let mut p = pending();
    hit(&mut p, Tab);
    hit(&mut p, Char('n'));
    p.sidekick_moved(false);
    p.sidekick_moved(true);
    assert_eq!(p.row(), pending().row());
}

#[cfg(debug_assertions)]
mod lead {
    use super::*;
    use crate::tests::limit;
    use JournalEntry::*;
    use fusor_agent::TurnOutcome;
    use fusor_protocol::ErrorClass;

    async fn paused(times: usize) -> (Env, TestChat, Arc<FakeProvider>) {
        let e = env();
        let mut script: Vec<_> = (0..times).map(|_| limit()).collect();
        script.push(end("recovered"));
        let fake = Arc::new(FakeProvider::new(script).on_plan());
        let mut c = chat(launch(&e, fake.clone(), None));
        c.send("first");
        c.idle().await;
        assert_eq!(c.app.plan_prompt.row(), pending().row());
        assert!(c.screen().contains("The lead is paused."));
        (e, c, fake)
    }

    #[tokio::test]
    async fn a_plan_lead_pauses_and_a_message_tries_again() {
        let (_env, mut c, fake) = paused(1).await;
        let notice =
            "the lead is paused: ChatGPT plan limit reached. Tab answers. A message tries again.";
        assert_eq!(c.app.notice.as_deref(), Some(notice));
        c.send("again");
        c.idle().await;
        let requests = fake.requests();
        assert!(requests[1].messages.starts_with(&requests[0].messages));
        assert_eq!(last_texts(&requests, 1), ["again"]);
        assert!(c.screen().contains("recovered"));
    }

    #[tokio::test]
    async fn a_queued_retry_clears_the_pause_notice() {
        let e = env();
        let fake = FakeProvider::new(vec![limit(), end("recovered")]).on_plan();
        let mut c = chat(launch(&e, Arc::new(fake), None));
        c.send("first");
        c.send("queued");
        c.pump_until(|c| c.screen().contains("recovered")).await;
        assert_eq!(c.app.notice, None);
    }

    #[tokio::test]
    async fn a_second_stop_of_a_paused_lead_raises_nothing_new() {
        let (_env, mut c, _) = paused(2).await;
        c.send("again");
        c.idle().await;
        assert_eq!(c.screen().matches("The lead is paused.").count(), 1);
        assert_eq!(c.app.plan_prompt.row(), pending().row());
    }

    #[tokio::test]
    async fn esc_does_not_arm_an_interrupt_while_the_lead_is_paused() {
        let (_env, mut c, _) = paused(1).await;
        press(&mut c, Esc);
        c.send("again");
        c.idle().await;
        assert!(c.screen().contains("recovered"));
    }

    #[tokio::test]
    async fn a_quit_while_the_lead_is_paused_ends_the_session_as_paused() {
        let (_env, c, _) = paused(1).await;
        let class = ErrorClass::PlanLimit;
        assert_eq!(c.quit().await.outcome, Some(TurnOutcome::Paused { class }));
    }

    #[tokio::test]
    async fn after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again() {
        let (e, mut c, fake) = paused(2).await;
        for (marker, count) in [("The lead is paused.", 2), ("recovered", 1)] {
            usage(&mut c);
            press(&mut c, Char('t'));
            assert!(c.app.plan_prompt.row().is_none());
            let log = e.store.read_journal(&c.id).unwrap();
            let (cause, answer) = (PlanLimit, PlanAnswer::TryAgain);
            let last = &log.last().unwrap().entry;
            assert_eq!(last, &PlanAccessAnswer { cause, answer });
            c.pump_until(|c| !c.app.busy && c.screen().matches(marker).count() == count)
                .await;
        }
        let r = fake.requests();
        assert_eq!(r[0].messages, r[1].messages);
    }

    #[tokio::test]
    async fn try_again_gives_the_go_ahead_only_to_a_lead_the_chat_saw_stop() {
        let e = env();
        let lead = Arc::new(HeldProvider::new(vec![end("working now\nfinished")]));
        let mut c = chat(launch(&e, lead.clone(), None));
        c.send("working");
        c.pump_until(|c| c.screen().contains("working now")).await;
        c.app.on_plan_stops(stops(&[PlanLimit]));
        usage(&mut c);
        press(&mut c, Char('t'));
        assert!(!c.app.plan_prompt.go.is_given());
        let (_env, mut c, _) = paused(1).await;
        usage(&mut c);
        press(&mut c, Char('t'));
        assert!(c.app.plan_prompt.go.is_given());
        c.pump_until(|c| c.screen().contains("recovered")).await;
    }

    #[tokio::test]
    async fn a_tasks_limit_retry_leaves_a_lead_paused_on_an_ended_sign_in() {
        let e = env();
        let mut ended = limit().unwrap_err();
        ended.class = ErrorClass::SignInEnded;
        let fake = Arc::new(FakeProvider::new(vec![Err(ended), end("recovered")]).on_plan());
        let mut c = chat(launch(&e, fake.clone(), None));
        c.app.on_plan_stops(stops(&[PlanLimit]));
        c.send("first");
        c.idle().await;
        assert_eq!(c.app.plan_prompt.lead_paused(), Some(SignInEnded));
        usage(&mut c);
        press(&mut c, Char('t'));
        assert!(!c.app.plan_prompt.go.is_given());
        assert!(
            c.app
                .plan_prompt
                .row()
                .unwrap()
                .contains("ChatGPT sign-in ended")
        );
        assert!(c.app.notice.as_deref().unwrap().contains("lead is paused"));
        c.send("signed in");
        c.pump_until(|c| c.screen().contains("recovered")).await;
        assert_eq!(last_texts(&fake.requests(), 1), ["signed in"]);
        let log = e.store.read_journal(&c.id).unwrap();
        assert_eq!(log.len(), 2);
        let (cause, answer) = (PlanLimit, PlanAnswer::TryAgain);
        assert_eq!(log[1].entry, PlanAccessAnswer { cause, answer });
    }

    #[tokio::test]
    async fn each_answer_and_a_leads_stop_are_journalled() {
        let (e, mut c, _) = paused(1).await;
        usage(&mut c);
        let id = c.id;
        let log = || e.store.read_journal(&id).unwrap();
        let (cause, tasks, answer) = (PlanLimit, vec![], PlanAnswer::NotNow);
        assert_eq!(log().len(), 1);
        assert_eq!(log()[0].entry, PlanAccessStopped { cause, tasks });
        press(&mut c, Enter);
        assert_eq!(log()[1].entry, PlanAccessAnswer { cause, answer });
    }

    #[tokio::test]
    async fn not_now_changes_nothing_but_the_row() {
        let (_env, mut c, fake) = paused(2).await;
        usage(&mut c);
        press(&mut c, Esc);
        assert_eq!(c.app.plan_prompt.lead_paused(), Some(PlanLimit));
        c.send("after");
        c.idle().await;
        assert_eq!(last_texts(&fake.requests(), 1), ["after"]);
        assert_eq!(c.screen().matches("The lead is paused.").count(), 1);
        let notice = "the lead is paused: ChatGPT plan limit reached. A message tries again.";
        assert_eq!(c.app.notice.as_deref(), Some(notice));
    }
}

#[test]
fn only_the_confirmed_answer_moves_openai_to_the_key() {
    use std::{collections::BTreeMap, fs, path::Path};

    fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if !path.ends_with("tests") {
                    walk(root, &path, files);
                }
            } else if path.extension().is_some_and(|ext| ext == "rs") && !path.ends_with("tests.rs")
            {
                let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                let text = fs::read_to_string(&path).unwrap();
                let mut lines: Vec<_> = text
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .collect();
                // Some tests quote the attribute in their own source walks.
                if let Some(tests) = lines.iter().rposition(|l| l.trim() == "#[cfg(test)]") {
                    lines.truncate(tests);
                }
                files.insert(name.into(), lines.join("\n"));
            }
        }
    }

    // Take the body through its closing brace at the same indentation.
    fn body<'a>(src: &'a str, start: &str) -> &'a str {
        let (before, after) = src
            .split_once(start)
            .unwrap_or_else(|| panic!("missing {start}"));
        let prefix = before.rsplit('\n').next().unwrap();
        let indent = prefix.len() - prefix.trim_start().len();
        after
            .split_once(&format!("\n{}}}", " ".repeat(indent)))
            .unwrap()
            .0
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = BTreeMap::new();
    for name in ["agent", "supervisor", "tui", "code"] {
        walk(root, &root.join(format!("fusor-{name}/src")), &mut files);
    }
    let sources = |prefix: &str| {
        files
            .iter()
            .filter(|(p, _)| p.starts_with(prefix))
            .map(|(_, s)| s.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    };
    let all = sources("");
    let session = &files["fusor-agent/src/session.rs"];
    let supervisor = sources("fusor-supervisor/");
    let change = body(
        &files["fusor-supervisor/src/plan_access.rs"],
        "fn use_openai_key(",
    );
    let prompt = &files["fusor-tui/src/plan_prompt.rs"];
    let run = body(prompt, "fn run(");
    let confirmed = body(run, "Act::UseKey(cause) =>");
    let commands = &files["fusor-tui/src/commands.rs"];
    let launch = &files["fusor-code/src/launch.rs"];
    assert!(files["fusor-code/src/tui_cmd.rs"].contains("plan_hooks("));

    assert_eq!(all.matches("use_openai_key(").count(), 2);
    assert_eq!(all.matches(".to_key(").count(), 1);
    assert_eq!(all.matches("critic_to_key(").count(), 2); // definition and confirmed answer
    assert_eq!(all.matches("critic_switch.use_key(").count(), 1);
    assert_eq!(all.matches("fn to_key(").count(), 1);
    let compact = |s: &str| s.split_whitespace().collect::<String>();
    for call in [
        "use_openai_key(",
        ".to_key(",
        ".plan_limit_key_hook()",
        "build_key()",
        "critic_to_key(",
    ] {
        assert!(compact(confirmed).contains(call), "{call}");
    }
    // Count references too, so even passing the accessor as a function fails.
    let hooks = compact(body(&files["fusor-tui/src/lib.rs"], "mod plan_hooks {"));
    assert!(hooks.contains(",deferred_key:Option<KeyProvider>,}"));
    assert!(hooks.contains(&compact(
        "fn plan_limit_key_hook(&self) -> Option<&KeyProvider> { self.deferred_key.as_ref() }"
    )));
    assert!(hooks.contains(&compact(
        "fn has_key(&self) -> bool { self.deferred_key.is_some() }"
    )));
    assert_eq!(all.matches("deferred_key").count(), 4); // field, constructor and two reads
    assert_eq!(all.matches("plan_limit_key_hook").count(), 2); // definition and confirmed answer
    assert_eq!(compact(prompt).matches("build_key()").count(), 1);
    assert_eq!(all.matches("Act::UseKey").count(), 2);
    let mark = body(prompt, "Char('y') if self.focus == Focus::Confirm =>");
    assert!(mark.contains("self.focus = Focus::Marked"));
    let enter = body(prompt, "Enter if self.focus == Focus::Marked =>");
    assert!(enter.contains("Act::UseKey(cause)"));
    let mut reads = Vec::new();
    for (path, text) in &files {
        if path.starts_with("fusor-code/") && !path.contains("/chatgpt/") {
            reads.extend(
                text.lines()
                    .filter(|l| l.contains("launch.openai_key"))
                    .map(str::trim),
            );
            assert!(
                !text.contains("openai_key)(") && !text.contains("openai_key("),
                "{path}"
            );
        }
    }
    assert_eq!(
        reads,
        [
            "let openai_key = launch.openai_key.is_some();",
            ".map(|s| crate::chatgpt::source::plan_hooks(s, launch.openai_key.clone()));",
            "launch.openai_key.is_some(),",
        ]
    );
    let calls: usize = files
        .iter()
        .filter(|(p, _)| p.starts_with("fusor-code/src/") && !p.contains("/chatgpt/"))
        .map(|(_, src)| compact(src).matches("key_provider(").count())
        .sum();
    assert_eq!(calls, 2); // definition and sole call
    assert!(compact(launch).contains("key_provider(source.as_ref(),&keys,settings,scanner)"));

    assert_eq!(session.matches("self.provider = ").count(), 1);
    assert!(body(session, "fn set_provider(").contains("self.provider = self.access.over("));
    assert_eq!(session.matches("provider: deps.provider").count(), 1);
    assert!(body(session, "fn open(").contains("provider: deps.provider"));
    assert!(body(session, "fn to_key(").contains("guard(&self.key).get_or_insert("));
    assert_eq!(session.matches("&self.key").count(), 2);
    assert!(session.contains("guard(&self.key).clone()?"));
    assert!(!body(session, "impl AccessSwitch").contains(".take()"));

    let initializers = supervisor
        .lines()
        .filter(|l| l.trim_start().starts_with("providers: "));
    assert_eq!(initializers.count(), 1);
    assert!(
        body(&files["fusor-supervisor/src/supervisor.rs"], "fn open(")
            .contains("providers: Mutex::new(")
    );
    let locks = "lock(&self.providers)";
    let writes = |src: &str| {
        src.split(locks)
            .skip(1)
            .filter(|s| !s.split(';').next().unwrap().contains(".get("))
            .count()
    };
    // Five reads, one of them whether a new sidekick is on a stopped plan, and one write.
    assert_eq!(supervisor.matches(locks).count(), 6);
    assert_eq!(writes(&supervisor), 1);
    let sidekick = &files["fusor-supervisor/src/sidekick.rs"];
    assert_eq!(writes(body(sidekick, "fn install_provider(")), 1);
    // The definition, the confirmed answer, and a change of the sidekick, which installs a
    // client only where none is held, so it never replaces the plan's.
    assert_eq!(supervisor.matches("install_provider").count(), 3);
    assert!(change.contains("self.install_provider(provider)"));
    let sidekick_change = body(sidekick, "fn change_sidekick(");
    assert!(sidekick_change.contains("self.install_provider(inner)"));
    assert!(sidekick_change.contains("_ if held => None"));

    let tui = sources("fusor-tui/");
    assert_eq!(tui.matches("providers.build)(").count(), 1);
    assert!(body(commands, "fn client(").contains("providers.build)("));
    assert_eq!(tui.matches("openai_key = Some(").count(), 1);
    assert!(confirmed.contains("openai_key = Some("));
    assert!(!tui.contains("openai_key = None"));
    assert_eq!(tui.matches("openai_key: None").count(), 1);
    assert!(body(&files["fusor-tui/src/lib.rs"], "fn start(").contains("openai_key: None"));
}

#[cfg(debug_assertions)]
mod choice {
    use super::*;
    use crate::{Event, TuiLaunch, tests::limit};
    use fusor_agent::{Answer, CreatedSession, SpendMeter, TurnOutcome};
    use fusor_protocol::{Billing, LogEvent, ModelRef, ProviderId::OpenAi};
    use fusor_store::SessionId;
    use rust_decimal::Decimal;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    const K: KeyCode = Char('k');
    const Y: KeyCode = Char('y');
    const CHOSEN: &str = "limit reached. You chose your API key for the rest of this session";
    const PAID: &str =
        "OpenAI requests now use your API key for the rest of this session. They are metered.";
    const BACK: &str = "This session was moved to your OpenAI API key before; this launch uses your ChatGPT plan again.";

    struct Clients {
        first: Arc<FakeProvider>,
        paid: Arc<FakeProvider>,
        calls: Arc<AtomicUsize>,
    }

    fn setup(e: &Env) -> (Clients, TuiLaunch) {
        let first = Arc::new(
            FakeProvider::new(vec![limit(), end("still on plan")])
                .with_id(OpenAi)
                .on_plan(),
        );
        let paid = Arc::new(FakeProvider::new(vec![end("paid turn")]).with_id(OpenAi));
        let calls = Arc::new(AtomicUsize::new(0));
        let clients = Clients {
            first: first.clone(),
            paid: paid.clone(),
            calls: calls.clone(),
        };
        let mut l = launch(e, first.clone(), None);
        l.cfg.model = ModelRef {
            provider: OpenAi,
            model: "gpt-6-luna".into(),
        };
        l.deps.prices = load_price_table(BUILTIN_PRICES, None).unwrap();
        l.providers.add_fake(first);
        l.plan_hooks = Some(PlanHooks::new(
            Arc::new(|| None),
            Some(Arc::new(move || {
                calls.fetch_add(1, SeqCst);
                Ok(paid.clone())
            })),
        ));
        (clients, l)
    }

    fn task(e: &Env) -> (Clients, TestChat) {
        let (clients, l) = setup(e);
        let mut c = chat(l);
        c.app.on_plan_stops(stops(&[PlanLimit]));
        (clients, c)
    }

    fn open(c: &mut TestChat) {
        press(c, Tab);
        press(c, K);
        assert!(c.app.plan_prompt.confirming());
    }

    fn mark(c: &mut TestChat) {
        c.draw().unwrap();
        assert!(c.live_region().contains(CONFIRM_ROW));
        press(c, Y);
        c.draw().unwrap();
        assert!(
            c.live_region()
                .contains("Yes, metered API key. Enter to confirm")
        );
    }

    fn choose(c: &mut TestChat) {
        open(c);
        mark(c);
        press(c, Enter);
        assert!(c.app.plan_prompt.key_chosen());
    }

    fn unchanged(e: &Env, id: SessionId, clients: &Clients) {
        assert_eq!(clients.calls.load(SeqCst), 0);
        assert!(clients.paid.requests().is_empty());
        assert!(!e.store.read_journal(&id).unwrap().iter().any(|r| matches!(
            r.entry,
            JournalEntry::PlanAccessAnswer {
                answer: PlanAnswer::UseKey,
                ..
            }
        )));
    }

    #[tokio::test]
    async fn a_word_starting_with_y_and_a_hasty_enter_cannot_choose_the_key() {
        let e = env();
        let (clients, mut c) = task(&e);
        open(&mut c);
        c.draw().unwrap();
        c.app.pause();
        c.type_str("yarn install");
        c.draw().unwrap();
        assert!(c.live_region().contains(CONFIRM_ROW));
        assert!(c.app.editor.is_empty());
        unchanged(&e, c.id, &clients);
        press(&mut c, Enter);
        assert!(c.app.plan_prompt.row().is_none());
        unchanged(&e, c.id, &clients);

        let (clients, mut c) = task(&e);
        open(&mut c);
        mark(&mut c);
        c.on_event(Event::Key(key(Enter)));
        unchanged(&e, c.id, &clients);
        assert!(c.app.plan_prompt.confirming());
        press(&mut c, Enter);
        assert_eq!(clients.calls.load(SeqCst), 1);
        assert!(c.app.plan_prompt.key_chosen());
    }

    #[tokio::test]
    async fn enter_requires_a_drawn_mark_and_a_plain_press() {
        use crossterm::event::{KeyEventKind, KeyModifiers};
        let e = env();
        let (clients, mut c) = task(&e);
        open(&mut c);
        c.draw().unwrap();
        press(&mut c, Y);
        c.on_event(Event::Key(key(Enter)));
        unchanged(&e, c.id, &clients);
        press(&mut c, Enter);
        unchanged(&e, c.id, &clients);
        c.draw().unwrap();
        assert!(c.live_region().contains("Enter to confirm"));
        c.on_event(Event::Resize(80, 24));
        press(&mut c, Enter);
        unchanged(&e, c.id, &clients);
        c.draw().unwrap();
        press(&mut c, Enter);
        assert_eq!(clients.calls.load(SeqCst), 1);

        for event in [
            KeyEvent {
                kind: KeyEventKind::Repeat,
                ..key(Enter)
            },
            KeyEvent::new(Enter, KeyModifiers::ALT),
        ] {
            let (clients, mut c) = task(&e);
            open(&mut c);
            mark(&mut c);
            c.app.pause();
            c.app.on_key(event);
            assert!(c.app.plan_prompt.row().is_none());
            press(&mut c, Enter);
            unchanged(&e, c.id, &clients);
        }
    }

    #[tokio::test]
    async fn a_stray_key_paste_or_focus_loss_clears_the_mark() {
        let e = env();
        for action in ["stray", "paste", "picker"] {
            let (clients, mut c) = task(&e);
            open(&mut c);
            mark(&mut c);
            match action {
                "stray" => press(&mut c, Char('x')),
                "paste" => c.app.on_paste("x"),
                _ => {
                    commands::run(&mut c.app, "/model");
                    press(&mut c, Esc);
                }
            }
            assert!(!c.app.plan_prompt.in_front());
            assert_eq!(
                c.app.editor.take(),
                if action == "picker" { "" } else { "x" }
            );
            open(&mut c);
            c.draw().unwrap();
            press(&mut c, Enter);
            assert!(c.app.plan_prompt.row().is_none());
            unchanged(&e, c.id, &clients);
        }
    }

    #[tokio::test]
    async fn a_new_approval_cannot_take_a_y_meant_for_the_plan_row() {
        let e = env();
        for confirm in [false, true] {
            let (clients, mut c) = task(&e);
            press(&mut c, Tab);
            if confirm {
                press(&mut c, K);
            }
            c.draw().unwrap();
            c.app.pause();
            let (tx, mut rx) = tokio::sync::oneshot::channel();
            c.app.on_request(
                ApprovalRequest {
                    details: Default::default(),
                    tool: "Bash".into(),
                    input: serde_json::json!({"command":"cargo doc"}),
                    cwd: e.root.clone(),
                    reason: "docs".into(),
                    asker: Asker::Lead,
                    class: AskClass::Person,
                },
                tx,
            );
            c.app.on_key(key(Y));
            assert_eq!(c.app.editor.take(), "y");
            assert!(c.app.approvals.current().is_some());
            assert_eq!(
                rx.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            );
            unchanged(&e, c.id, &clients);
            c.draw().unwrap();
            press(&mut c, Y);
            assert_eq!(rx.try_recv().unwrap().answer, Answer::Yes);
        }
    }

    #[tokio::test]
    async fn only_a_plain_k_press_opens_the_confirmation() {
        use crossterm::event::{KeyEventKind, KeyModifiers};
        let e = env();
        let (_, mut c) = task(&e);
        press(&mut c, Tab);
        for event in [
            KeyEvent {
                kind: KeyEventKind::Repeat,
                ..key(K)
            },
            KeyEvent::new(K, KeyModifiers::ALT),
        ] {
            c.app.pause();
            c.app.on_key(event);
            assert!(!c.app.plan_prompt.confirming());
        }
        press(&mut c, K);
        assert!(c.app.plan_prompt.confirming());
    }

    #[tokio::test]
    async fn no_default_enter_esc_or_stray_key_selects_the_api_key() {
        use crossterm::event::KeyEventKind;
        let e = env();
        for code in [Enter, Esc, Char('n'), K, Char('x')] {
            for stage in 0..=2 {
                let (clients, mut c) = task(&e);
                match stage {
                    1 => press(&mut c, Tab),
                    2 => open(&mut c),
                    _ => {}
                }
                press(&mut c, code);
                if stage == 0 && code == K {
                    assert_eq!(c.app.editor.take(), "k");
                }
                if stage == 2 && matches!(code, Enter | Esc | Char('n')) {
                    assert!(c.app.plan_prompt.row().is_none());
                }
                assert!(!status_lines(&c.app).join("").contains("API key"));
                unchanged(&e, c.id, &clients);
            }
        }
        let (clients, mut c) = task(&e);
        press(&mut c, Tab);
        c.type_str("k");
        assert!(!c.app.plan_prompt.confirming());
        c.app.pause();
        c.type_str("ky");
        assert!(c.app.plan_prompt.confirming());
        c.app.pause(); // a slow first draw must start its own pause
        c.draw().unwrap();
        c.type_str("y");
        assert_eq!(c.app.plan_prompt.confirm_row(), Some(CONFIRM_ROW));
        c.app.pause();
        c.app.on_key(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..key(Y)
        });
        assert!(c.app.plan_prompt.confirming());
        assert_eq!(c.app.plan_prompt.confirm_row(), Some(CONFIRM_ROW));
        assert!(c.app.editor.is_empty());
        unchanged(&e, c.id, &clients);

        for stage in 0..=2 {
            let (clients, mut c) = task(&e);
            if stage > 0 {
                press(&mut c, Tab);
            }
            if stage == 2 {
                press(&mut c, K);
            }
            c.app.on_paste("ky\n");
            press(&mut c, Y);
            assert_eq!(c.app.editor.take(), "ky\ny");
            unchanged(&e, c.id, &clients);
        }
        for interrupt in [
            "approval",
            "paste",
            "/model",
            "/model claude-opus-5-5",
            "quit",
        ] {
            let (clients, mut c) = task(&e);
            c.app
                .ctl
                .as_mut()
                .unwrap()
                .providers
                .add_fake(Arc::new(FakeProvider::default()));
            open(&mut c);
            c.draw().unwrap();
            match interrupt {
                "approval" => {
                    let (tx, mut rx) = tokio::sync::oneshot::channel();
                    c.app.on_request(
                        ApprovalRequest {
                            details: Default::default(),
                            tool: "Bash".into(),
                            input: serde_json::json!({"command":"cargo doc"}),
                            cwd: e.root.clone(),
                            reason: "docs".into(),
                            asker: Asker::Lead,
                            class: AskClass::Person,
                        },
                        tx,
                    );
                    c.draw().unwrap();
                    assert!(!c.live_region().contains(CONFIRM_ROW));
                    press(&mut c, Y);
                    assert_eq!(rx.try_recv().unwrap().answer, Answer::Yes);
                    c.draw().unwrap();
                }
                "paste" => {
                    c.app.on_paste("text");
                    assert_eq!(c.app.editor.take(), "text");
                }
                "quit" => {
                    held(&mut c);
                    c.app.delegating = true;
                    c.on_event(ctrl('d'));
                    assert!(c.app.quit_dialog.is_some());
                    press(&mut c, Esc);
                }
                cmd => {
                    commands::run(&mut c.app, cmd);
                    assert!(c.app.picker.is_some() || c.app.warning.is_some());
                    press(&mut c, Esc);
                }
            }
            assert_eq!(c.app.plan_prompt.row(), pending().row());
            press(&mut c, Y);
            assert_eq!(c.app.editor.take(), "y");
            press(&mut c, Tab);
            press(&mut c, Y);
            assert_eq!(c.app.editor.take(), "y");
            assert!(!status_lines(&c.app).join("").contains("API key"));
            unchanged(&e, c.id, &clients);
        }
        for eof in [true, false] {
            let (clients, mut c) = task(&e);
            open(&mut c);
            c.draw().unwrap();
            let ended = if eof {
                c.run_loop(futures::stream::empty()).await
            } else {
                commands::run(&mut c.app, "/quit");
                c.run_loop(futures::stream::pending()).await
            };
            unchanged(&e, ended.id, &clients);
        }
    }

    fn last_turn(e: &Env, id: SessionId, mark: Option<Billing>) -> Decimal {
        let log = e.store.read_log(&id).unwrap();
        let event = log
            .iter()
            .rev()
            .map(|r| &r.event)
            .find(|ev| matches!(ev, LogEvent::ModelTurn { .. }))
            .unwrap();
        let LogEvent::ModelTurn {
            billing, cost_usd, ..
        } = event
        else {
            unreachable!()
        };
        assert_eq!(*billing, mark);
        assert_eq!(
            serde_json::to_value(event)
                .unwrap()
                .get("billing")
                .is_some(),
            mark.is_some()
        );
        *cost_usd
    }

    async fn stopped(l: TuiLaunch) -> TestChat {
        let mut c = chat(l);
        c.send("start");
        c.pump_until(|c| c.app.plan_prompt.lead_paused() == Some(PlanLimit))
            .await;
        c
    }

    #[tokio::test]
    async fn the_key_is_used_only_after_the_person_chooses_it_and_its_cost_is_metered() {
        let e = env();
        let (clients, mut l) = setup(&e);
        let meter = Arc::new(SpendMeter::new(Some(Decimal::new(1, 9)), None));
        l.deps.meter = meter.clone();
        l.cfg.budget_usd = meter.limit();
        let mut c = stopped(l).await;
        assert!(c.live_region().contains("[k] use my API key"));
        open(&mut c);
        c.draw().unwrap();
        assert!(c.live_region().contains(CONFIRM_ROW));
        let notes = c.recent.iter().map(|r| r.text.as_str()).collect::<String>();
        for part in [
            "OpenAI bills the key per token",
            "dollar budgets count it",
            "providers.openai.auth",
        ] {
            assert_eq!(notes.matches(part).count(), 1);
        }
        unchanged(&e, c.id, &clients);
        mark(&mut c);
        unchanged(&e, c.id, &clients);
        press(&mut c, Enter);
        c.pump_until(|c| c.screen().contains("paid turn") && !c.app.busy)
            .await;
        assert_eq!(clients.calls.load(SeqCst), 1);
        assert_eq!(
            e.store.read_journal(&c.id).unwrap()[1].entry,
            JournalEntry::PlanAccessAnswer {
                cause: PlanLimit,
                answer: PlanAnswer::UseKey
            }
        );
        assert_eq!(
            clients.first.requests()[0].messages,
            clients.paid.requests()[0].messages
        );
        assert_eq!(last_turn(&e, c.id, None), meter.spent());
        assert!(meter.spent() > Decimal::ZERO && meter.exhausted());
        assert_eq!(status_lines(&c.app), [CHOSEN]);
        assert!(c.recent.iter().any(|r| r.text.trim() == PAID));
        assert!(!c.live_region().contains("Using ChatGPT plan"));
        c.send("one more");
        let ended = c.run_loop(futures::stream::pending()).await;
        assert_eq!(ended.outcome, Some(TurnOutcome::BudgetReached));
        assert_eq!(clients.first.requests().len(), 1);
        assert_eq!(clients.paid.requests().len(), 1);
    }

    #[tokio::test]
    async fn the_key_is_accepted_only_while_its_confirmation_is_drawn() {
        let e = env();
        for case in ["missing", "small", "resize", "shrink"] {
            let (clients, l) = setup(&e);
            let mut c = stopped(l).await;
            open(&mut c);
            if matches!(case, "resize" | "shrink") {
                c.draw().unwrap();
            }
            if case == "resize" {
                c.on_event(Event::Resize(80, 30));
            }
            let small = matches!(case, "small" | "shrink");
            if small {
                c.term.backend_mut().resize(20, 2);
                c.draw().unwrap();
                assert_eq!(c.app.plan_prompt.row(), pending().row());
                assert_eq!(
                    c.recent
                        .iter()
                        .filter(|r| r.text.contains("does not fit"))
                        .count(),
                    1
                );
            }
            press(&mut c, Y);
            unchanged(&e, c.id, &clients);
            assert_eq!(e.store.read_journal(&c.id).unwrap().len(), 1);
            assert_eq!(c.app.editor.take(), if small { "y" } else { "" });
            if small {
                c.term.backend_mut().resize(80, 30);
                open(&mut c);
            }
            assert!(c.app.plan_prompt.confirming());
            mark(&mut c);
            press(&mut c, Enter);
            c.pump_until(|c| c.screen().contains("paid turn")).await;
            assert_eq!(clients.paid.requests().len(), 1);
        }
    }

    fn anthropic(l: &mut TuiLaunch) -> Arc<FakeProvider> {
        let lead = Arc::new(FakeProvider::new(vec![end("other")]));
        l.stand_in = Some(l.cfg.model.clone());
        l.cfg.model = ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".into(),
        };
        l.deps.provider = lead.clone();
        lead
    }

    #[tokio::test]
    async fn losing_the_offer_drops_the_confirmation_until_k_is_pressed_again() {
        let e = env();
        for lost in ["key", "price", "at enter"] {
            let (clients, mut c) = task(&e);
            open(&mut c);
            mark(&mut c);
            let ctl = c.app.ctl.as_mut().unwrap();
            let hooks = if lost == "price" {
                ctl.stand_in = Some(ModelRef {
                    provider: OpenAi,
                    model: "unknown".into(),
                });
                None
            } else {
                ctl.plan_hooks.take()
            };
            if lost == "at enter" {
                press(&mut c, Enter);
            } else {
                c.draw().unwrap();
            }
            assert!(!c.app.plan_prompt.in_front());
            assert_eq!(
                c.app.notice.as_deref(),
                Some(
                    "The API key is no longer available for these models. OpenAI stays on your ChatGPT plan."
                )
            );
            let ctl = c.app.ctl.as_mut().unwrap();
            ctl.stand_in = None;
            if lost != "price" {
                // Restore the same deferred client after its temporary disappearance.
                ctl.plan_hooks = hooks;
            }
            c.draw().unwrap();
            assert!(c.live_region().contains("[k] use my API key"));
            press(&mut c, Y);
            assert_eq!(c.app.editor.take(), "y");
            unchanged(&e, c.id, &clients);
            choose(&mut c);
            assert_eq!(clients.calls.load(SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn the_key_choice_needs_a_key_and_a_price_row_for_every_openai_model_in_use() {
        let e = env();
        for missing in ["key", "lead", "sidekick", "at answer"] {
            let (clients, mut c) = task(&e);
            if missing == "at answer" {
                open(&mut c);
                c.draw().unwrap();
            }
            let ctl = c.app.ctl.as_mut().unwrap();
            let unknown = ModelRef {
                provider: OpenAi,
                model: "unknown".into(),
            };
            match missing {
                "key" => ctl.plan_hooks = Some(PlanHooks::new(Arc::new(|| None), None)),
                "lead" => ctl.model = unknown,
                _ => ctl.stand_in = Some(unknown),
            }
            if missing == "at answer" {
                press(&mut c, Y);
                assert!(c.app.notice.is_some());
                assert!(!c.app.plan_prompt.in_front());
            } else {
                c.draw().unwrap();
                assert!(!c.live_region().contains("[k]"));
                press(&mut c, Tab);
                press(&mut c, K);
                assert_eq!(c.app.editor.take(), "k");
            }
            unchanged(&e, c.id, &clients);
        }
        let (clients, mut l) = setup(&e);
        let lead = anthropic(&mut l);
        let mut c = chat(l);
        c.app.on_plan_stops(stops(&[PlanLimit]));
        choose(&mut c);
        assert!(c.app.plan_prompt.go.is_given());
        c.send("next");
        c.idle().await;
        assert_eq!(lead.requests().len(), 1);
        assert!(!c.app.ctl.as_ref().unwrap().access.on_plan());
        assert!(clients.paid.requests().is_empty());
    }

    #[tokio::test]
    async fn the_key_choice_moves_the_critic_and_its_shown_payer_together() {
        use fusor_protocol::Access;
        // The person's choice stays as it was made, a picked model included.
        for (typed, model) in [
            ("sol", "GPT-6.2 Sol"),
            ("auto", "GPT-6.3 Astra"),
            ("fable", "Fable 5.2"),
        ] {
            let e = env();
            let (clients, mut l) = setup(&e);
            anthropic(&mut l);
            let on_plan = typed != "fable";
            if on_plan {
                l.roles = Arc::new(crate::tests::TestRoles {
                    client: clients.first.clone(),
                    ..Default::default()
                });
            } else {
                l.roles = Arc::new(crate::tests::TestRoles {
                    client: Arc::new(FakeProvider::default()),
                    ..Default::default()
                });
            }
            let mut c = chat(l);
            c.send(&format!("/model critic {typed}"));
            // Only a critic away from the lead's destination is asked about.
            assert_eq!(c.app.warning.is_some(), on_plan);
            if on_plan {
                c.app.pause();
                press(&mut c, Enter);
            }
            let access = |c: &TestChat| c.app.ctl.as_ref().unwrap().critic_switch.access();
            if on_plan {
                assert_eq!(access(&c), Some(Access::Plan));
                let said = c.report("/status");
                let row = format!(
                    "Critic {model} high effort · context review OpenAI ChatGPT plan, set in this session"
                );
                assert!(said.contains(&row), "{said}");
            }
            c.app.on_plan_stops(stops(&[PlanLimit]));
            choose(&mut c);
            assert_eq!(access(&c), Some(Access::Metered));
            let provider = if on_plan { "OpenAI" } else { "Anthropic" };
            let said = c.report("/status");
            let row = format!(
                "Critic {model} high effort · context review {provider} API key, set in this session"
            );
            assert!(said.contains(&row), "{said}");
            let choices: Vec<_> = e
                .store
                .read_log(&c.id)
                .unwrap()
                .into_iter()
                .filter_map(|r| match r.event {
                    LogEvent::CriticChanged { choice, payer, .. } => Some((choice, payer)),
                    _ => None,
                })
                .collect();
            assert_eq!(choices.len(), if on_plan { 2 } else { 1 });
            assert_eq!(choices[0].0, choices.last().unwrap().0);
            if on_plan {
                assert_eq!(choices[1].1, Some(Access::Metered));
            }
            c.send(&format!("/model critic {typed}"));
            let said = c.committed().join("\n");
            assert!(said.contains("critic: already"));
            assert!(!said.contains("on again"), "{said}");
            c.quit().await;
        }
    }

    /// A chat whose critic stopped on the plan's limit.
    async fn stopped_critic(e: &Env) -> TestChat {
        fs::remove_dir(e.root.join(".git")).unwrap();
        let (_, mut l) = setup(e);
        anthropic(&mut l);
        let critic = FakeProvider::new(vec![limit()]).with_id(OpenAi).on_plan();
        crate::tests::with_critic(e, &mut l, Arc::new(critic));
        let mut c = chat(l);
        c.send("go");
        c.idle().await;
        let switch = &c.app.ctl.as_ref().unwrap().critic_switch;
        assert_eq!(switch.stopped(), Some("plan limit reached"));
        c.app.on_plan_stops(stops(&[PlanLimit]));
        c
    }

    #[tokio::test]
    async fn status_explains_why_the_stopped_critic_receives_no_code() {
        let e = env();
        let mut c = stopped_critic(&e).await;
        let status = c.report("/status");
        let (models, routes) = status.split_once("Where your code goes").unwrap();
        assert!(models.contains(
            "Critic GPT-6.3 Astra high effort · context review OpenAI ChatGPT plan, set in this session Stopped plan limit reached"
        ), "{models}");
        assert!(
            routes.contains("Anthropic the lead claude-opus-5-5"),
            "{routes}"
        );
        assert!(!routes.contains("the critic"), "{routes}");
        assert!(!routes.contains("gpt-6.3-astra"), "{routes}");
        c.quit().await;
    }

    #[tokio::test]
    async fn the_key_choice_says_that_a_stopped_critic_is_on_again() {
        let e = env();
        let mut c = stopped_critic(&e).await;
        choose(&mut c);
        assert_eq!(c.app.ctl.as_ref().unwrap().critic_switch.stopped(), None);
        assert_eq!(c.app.notice, None);
        c.draw().unwrap();
        let said = c.committed().join("\n");
        assert!(
            said.contains("The critic is on again: GPT-6.3 Astra · OpenAI API key."),
            "{said}"
        );
        // Nothing is in progress, so the next request needs no mention.
        assert!(!said.contains("from your next request"), "{said}");
        let said = c.report("/status");
        assert!(
            said.contains(
                "Critic GPT-6.3 Astra high effort · context review OpenAI API key, set in this session"
            ),
            "{said}"
        );
        c.quit().await;
    }

    #[tokio::test]
    async fn a_critic_turned_on_at_a_plan_stop_says_it_starts_with_the_next_request() {
        const LINE: &str = "The critic reviews the lead's own work from your next request";
        for by_key in [true, false] {
            let e = env();
            fs::remove_dir(e.root.join(".git")).unwrap();
            let (clients, mut l) = setup(&e);
            // The first request is answered, the second stops the lead.
            let lead = FakeProvider::new(vec![end("first"), limit(), end("second")]);
            let lead = Arc::new(lead.with_id(OpenAi).on_plan());
            l.deps.provider = lead.clone();
            l.providers.add_fake(lead);
            let critic = Arc::new(FakeProvider::new(vec![limit()]).with_id(OpenAi).on_plan());
            crate::tests::with_critic(&e, &mut l, critic.clone());
            let mut c = chat(l);
            c.send("go");
            c.idle().await;
            let switch = c.app.ctl.as_ref().unwrap().critic_switch.clone();
            assert_eq!(switch.stopped(), Some("plan limit reached"));
            c.send("again");
            c.pump_until(|c| c.app.plan_prompt.lead_paused() == Some(PlanLimit))
                .await;
            assert!(!c.app.busy && !switch.covers_request());
            if by_key {
                choose(&mut c);
            } else {
                c.send("/model critic sol");
            }
            assert_eq!(switch.stopped(), None);
            c.draw().unwrap();
            let said = c.committed().join("\n");
            assert_eq!(said.contains("The critic is on again"), by_key, "{said}");
            assert_eq!(said.matches(LINE).count(), 1, "{said}");
            if by_key {
                c.pump_until(|c| c.screen().contains("paid turn") && !c.app.busy)
                    .await;
                // The lead's answer is the only thing the key paid for.
                assert_eq!(clients.paid.requests().len(), 1);
            }
            assert_eq!(critic.requests().len(), 1);
            c.quit().await;
        }
    }

    #[tokio::test]
    async fn a_key_move_that_cannot_be_recorded_leaves_the_critic_as_it_was() {
        use fusor_protocol::Access;
        use std::{io::Write, os::unix::fs::PermissionsExt};
        let e = env();
        let mut c = stopped_critic(&e).await;
        let path = e.store.log_path(&c.id);
        let mut log = fs::OpenOptions::new().append(true).open(&path).unwrap();
        log.write_all(b"x").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
        choose(&mut c);
        let ctl = c.app.ctl.as_ref().unwrap();
        // The lead and sidekick still move.
        assert!(ctl.openai_key.is_some());
        assert_eq!(ctl.critic_switch.access(), Some(Access::Plan));
        assert_eq!(ctl.critic_switch.stopped(), Some("plan limit reached"));
        let notice = c.app.notice.clone().unwrap();
        assert!(
            notice.starts_with("Could not record the critic's change: ")
                && notice.ends_with(". It stays on your ChatGPT plan."),
            "{notice}"
        );
        c.draw().unwrap();
        assert!(!c.committed().join("\n").contains("on again"));
    }

    #[tokio::test]
    async fn after_the_key_choice_no_openai_request_of_the_lead_goes_to_the_plan() {
        let e = env();
        for when in ["after", "pending", "no choice"] {
            let (clients, mut l) = setup(&e);
            anthropic(&mut l);
            let first = Arc::new(
                FakeProvider::new(vec![end("on plan")])
                    .with_id(OpenAi)
                    .on_plan(),
            );
            let calls = Arc::new(AtomicUsize::new(0));
            let (count, provider) = (calls.clone(), first.clone());
            l.providers.build = Arc::new(move |id| {
                assert_eq!(id, OpenAi);
                count.fetch_add(1, SeqCst);
                Ok(provider.clone())
            });
            let mut c = chat(l);
            c.app.on_plan_stops(stops(&[PlanLimit]));
            if when == "after" {
                choose(&mut c);
            }
            c.send("/model gpt-6-luna");
            assert!(c.app.warning.is_some());
            press(&mut c, Enter);
            assert!(c.app.ctl.as_ref().unwrap().waiting().is_some());
            if when == "pending" {
                choose(&mut c);
            }
            assert_eq!(calls.load(SeqCst), if when == "after" { 0 } else { 2 });
            c.send("next");
            c.idle().await;
            let marked = when == "no choice";
            assert_eq!(clients.paid.requests().len(), usize::from(!marked));
            assert_eq!(first.requests().len(), usize::from(marked));
            last_turn(&e, c.id, marked.then_some(Billing::Plan));
        }
    }

    fn resume(e: &Env, id: SessionId, l: &mut TuiLaunch) {
        l.deps.session = Some(CreatedSession::reopen(&e.store, &id).unwrap());
        l.resume = Some(Default::default());
    }

    fn back_notes(c: &TestChat) -> usize {
        c.recent.iter().filter(|r| r.text.trim() == BACK).count()
    }

    #[tokio::test]
    async fn the_key_choice_ends_with_the_session_and_is_not_replayed_on_resume_or_clear() {
        let e = env();
        let (clients, mut c) = task(&e);
        choose(&mut c);
        c.send("one");
        c.idle().await;
        let id = c.quit().await.id;
        let (fresh, mut l) = setup(&e);
        let first = Arc::new(
            FakeProvider::new(vec![end("again")])
                .with_id(OpenAi)
                .on_plan(),
        );
        l.deps.provider = first.clone();
        resume(&e, id, &mut l);
        let mut c = chat(l);
        c.send("two");
        c.idle().await;
        assert_eq!(back_notes(&c), 1);
        assert_eq!(first.requests().len(), 1);
        last_turn(&e, id, Some(Billing::Plan));
        assert!(!c.app.plan_prompt.key_chosen());
        assert!(status_lines(&c.app).is_empty());
        assert!(c.app.ctl.as_ref().unwrap().openai_key.is_none());
        assert_eq!(clients.calls.load(SeqCst), 1);
        assert_eq!(fresh.calls.load(SeqCst), 0);
        assert!(!e.base.join("home/.fusor/settings.json").exists());
    }

    #[tokio::test]
    async fn a_launch_after_the_key_choice_says_it_is_back_on_the_plan() {
        let e = env();
        let (_, mut l) = setup(&e);
        l.key_before = true;
        let mut c = chat(l);
        c.draw().unwrap();
        assert_eq!(back_notes(&c), 1);
        let journal = e.store.log_path(&c.id).with_file_name("journal.jsonl");
        assert!(!journal.exists());
        assert!(!moved_before(&e.store, &c.id));
        c.send("start");
        c.pump_until(|c| c.app.plan_prompt.lead_paused() == Some(PlanLimit))
            .await;
        assert!(journal.exists());
        assert!(!moved_before(&e.store, &c.id));
        for answer in [PlanAnswer::NotNow, PlanAnswer::TryAgain] {
            c.app
                .ctl
                .as_ref()
                .unwrap()
                .record(&JournalEntry::PlanAccessAnswer {
                    cause: PlanLimit,
                    answer,
                })
                .unwrap();
        }
        let id = c.quit().await.id;

        let (clients, mut l) = setup(&e);
        resume(&e, id, &mut l);
        let mut c = stopped(l).await;
        assert_eq!(back_notes(&c), 0);
        assert_eq!(clients.first.requests().len(), 1);
        choose(&mut c);
        c.pump_until(|c| c.screen().contains("paid turn") && !c.app.busy)
            .await;
        c.quit().await;

        let (clients, mut l) = setup(&e);
        resume(&e, id, &mut l);
        let c = stopped(l).await;
        assert_eq!(back_notes(&c), 1);
        assert_eq!(clients.first.requests().len(), 1);
        assert_eq!(clients.calls.load(SeqCst), 0);
        c.quit().await;
        std::fs::write(journal, "{}\n").unwrap();
        assert!(e.store.read_journal(&id).is_err());
        assert!(!moved_before(&e.store, &id));
    }

    #[tokio::test]
    async fn a_key_launch_reads_no_journal_and_writes_no_note() {
        let e = env();
        let (_, mut c) = task(&e);
        choose(&mut c);
        c.send("one");
        c.idle().await;
        let id = c.quit().await.id;

        let (clients, mut l) = setup(&e);
        l.deps.provider = clients.paid;
        l.plan_hooks = None;
        l.key_before = true;
        resume(&e, id, &mut l);
        let mut c = chat(l);
        c.draw().unwrap();
        let rows: Vec<_> = c.recent.iter().map(|r| r.text.as_str()).collect();
        let resumed = format!(
            "  resumed session {} · the lead has its full history",
            id.tag()
        );
        assert_eq!(rows, ["› one", "", "● paid turn", "", &resumed]);
    }

    #[tokio::test]
    async fn a_chat_that_ends_on_a_used_up_budget_says_plan_turns_stop_too() {
        for (plan, choose_key) in [(true, false), (true, true), (false, false)] {
            let e = env();
            let (clients, mut l) = setup(&e);
            if !plan {
                l.deps.provider = clients.paid.clone();
                l.plan_hooks = None;
            }
            l.cfg.budget_usd = Some(Decimal::ONE);
            l.deps.meter = Arc::new(SpendMeter::new(l.cfg.budget_usd, None));
            l.deps.meter.charge(Decimal::ONE);
            l.text.describe = |_| "the spend limit was reached".into();
            let text = l.text;
            let mut c = chat(l);
            if choose_key {
                // The budget can stop the lead before it installs the chosen client.
                c.app.on_plan_stops(stops(&[PlanLimit]));
                choose(&mut c);
            }
            let mut expected = format!("fusor: session {}: the spend limit was reached\n", c.id);
            if plan && !choose_key {
                expected
                    .push_str("fusor: the dollar budget is used up; plan turns are stopped too\n");
            }
            c.send("start");
            let ended = c.run_loop(futures::stream::pending()).await;
            assert_eq!(ended.outcome, Some(TurnOutcome::BudgetReached));
            let mut out = Vec::new();
            ended.write_end(text, &mut out);
            assert_eq!(String::from_utf8(out).unwrap(), expected);
            assert!(clients.first.requests().is_empty() && clients.paid.requests().is_empty());
        }
    }

    #[tokio::test]
    async fn the_chat_reports_whether_the_key_was_chosen() {
        for confirmed in [false, true] {
            let e = env();
            let (_, mut c) = task(&e);
            open(&mut c);
            mark(&mut c);
            press(&mut c, if confirmed { Enter } else { Esc });
            let text = c.text;
            c.send("/clear");
            let ended = c.run_loop(futures::stream::pending()).await;
            let end = ended.write_end(text, std::io::sink());
            assert!(end.clear);
            assert_eq!(end.key_chosen, confirmed);
        }
    }

    #[tokio::test]
    async fn a_failed_build_or_a_failed_record_changes_nothing() {
        use std::{fs, io::Write, os::unix::fs::PermissionsExt};
        let e = env();
        for build in [true, false] {
            let (clients, mut l) = setup(&e);
            if build {
                l.plan_hooks = Some(PlanHooks::new(
                    Arc::new(|| None),
                    Some(Arc::new(|| Err("unavailable".into()))),
                ));
            }
            let mut c = stopped(l).await;
            let path = e.store.log_path(&c.id).with_file_name("journal.jsonl");
            if !build {
                fs::OpenOptions::new()
                    .append(true)
                    .open(&path)
                    .unwrap()
                    .write_all(b"x")
                    .unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
            }
            open(&mut c);
            mark(&mut c);
            press(&mut c, Enter);
            let why = if build {
                "use the API key: unavailable"
            } else {
                "record the choice"
            };
            assert_eq!(
                c.app.notice,
                Some(format!(
                    "Could not {why}. OpenAI stays on your ChatGPT plan."
                ))
            );
            assert_eq!(c.app.plan_prompt.lead_paused(), Some(PlanLimit));
            assert!(c.app.plan_prompt.pending().is_some());
            assert!(c.app.ctl.as_ref().unwrap().openai_key.is_none());
            assert_eq!(e.store.read_journal(&c.id).unwrap().len(), 1);
            c.app.pause();
            c.send("retry");
            c.pump_until(|c| c.screen().contains("still on plan")).await;
            assert_eq!(clients.first.requests().len(), 2);
            assert!(clients.paid.requests().is_empty());
        }
    }

    #[tokio::test]
    async fn a_tasks_key_choice_covers_a_lead_pause_still_in_transit() {
        use fusor_agent::{Inbox, LiveEvent, Pause};
        use fusor_protocol::ErrorClass;
        use futures::FutureExt;

        let e = env();
        let (_, mut c) = task(&e);
        let (inbox, _tx) = crate::ChatInbox::new(None, None);
        c.app.plan_prompt.go = inbox.plan_go();
        let stop = Pause::PlanStopped(ErrorClass::SignInEnded);
        let cancel = c.cancel.clone();
        let mut wait = inbox.wait(stop.clone(), &cancel);
        assert!((&mut wait).now_or_never().is_none());
        choose(&mut c);
        // The task's limit answer cannot release a different cause.
        assert!((&mut wait).now_or_never().is_none());
        c.on_live(LiveEvent::Paused(stop));
        assert_eq!(wait.now_or_never(), Some(Some(vec![])));
        assert!(c.app.plan_prompt.row().is_none());
    }

    #[tokio::test]
    async fn after_the_key_a_late_stop_is_a_note_not_a_prompt() {
        let e = env();
        let (_, mut c) = task(&e);
        choose(&mut c);
        c.app.on_plan_stops(stops(&[PlanLimit; 3]));
        c.draw().unwrap();
        assert!(c.app.plan_prompt.row().is_none());
        assert!(c.recent.iter().any(|r| r.text.trim() == "Task t3 was still on your ChatGPT plan and has paused (ChatGPT plan limit reached). New tasks use your API key. The lead may cancel it and delegate again."));
    }

    #[test]
    fn the_note_after_the_key_choice_names_a_paused_task() {
        use fusor_protocol::ErrorClass;
        let paused = [
            (TaskId(3), ErrorClass::PlanLimit),
            (TaskId(4), ErrorClass::CreditsExhausted),
            (TaskId(5), ErrorClass::SignInEnded),
            (TaskId(6), ErrorClass::PlanLimit),
        ];
        assert_eq!(key_note(&[]), PAID);
        assert_eq!(
            key_note(&paused[..1]),
            format!("{PAID} Task t3 stays paused. The lead may cancel it and delegate again.")
        );
        assert_eq!(
            key_note(&paused),
            format!(
                "{PAID} Tasks t3 and t4 and t5 and t6 stay paused. The lead may cancel them and delegate again."
            )
        );
    }
}

#[tokio::test]
async fn the_plan_hint_lights_esc_after_the_typing_pause() {
    use ratatui::style::Modifier;
    use std::time::Instant;

    let (_env, mut c) = with_prompt();
    c.app.colour_enabled = true;
    press(&mut c, Tab);
    let palette = c.app.palette();
    let esc = |a: &App, width| {
        a.status_lines(width)[0]
            .spans
            .iter()
            .find(|span| span.content == "Esc")
            .unwrap()
            .style
    };
    assert_eq!(c.app.status_rows(11)[0], "Esc not now");
    assert!(c.app.status_rows(60)[0].starts_with("ChatGPT plan · choose a letter · Esc not now"));
    for width in [11, 60] {
        assert_eq!(esc(&c.app, width), palette.dim);
    }
    assert!(!c.app.settle(Instant::now()));
    c.app.pause();
    assert!(c.app.settle(Instant::now()));
    for width in [11, 60] {
        assert_eq!(esc(&c.app, width), palette.act.add_modifier(Modifier::BOLD));
    }
    assert!(!c.app.settle(Instant::now()));
    press(&mut c, Esc);
    c.quit().await;
}

#[tokio::test]
async fn slash_menu_makes_room_for_the_pending_plan_row() {
    let (_env, mut c) = with_prompt();
    hooks(&mut c);
    c.type_str("/");
    c.draw().unwrap();
    let screen = c.live_region();
    assert!(screen.contains("ChatGPT plan limit reached."), "{screen}");
    assert!(
        screen.contains("Bring back the ChatGPT plan prompt."),
        "{screen}"
    );
    assert!(screen.contains("List every command."), "{screen}");
    assert!(
        screen.contains("Tokens and cost for each model."),
        "{screen}"
    );
    assert!(screen.contains("End the session.\n\n› /"), "{screen}");
    c.app.editor.take();
    c.quit().await;
}
