//! `fusor setup`: finds the provider keys in the environment and the credentials file, asks
//! for each missing one with hidden input, tests every key against its provider's free model
//! list and shows the model screen, with any one-time suggestions from Claude Code. Without a
//! person, or a terminal that can draw the screen, it goes by the recommended pair instead.
//! It saves only keys typed in, never the environment's (Ruling P8).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder};
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use fusor_config::{MergedSettings, Setting, TrustState, load_settings};
use fusor_protocol::{AgentRole, Effort, ErrorClass, ModelRef, ProviderId};
use fusor_provider::Destination;
use fusor_provider::models::retired_replacement;
use fusor_provider::pairing::{Pairing, PlanModels, Suggestion, default_pairing, suggest};
use fusor_provider::pricing::PriceTable;
use fusor_secrets::Scanner;
use secrecy::SecretString;

use crate::carry::Proposal;
use crate::credentials::{self, CredentialsError, Keys};
use crate::defaults::{NotSaved, is_claude_path};
use crate::headless::{ModelChoices, ModelSource, built, destinations, key_var};
use crate::launch::build_provider;
use crate::prechat::Prechat;
use crate::{Launch, access, exit, output, stats};

mod screen;

/// The providers setup asks about, in order.
pub(crate) const PROVIDERS: [ProviderId; 3] = [
    ProviderId::Anthropic,
    ProviderId::OpenAi,
    ProviderId::OpenRouter,
];

/// The two lines every setup ends with: what this release does not have.
pub(crate) const NOT_AVAILABLE: [&str; 2] = [
    "Sandbox: not available in this release; commands run with your user's rights.",
    "Auto reviewer: not available in this release; auto mode asks or denies as manual mode does.",
];

/// A provider's name as a person reads it.
pub(crate) fn display_name(p: ProviderId) -> &'static str {
    match p {
        ProviderId::Anthropic => "Anthropic",
        ProviderId::OpenAi => "OpenAI",
        ProviderId::OpenRouter => "OpenRouter",
        ProviderId::Local => "Local",
    }
}

/// Where a key came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    Env(&'static str),
    File,
    Typed,
}

impl Source {
    fn describe(&self) -> String {
        match self {
            Self::Env(var) => format!("from {var}"),
            Self::File => format!("from ~/.fusor/{}", credentials::FILE),
            Self::Typed => "typed in".to_owned(),
        }
    }
}

/// Asks for a key: hidden on a terminal, a plain line otherwise (a pipe, a test). Enter, or
/// the end of input, skips it. On a terminal, input typed before the prompt is discarded, as
/// at launch, and a prompt that cannot be shown or read is skipped.
fn ask(prompt: &str, terminal: Option<&Prechat>) -> Option<String> {
    let line = if let Some(terminal) = terminal {
        terminal.discard_typing();
        let read = || match crate::prechat::read_hidden(prompt) {
            Err(e) if e.kind() != io::ErrorKind::Interrupted => Ok(String::new()),
            read => read,
        };
        return read_at_launch(read).unwrap_or_else(|_| terminal.interrupt());
    } else {
        eprint!("{prompt}");
        let _ = io::stderr().flush();
        let mut line = String::new();
        io::stdin().lock().read_line(&mut line).ok()?;
        line
    };
    let key = line.trim();
    (!key.is_empty()).then(|| key.to_owned())
}

/// Asks for a key at launch: always on the terminal, always hidden, never as a plain line.
/// Input typed before the prompt is discarded each time, so a line typed during the last
/// key's check answers nothing. `Err` is the exit code that ends the key step: Ctrl+C, or a
/// terminal that cannot be opened or read, is not a skipped provider.
fn ask_at_launch(prompt: &str) -> Result<Option<String>, u8> {
    use rustix::termios::{QueueSelector, tcflush};

    let cleared = fs::File::open("/dev/tty")
        .and_then(|tty| tcflush(&tty, QueueSelector::IFlush).map_err(io::Error::from));
    if let Err(e) = cleared {
        eprintln!("fusor: cannot open the terminal to ask for a key: {e}");
        return Err(exit::USAGE);
    }
    read_at_launch(|| crate::prechat::read_hidden(prompt))
}

/// What one hidden read, repeated while a signal cuts it short, means to the key step.
pub(crate) fn read_at_launch(
    mut read: impl FnMut() -> io::Result<String>,
) -> Result<Option<String>, u8> {
    loop {
        return match read() {
            Ok(line) => {
                let key = line.trim();
                Ok((!key.is_empty()).then(|| key.to_owned()))
            }
            // A signal cut the read short: the launch was stopped from outside and has been
            // continued. What was typed before is gone, so ask again, hidden again.
            Err(e) if e.kind() == io::ErrorKind::Interrupted && e.raw_os_error().is_some() => {
                continue;
            }
            // Ctrl+C. The reader has already raised the signal, and the launch's listener
            // exits on it.
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Err(exit::INTERRUPTED),
            // Ctrl+D at an empty prompt skips it, as Enter does.
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
            Err(e) => {
                eprintln!("fusor: cannot read a key from the terminal: {e}");
                Err(exit::USAGE)
            }
        };
    }
}

/// What to do about a key its provider refused, given where it came from.
fn check_fix(c: &ErrorClass, source: &Source, fusor_dir: &Path) -> String {
    match c {
        ErrorClass::Auth => match source {
            Source::Env(var) => {
                format!("check the key in the provider's console and set {var} to a working one")
            }
            Source::File => format!(
                "check the key in the provider's console and replace it in {}",
                credentials::path(fusor_dir).display()
            ),
            Source::Typed => {
                "check the key in the provider's console and run fusor setup again".to_owned()
            }
        },
        ErrorClass::Dropped | ErrorClass::Overloaded => {
            "the provider could not be reached; try again later with fusor setup".to_owned()
        }
        other => output::pause_hint(other).to_owned(),
    }
}

pub(crate) type KeyCheck = Result<Option<Vec<String>>, (String, Option<ErrorClass>)>;

/// The two operations that need a terminal or a provider.
pub(crate) trait KeyIo {
    fn ask(&mut self, prompt: &str) -> Option<String>;
    fn check(&mut self, p: ProviderId, key: &str) -> KeyCheck;
    fn report(&mut self, line: &str) {
        println!("{line}");
    }
    /// The exit code, once a prompt was interrupted or could not be shown. The key step
    /// then asks nothing more and stores nothing. Setup never stops this way.
    fn stopped(&self) -> Option<u8> {
        None
    }
}

pub(crate) struct SetupIo<'a> {
    /// Setup drives its own runtime. At launch the chat runtime
    /// is already running and Prechat owns the terminal with echo off.
    pub setup_runtime: Option<&'a tokio::runtime::Runtime>,
    /// Setup's terminal, with echo off. `None` at launch and when setup reads a pipe.
    pub terminal: Option<&'a Prechat>,
    pub settings: &'a MergedSettings,
    /// Set by a launch's prompt only.
    pub stopped: Option<u8>,
}

