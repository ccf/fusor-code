//! `fusor` with no prompt: the interactive chat with the lead, in this terminal, delegating
//! to sidekicks unless `--no-delegate` says not to. `--continue`, `--resume` and `/resume`
//! reopen an earlier lead session of this folder, including its tasks and held landings
//! when delegation starts.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use fusor_config::LaunchBanner;
use fusor_protocol::{AgentRole, ProviderId};
use fusor_provider::Destination;
use fusor_provider::pricing::PriceTable;
use fusor_store::{SessionId, SessionStore};
use fusor_supervisor::landing::{LandingInfo, PendingMerge};
use fusor_supervisor::{RunEnd, RunReport};
use fusor_tui::resume::FixedLead;
use fusor_tui::{Banner, Input, PendingWork, Resumed, TuiLaunch, TuiText};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;

use crate::access::{self, Access};
use crate::headless::{self, RunArgs};
use crate::launch::{self, LaunchMode};
use crate::prechat::{Asker, Prechat};
use crate::stats::Summary;
use crate::{Launch as Process, exit, output, stats, update};

/// Which session the chat runs in.
#[derive(Clone, Copy)]
enum Target {
    /// A new one: at launch, or after `/clear` (Ruling T12).
    New,
    /// This folder's latest lead session (`--continue`).
    Latest,
    /// One the person picks from this folder's sessions (`--resume`, `/resume`).
    Pick,
    Id(SessionId),
}

/// Runs the chat. Without a terminal on stdin and stdout there is nobody to chat with, so it
/// prints the usage instead (Ruling T14).
pub fn run(mut args: RunArgs, bare: bool) -> u8 {
    if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
        eprintln!(
            "fusor: the interactive session needs a terminal. To run one prompt without one, \
             use `fusor -p PROMPT`. Delegated edits are held unless you add `--land in-place`."
        );
        return exit::USAGE;
    }
    if args.land.is_some() {
        eprintln!("fusor: --land is for -p; the interactive session ignores it");
    }
    let mut target = match (&args.resume, args.continue_session) {
        (_, true) => Target::Latest,
        (Some(Some(id)), _) => match id.parse() {
            Ok(id) => Target::Id(id),
            Err(_) => {
                eprintln!("fusor: {id:?} is not a session id");
                return exit::USAGE;
            }
        },
        (Some(None), _) => Target::Pick,
        (None, _) => Target::New,
    };
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("fusor: cannot start the async runtime: {e}");
            return exit::FAILED;
        }
    };
    let mut pre = {
        let _entered = rt.enter();
        match Prechat::new() {
            Ok(pre) => pre,
            Err(e) => {
                eprintln!("fusor: cannot set up the terminal or listen for signals: {e}");
                return exit::FAILED;
            }
        }
    };
    pre.bare = bare;
    // `/clear` and `/resume` end a session and start the next one here, each with a fresh
    // launch.
    let mut notices = None;
    let mut input = Input::default();
    let process = match Process::here() {
        Ok(process) => process,
        Err(code) => return code,
    };
    // A flag that is wrong whatever the folder holds is said before anything is asked.
    if let Err(code) = launch::flag_mode(&args) {
        return code;
    }
    if matches!(target, Target::Pick)
        && let Err(code) = picker_usage(&process, args.model.as_deref(), args.openai_auth)
    {
        return code;
    }
    let asker = Asker {
        pre: &mut pre,
        input: &mut input,
    };
    pre.folder = match rt.block_on(crate::first_run::attended(&process, &args, asker)) {
        Ok(folder) => Some(folder),
        Err(code) => return code,
    };
    let mut pending = PendingWork::default();
    let mut key_before = false;
    let loaded = matches!(pre.folder, Some(crate::first_run::Folder::With(_)));
    let code = loop {
        let resume = match rt.block_on(find(target, &args, &pre, loaded, &mut input)) {
            Ok(Some(id)) => Some(id),
            Ok(None) if matches!(target, Target::New) => None,
            // The picker was cancelled, or offered nothing. No launch follows, so the
            // listener stands down: a signal during the exit below does what it did
            // before the listener existed, and the exit code stands.
            Ok(None) => {
                pre.hand_over();
                break exit::OK;
            }
            Err(code) => break code,
        };
        let (code, next) = rt.block_on(chat(
            &mut args,
            resume,
            &mut notices,
            &mut pre,
            &mut input,
            &mut pending,
            &mut key_before,
        ));
        pre.first_chat = false;
        match next {
            Some(next) => {
                // The ended chat's work is done. The picker and the next launch are
                // covered by the pre-chat listener again.
                pre.take_back();
                target = next;
            }
            None => break code,
        }
    };
    #[cfg(all(feature = "test-rig", debug_assertions))]
    if let Some(ms) = std::env::var("FUSOR_RIG_HOLD_AT_EXIT_MS")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        let _ = writeln!(std::io::stderr(), "[rig at exit]");
        std::thread::sleep(Duration::from_millis(ms));
    }
    drop(input);
    rt.shutdown_timeout(Duration::from_secs(5));
    // Report every unreadable session even when the last chat already exits 7.
    let needs_you = pending.needs_you();
    match code {
        exit::OK | exit::LIMIT | exit::PAUSED | exit::REFUSED if needs_you => exit::NEEDS_YOU,
        _ => code,
    }
}

