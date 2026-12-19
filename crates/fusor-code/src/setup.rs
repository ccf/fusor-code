//! `fusor setup`: finds the provider keys in the environment and the credentials file, asks
//! for each missing one with hidden input, tests every key against its provider's free model
//! list, picks the default pairing (Ruling P10) and writes it to `~/.fusor/settings.json`,
//! then says where code will go, what the prices date from, and what this release cannot do
//! yet. It stores only keys typed in, never the environment's (Ruling P8).

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, DirBuilder};
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;

use fusor_config::{MergedSettings, TrustState, load_settings};
use fusor_protocol::{ErrorClass, ModelRef, ProviderId};
use fusor_provider::Destination;
use fusor_provider::models::{Chosen, choose_ref, retired_replacement};
use fusor_provider::pairing::default_pairing;
use fusor_provider::pricing::PriceTable;
use secrecy::SecretString;

use crate::credentials::{self, CredentialsError, Keys};
use crate::defaults::{NotSaved, write_models};
use crate::headless::{built, destinations, key_var};
use crate::launch::build_provider;
use crate::{Launch, access, exit, output, stats};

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
/// the end of input, skips it.
fn ask(prompt: &str) -> Option<String> {
    let line = if io::stdin().is_terminal() {
        rpassword::prompt_password(prompt).ok()?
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
    read_at_launch(|| rpassword::prompt_password(prompt))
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
    /// Setup drives its own single-thread runtime. At launch the chat runtime
    /// is already running and Prechat owns the terminal with echo off.
    pub setup_runtime: Option<&'a tokio::runtime::Runtime>,
    pub settings: &'a MergedSettings,
    /// Set by a launch's prompt only.
    pub stopped: Option<u8>,
}

impl KeyIo for SetupIo<'_> {
    fn ask(&mut self, prompt: &str) -> Option<String> {
        if self.setup_runtime.is_some() {
            return ask(prompt);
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
    let mut outcome = KeyOutcome::default();
    let mut to_store = Keys::default();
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
                to_store.0.insert(p, key);
            }
        }
    }
    if !to_store.0.is_empty() {
        // A first launch can reach this point before the session store exists.
        if again
            && let Err(e) = DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(fusor_dir)
        {
            eprintln!("fusor: {}: {e}", fusor_dir.display());
            outcome.save_failed = true;
            return outcome;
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
                outcome.save_failed = true;
            }
        }
    }
    outcome
}

/// Setup tests keys, but a direct role may use the plan at the next launch.
/// Project that choice once, without opening a client or fetching the list.
fn projected_destinations(
    lead: &ModelRef,
    sidekick: &ModelRef,
    select: impl FnOnce() -> Result<access::Selection, String>,
) -> Result<String, String> {
    let label = if [lead, sidekick]
        .iter()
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
    Ok(destinations(lead, Some(sidekick), label))
}