impl KeyIo for SetupIo<'_> {
    fn ask(&mut self, prompt: &str) -> Option<String> {
        #[cfg(all(feature = "test-rig", debug_assertions))]
        crate::prechat::rig_pause("FUSOR_RIG_HOLD_BEFORE_PROMPT_MS", "before prompt");
        if self.setup_runtime.is_some() {
            return ask(prompt, self.terminal);
        }
        if self.stopped.is_some() {
            return None;
        }
        ask_at_launch(prompt).unwrap_or_else(|code| {
            self.stopped = Some(code);
            None
        })
    }

    fn stopped(&self) -> Option<u8> {
        self.stopped
    }

    fn check(&mut self, p: ProviderId, key: &str) -> KeyCheck {
        #[cfg(all(feature = "test-rig", debug_assertions))]
        if self.setup_runtime.is_none()
            && std::env::var_os("FUSOR_FAKE_PROVIDER").is_some()
            && key.starts_with("sk-ant-test")
        {
            return Ok(None);
        }
        let provider = build_provider(
            p,
            self.settings.base_url(p.as_str()),
            SecretString::from(key.to_owned()),
            self.settings.openrouter_zdr(),
        )
        .map_err(|e| (e.to_string(), None))?;
        let checked = match self.setup_runtime {
            Some(rt) => rt.block_on(provider.check()),
            None => tokio::runtime::Handle::current().block_on(provider.check()),
        };
        checked.map_err(|e| {
            let status = e.status.map(|s| format!(", HTTP {s}")).unwrap_or_default();
            (
                format!("{}{status}", output::class_name(&e.class)),
                Some(e.class),
            )
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum KeyStatus {
    /// The provider's model list, when it offers one.
    Usable(Option<Vec<String>>),
    NotGiven,
    Refused(Source),
    Unreachable,
}

#[derive(Default)]
pub(crate) struct KeyOutcome {
    pub(crate) providers: BTreeMap<ProviderId, KeyStatus>,
    pub(crate) save_failed: bool,
    /// Setup waits for confirmation of any proposed settings before saving these.
    typed: Keys,
    /// A launch's prompt ended the step with this exit code, and nothing was stored.
    pub(crate) stopped: Option<u8>,
}

#[derive(Clone, Copy)]
pub(crate) enum KeyStep {
    All,
    /// A missing provider for a model the person wants to run.
    One(ProviderId),
    /// A choice on the start screen gets a single confirmation, after saving.
    Start(ProviderId),
}

/// Finds or asks for the requested keys and tests them.
/// Only typed keys that pass are stored. At launch, `again` lets the person
/// correct a refused key without starting over.
pub(crate) fn key_step(
    io: &mut dyn KeyIo,
    (env, stored): (&BTreeMap<String, String>, &Keys),
    step: KeyStep,
    fusor_dir: &Path,
    non_interactive: bool,
    broken: bool,
    again: bool,
) -> KeyOutcome {
    let mut outcome = check_keys(io, (env, stored), step, fusor_dir, non_interactive, again);
    if outcome.stopped.is_none() {
        outcome.save(io, step, fusor_dir, broken);
    }
    outcome
}

fn check_keys(
    io: &mut dyn KeyIo,
    (env, stored): (&BTreeMap<String, String>, &Keys),
    step: KeyStep,
    fusor_dir: &Path,
    non_interactive: bool,
    again: bool,
) -> KeyOutcome {
    let mut outcome = KeyOutcome::default();
    for p in PROVIDERS.into_iter().filter(|&p| match step {
        KeyStep::All => true,
        KeyStep::One(id) | KeyStep::Start(id) => id == p,
    }) {
        let (var, _) = key_var(p);
        let prompt = || format!("{} API key (Enter to skip): ", display_name(p));
        let (mut key, mut source) = if let Some(k) = env.get(var).filter(|k| !k.is_empty()) {
            (k.clone(), Source::Env(var))
        } else if let Some(k) = stored.0.get(&p) {
            (k.clone(), Source::File)
        } else if !non_interactive && let Some(k) = io.ask(&prompt()) {
            (k, Source::Typed)
        } else {
            if let Some(code) = io.stopped() {
                outcome.stopped = Some(code);
                return outcome;
            }
            println!("  {p}: no key; set {var} or type one in fusor setup");
            outcome.providers.insert(p, KeyStatus::NotGiven);
            continue;
        };
        let mut checked = io.check(p, &key);
        if let Err((_, Some(ErrorClass::Auth))) = &checked
            && matches!(source, Source::File)
            && !non_interactive
        {
            println!("  {p}: stored key refused: auth");
            if let Some(k) = io.ask(&format!(
                "{} API key (Enter to keep the stored key): ",
                display_name(p)
            )) {
                key = k;
                source = Source::Typed;
                checked = io.check(p, &key);
            }
        }
        while let Err((why, class)) = &checked {
            let fix = class
                .as_ref()
                .map(|c| format!("; {}", check_fix(c, &source, fusor_dir)))
                .unwrap_or_default();
            // A check that got no answer says nothing about the key.
            let (status, description) = match class {
                Some(ErrorClass::Dropped | ErrorClass::Overloaded) => {
                    (KeyStatus::Unreachable, "could not be checked")
                }
                _ => (KeyStatus::Refused(source), "refused"),
            };
            println!("  {p}: key {} {description}: {why}{fix}", source.describe());
            let retry = again && status == KeyStatus::Refused(Source::Typed);
            outcome.providers.insert(p, status);
            // Enter after a refusal keeps the refusal as this provider's outcome.
            if !retry || non_interactive {
                break;
            }
            let Some(another) = io.ask(&prompt()) else {
                break;
            };
            key = another;
            checked = io.check(p, &key);
        }
        if let Some(code) = io.stopped() {
            outcome.stopped = Some(code);
            return outcome;
        }
        if let Ok(list) = checked {
            if !matches!(step, KeyStep::Start(_)) {
                let count = list
                    .as_ref()
                    .map(|l| format!(", {} models", l.len()))
                    .unwrap_or_default();
                io.report(&format!("  {p}: ok, key {}{count}", source.describe()));
            }
            outcome.providers.insert(p, KeyStatus::Usable(list));
            if matches!(source, Source::Typed) {
                outcome.typed.0.insert(p, key);
            }
        }
    }
    outcome
}

impl KeyOutcome {
    fn save(&mut self, io: &mut dyn KeyIo, step: KeyStep, fusor_dir: &Path, broken: bool) {
        let to_store = std::mem::take(&mut self.typed);
        if to_store.0.is_empty() {
            return;
        }
        // A first launch can reach this point before the session store exists.
        if let Err(e) = DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(fusor_dir)
        {
            eprintln!("fusor: {}: {e}", fusor_dir.display());
            self.save_failed = true;
            return;
        }
        let saved = if broken {
            credentials::replace(fusor_dir, &to_store)
        } else {
            credentials::store(fusor_dir, &to_store)
        };
        match (saved, step) {
            (Ok(()), KeyStep::Start(p)) => io.report(&format!(
                "Saved. You can also set {} in your shell.",
                key_var(p).0
            )),
            (Ok(()), _) => io.report(&format!(
                "Saved {} key(s) to {} (readable only by you)",
                to_store.0.len(),
                credentials::path(fusor_dir).display()
            )),
            (Err(e), _) => {
                println!("Could not save the keys: {e}");
                self.save_failed = true;
            }
        }
    }
}

/// Setup tests keys, but a direct role may use the plan at the next launch.
/// Project that choice once, without opening a client or fetching the list.
fn projected_destinations(
    lead: &ModelRef,
    sidekick: Option<&ModelRef>,
    select: impl FnOnce() -> Result<access::Selection, String>,
) -> Result<String, String> {
    let label = if std::iter::once(lead)
        .chain(sidekick)
        .any(|m| m.provider == ProviderId::OpenAi)
    {
        let selection = select()?;
        if let Some(stop) = selection.local_stop() {
            return Err(access::stop_text(stop, selection.has_key));
        }
        selection.label()
    } else {
        fusor_tui::OpenAiLabel::Plain
    };
    Ok(destinations(lead, sidekick, label, None))
}

/// Setup's runtime, shut down on every way out. A key check that gave up can leave a name
/// lookup behind, which nothing can cancel. A plain drop would wait for it, with Ctrl+C
/// caught and nothing left to act on it.
struct SetupRuntime(Option<tokio::runtime::Runtime>);

impl Drop for SetupRuntime {
    fn drop(&mut self) {
        if let Some(rt) = self.0.take() {
            rt.shutdown_timeout(Duration::from_secs(1));
        }
    }
}

pub fn run(non_interactive: bool) -> u8 {
    let launch = match Launch::here() {
        Ok(l) => l,
        Err(code) => return code,
    };
    let paths = &launch.paths;
    let fusor_dir = &paths.fusor_dir;
    let file = fusor_dir.join("settings.json");
    // Check before asking for keys. Setup may need to write credentials even
    // when the pairing is already saved.
    let target = file.canonicalize().unwrap_or_else(|_| file.clone());
    if is_claude_path(&target, &paths.claude_dir)
        || is_claude_path(&credentials::path(fusor_dir), &paths.claude_dir)
    {
        eprintln!("fusor: refusing to write to Claude Code's files");
        return exit::FAILED;
    }
    // Only `~/.fusor/settings.json`'s endpoints count, so no repo config is read.
    let snapshot = match crate::carry::snapshot_fs(&launch) {
        Ok((fs, None)) => fs,
        Ok((_, Some(reason))) | Err(reason) => {
            eprintln!("fusor: {reason}");
            return exit::FAILED;
        }
    };
    let (settings, _) = load_settings(paths, &snapshot, TrustState::Untrusted, None);
    // A credentials file that is not keys is replaced when setup saves one, with a copy kept
    // beside it; unattended, setup stops first, since it would ask for nothing to save.
    let mut broken = false;
    let stored = match credentials::load(fusor_dir) {
        Ok(keys) => keys,
        Err(CredentialsError::Invalid { path }) => {
            let bad = credentials::bad_path(fusor_dir);
            if non_interactive {
                println!(
                    "{p} is not a JSON object of provider keys. Run `fusor setup` without \
                     --non-interactive to replace it (the old file is kept as {b}), or move it \
                     aside with `mv {p} {b}` and run this again.",
                    p = path.display(),
                    b = bad.display()
                );
                return exit::FAILED;
            }
            println!(
                "{} is not a JSON object of provider keys; setup replaces it when it saves a \
                 key, and keeps the old file as {}.",
                path.display(),
                bad.display()
            );
            broken = true;
            Keys::default()
        }
        Err(e) => {
            println!("{e}");
            Keys::default()
        }
    };

    // The worker hears a signal while this thread waits at a prompt.
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
    {
        Ok(rt) => SetupRuntime(Some(rt)),
        Err(e) => {
            eprintln!("fusor: cannot start the async runtime: {e}");
            return exit::FAILED;
        }
    };
    let rt = rt.0.as_ref().expect("taken only as it is dropped");
    #[cfg(all(feature = "test-rig", debug_assertions))]
    if let Some(ms) = std::env::var("FUSOR_RIG_STUCK_LOOKUP_MS")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        eprintln!("[rig stuck lookup]");
        rt.spawn_blocking(move || std::thread::sleep(Duration::from_millis(ms)));
    }
    // Until setup returns, every way out puts the terminal back.
    let mut terminal = None;
    if !non_interactive && io::stdin().is_terminal() {
        let _entered = rt.enter();
        match Prechat::new() {
            Ok(pre) => terminal = Some(pre),
            Err(e) => {
                eprintln!("fusor: cannot set up the terminal or listen for signals: {e}");
                return exit::FAILED;
            }
        }
    }
    if let Some(terminal) = &terminal {
        terminal.end_by_signal(true);
        // Echo stays off at each prompt, during each check and in between, and then until
        // setup returns, except while `confirm` waits for an answer.
        if let Err(e) = terminal.hide_typing() {
            eprintln!("fusor: cannot hide key input: {e}");
            return exit::FAILED;
        }
    }
    println!("Keys:");
    let mut io = SetupIo {
        setup_runtime: Some(rt),
        terminal: terminal.as_ref(),
        settings: &settings,
        stopped: None,
    };
    let mut keys = Keys(stored.0.clone());
    let mut outcome = check_keys(
        &mut io,
        (&launch.env, &stored),
        KeyStep::All,
        fusor_dir,
        non_interactive,
        false,
    );
    if let Some(terminal) = &terminal {
        // A Ctrl+C typed right after the last key must end setup before it saves anything.
        terminal.discard_typing();
    }
    let available: BTreeSet<ProviderId> = outcome
        .providers
        .iter()
        .filter_map(|(&p, status)| matches!(status, KeyStatus::Usable(_)).then_some(p))
        .collect();

    let prices = stats::prices(fusor_dir);
    let mut proposal =
        match Proposal::personal(&launch, &snapshot, &settings, &available, non_interactive) {
            Ok(p) => p,
            Err(why) => {
                eprintln!("fusor: {why}");
                return exit::FAILED;
            }
        };
    keys.0.extend(outcome.typed.0.clone());
    #[cfg(all(feature = "test-rig", debug_assertions))]
    crate::prechat::rig_wait("FUSOR_RIG_HOLD_BEFORE_QUESTION", "before question");
    // A person at a terminal that cannot draw the screen confirms what it would have shown.
    let mut asks = !non_interactive && io::stdin().is_terminal();
    let reach = |keys: &Keys, available: BTreeSet<ProviderId>| {
        Reach::new(&launch, &settings, keys, available, rt)
    };
    if !non_interactive
        && screen::draws(&launch)
        && prices.is_ok()
        && let Ok(reach) = reach(&keys, available.clone())
    {
        let providers = std::mem::take(&mut outcome.providers);
        let screen = screen::Screen::new(&launch, &settings, &prices, &providers, reach, proposal);
        if screen.any_model() {
            // The keys stay, whatever the answer on the screen is.
            outcome.save(&mut io, KeyStep::All, fusor_dir, broken);
            if outcome.save_failed {
                return exit::FAILED;
            }
            let terminal = terminal.as_mut().expect("the screen draws on a terminal");
            return screen.run(rt, terminal);
        }
        proposal = screen.into_proposal();
        outcome.providers = providers;
    }
    // A previous `default` or `opusplan` import must not turn into a
    // hard-coded pairing on the next unattended setup.
    if !proposal.is_empty() || proposal.leave_lead_unset() {
        let review = Review {
            terminal: terminal.as_ref(),
            launch: &launch,
            settings: &settings,
            prices: &prices,
            providers: &outcome.providers,
            available,
        };
        let choices = match review.choose(&proposal, keys, rt, non_interactive) {
            Ok(Decision::Save(choices)) => choices,
            Ok(Decision::DeferLead(reason)) => {
                // Unattended setup cannot confirm a replacement. The cap,
                // compaction, aliases and lead-only effort are independent.
                eprintln!("fusor: {reason} Leaving the lead pending for the next run.");
                proposal.defer_lead();
                if let Err(e) = proposal.save(None, None, None) {
                    return save_failed(e);
                }
                return exit::FAILED;
            }
            Ok(Decision::Cancel) => {
                println!("No settings or keys saved.");
                return exit::FAILED;
            }
            Err(why) => {
                eprintln!("fusor: {why}");
                return exit::FAILED;
            }
        };
        outcome.save(&mut io, KeyStep::All, fusor_dir, broken);
        if outcome.save_failed {
            return exit::FAILED;
        }
        if choices.alone {
            proposal.lead_alone();
        }
        let wrote = match proposal.save(
            choices.write_lead.then_some(&choices.lead),
            choices.sidekick.as_ref().filter(|_| choices.write_sidekick),
            choices.effort.as_deref(),
        ) {
            Ok(wrote) => wrote,
            Err(e) => return save_failed(e),
        };
        show_prices(&prices, &choices.lead, choices.sidekick.as_ref(), fusor_dir);
        if wrote {
            println!("Saved defaults to {}", file.display());
        }
        return exit::OK;
    }
    outcome.save(&mut io, KeyStep::All, fusor_dir, broken);
    if outcome.save_failed {
        return exit::FAILED;
    }
    let models = ModelChoices {
        session_sidekick: None,
        settings: &settings,
        env: &launch.env,
        flags: (None, None),
        resuming: false,
        available: &available,
    };
    let refused = proposal.refusals();
    let roles = saved_roles(&settings, &models, &outcome.providers, &prices, &refused);

    // A kept model is checked against its provider's own list, as a recommended one is.
    let offered = |m: &ModelRef| {
        let Some(KeyStatus::Usable(Some(list))) = outcome.providers.get(&m.provider) else {
            return true;
        };
        if list.contains(&m.model) {
            return true;
        }
        match retired_replacement(&m.model, list) {
            Some(new) => println!("model {} is retired; try {new}", m.model),
            None => println!(
                "model {} is not offered to this {} key; pick another with --model or \
                 --sidekick-model",
                m.model, m.provider
            ),
        }
        false
    };
    let unavailable = || {
        println!(
            "The pairing was not saved; set lead.model and sidekick.model in {} instead.",
            file.display()
        );
        exit::FAILED
    };
    let mut missing = false;
    for saved in roles.iter().flatten() {
        if let State::Runs { model, .. } = &saved.state {
            missing |= !offered(model);
        }
    }
    if missing {
        return unavailable();
    }

    // The recommended pair fills a role that is not saved, and stands in for a saved
    // model that cannot run.
    let default = default_pairing(&available);
    let mut offer = None;
    if !non_interactive
        && roles.iter().all(Option::is_none)
        && let Ok(reach) = reach(&keys, available.clone())
    {
        let access = (&prices, &outcome.providers);
        offer = reach.offer(access, default.as_ref().ok(), None);
    }
    let offers = offer.is_some();
    asks |= offers;
    let recommended = if roles.iter().all(|r| r.as_ref().is_some_and(Saved::kept)) {
        None
    } else if let Some(offer) = offer {
        Some((offer, None))
    } else {
        match default {
            Ok(p) => {
                let (lead, sidekick) = (p.lead, Some(p.sidekick));
                Some((Suggestion { lead, sidekick }, p.label))
            }
            Err(e) => {
                for saved in roles.iter().flatten() {
                    if let State::Cannot { why, .. } = &saved.state {
                        println!(
                            "Your saved {} {} cannot run: {why}.",
                            saved.role, saved.stored
                        );
                    }
                }
                // The message's last way out is this command.
                let e = e.to_string();
                println!(
                    "No pairing: {}",
                    e.trim_end_matches(", or run `fusor setup`")
                );
                return exit::FAILED;
            }
        }
    };
    let new_for = |role: &str| {
        recommended.as_ref().and_then(|(p, _)| match role {
            "lead" => Some(&p.lead),
            _ => p.sidekick.as_ref(),
        })
    };
    // Check the models setup is about to save are offered. An offer is checked already.
    for (i, role) in ["lead", "sidekick"].into_iter().enumerate() {
        let kept = roles[i].as_ref().is_some_and(Saved::kept);
        if !kept
            && !offers
            && let Some(new) = new_for(role)
        {
            missing |= !offered(new);
        }
    }
    if missing {
        return unavailable();
    }

    // A replacement that sends code somewhere the saved model did not is the person's to
    // make. Unattended, setup leaves the saved model and stops.
    let moves: Vec<(&Saved, &ModelRef)> = roles
        .iter()
        .flatten()
        .filter_map(|saved| {
            let new = new_for(saved.role)?;
            match &saved.state {
                State::Cannot { place, .. } if place.moves_to(new) => Some((saved, new)),
                _ => None,
            }
        })
        .collect();
    // The pair as it would stand: each role's model, and whether setup writes it.
    let [lead_role, sidekick_role] = &roles;
    let (lead, write_lead) = initial_choice(lead_role.as_ref(), new_for("lead"));
    let lead = lead.expect("a lead or its recommendation");
    let (sidekick, write_sidekick) = initial_choice(sidekick_role.as_ref(), new_for("sidekick"));
    let project = || {
        // Include keys just saved. The key step already reported any read error.
        let saved = access::installed()
            .and_then(|_| credentials::load(fusor_dir).ok())
            .unwrap_or(stored);
        let keys = crate::headless::provider_keys(&launch.env, &saved);
        access::for_launch(paths, &keys, &fusor_secrets::Scanner::empty(), || {
            settings.openai_settings()
        })
    };
    let where_to = match projected_destinations(&lead, sidekick.as_ref(), project) {
        Ok(line) => line,
        Err(reason) => {
            eprintln!("fusor: {reason}");
            return exit::FAILED;
        }
    };
    if !moves.is_empty() {
        let agreed = !non_interactive && {
            for (saved, _) in &moves {
                let State::Cannot { why, .. } = &saved.state else {
                    continue;
                };
                println!(
                    "Your saved {} {} cannot run: {why}.",
                    saved.role, saved.stored
                );
            }
            let changes: Vec<_> = moves
                .iter()
                .map(|(saved, new)| format!("the {} with {new}", saved.role))
                .collect();
            confirm(
                &format!(
                    "Replace {}? Code would then go to: {where_to}. [y/N] ",
                    changes.join(" and ")
                ),
                terminal.as_ref(),
            )
        };
        if !agreed {
            for (saved, new) in &moves {
                let State::Cannot { why, key, .. } = &saved.state else {
                    continue;
                };
                let change = format!("change {}.model in {}", saved.role, file.display());
                let fix = match key {
                    Some(var) => format!("Set {var} to a working key, or {change}."),
                    None => format!("C{}.", &change[1..]),
                };
                println!(
                    "Kept your saved {} {}, which cannot run: {why}. Setup did not replace it \
                     with {new}, because that sends code somewhere else. {fix}",
                    saved.role, saved.stored
                );
            }
            return exit::FAILED;
        }
    }

    let kept: Vec<&Saved> = roles.iter().flatten().filter(|s| s.kept()).collect();
    if let [lead, sidekick] = kept[..] {
        println!(
            "Keeping your saved models: lead {}, sidekick {}. Change them with lead.model and \
             sidekick.model in {}.",
            lead.shown(),
            sidekick.shown(),
            file.display()
        );
    } else {
        for saved in roles.iter().flatten() {
            match &saved.state {
                State::Runs { .. } | State::Solo => {
                    println!("Keeping your saved {}: {}.", saved.role, saved.shown());
                }
                State::Cannot { why, .. } => {
                    let new = new_for(saved.role).expect("a role not kept has one");
                    println!(
                        "Replacing your saved {} {} with {new}: {why}.",
                        saved.role, saved.stored
                    );
                }
            }
        }
    }
    for saved in &kept {
        if let State::Runs {
            model,
            unchecked: true,
        } = &saved.state
        {
            println!("{}", not_checked(saved.role, model));
        }
    }
    // Say what was chosen. The label describes the recommended pair as a whole.
    let label = recommended
        .as_ref()
        .and_then(|(_, label)| *label)
        .filter(|_| write_lead && write_sidekick)
        .map(|l| format!(" ({l})"))
        .unwrap_or_default();
    let side = sidekick
        .as_ref()
        .map_or_else(|| "none".into(), ToString::to_string);
    let alone = offers && sidekick.is_none();
    if alone {
        proposal.lead_alone();
    }
    let pairing = format!("Pairing: lead {lead}, sidekick {side}{label}");
    // A replacement at another destination was confirmed above.
    let confirms = asks && moves.is_empty() && (write_lead || write_sidekick);
    if confirms {
        println!("{pairing}\nCode goes to: {where_to}");
        if alone {
            println!("{LEAD_ALONE}");
        }
        if !confirm("Save these models? [y/N] ", terminal.as_ref()) {
            println!("No models saved.");
            return exit::FAILED;
        }
    }
    // Only a role setup changes is written. A kept one stays as it is stored.
    let wrote = match (write_lead, write_sidekick) {
        (true, true) => "lead.model and sidekick.model",
        (true, false) => "lead.model",
        (false, true) => "sidekick.model",
        (false, false) => "",
    };
    if let Err(e) = proposal.save(
        write_lead.then_some(&lead),
        sidekick.as_ref().filter(|_| write_sidekick),
        None,
    ) {
        return save_failed(e);
    }
    if !wrote.is_empty() && !confirms {
        println!("{pairing}");
    }

    // Say where code goes.
    if !confirms {
        println!("Code goes to: {where_to}");
    }
    show_prices(&prices, &lead, sidekick.as_ref(), fusor_dir);
    if !wrote.is_empty() {
        println!("Saved {wrote} to {}", file.display());
    }
    exit::OK
}

/// Before what an answer saves in place of the default pairing.
const NO_DEFAULT_PAIRING: &str = "No default pairing can run with this access.";

const LEAD_ALONE: &str = "No sidekick: the lead works alone.";

fn save_failed(error: NotSaved) -> u8 {
    println!("{}", not_saved(error));
    exit::FAILED
}

fn not_saved(error: NotSaved) -> String {
    match error {
        NotSaved::NotAnObject(file) => format!(
            "Could not save the pairing: {} is not a JSON object; fix it and run fusor setup again",
            file.display()
        ),
        NotSaved::KeyNotAnObject(file, key) => format!(
            "Could not save the pairing: {key} in {} is not an object; fix or remove it \
                     and run fusor setup again",
            file.display()
        ),
        NotSaved::Taken(file, key) => format!(
            "Could not save the pairing: {} already sets {key}",
            file.display()
        ),
        NotSaved::Io(_, error) if error.kind() == io::ErrorKind::TimedOut => {
            format!(
                "Could not save the pairing: {}",
                fusor_tui::shown_safely(&error.to_string())
            )
        }
        NotSaved::Io(file, error) => {
            format!("Could not save the pairing: {}: {error}", file.display())
        }
        NotSaved::Record(file, error) => format!(
            "Could not update the import record: {}: {error}. Your settings were saved.",
            file.display()
        ),
    }
}

/// What a launch with these keys can use. A selected plan has had its list read, or says why
/// not.
struct Reach {
    selection: access::Selection,
    available: BTreeSet<ProviderId>,
    scanner: Arc<Scanner>,
}

impl Reach {
    /// `available` is the providers whose key works.
    fn new(
        launch: &Launch,
        settings: &MergedSettings,
        stored: &Keys,
        mut available: BTreeSet<ProviderId>,
        rt: &tokio::runtime::Runtime,
    ) -> Result<Self, String> {
        let paths = &launch.paths;
        let keys = crate::headless::provider_keys(&launch.env, stored);
        let scanner = Arc::new(Scanner::new(fusor_secrets::KnownSecrets::from_env(
            &launch.env,
            &keys.secrets(),
        )));
        let mut selection =
            access::for_launch(paths, &keys, &scanner, || settings.openai_settings())?;
        if selection.uses_plan(ProviderId::OpenAi) {
            available.insert(ProviderId::OpenAi);
            let backend = access::installed().ok_or("No OpenAI access backend installed.")?;
            rt.block_on(async {
                let opened = selection
                    .open_checked(backend.as_ref(), &paths.fusor_dir, &scanner)
                    .await;
                if let Some(opened) = opened {
                    crate::headless::finish_plan(Some(opened.source)).await;
                }
            });
        }
        Ok(Self {
            selection,
            available,
            scanner,
        })
    }

    /// Whether a launch can run this model, from the plan's list where the plan pays and from
    /// the list of the key otherwise.
    fn check(
        &self,
        (prices, providers): Access<'_>,
        role: &str,
        m: &ModelRef,
    ) -> Result<(), String> {
        crate::launch_plan::check_candidate(m, prices, &self.available)?;
        if self.selection.uses_plan(m.provider) {
            self.selection.check_role(role, m)?;
        } else if let Some(KeyStatus::Usable(Some(list))) = providers.get(&m.provider)
            && !list.contains(&m.model)
        {
            return Err(format!("is not offered to this {} key", m.provider));
        }
        Ok(())
    }

    /// What to offer a person who has saved no model, where the default pairing is missing or
    /// cannot run. A `lead` that can run is chosen already, so only the sidekick counts then.
    fn offer(
        &self,
        access: Access<'_>,
        default: Option<&Pairing>,
        lead: Option<&ModelRef>,
    ) -> Option<Suggestion> {
        let (prices, providers) = access;
        let runs = |own: &ModelRef, sidekick: Option<&ModelRef>| {
            (lead.is_some() || self.check(access, "lead", own).is_ok())
                && sidekick.is_none_or(|m| self.check(access, "sidekick", m).is_ok())
        };
        if default.is_some_and(|pair| runs(&pair.lead, Some(&pair.sidekick))) {
            return None;
        }
        let models = match (
            self.selection.plan_models(),
            providers.get(&ProviderId::OpenAi),
        ) {
            (PlanModels::Unused, Some(KeyStatus::Usable(Some(list)))) => PlanModels::Listed(list),
            (plan, _) => plan,
        };
        suggest(&self.available, models, prices.as_ref().ok()?)
            .filter(|offer| runs(&offer.lead, offer.sidekick.as_ref()))
    }
}

/// The prices, and what the check of each key found.
type Access<'a> = (
    &'a Result<PriceTable, String>,
    &'a BTreeMap<ProviderId, KeyStatus>,
);

struct Review<'a> {
    terminal: Option<&'a Prechat>,
    launch: &'a Launch,
    settings: &'a MergedSettings,
    prices: &'a Result<PriceTable, String>,
    providers: &'a BTreeMap<ProviderId, KeyStatus>,
    available: BTreeSet<ProviderId>,
}