/// The session `target` names: `None` for a new one, or when the person cancels the picker.
async fn find(
    target: Target,
    args: &RunArgs,
    pre: &Prechat,
    loaded: bool,
    input: &mut Input,
) -> Result<Option<SessionId>, u8> {
    match target {
        Target::New => Ok(None),
        Target::Id(id) => Ok(Some(id)),
        Target::Latest | Target::Pick => {
            find_in(
                &Process::here()?,
                target,
                pre.models.resume_flag(args.model.as_deref()),
                args.openai_auth,
                loaded,
                input,
            )
            .await
        }
    }
}

async fn find_in(
    process: &Process,
    target: Target,
    model_flag: Option<&str>,
    auth: Option<Access>,
    loaded: bool,
    input: &mut Input,
) -> Result<Option<SessionId>, u8> {
    let store = SessionStore::open(&process.paths.fusor_dir).map_err(|e| {
        eprintln!("fusor: {e}");
        exit::FAILED
    })?;
    let root = &process.paths.project_root;
    if matches!(target, Target::Latest) {
        return match fusor_tui::resume::latest(&store, root) {
            Ok(Some(id)) => Ok(Some(id)),
            Err(e) => {
                eprintln!("fusor: --continue: {e}. Use --resume to choose a session");
                Err(exit::FAILED)
            }
            Ok(None) => {
                eprintln!("fusor: no earlier session in this folder to continue");
                Err(exit::FAILED)
            }
        };
    }
    let (keys, scanner) = launch::keys_and_scanner(process);
    let (selection, settings) = picker_selection(process, &keys, &scanner, auth)?;
    let fixed = picker_destination(process, &settings, model_flag, &selection.available(&keys))
        .map_err(|e| {
            eprintln!("fusor: {e}");
            exit::USAGE
        })?;
    let prices = stats::prices(&process.paths.fusor_dir).map_err(|e| {
        eprintln!("fusor: {e}");
        exit::USAGE
    })?;
    let choices =
        fusor_tui::resume::choices(&store, root, &scanner, &prices, fixed.as_ref(), loaded);
    // Between chats there is no active session to cancel on a signal.
    let listen = |kind| {
        signal(kind).map_err(|e| {
            eprintln!("fusor: cannot listen for signals: {e}");
            exit::FAILED
        })
    };
    let mut int = listen(SignalKind::interrupt())?;
    let mut term = listen(SignalKind::terminate())?;
    tokio::select! {
        picked = fusor_tui::resume::pick_with_scanner(choices, input, &scanner) => return picked.map_err(|e| {
            eprintln!("fusor: cannot show the session picker: {e}");
            exit::FAILED
        }),
        _ = int.recv() => {}
        _ = term.recv() => {}
    }
    fusor_tui::restore_terminal();
    Err(exit::INTERRUPTED)
}

/// The usage errors `find` reports for the picker, which read nothing from the folder: a
/// `--model` that names no provider, and a price table that cannot be read. `run` asks
/// before the trust question, so they still come first.
fn picker_usage(
    process: &Process,
    model_flag: Option<&str>,
    auth: Option<Access>,
) -> Result<(), u8> {
    let usage = |e: String| {
        eprintln!("fusor: {e}");
        exit::USAGE
    };
    if model_flag.is_some() {
        let (keys, scanner) = launch::keys_and_scanner(process);
        let (selection, settings) = picker_selection(process, &keys, &scanner, auth)?;
        picker_destination(process, &settings, model_flag, &selection.available(&keys))
            .map_err(|e| usage(e.to_string()))?;
    }
    stats::prices(&process.paths.fusor_dir).map_err(usage)?;
    Ok(())
}

