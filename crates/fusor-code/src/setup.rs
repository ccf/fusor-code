//! `fusor setup`: finds the provider keys in the environment and the credentials file, asks
//! for each missing one with hidden input, tests every key against its provider's free model
//! list, picks the default pairing (Ruling P10) and writes it to `~/.fusor/settings.json`,
//! then says where code will go, what the prices date from, and what this release cannot do
//! yet. It stores only keys typed in, never the environment's (Ruling P8).

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder};
use std::io::{self, BufRead, IsTerminal, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

use fusor_config::{MergedSettings, TrustState, load_settings};
use fusor_protocol::{ErrorClass, ModelRef, ProviderId};
use fusor_provider::models::retired_replacement;
use fusor_provider::pairing::default_pairing;
use secrecy::SecretString;
use serde_json::{Map, Value, json};

use crate::credentials::{self, CredentialsError, Keys};
use crate::headless::{destinations, key_var};
use crate::launch::build_provider;
use crate::{Launch, exit, output, stats};

/// The providers setup asks about, in order.
const PROVIDERS: [ProviderId; 3] = [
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

/// Finds or asks for each provider's key and tests it. `only` limits this to one provider.
/// Only typed keys that pass are stored. At launch, `again` lets the person
/// correct a refused key without starting over.
pub(crate) fn key_step(
    io: &mut dyn KeyIo,
    (env, stored): (&BTreeMap<String, String>, &Keys),
    only: Option<ProviderId>,
    fusor_dir: &Path,
    non_interactive: bool,
    broken: bool,
    again: bool,
) -> KeyOutcome {
    let mut outcome = KeyOutcome::default();
    let mut to_store = Keys::default();
    for p in PROVIDERS
        .into_iter()
        .filter(|&p| only.is_none_or(|id| p == id))
    {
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
            let count = list
                .as_ref()
                .map(|l| format!(", {} models", l.len()))
                .unwrap_or_default();
            println!("  {p}: ok, key {}{count}", source.describe());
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
        match saved {
            Ok(()) => println!(
                "Saved {} key(s) to {} (readable only by you)",
                to_store.0.len(),
                credentials::path(fusor_dir).display()
            ),
            Err(e) => {
                println!("Could not save the keys: {e}");
                outcome.save_failed = true;
            }
        }
    }
    outcome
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
        None,
        fusor_dir,
        non_interactive,
        broken,
        false,
    );
    if outcome.save_failed {
        return exit::FAILED;
    }
    let available = outcome
        .providers
        .iter()
        .filter_map(|(&p, status)| matches!(status, KeyStatus::Usable(_)).then_some(p))
        .collect();

    // Pick the pairing and check both models are offered.
    let pairing = match default_pairing(&available) {
        Ok(p) => p,
        Err(e) => {
            // The message's last way out is this command.
            let e = e.to_string();
            println!(
                "No pairing: {}",
                e.trim_end_matches(", or run `fusor setup`")
            );
            return exit::FAILED;
        }
    };
    let mut missing = false;
    for m in [&pairing.lead, &pairing.sidekick] {
        let Some(KeyStatus::Usable(Some(list))) = outcome.providers.get(&m.provider) else {
            continue;
        };
        if list.contains(&m.model) {
            continue;
        }
        missing = true;
        match retired_replacement(&m.model, list) {
            Some(new) => println!("model {} is retired; try {new}", m.model),
            None => println!(
                "model {} is not offered to this {} key; pick another with --model or \
                 --sidekick-model",
                m.model, m.provider
            ),
        }
    }
    if missing {
        println!(
            "The pairing was not saved; set lead.model and sidekick.model in {} instead.",
            fusor_dir.join("settings.json").display()
        );
        return exit::FAILED;
    }
    if let Err(e) = write_pairing(fusor_dir, &pairing.lead, &pairing.sidekick) {
        println!("Could not save the pairing: {e}");
        return exit::FAILED;
    }

    // Say what was chosen and where code goes.
    let label = pairing.label.map(|l| format!(" ({l})")).unwrap_or_default();
    println!(
        "Pairing: lead {}, sidekick {}{label}",
        pairing.lead, pairing.sidekick
    );
    println!(
        "Code goes to: {}",
        destinations(&pairing.lead, Some(&pairing.sidekick))
    );
    match stats::prices(fusor_dir) {
        Ok(prices) => {
            println!("Prices: {}", stats::prices_as_of(&prices));
            for m in [&pairing.lead, &pairing.sidekick] {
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
    println!(
        "Saved lead.model and sidekick.model to {}",
        fusor_dir.join("settings.json").display()
    );
    exit::OK
}

/// Sets `lead.model` and `sidekick.model` in `fusor_dir`'s `settings.json`, keeping its other
/// keys. A file that is not a JSON object is left alone.
fn write_pairing(fusor_dir: &Path, lead: &ModelRef, sidekick: &ModelRef) -> Result<(), String> {
    let file = fusor_dir.join("settings.json");
    // A settings file that is a link to a shared one is written through the link: the
    // rename below replaces the file the link names, never the link.
    let file = fs::canonicalize(&file).unwrap_or(file);
    let mut doc = match fs::read_to_string(&file) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(m)) => m,
            _ => {
                return Err(format!(
                    "{} is not a JSON object; fix it and run fusor setup again",
                    file.display()
                ));
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    for (key, model) in [("lead", lead), ("sidekick", sidekick)] {
        let entry = doc.entry(key).or_insert_with(|| json!({}));
        if !entry.is_object() {
            *entry = json!({});
        }
        entry["model"] = json!(model.to_string());
    }
    let text = serde_json::to_string_pretty(&Value::Object(doc)).expect("a map serializes");
    // Written whole and renamed into place, keeping the old file's mode, so a full disk or
    // an interruption cannot lose the settings already there.
    let mode = fs::metadata(&file).map_or(0o644, |m| m.permissions().mode() & 0o777);
    credentials::write_whole(&file, format!("{text}\n").as_bytes(), mode)
        .map_err(|e| format!("{}: {e}", file.display()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use super::*;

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
            None,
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
            None,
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
            None,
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
            Some(ProviderId::OpenAi),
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

    #[test]
    fn write_pairing_writes_through_a_link_and_keeps_it() {
        let dir = tempfile::TempDir::new().unwrap();
        let shared = dir.path().join("shared.json");
        fs::write(&shared, r#"{"output": {"capChars": 1234}}"#).unwrap();
        let home = dir.path().join("fusor");
        fs::create_dir(&home).unwrap();
        std::os::unix::fs::symlink(&shared, home.join("settings.json")).unwrap();
        let lead = ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".to_owned(),
        };
        let sidekick = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6-luna".to_owned(),
        };
        write_pairing(&home, &lead, &sidekick).unwrap();
        assert!(
            fs::symlink_metadata(home.join("settings.json"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let text = fs::read_to_string(&shared).unwrap();
        assert!(text.contains("anthropic:claude-opus-5-5"), "{text}");
        assert!(text.contains("capChars"), "{text}");
    }

    #[test]
    fn write_pairing_replaces_the_settings_file_whole() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = dir.path().join("settings.json");
        fs::write(&file, r#"{"output": {"capChars": 1234}}"#).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        let before = fs::metadata(&file).unwrap().ino();
        let lead = ModelRef {
            provider: ProviderId::Anthropic,
            model: "claude-opus-5-5".to_owned(),
        };
        let sidekick = ModelRef {
            provider: ProviderId::OpenAi,
            model: "gpt-6-luna".to_owned(),
        };
        write_pairing(dir.path(), &lead, &sidekick).unwrap();
        // A new file was renamed into place, so a failed write could not have truncated
        // the old one; it keeps the old file's mode and other keys.
        let meta = fs::metadata(&file).unwrap();
        assert_ne!(meta.ino(), before);
        assert_eq!(meta.permissions().mode() & 0o777, 0o640);
        let doc: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(doc["output"]["capChars"], 1234);
        assert_eq!(doc["lead"]["model"], "anthropic:claude-opus-5-5");
        // No temporary file is left behind.
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().collect();
        assert_eq!(names.len(), 1);
    }
}