enum Decision {
    Save(Choices),
    DeferLead(String),
    Cancel,
}

struct Choices {
    lead: ModelRef,
    sidekick: Option<ModelRef>,
    write_lead: bool,
    write_sidekick: bool,
    /// The lead was offered without a sidekick.
    alone: bool,
    effort: Option<String>,
}

impl Review<'_> {
    /// Review the personal settings only. A checked key's list is irrelevant for
    /// a plan role, which needs the list for the account the next launch will use.
    fn choose(
        self,
        proposal: &Proposal,
        stored: Keys,
        rt: &tokio::runtime::Runtime,
        non_interactive: bool,
    ) -> Result<Decision, String> {
        let keys = crate::headless::provider_keys(&self.launch.env, &stored);
        let scanner = std::sync::Arc::new(fusor_secrets::Scanner::new(
            fusor_secrets::KnownSecrets::from_env(&self.launch.env, &keys.secrets()),
        ));
        let safe = |s: &str| fusor_tui::shown_safely(&scanner.redact(s).text);
        // An unresolvable suggestion has no ModelRef for the access check.
        // Report its reason once, on stderr when deferring the lead.
        let deferred = proposal.unavailable().filter(|_| non_interactive);
        for line in proposal.preview() {
            if deferred != Some(line.as_str()) {
                println!("{}", safe(&line));
            }
        }
        if let Some(reason) = deferred {
            return Ok(Decision::DeferLead(safe(reason)));
        }
        let reach = Reach::new(self.launch, self.settings, &stored, self.available, rt)?;
        let access = (self.prices, self.providers);
        let check = |role, model: &ModelRef| reach.check(access, role, model);
        let choices = ModelChoices {
            session_sidekick: None,
            settings: proposal.settings(),
            env: &self.launch.env,
            flags: (None, None),
            resuming: false,
            available: &reach.available,
        };
        let [saved_lead, saved_sidekick] = saved_roles(
            self.settings,
            &choices,
            self.providers,
            self.prices,
            &proposal.refusals(),
        );
        let suggested = if let Some(model) = proposal.lead() {
            match check("lead", model) {
                Ok(()) => Some(model),
                Err(why) => {
                    let reason = safe(&format!("Suggested lead {model} {why}."));
                    if non_interactive {
                        return Ok(Decision::DeferLead(reason));
                    }
                    println!("{reason}");
                    None
                }
            }
        } else {
            None
        };
        let mut defaults = default_pairing(&reach.available).ok();
        let mut offered = None;
        if !non_interactive && saved_lead.is_none() && saved_sidekick.is_none() {
            offered = reach.offer(access, defaults.as_ref(), suggested);
        }
        if offered.is_some() {
            defaults = None;
        }
        let (lead, edit_lead) = initial_choice(
            saved_lead.as_ref(),
            suggested
                .or(defaults.as_ref().map(|pair| &pair.lead))
                .or(offered.as_ref().map(|models| &models.lead)),
        );
        let (sidekick, edit_sidekick) = initial_choice(
            saved_sidekick.as_ref(),
            defaults
                .as_ref()
                .map(|pair| &pair.sidekick)
                .or(offered.as_ref().and_then(|models| models.sidekick.as_ref()))
                .filter(|sidekick| offered.is_none() || Some(*sidekick) != lead.as_ref()),
        );
        let alone = offered.is_some() && sidekick.is_none();

        // Show any repair before confirmation. The normal setup rule
        // against moving a saved role unattended still applies.
        for (saved, replacement) in [
            (saved_lead.as_ref(), lead.as_ref()),
            (saved_sidekick.as_ref(), sidekick.as_ref()),
        ] {
            let Some(Saved {
                role,
                stored,
                state: State::Cannot { why, place, .. },
            }) = saved
            else {
                continue;
            };
            let reason = format!("Your saved {role} {stored} cannot run: {why}.");
            if let Some(new) = replacement {
                if non_interactive && place.moves_to(new) {
                    return Err(safe(&format!(
                        "{reason} Replacing it with {new} would send code somewhere else. Run fusor setup interactively to confirm."
                    )));
                }
                println!(
                    "{}",
                    safe(&format!("{reason} Suggested replacement: {new}."))
                );
            } else if non_interactive {
                return Err(safe(&reason));
            } else {
                println!("{}", safe(&reason));
            }
        }

        // The pairing behind `default` or `opusplan` depends on the keys at
        // launch. Show it here, but save neither role. Where that pairing is
        // missing or cannot run, an offered one is saved.
        let unset = proposal.leave_lead_unset() && offered.is_none();
        let write_lead = edit_lead && (saved_lead.is_some() || !unset);
        let write_sidekick = edit_sidekick && (saved_sidekick.is_some() || !unset);
        let checked = |role, model: &ModelRef| {
            check(role, model).map_err(|why| safe(&format!("{role} {model} {why}.")))
        };
        let ready = lead
            .ok_or_else(|| "No recommended lead is available with these keys.".to_owned())
            .and_then(|m| {
                checked("lead", &m)?;
                if let Some(sidekick) = &sidekick {
                    checked("sidekick", sidekick)?;
                } else if saved_sidekick.is_some() && edit_sidekick {
                    return Err("No replacement sidekick is available with these keys.".into());
                }
                Ok(m)
            });
        let lead = match ready {
            Ok(lead) => lead,
            Err(why) if non_interactive => return Err(why),
            Err(why) => {
                println!(
                    "{why} To choose others, run fusor setup in a terminal that can show the \
                     model screen."
                );
                return Ok(Decision::Cancel);
            }
        };
        let where_to = destinations(&lead, sidekick.as_ref(), reach.selection.label(), None);
        println!("Code goes to: {}", safe(&where_to));
        if alone {
            println!("{LEAD_ALONE}");
        }
        if offered.is_some() && proposal.leave_lead_unset() {
            println!("{NO_DEFAULT_PAIRING} Answer y to save these models.");
        }
        let effort = proposal.effort().map(str::to_owned);
        if let Some(effort) = &effort {
            println!("Shared effort: {effort}");
        }
        if !non_interactive && !confirm("Save these defaults? [y/N] ", self.terminal) {
            return Ok(Decision::Cancel);
        }
        Ok(Decision::Save(Choices {
            lead,
            sidekick,
            write_lead,
            write_sidekick,
            alone,
            effort,
        }))
    }
}