/// Local only. Actual launch takes a fresh snapshot after the picker closes.
fn picker_selection(
    process: &Process,
    keys: &headless::ProviderKeys,
    scanner: &fusor_secrets::Scanner,
    auth: Option<Access>,
) -> Result<(crate::access::Selection, fusor_config::MergedSettings), u8> {
    use fusor_config::{TrustState, load_settings};
    let (settings, _) = load_settings(&process.paths, &process.fs, TrustState::Untrusted, None);
    let selection = access::with_backend(
        &process.paths,
        keys,
        scanner,
        auth,
        settings.openai_settings(),
        access::installed().as_deref(),
    )
    .map_err(|e| {
        eprintln!("fusor: {e}");
        exit::USAGE
    })?;
    Ok((selection, settings))
}

/// Where a lead that overrides the session's own would send requests: one from managed
/// policy, else an explicit `--model`. Without either the picker offers every session. It
/// also does when the keys present give no pair for a managed `default` or `opusplan`:
/// launch asks what to run, and checks the destination again.
fn picker_destination(
    process: &Process,
    settings: &fusor_config::MergedSettings,
    model_flag: Option<&str>,
    available: &std::collections::BTreeSet<ProviderId>,
) -> Result<Option<FixedLead>, headless::ModelError> {
    let managed = settings.managed_lead();
    if model_flag.is_none() && !managed {
        return Ok(None);
    }
    let choices = headless::ModelChoices {
        session_sidekick: None,
        resuming: true,
        settings,
        env: &process.env,
        available,
        flags: (model_flag, None),
    };
    let lead = match choices.choose_role(AgentRole::Lead, None, &mut Vec::new()) {
        Err(headless::ModelError::NoPairing(_)) if managed => return Ok(None),
        lead => lead?,
    };
    Ok(lead.model.map(|m| FixedLead {
        destination: Destination::of(&m.model),
        managed,
    }))
}

/// A plain logo or a later chat still honours the user's motion preference.
fn banner_and_motion(
    setting: LaunchBanner,
    show_logo: bool,
    term: Option<&str>,
    true_colour: bool,
) -> (Option<Banner>, bool) {
    if setting == LaunchBanner::Off || term == Some("dumb") {
        return (None, false);
    }
    let banner = if !show_logo {
        None
    } else if !true_colour {
        Some(Banner::Plain)
    } else if setting == LaunchBanner::Static {
        Some(Banner::Static)
    } else {
        Some(Banner::Animated)
    };
    (banner, setting == LaunchBanner::Animated)
}

