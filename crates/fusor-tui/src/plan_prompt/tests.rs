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
        Some("unknown command /sidekick; /help lists the commands. Nothing was sent")
    );
    held(&mut c);
    press(&mut c, Tab);
    c.draw().unwrap();
    assert!(c.live_region().contains("[l]ater [Esc]"));
    assert!(!c.screen().contains("ChatGPT"));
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
    p.on_key(key(code), true)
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
    assert!(note(&change[0]).starts_with("ChatGPT is now"));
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
        assert_eq!(p.on_key(key(code), false), (true, None));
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
            assert_eq!(p.on_key(key(code), false), (true, None));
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
        assert!(note(&p.on_stops(&stops(&[SignInEnded]), why)[0]).contains(line));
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
        let text = note(&PlanPrompt::default().on_lead_stop(cause, None).unwrap());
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

#[tokio::test]
async fn an_approval_takes_the_row_out_of_front() {
    use crate::app::PromptInput;
    let (e, mut c) = with_prompt();
    usage(&mut c);
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    c.app.on_request(
        ApprovalRequest {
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
    assert!(c.app.landings.row().unwrap().contains("[Esc]"));
}

#[tokio::test]
async fn an_open_revert_confirmation_keeps_tab_and_n_when_a_plan_stop_arrives() {
    let e = env();
    let mut c = chat(launch(&e, Arc::new(FakeProvider::default()), None));
    held(&mut c);
    press(&mut c, Tab);
    press(&mut c, Char('r'));
    assert!(c.app.landings.row().unwrap().contains("[y]es [n]o"));
    c.app.on_plan_stops(stops(&[PlanLimit]));
    press(&mut c, Tab);
    press(&mut c, Char('n'));
    assert!(c.app.landings.row().unwrap().contains("Tab: [v]iew"));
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
    c.app.ctl.as_mut().unwrap().plan_hooks = Some(PlanHooks {
        cause: Arc::new(|| None),
    });
}

#[tokio::test]
async fn status_names_the_stop_and_the_answer() {
    let (_env, mut c) = with_prompt();
    c.send("/status");
    assert!(!c.screen().contains("ChatGPT plan: limit"));
    hooks(&mut c);
    c.send("/status");
    let unanswered = "ChatGPT plan: limit reached, not answered";
    assert!(c.screen().contains(unanswered));
    usage(&mut c);
    press(&mut c, Esc);
    c.send("/status");
    assert!(c.screen().contains("ChatGPT plan: limit reached, not now"));
}

#[tokio::test]
async fn sidekick_brings_back_a_dismissed_prompt_only_with_plan_hooks() {
    let (_env, mut c) = with_prompt();
    usage(&mut c);
    press(&mut c, Esc);
    c.send("/sidekick");
    assert!(c.app.notice.as_ref().unwrap().contains("unknown command"));
    hooks(&mut c);
    c.send("/help");
    assert!(!c.screen().contains("/sidekick"));
    c.send("/sidekick");
    plain(&mut c);
    usage(&mut c);
    press(&mut c, Char('t'));
    c.send("/sidekick");
    let empty = "No ChatGPT plan prompt is waiting. /model changes the lead's model.";
    assert!(c.screen().contains(empty));
}

#[tokio::test]
async fn without_live_pairing_the_prompt_names_the_setting_and_the_flag_and_writes_nothing() {
    let words = note(&PlanPrompt::default().on_stops(&stops(&[PlanLimit]), None)[0]);
    assert!(words.contains("pass --sidekick-model or set sidekick.model."));
    assert!(
        words.contains("~/.fusor/settings.json covers every project, and the flag overrides it.")
    );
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