/// The lines about prices, and the two that every finished setup ends with.
fn price_lines(
    prices: &Result<PriceTable, String>,
    lead: &ModelRef,
    sidekick: Option<&ModelRef>,
    fusor_dir: &Path,
) -> Vec<String> {
    let mut lines = Vec::new();
    match prices {
        Ok(prices) => {
            lines.push(format!("Prices: {}", stats::prices_as_of(prices)));
            for m in std::iter::once(lead).chain(sidekick) {
                if prices.lookup_ref(m).is_none() {
                    lines.push(format!(
                        "Warning: {m} has no price, so runs refuse it; add it to {}",
                        fusor_dir.join("prices.json").display()
                    ));
                }
            }
        }
        Err(e) => lines.push(format!("Prices: {e}")),
    }
    lines.extend(NOT_AVAILABLE.map(str::to_owned));
    lines
}

fn show_prices(
    prices: &Result<PriceTable, String>,
    lead: &ModelRef,
    sidekick: Option<&ModelRef>,
    fusor_dir: &Path,
) {
    for line in price_lines(prices, lead, sidekick, fusor_dir) {
        println!("{line}");
    }
}

fn not_checked(role: &str, model: &ModelRef) -> String {
    format!(
        "Your saved {role} was not checked, because {} could not be reached.",
        display_name(model.provider)
    )
}