/// One chat, new or resuming `resume`, to its end: its exit code, and the session to run
/// next when the person asked for `/clear` or `/resume`.
async fn chat(
    args: &mut RunArgs,
    resume: Option<SessionId>,
    notices: &mut Option<watch::Receiver<Option<String>>>,
    pre: &mut Prechat,
    input: &mut Input,
    pending: &mut PendingWork,
    key_before: &mut bool,
) -> (u8, Option<Target>) {
    let prepared = match resume {
        Some(id) => launch::prepare_resumed(args, id, Some(Asker { pre, input })).await,
        None => launch::prepare(args, LaunchMode::Interactive, Some(Asker { pre, input })).await,
    };
    // The launch has asked all it will. The chat must start from, and so leave, a
    // terminal that echoes.
    pre.show_typing();
    let mut launch = match prepared {
        Ok(l) => l,
        Err(code) => return (code, None),
    };
    let after_clear = !pre.first_chat && resume.is_none();
    if after_clear {
        say_starting(false);
    }
    let plan = launch.plan.clone();
    let plan_hooks = plan
        .as_ref()
        .map(|s| crate::chatgpt::source::plan_hooks(s, launch.openai_key.clone()));
    // Keep even an in-flight check across /clear and /resume.
    let mut updates = match notices {
        Some(rx) if launch.update_check => rx.clone(),
        _ => update::start(
            &launch.deps.policy.fusor_dir,
            launch.deps.clock.as_ref(),
            update::INDEX,
            launch.update_check,
        ),
    };
    *notices = launch.update_check.then(|| updates.clone());
    let update_notice = updates.borrow_and_update().clone();
    // A resumed supervisor drives the same task panel and /land prompts as a new one.
    // Keep it through the exit summary so it can report what remains held.
    let (sup, store) = (launch.sup.clone(), launch.store.clone());
    let (policy, overlay) = (launch.deps.policy.clone(), launch.deps.overlay.clone());
    let personal = policy.fusor_dir.clone();
    launch.first_run.after_clear = after_clear;
    let (banner, motion) = banner_and_motion(
        launch.launch_banner,
        pre.first_chat || after_clear,
        std::env::var("TERM").ok().as_deref(),
        fusor_tui::true_colour(),
    );
    let tui = TuiLaunch {
        deps: launch.deps,
        cfg: launch.cfg,
        model_aliases: launch.model_aliases,
        providers: launch.providers,
        plan_hooks,
        key_before: *key_before,
        requests: launch.requests,
        sup: launch.sup,
        cancel: launch.cancel,
        critic: launch.critic,
        roles: launch.roles,
        fixed: launch.fixed,
        solo: launch.solo,
        none_chosen: launch.none_chosen,
        pair: launch.pair,
        text: TuiText {
            describe: output::describe,
            budget_note: output::budget_note,
            exit_code: output::exit_code,
            stats: stats_text,
            cost: stats::session_cost_at,
            destinations: headless::destinations,
            reconcile_notes: headless::reconcile_notes,
        },
        cache_intent: launch.cache_intent,
        compact_at: launch.compact_at,
        auto_compact: launch.auto_compact,
        cache_note: launch
            .cache_note
            .map(|note| pre.starts.notices(&note, after_clear))
            .filter(|note| !note.is_empty()),
        delegation_off: launch.delegation.strip_prefix("off: ").map(str::to_owned),
        fresh_screen: pre.first_chat,
        version: env!("CARGO_PKG_VERSION"),
        banner,
        motion,
        update_notice,
        resume: launch.resumed.then_some(Resumed {
            reconciled: launch.reconciled,
            unfinished: launch.unfinished_note,
            recoverable: launch.recoverable,
        }),
        first_run: launch.first_run,
        switch_extension: std::sync::Arc::new(move |name, on| {
            crate::defaults::switch_extension(&personal, name, on)
        }),
    };
    let mut end = fusor_tui::run(tui, updates, input, pending, &mut pre.starts).await;
    *key_before = end.key_chosen;
    // The chat's own handler keeps the signals through everything below, as it did before
    // the pre-chat listener existed: one signal here only cancels. `run` takes the listener
    // back, and only when another launch follows.
    #[cfg(all(feature = "test-rig", debug_assertions))]
    if let Some(ms) = std::env::var("FUSOR_RIG_HOLD_AFTER_CHAT_MS")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        let _ = writeln!(std::io::stderr(), "[rig after chat]");
        tokio::time::sleep(Duration::from_millis(ms)).await;
    }
    // A hangup ends a chat, and then the terminal is gone: `eprintln!` would panic on it.
    // What is said from here to the end of the run is written with its failure ignored.
    let mut err = std::io::stderr();
    let next = next(end.clear, end.resume);
    if next.is_some() {
        // The launch flag is spent. Carry the live mode as a floor, so the
        // next session can still take a stricter setting or journalled mode.
        args.permission_mode = None;
        args.mode_floor = Some(overlay.apply(&policy, None).mode);
    }
    // A restored sidekick can already be running if the terminal or the lead's
    // log could not be opened. The chat never got to its usual end_run in that case.
    if resume.is_some()
        && end.code != 0
        && end.report.is_none()
        && let Some(sup) = &sup
    {
        end.report = Some(sup.end_run(RunEnd::Quit).await);
    }
    // What the end of the run left, once the terminal is back, as `-p` reports it.
    if let (Some(r), Some(sup)) = (&end.report, &sup)
        && let Ok(id) = sup.session_id().parse::<SessionId>()
    {
        let pending = headless::pending_merges(&store, &id);
        let mut lines = summary(
            r,
            &sup.landings().list(),
            &id.tag(),
            &pending,
            launch.openai_key.is_some(),
        );
        // Another session starts here: `--continue` would open that one, not this.
        if next.is_some() && !lines.is_empty() {
            lines.pop();
        }
        for line in lines {
            let _ = writeln!(err, "fusor: {line}");
        }
    }
    if matches!(next, Some(Target::New)) {
        say_starting(true);
    }
    headless::finish_plan(plan).await;
    (end.code, next)
}