pub fn run(non_interactive: bool) -> u8 {
    let launch = match Launch::here() {
        Ok(l) => l,
        Err(code) => return code,
    };
    let paths = &launch.paths;
    let fusor_dir = &paths.fusor_dir;
    if let Err(e) = DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(fusor_dir)
    {
        eprintln!("fusor: {}: {e}", fusor_dir.display());
        return exit::FAILED;
    }
    // Only `~/.fusor/settings.json`'s endpoints count, so no repo config is read.
    let (settings, _) = load_settings(paths, &launch.fs, TrustState::Untrusted, None);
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

    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("fusor: cannot start the async runtime: {e}");
            return exit::FAILED;
        }
    };
    println!("Keys:");
    let outcome = key_step(
        &mut SetupIo {
            setup_runtime: Some(&rt),
            settings: &settings,
            stopped: None,
        },
        (&launch.env, &stored),
        KeyStep::All,
        fusor_dir,
        non_interactive,
        broken,
        false,
    );
    if outcome.save_failed {
        return exit::FAILED;
    }
    let available: BTreeSet<ProviderId> = outcome
        .providers
        .iter()
        .filter_map(|(&p, status)| matches!(status, KeyStatus::Usable(_)).then_some(p))
        .collect();

    let file = fusor_dir.join("settings.json");
    let prices = stats::prices(fusor_dir);
    let lookup = |var: &str| {
        settings
            .user_env(var)
            .or_else(|| launch.env.get(var).cloned())
    };
    // Only a model saved in the person's own Fusor settings counts as saved.
    let saved = |role: &'static str, stored: Option<String>| {
        let own = settings
            .sources
            .get(&format!("/{role}/model"))
            .is_some_and(|(_, path)| *path == file);
        let stored = stored.filter(|_| own)?;
        let state = judge(&stored, &lookup, &outcome.providers, &prices);
        Some(Saved {
            role,
            stored,
            state,
        })
    };
    let roles = [
        saved("lead", settings.lead_model()),
        saved("sidekick", settings.sidekick_model()),
    ];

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
    let not_saved = || {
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
        return not_saved();
    }

    // The recommended pair fills a role that is not saved, and stands in for a saved
    // model that cannot run.
    let recommended = if roles
        .iter()
        .all(|r| matches!(r, Some(s) if matches!(s.state, State::Runs { .. })))
    {
        None
    } else {
        match default_pairing(&available) {
            Ok(p) => Some(p),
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
        recommended.as_ref().map(|p| match role {
            "lead" => &p.lead,
            _ => &p.sidekick,
        })
    };
    // Check the models setup is about to save are offered.
    for (i, role) in ["lead", "sidekick"].into_iter().enumerate() {
        let kept = matches!(&roles[i], Some(s) if matches!(s.state, State::Runs { .. }));
        if !kept && let Some(new) = new_for(role) {
            missing |= !offered(new);
        }
    }
    if missing {
        return not_saved();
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
    let resolve = |i: usize, role: &str| match &roles[i] {
        Some(Saved {
            state: State::Runs { model, .. },
            ..
        }) => (model.clone(), false),
        _ => (
            new_for(role).expect("a role not kept has one").clone(),
            true,
        ),
    };
    let (lead, write_lead) = resolve(0, "lead");
    let (sidekick, write_sidekick) = resolve(1, "sidekick");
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
    let where_to = match projected_destinations(&lead, &sidekick, project) {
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
            confirm(&format!(
                "Replace {}? Code would then go to: {where_to}. [y/N] ",
                changes.join(" and ")
            ))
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

    let kept: Vec<&Saved> = roles
        .iter()
        .flatten()
        .filter(|s| matches!(s.state, State::Runs { .. }))
        .collect();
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
                State::Runs { .. } => {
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
            println!(
                "Your saved {} was not checked, because {} could not be reached.",
                saved.role,
                display_name(model.provider)
            );
        }
    }
    // Only a role setup changes is written. A kept one stays as it is stored.
    let wrote = match (write_lead, write_sidekick) {
        (true, true) => "lead.model and sidekick.model",
        (true, false) => "lead.model",
        (false, true) => "sidekick.model",
        (false, false) => "",
    };
    if !wrote.is_empty() {
        let written = write_models(
            fusor_dir,
            write_lead.then_some(&lead),
            write_sidekick.then_some(&sidekick),
        );
        if let Err(e) = written {
            match e {
                NotSaved::NotAnObject(file) => println!(
                    "Could not save the pairing: {} is not a JSON object; fix it and run fusor setup again",
                    file.display()
                ),
                NotSaved::KeyNotAnObject(file, key) => println!(
                    "Could not save the pairing: {key} in {} is not an object; fix or remove it \
                     and run fusor setup again",
                    file.display()
                ),
                NotSaved::Io(file, error) => {
                    println!("Could not save the pairing: {}: {error}", file.display())
                }
            }
            return exit::FAILED;
        }
        // Say what was chosen. The label describes the recommended pair as a whole.
        let label = recommended
            .and_then(|p| p.label)
            .filter(|_| write_lead && write_sidekick)
            .map(|l| format!(" ({l})"))
            .unwrap_or_default();
        println!("Pairing: lead {lead}, sidekick {sidekick}{label}");
    }

    // Say where code goes.
    println!("Code goes to: {where_to}");
    match prices {
        Ok(prices) => {
            println!("Prices: {}", stats::prices_as_of(&prices));
            for m in [&lead, &sidekick] {
                if prices.lookup_ref(m).is_none() {
                    println!(
                        "Warning: {m} has no price, so runs refuse it; add it to {}",
                        fusor_dir.join("prices.json").display()
                    );
                }
            }
        }
        Err(e) => println!("Prices: {e}"),
    }
    for line in NOT_AVAILABLE {
        println!("{line}");
    }
    if !wrote.is_empty() {
        println!("Saved {wrote} to {}", file.display());
    }
    exit::OK
}

/// A model saved in the person's own settings, and what setup makes of it.
struct Saved {
    role: &'static str,
    /// The text in the file: a full reference or an alias.
    stored: String,
    state: State,
}

enum State {
    /// Kept. `unchecked` when its provider could not be reached, so its key is unknown.
    Runs { model: ModelRef, unchecked: bool },
    Cannot {
        why: String,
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

/// Whether a saved model can run, as the launch judges it: a provider in this build, a
/// price row and a working key. A price table that could not be read says nothing about
/// the model, and neither does a key whose check got no answer.
fn judge(
    stored: &str,
    lookup: &dyn Fn(&str) -> Option<String>,
    keys: &BTreeMap<ProviderId, KeyStatus>,
    prices: &Result<PriceTable, String>,
) -> State {
    let cannot = |why: String, place, key| State::Cannot { why, place, key };
    let model = match choose_ref(stored, lookup) {
        Ok(Chosen::Model { model, .. }) => model,
        Ok(Chosen::Default | Chosen::OpusPlan) => {
            return cannot("it names no one model".into(), Place::AsRecommended, None);
        }
        Err(e) => return cannot(e.to_string(), Place::Unknown, None),
    };
    let place = Place::At(Destination::of(&model));
    if built(&model).is_err() {
        return cannot("its provider is not in this build".into(), place, None);
    }
    if prices
        .as_ref()
        .is_ok_and(|p| p.lookup_ref(&model).is_none())
    {
        let why = "it has no price row, so Fusor cannot price its turns";
        return cannot(why.into(), place, None);
    }
    match keys.get(&model.provider) {
        Some(KeyStatus::Usable(_)) => State::Runs {
            model,
            unchecked: false,
        },
        Some(KeyStatus::Unreachable) => State::Runs {
            model,
            unchecked: true,
        },
        _ => cannot(
            format!("no working {} key was found", display_name(model.provider)),
            place,
            Some(key_var(model.provider).0),
        ),
    }
}

/// One visible yes or no, read as a line. Anything but `y` or `yes` is No, as is the end
/// of the input.
fn confirm(question: &str) -> bool {
    eprint!("{question}");
    let _ = io::stderr().flush();
    let mut line = String::new();
    if io::stdin().lock().read_line(&mut line).is_err() {
        return false;
    }
    matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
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
            projected_destinations(&lead, &direct, || {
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
        assert!(projected_destinations(&lead, &lead, || unreachable!()).is_ok());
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