/// A model saved in the person's own settings, and what setup makes of it.
struct Saved {
    role: &'static str,
    /// The text in the file: a full reference or an alias.
    stored: String,
    state: State,
}

enum State {
    /// Turning delegation off is an explicit choice, including on a later setup.
    Solo,
    /// Kept. `unchecked` when its provider could not be reached, so its key is unknown.
    Runs { model: ModelRef, unchecked: bool },
    Cannot {
        why: String,
        /// The model, when the name could be read as one.
        model: Option<ModelRef>,
        place: Place,
        /// The variable for the key it lacks, when that is the reason.
        key: Option<&'static str>,
    },
}

/// Where a saved model that cannot run would have sent code.
enum Place {
    At(Destination),
    /// `default`: a launch runs the recommended model for it, so writing that one
    /// changes nothing.
    AsRecommended,
    /// The name could not be read as a model.
    Unknown,
}

impl Place {
    fn moves_to(&self, new: &ModelRef) -> bool {
        match self {
            Self::At(place) => *place != Destination::of(new),
            Self::AsRecommended => false,
            Self::Unknown => true,
        }
    }
}

impl Saved {
    fn kept(&self) -> bool {
        matches!(self.state, State::Runs { .. } | State::Solo)
    }

    /// The model as it is stored, with what that names today where the two differ.
    fn shown(&self) -> String {
        match &self.state {
            State::Runs { model, .. } if model.to_string() != self.stored => {
                format!("{} ({model})", self.stored)
            }
            _ => self.stored.clone(),
        }
    }
}