/// Says that the next chat is starting, which can take seconds on a slow network, or erases
/// that line. The line fills its row without ending it: the terminal puts what a launch
/// prints on the next row, and until then the cursor is on the row to erase.
fn say_starting(on: bool) {
    let mut err = std::io::stderr();
    if !err.is_terminal() {
        return;
    }
    let _ = if on {
        let width = rustix::termios::tcgetwinsize(&err).map_or(0, |size| usize::from(size.ws_col));
        write!(err, "{:<width$.width$}", "Starting a new chat…")
    } else {
        write!(err, "\r\x1b[2K")
    };
    let _ = err.flush();
}

/// What the end of the run left for a person, one line each, ending with how to take it up
/// again: what was parked, held or left pending (Ruling T13). Empty when nothing was left.
fn summary(
    r: &RunReport,
    landings: &[LandingInfo],
    tag: &str,
    pending: &[PendingMerge],
    key: bool,
) -> Vec<String> {
    let mut out = headless::report_notes(LaunchMode::Interactive, r, landings, tag, pending, key);
    if !out.is_empty() {
        out.push("resume with `fusor --continue`".into());
    }
    out
}

/// The session after one that ended: a new one after `/clear`, one the person picks after
/// `/resume`, or none.
fn next(clear: bool, resume: bool) -> Option<Target> {
    match (clear, resume) {
        (true, _) => Some(Target::New),
        (_, true) => Some(Target::Pick),
        _ => None,
    }
}