fn saved_roles(
    settings: &MergedSettings,
    models: &ModelChoices<'_>,
    providers: &BTreeMap<ProviderId, KeyStatus>,
    prices: &Result<PriceTable, String>,
    refused_alias: &dyn Fn(&str) -> Option<String>,
) -> [Option<Saved>; 2] {
    // Only a model saved in the person's own Fusor settings counts as saved.
    let saved = |role: &'static str, choice: Option<Setting<'_, &str>>| {
        let setting = choice?;
        let stored = setting.value.to_owned();
        let state = if role == "sidekick" && stored == "none" {
            State::Solo
        } else if let Some(why) = refused_alias(&stored) {
            let why = format!("Fusor {}", why.trim_end_matches('.'));
            State::Cannot {
                why,
                model: None,
                place: Place::Unknown,
                key: None,
            }
        } else {
            judge(setting, models, providers, prices)
        };
        Some(Saved {
            role,
            stored,
            state,
        })
    };
    [
        saved("lead", settings.personal_lead_choice()),
        saved("sidekick", settings.personal_sidekick_choice()),
    ]
}

/// Keep each working role as stored, including an explicit solo choice.
/// Only missing or broken roles can use a suggestion.
fn initial_choice(saved: Option<&Saved>, suggested: Option<&ModelRef>) -> (Option<ModelRef>, bool) {
    match saved.map(|s| &s.state) {
        Some(State::Runs { model, .. }) => (Some(model.clone()), false),
        Some(State::Solo) => (None, false),
        Some(State::Cannot { .. }) | None => (suggested.cloned(), true),
    }
}