/// `/stats`: the session as `fusor stats` prints it.
fn stats_text(store: &SessionStore, id: &SessionId, prices: &PriceTable) -> String {
    match Summary::from_session(store, id, prices) {
        Ok(s) => stats::stats_text(id, &s, prices),
        Err(e) => format!("cannot read session {id}: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use fusor_tui::{Charge, CostRole};
    use rust_decimal::Decimal;
    use std::path::PathBuf;

    use fusor_protocol::{
        AgentRole, CacheIntent, CacheTier, Effort, LogEvent, Message, ModelRef, ProviderId,
        RequestMeta, Role, SessionMeta, StopReason, Timestamp, Usage,
    };

    use super::*;

    #[test]
    fn chat_motion_follows_the_setting_even_without_a_moving_logo() {
        use LaunchBanner::{Animated, Off, Static};
        let term = Some("xterm");
        for (setting, show, colour, logo, motion) in [
            (Animated, true, true, Some(Banner::Animated), true),
            (Animated, true, false, Some(Banner::Plain), true),
            (Animated, false, true, None, true),
            (Static, true, true, Some(Banner::Static), false),
            (Static, true, false, Some(Banner::Plain), false),
            (Static, false, true, None, false),
            (Off, true, true, None, false),
        ] {
            let actual = banner_and_motion(setting, show, term, colour);
            assert!(actual == (logo, motion), "{setting:?} {show} {colour}");
        }
        assert!(banner_and_motion(Animated, true, Some("dumb"), true) == (None, false));
    }

    #[test]
    fn picker_counts_a_sign_in_without_an_openai_key() {
        use crate::access::tests::{scripted, signed_in};
        use ProviderId::{Anthropic, OpenRouter};
        let stored = crate::credentials::Keys(
            [(Anthropic, "fake-a".into()), (OpenRouter, "fake-r".into())].into(),
        );
        let keys = headless::provider_keys(&Default::default(), &stored);
        let available = scripted(signed_in(), false, &[]).available(&keys);
        let home = tempfile::tempdir().unwrap();
        let env = [("HOME".into(), home.path().display().to_string())].into();
        let fs = fusor_config::StdFs::new(&env);
        let mut paths = fusor_config::ConfigPaths::from_env(&env, home.path(), &fs);
        paths.managed_dir = None;
        let process = Process { env, fs, paths };
        let (settings, _) = fusor_config::load_settings(
            &process.paths,
            &process.fs,
            fusor_config::TrustState::Untrusted,
            None,
        );
        let at = picker_destination(&process, &settings, Some("default"), &available).unwrap();
        assert_eq!(at.unwrap().destination.provider, Anthropic);
    }

    #[tokio::test]
    async fn key_only_resume_and_profile_are_unchanged() {
        use ProviderId::{Anthropic, OpenAi, OpenRouter};
        use fusor_config::{ConfigPaths, StdFs, TrustState, load_settings};
        let home = tempfile::tempdir().unwrap();
        for (ids, lead, profile) in [
            (&[Anthropic, OpenAi][..], Anthropic, "opus-luna"),
            (&[OpenRouter, OpenAi], OpenRouter, "opus-luna-openrouter"),
            (&[Anthropic], Anthropic, "opus-haiku"),
        ] {
            let mut env = std::collections::BTreeMap::from([(
                "HOME".into(),
                home.path().display().to_string(),
            )]);
            for &id in ids {
                env.insert(headless::key_var(id).0.into(), format!("{id}-test-key"));
            }
            let fs = StdFs::new(&env);
            let mut paths = ConfigPaths::from_env(&env, home.path(), &fs);
            paths.managed_dir = None;
            let process = Process { env, fs, paths };
            let (settings, _) =
                load_settings(&process.paths, &process.fs, TrustState::Untrusted, None);
            let (keys, scanner) = launch::keys_and_scanner(&process);
            let (selection, _) = picker_selection(&process, &keys, &scanner, None).unwrap();
            let available = selection.available(&keys);
            for (flag, provider, name) in [
                ("default", lead, profile),
                ("openai:gpt-6-luna", OpenAi, "generic"),
            ] {
                picker_usage(&process, Some(flag), None).unwrap();
                let mut input = Input::default();
                let picked =
                    find_in(&process, Target::Pick, Some(flag), None, true, &mut input).await;
                assert_eq!(picked, Ok(None));
                let at = picker_destination(&process, &settings, Some(flag), &available).unwrap();
                let at = at.unwrap();
                assert_eq!((at.destination.provider, at.managed), (provider, false));
                for delegate in [false, true] {
                    let models = headless::ModelChoices {
                        session_sidekick: None,
                        resuming: false,
                        flags: (Some(flag), None),
                        settings: &settings,
                        env: &process.env,
                        available: &available,
                    }
                    .choose_models(delegate, None, &mut headless::Skipped::default())
                    .unwrap();
                    assert_eq!(models.lead.model.provider, provider);
                    let (p, _) = headless::run_profile(
                        None,
                        &settings,
                        &models.lead.model,
                        models.sidekick.as_ref(),
                        &available,
                    );
                    assert_eq!(p.name, name);
                }
            }
            assert_eq!(picker_usage(&process, Some("unknown:x"), None), Err(2));
            assert_eq!(
                picker_destination(&process, &settings, None, &available).unwrap(),
                None
            );
        }
    }

    /// A launch with one test key, where managed policy sets the lead.
    fn managed_process(home: &std::path::Path, key: ProviderId, lead: &str) -> Process {
        use fusor_config::{ConfigPaths, StdFs};
        let env = [
            ("HOME".into(), home.display().to_string()),
            (headless::key_var(key).0.into(), "fake-key".into()),
        ]
        .into();
        let fs = StdFs::new(&env);
        let mut paths = ConfigPaths::from_env(&env, home, &fs);
        let managed = home.join("managed");
        std::fs::create_dir(&managed).unwrap();
        std::fs::write(
            managed.join("managed-settings.json"),
            serde_json::json!({"model": lead}).to_string(),
        )
        .unwrap();
        paths.managed_dir = Some(managed);
        Process { env, fs, paths }
    }

    #[tokio::test]
    async fn a_managed_lead_without_its_pair_leaves_the_picker_to_the_launch() {
        for lead in ["default", "opusplan"] {
            let home = tempfile::tempdir().unwrap();
            let process = managed_process(home.path(), ProviderId::OpenAi, lead);
            for flag in [None, Some("openai:gpt-6-luna")] {
                assert_eq!(
                    picker_usage(&process, flag, None),
                    Ok(()),
                    "{lead} {flag:?}"
                );
                let mut input = Input::default();
                let picked = find_in(&process, Target::Pick, flag, None, true, &mut input).await;
                assert_eq!(picked, Ok(None), "{lead} {flag:?}");
            }
        }
        // A flag that needs the missing pair is still refused.
        let home = tempfile::tempdir().unwrap();
        let mut process = managed_process(home.path(), ProviderId::OpenAi, "default");
        process.paths.managed_dir = None;
        assert_eq!(picker_usage(&process, Some("default"), None), Err(2));
    }

    #[test]
    fn a_managed_lead_decides_which_sessions_the_picker_offers() {
        let home = tempfile::tempdir().unwrap();
        let process = managed_process(
            home.path(),
            ProviderId::Anthropic,
            "openrouter:openai/gpt-6-luna",
        );
        let (keys, scanner) = launch::keys_and_scanner(&process);
        let (selection, settings) = picker_selection(&process, &keys, &scanner, None).unwrap();
        let available = selection.available(&keys);
        for flag in [None, Some("opus")] {
            let at = picker_destination(&process, &settings, flag, &available).unwrap();
            let expected = FixedLead {
                destination: Destination::at(ProviderId::OpenRouter, "openai/gpt-6-luna"),
                managed: true,
            };
            assert_eq!(at, Some(expected), "{flag:?}");
        }
    }

    /// `/clear` and `/resume` go round the one relaunch loop: a new session, or the picker.
    #[test]
    fn clear_starts_a_new_session_and_resume_opens_the_picker() {
        assert!(matches!(next(true, false), Some(Target::New)));
        assert!(matches!(next(false, true), Some(Target::Pick)));
        assert!(next(false, false).is_none());
    }

    /// The summary after a quit that parked a task with a landing held names both, how to
    /// settle the landing, and ends with how to resume (Ruling T13).
    #[test]
    fn summary_names_pending_landings() {
        use fusor_protocol::journal::{HoldReason, LandingId, LandingKind};
        use fusor_protocol::task::{GitSha, TaskId};
        use fusor_supervisor::RunReport;
        use fusor_supervisor::landing::{LandingInfo, LandingState};
        let r = RunReport {
            parked: vec![TaskId(2)],
            held: vec![LandingId(1)],
            ..RunReport::default()
        };
        let landings = vec![LandingInfo {
            id: LandingId(1),
            kind: LandingKind::Merge {
                task: TaskId(1),
                commit: GitSha::parse(&"a".repeat(40)).unwrap(),
            },
            state: LandingState::Held(HoldReason::Requested),
            flags: vec![],
            landed: vec![],
        }];
        let lines = summary(&r, &landings, "abcd1234", &[], false);
        let all = lines.join("\n");
        assert!(all.contains("parked for you: t2"), "{all}");
        assert!(all.contains("landing abcd1234/L1 is held for you"), "{all}");
        assert!(all.contains("`fusor land apply abcd1234/L1`"), "{all}");
        assert_eq!(
            lines.last().map(String::as_str),
            Some("resume with `fusor --continue`")
        );
        // Nothing left: no summary at all.
        assert!(summary(&RunReport::default(), &[], "abcd1234", &[], false).is_empty());
    }

    fn chat_with_one_turn() -> (tempfile::TempDir, SessionStore, SessionId, PriceTable) {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(dir.path()).unwrap();
        let meta = SessionMeta {
            created_at: Timestamp::now(),
            cwd: PathBuf::from("/tmp"),
            project_root: PathBuf::from("/tmp"),
            model: ModelRef {
                provider: ProviderId::Anthropic,
                model: "claude-opus-5-5".into(),
            },
            effort: Effort::Medium,
            cache_intent: CacheIntent::Long,
            cache_tier: CacheTier::H1,
            unattended: false,
            fusor_version: "0.0.1".into(),
            parent: None,
            role: AgentRole::Lead,
            approve_exec_config: false,
        };
        let (id, lock) = store.create_session(&meta).unwrap();
        store
            .append(&lock, &LogEvent::SessionStarted { meta })
            .unwrap();
        let prefix = store.put_blob(&lock, b"prefix").unwrap();
        store
            .append(
                &lock,
                &LogEvent::ModelTurn {
                    draft: None,
                    model: "claude-opus-5-5".into(),
                    request: RequestMeta {
                        effort: Effort::Medium,
                        cache_intent: CacheIntent::Long,
                        cache_tier: CacheTier::H1,
                        max_tokens: Some(1000),
                        prefix,
                        message_count: 1,
                    },
                    message: Message {
                        role: Role::Assistant,
                        content: vec![],
                    },
                    usage: Usage {
                        input: 100,
                        output: 10,
                        ..Usage::default()
                    },
                    cost_usd: "0.25".parse().unwrap(),
                    stop: StopReason::EndTurn,
                    duration_ms: 5,
                    billing: None,
                    compaction: None,
                },
            )
            .unwrap();
        drop(lock);
        let prices = stats::prices(std::path::Path::new("/nonexistent-fusor-home")).unwrap();
        (dir, store, id, prices)
    }

    /// `/cost` and `/stats` read the session's log as `-p` and `fusor stats` do.
    #[test]
    fn cost_and_stats_text_name_each_provider_model() {
        let (_dir, store, id, prices) = chat_with_one_turn();
        let cost = stats::session_cost(&store, &id, &prices).unwrap();
        assert_eq!(cost.total, Charge::Known(Decimal::new(25, 2)));
        assert_eq!(
            cost.rows[&(CostRole::Lead, "anthropic:claude-opus-5-5".into())].metered,
            Some(cost.total)
        );
        let stats = stats_text(&store, &id, &prices);
        assert!(stats.contains(&format!("Session {id}")), "{stats}");
        assert!(stats.contains("anthropic:claude-opus-5-5"), "{stats}");
    }

    #[test]
    fn cost_and_stats_distinguish_an_unfinished_critic_from_a_live_attempt() {
        let (_dir, store, id, prices) = chat_with_one_turn();
        let lock = store.lock_session(&id).unwrap().unwrap();
        stats::tests::unfinished_critic(&store, &lock, fusor_protocol::Access::Metered);
        assert_eq!(
            stats::session_cost(&store, &id, &prices).unwrap().total,
            Charge::Known(Decimal::new(29, 2))
        );
        assert!(stats_text(&store, &id, &prices).contains("critic openai:gpt-6.3-astra $0.04"));
        // Simulate a crash: the lock disappears without any final record.
        drop(lock);
        let cost = stats::session_cost(&store, &id, &prices).unwrap();
        assert_eq!(cost.total, Charge::Unknown(Some(Decimal::new(29, 2))));
        assert_eq!(
            cost.rows[&(CostRole::Lead, "anthropic:claude-opus-5-5".into())].metered,
            Some(Charge::Known(Decimal::new(25, 2)))
        );
        assert_eq!(
            cost.rows[&(CostRole::Critic, "openai:gpt-6.3-astra".into())].metered,
            Some(Charge::Unknown(Some(Decimal::new(4, 2))))
        );
        let text = stats_text(&store, &id, &prices);
        assert!(
            text.contains("critic openai:gpt-6.3-astra unknown ($0.04 known)"),
            "{text}"
        );
    }

    #[test]
    fn cost_and_stats_separate_a_critic_later_used_as_lead() {
        use fusor_protocol::critic::Outcome;
        let (_dir, store, id, prices) = chat_with_one_turn();
        let lock = store.lock_session(&id).unwrap().unwrap();
        let request = stats::tests::critic_request(&store, &lock, fusor_protocol::Access::Metered);
        let model = request.model.clone();
        let seq = store
            .append(
                &lock,
                &LogEvent::CriticRequested {
                    request: Box::new(request),
                },
            )
            .unwrap();
        store
            .append(
                &lock,
                &LogEvent::CriticFinished {
                    request: seq,
                    usage: Some(Usage {
                        input: 20,
                        ..Usage::default()
                    }),
                    cost_usd: Some("0.04".parse().unwrap()),
                    billing: None,
                    duration_ms: 10,
                    outcome: Outcome::Findings(vec![]),
                    closed: true,
                },
            )
            .unwrap();
        store
            .append(
                &lock,
                &LogEvent::SessionResumed {
                    model: model.clone(),
                    fusor_version: "test".into(),
                },
            )
            .unwrap();
        let mut turn = store.read_log(&id).unwrap()[1].event.clone();
        if let LogEvent::ModelTurn { model: name, .. } = &mut turn {
            name.clone_from(&model.model);
        }
        store.append(&lock, &turn).unwrap();
        let cost = stats::session_cost(&store, &id, &prices).unwrap();
        assert_eq!(cost.total, Charge::Known(Decimal::new(54, 2)));
        assert_eq!(
            cost.rows[&(CostRole::Lead, model.to_string())].metered,
            Some(Charge::Known(Decimal::new(25, 2)))
        );
        assert_eq!(
            cost.rows[&(CostRole::Critic, model.to_string())].metered,
            Some(Charge::Known(Decimal::new(4, 2)))
        );
        let stats = stats_text(&store, &id, &prices);
        assert!(
            stats.contains("critic openai:gpt-6.3-astra $0.04"),
            "{stats}"
        );
        let s = Summary::from_session(&store, &id, &prices).unwrap();
        assert_eq!(s.known_usd.to_string(), "0.54");
        assert_eq!(s.lead_models[&model.to_string()].usage.input, 100);
        assert_eq!(s.models_json(true)[model.to_string()]["input"], 120);
        assert_eq!(s.models_json(false)[model.to_string()]["cost_usd"], "0.29");
        let reviewed = s.critic_json().unwrap();
        assert_eq!(reviewed["cost_usd"], "0.04");
        assert_eq!(reviewed["usage"]["input"], 20);
    }
}