/// Whether a saved model can run, as the launch judges it: a provider in this build, a
/// price row and a working key. A price table that could not be read says nothing about
/// the model, and neither does a key whose check got no answer.
fn judge(
    setting: Setting<'_, &str>,
    models: &ModelChoices<'_>,
    keys: &BTreeMap<ProviderId, KeyStatus>,
    prices: &Result<PriceTable, String>,
) -> State {
    let unnamed = |why, place| State::Cannot {
        why,
        model: None,
        place,
        key: None,
    };
    if matches!(setting.value, "default" | "opusplan") {
        return unnamed("it names no one model".into(), Place::AsRecommended);
    }
    let source = ModelSource::File(setting.scope, setting.file.into());
    let model = match models.resolve(AgentRole::Lead, Some(setting.value), source) {
        Ok(choice) => choice.model.expect("a named lead has a model").model,
        Err(e) => return unnamed(e.to_string(), Place::Unknown),
    };
    let cannot = |why: String, key| State::Cannot {
        why,
        model: Some(model.clone()),
        place: Place::At(Destination::of(&model)),
        key,
    };
    if built(&model).is_err() {
        return cannot("its provider is not in this build".into(), None);
    }
    if prices
        .as_ref()
        .is_ok_and(|p| p.lookup_ref(&model).is_none())
    {
        let why = "it has no price row, so Fusor cannot price its turns";
        return cannot(why.into(), None);
    }
    match keys.get(&model.provider) {
        // Review includes the selected plan in available providers and
        // checks its exact model list before confirming the pair.
        _ if models.available.contains(&model.provider) => State::Runs {
            model,
            unchecked: false,
        },
        Some(KeyStatus::Unreachable) => State::Runs {
            model,
            unchecked: true,
        },
        _ => cannot(
            format!("no working {} key was found", display_name(model.provider)),
            Some(key_var(model.provider).0),
        ),
    }
}

/// One visible yes or no, read as a line. Anything but `y` or `yes` is No, as is the end
/// of the input. On a terminal, what was typed before the question is discarded, and typing
/// is hidden again once it is answered.
fn confirm(question: &str, terminal: Option<&Prechat>) -> bool {
    if let Some(terminal) = terminal {
        terminal.discard_typing();
        terminal.show_typing();
    }
    let mut line = String::new();
    let mut ask = || {
        eprint!("{question}");
        let _ = io::stderr().flush();
        io::stdin().lock().read_line(&mut line).is_ok()
    };
    let read = match terminal {
        Some(terminal) => terminal.with_default_signals(ask),
        None => ask(),
    };
    if let Some(terminal) = terminal
        && let Err(e) = terminal.hide_typing()
    {
        eprintln!("fusor: cannot hide key input: {e}");
        return false;
    }
    read && matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_destinations_line_names_the_access() {
        use crate::access::{Access, Snapshot, select, tests::signed_in};

        let lead = ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".into(),
        };
        let direct = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6-luna".into(),
        };
        let show = |choice, snapshot| {
            projected_destinations(&lead, Some(&direct), || {
                Ok(select(choice, Default::default(), Ok(snapshot), true).unwrap())
            })
        };
        for (choice, snapshot, suffix) in [
            (None, Snapshot::missing(), ""),
            (None, signed_in(), ", ChatGPT plan"),
            (Some(Access::ApiKey), signed_in(), ", API key"),
        ] {
            assert_eq!(
                show(choice, snapshot).unwrap(),
                format!("anthropic (lead claude-opus-5-5), openai (sidekick gpt-6-luna{suffix})")
            );
        }
        let mut blocked = signed_in();
        blocked.plan_usage = false;
        assert_eq!(
            show(None, blocked).unwrap_err(),
            crate::access::stop_text(crate::access::Stop::NoUsage, true)
        );
        assert!(projected_destinations(&lead, None, || unreachable!()).is_ok());
    }

    #[derive(Default)]
    struct Script {
        answers: std::collections::VecDeque<&'static str>,
        prompts: Vec<String>,
        checked: BTreeMap<ProviderId, String>,
    }

    impl KeyIo for Script {
        fn ask(&mut self, prompt: &str) -> Option<String> {
            self.prompts.push(prompt.to_owned());
            self.answers
                .pop_front()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        }

        fn check(&mut self, p: ProviderId, key: &str) -> KeyCheck {
            self.checked.insert(p, key.to_owned());
            match key {
                "test-refused" => Err(("auth".into(), Some(ErrorClass::Auth))),
                "test-unreachable" => Err(("dropped".into(), Some(ErrorClass::Dropped))),
                _ => Ok(None),
            }
        }
    }

    #[test]
    fn the_key_step_asks_in_setups_order_and_stores_only_typed_keys() {
        let dir = tempfile::tempdir().unwrap();
        let mut io = Script {
            answers: ["sk-ant-test-key", "", "test-refused"].into(),
            ..Script::default()
        };
        let stored = Keys::default();
        let result = key_step(
            &mut io,
            (&BTreeMap::new(), &stored),
            KeyStep::All,
            dir.path(),
            false,
            false,
            false,
        );
        assert_eq!(
            io.prompts,
            [
                "Anthropic API key (Enter to skip): ",
                "OpenAI API key (Enter to skip): ",
                "OpenRouter API key (Enter to skip): ",
            ]
        );
        assert!(matches!(
            result.providers[&ProviderId::Anthropic],
            KeyStatus::Usable(None)
        ));
        assert_eq!(result.providers[&ProviderId::OpenAi], KeyStatus::NotGiven);
        assert_eq!(
            result.providers[&ProviderId::OpenRouter],
            KeyStatus::Refused(Source::Typed)
        );
        let saved = credentials::load(dir.path()).unwrap();
        assert_eq!(saved.0.len(), 1);
        assert_eq!(
            saved.0[&ProviderId::Anthropic],
            io.checked[&ProviderId::Anthropic]
        );

        let env = BTreeMap::from([("OPENAI_API_KEY".into(), "openai-test-key".into())]);
        let mut io = Script {
            answers: ["test-unreachable"].into(),
            ..Script::default()
        };
        let result = key_step(
            &mut io,
            (&env, &saved),
            KeyStep::All,
            dir.path(),
            false,
            false,
            false,
        );
        assert_eq!(io.prompts, ["OpenRouter API key (Enter to skip): "]);
        assert_eq!(io.checked[&ProviderId::OpenAi], "openai-test-key");
        assert_eq!(
            result.providers[&ProviderId::OpenRouter],
            KeyStatus::Unreachable
        );
        assert_eq!(credentials::load(dir.path()).unwrap().0, saved.0);

        let env = BTreeMap::from([("OPENAI_API_KEY".into(), "test-refused".into())]);
        let result = key_step(
            &mut io,
            (&env, &saved),
            KeyStep::All,
            dir.path(),
            true,
            false,
            false,
        );
        assert_eq!(
            result.providers[&ProviderId::OpenAi],
            KeyStatus::Refused(Source::Env("OPENAI_API_KEY"))
        );
    }

    #[test]
    fn the_key_step_for_one_provider_asks_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut io = Script {
            answers: ["openai-test-key"].into(),
            ..Script::default()
        };
        let result = key_step(
            &mut io,
            (&BTreeMap::new(), &Keys::default()),
            KeyStep::One(ProviderId::OpenAi),
            dir.path(),
            false,
            false,
            false,
        );
        assert_eq!(io.prompts, ["OpenAI API key (Enter to skip): "]);
        assert_eq!(result.providers.len(), 1);
        assert_eq!(
            io.checked,
            BTreeMap::from([(ProviderId::OpenAi, "openai-test-key".into())])
        );
        assert_eq!(credentials::load(dir.path()).unwrap().0, io.checked);
    }
}
