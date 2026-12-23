//! Model defaults shared by setup and interactive launch.

use std::collections::BTreeSet;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use fusor_config::{ReadFs, Scope, StdFs};
use fusor_protocol::{AgentRole, Effort, ModelRef, ProviderId};
use fusor_provider::Destination;
use fusor_provider::pairing::{Pairing, pairings, suggest};
use fusor_provider::pricing::PriceTable;
use fusor_tui::ask::{Answer, Question, Row};
use fusor_tui::{model_name, sent_to, shown_safely};
use serde_json::{Value, json};

use crate::headless::{ModelChoices, ModelSource, Models, Skipped};
use crate::launch_plan::{
    Interactive, Prompts, list_rates, plan_lacks_luna, plan_note, shown_path,
};
use crate::{credentials, exit};

#[derive(Debug)]
pub(crate) enum NotSaved {
    NotAnObject(PathBuf),
    /// `lead`, `sidekick` or `critic` is in the file and is not an object.
    KeyNotAnObject(PathBuf, &'static str),
    Io(PathBuf, io::Error),
}

/// Merge into the file as it stands at the answer, never the launch's settings.
pub(crate) fn write_pairing(
    fusor_dir: &Path,
    lead: &ModelRef,
    sidekick: &ModelRef,
) -> Result<(), NotSaved> {
    write_personal(
        fusor_dir,
        &Personal {
            lead: Some(lead),
            sidekick: Some(&sidekick.to_string()),
            ..Personal::default()
        },
    )
}

/// The choices to save. The file keeps what it says about each one left `None`.
#[derive(Default)]
pub(crate) struct Personal<'a> {
    pub lead: Option<&'a ModelRef>,
    /// A full reference, or a deliberate `none`.
    pub sidekick: Option<&'a str>,
    /// A full reference, or a deliberate `auto` or `none`.
    pub critic: Option<&'a str>,
    /// The effort asked of both the lead and the sidekick.
    pub pair_effort: Option<Effort>,
}

/// The one writer of the file.
pub(crate) fn write_personal(fusor_dir: &Path, choices: &Personal<'_>) -> Result<(), NotSaved> {
    let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".claude")
        });
    SettingsLock::acquire(fusor_dir)?.update_settings(&claude_dir, |doc, file| {
        for (key, model) in [
            ("lead", choices.lead.map(ToString::to_string)),
            ("sidekick", choices.sidekick.map(str::to_owned)),
            ("critic", choices.critic.map(str::to_owned)),
        ] {
            let Some(model) = model else { continue };
            let entry = doc.entry(key).or_insert_with(|| json!({}));
            // Something else under that name is the person's own text. It is not replaced.
            if !entry.is_object() {
                return Err(NotSaved::KeyNotAnObject(file.to_owned(), key));
            }
            entry["model"] = json!(model);
        }
        if let Some(effort) = choices.pair_effort {
            doc.insert("pairEffort".into(), json!(effort));
        }
        Ok(())
    })
}

/// What [`write_personal`] would change, read without the lock.
pub(crate) fn preview_models(
    fusor_dir: &Path,
    models: [(&'static str, Option<String>); 3],
    pair_effort: Option<Effort>,
) -> Result<Vec<String>, NotSaved> {
    let file = fusor_dir.join("settings.json");
    let doc = match fs::read(&file) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(Value::Object(doc)) => doc,
            _ => return Err(NotSaved::NotAnObject(file)),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Default::default(),
        Err(e) => return Err(NotSaved::Io(file, e)),
    };
    let line = |key: &str, old: Option<&Value>, new: Value| match old {
        Some(old) if *old == new => format!("{key}: {new} (unchanged)"),
        Some(old) => format!("{key}: {old} -> {new}"),
        None => format!("{key}: {new}"),
    };
    let mut lines = Vec::new();
    for (key, model) in models {
        let Some(model) = model else { continue };
        if doc.get(key).is_some_and(|v| !v.is_object()) {
            return Err(NotSaved::KeyNotAnObject(file, key));
        }
        let old = doc.get(key).and_then(|v| v.get("model"));
        lines.push(line(&format!("{key}.model"), old, json!(model)));
    }
    if let Some(effort) = pair_effort {
        lines.push(line("pairEffort", doc.get("pairEffort"), json!(effort)));
    }
    Ok(lines)
}

/// Lock the stable directory, since both JSON files are replaced by rename.
/// Opening a fresh descriptor makes writers in this process serialize too.
/// Never hold the lock while asking a question or checking a provider.
pub(crate) struct SettingsLock<'a> {
    dir: &'a Path,
    _lock: fs::File,
    pub reader: StdFs,
}

impl<'a> SettingsLock<'a> {
    pub fn acquire(dir: &'a Path) -> Result<Self, NotSaved> {
        let failed = |e| NotSaved::Io(dir.into(), e);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(failed)?;
        let lock = fs::File::open(dir).map_err(failed)?;
        fusor_config::lock_settings_exclusive(&lock, dir).map_err(failed)?;
        let env = ["CODEX_HOME", "CLAUDE_CONFIG_DIR", "HOME"]
            .into_iter()
            .filter_map(|k| Some((k.to_owned(), std::env::var(k).ok()?)))
            .collect();
        Ok(Self {
            dir,
            _lock: lock,
            reader: StdFs::new(&env),
        })
    }

    pub fn update_settings(
        &self,
        claude_dir: &Path,
        edit: impl FnOnce(&mut serde_json::Map<String, Value>, &Path) -> Result<(), NotSaved>,
    ) -> Result<(), NotSaved> {
        let path = self.dir.join("settings.json");
        // The rename for a linked file replaces its target. The guard below
        // excludes Claude files. A link that names nothing resolves to
        // itself, so the new file takes its place.
        let file = fs::canonicalize(&path).unwrap_or(path);
        let failed = |e| NotSaved::Io(file.clone(), e);
        if is_claude_path(&file, claude_dir) {
            return Err(failed(io::Error::other(
                "refusing to write to Claude Code's files",
            )));
        }
        let (mut doc, mode) = match self.reader.read(&file) {
            Ok(bytes) => {
                let Ok(Value::Object(doc)) = serde_json::from_slice(&bytes) else {
                    return Err(NotSaved::NotAnObject(file));
                };
                (
                    doc,
                    fs::metadata(&file).map_err(failed)?.permissions().mode() & 0o777,
                )
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (Default::default(), 0o600),
            Err(e) => return Err(failed(e)),
        };
        let previous = doc.clone();
        edit(&mut doc, &file)?;
        if previous == doc {
            return Ok(());
        }
        let mut bytes = serde_json::to_vec_pretty(&doc).expect("a map serializes");
        bytes.push(b'\n');
        if mode == 0o600 {
            return credentials::write_whole(&file, &bytes, mode).map_err(failed);
        }
        // write_whole creates with the process umask. Restore an existing file's
        // other permissions before the final rename, so even a failed chmod
        // leaves the original intact. Both names are beside the resolved target.
        let id = getrandom::u64().map_err(|e| failed(io::Error::other(e.to_string())))?;
        let staged = file.with_file_name(format!(".settings-{id:016x}"));
        credentials::write_whole(&staged, &bytes, 0o600).map_err(failed)?;
        fs::set_permissions(&staged, fs::Permissions::from_mode(mode))
            .and_then(|()| fs::rename(&staged, &file))
            .inspect_err(|_| {
                let _ = fs::remove_file(&staged);
            })
            .map_err(failed)
    }
}

pub(crate) fn is_claude_path(file: &Path, claude_dir: &Path) -> bool {
    let parent = file.parent().unwrap_or(file);
    let resolved = fs::canonicalize(parent).unwrap_or_else(|_| parent.into());
    resolved
        .components()
        .any(|c| c.as_os_str().eq_ignore_ascii_case(".claude"))
        || resolved.starts_with(fs::canonicalize(claude_dir).unwrap_or_else(|_| claude_dir.into()))
        || fs::canonicalize(claude_dir.join("settings.json")).is_ok_and(|p| p == file)
}

/// Everything needed for a choice, including the warning, comes from this row.
struct Offer {
    pair: Pairing,
    label: String,
    warning: Option<String>,
}

fn places(lead: &ModelRef, sidekick: &ModelRef) -> Vec<Destination> {
    let mut places = vec![Destination::of(lead)];
    let other = Destination::of(sidekick);
    if other != places[0] {
        places.push(other);
    }
    places
}

fn names(places: &[Destination]) -> String {
    places.iter().map(sent_to).collect::<Vec<_>>().join(", ")
}

fn offers(
    selection: &crate::access::Selection,
    available: &BTreeSet<ProviderId>,
    prices: &PriceTable,
    lead: &ModelRef,
    sidekick: Option<ModelRef>,
    // The sidekick in the person's own Fusor settings.
    saved: Option<ModelRef>,
    // Whether `lead` runs this session. It does not when a folder's model leads: the
    // person's own pair keeps the mark, and no row says `in use`.
    in_use: bool,
) -> (Vec<Offer>, Option<usize>) {
    let mut pairs = pairings(available);
    let runnable = |m: &ModelRef| {
        available.contains(&m.provider)
            && prices.require_ref(m).is_ok()
            && selection.check_role("model", m).is_ok()
    };
    if selection.uses_plan(ProviderId::OpenAi) {
        pairs.retain(|pair| runnable(&pair.lead) && runnable(&pair.sidekick));
    }
    let sidekick = sidekick.filter(|m| runnable(lead) && runnable(m));
    // With no default pair, a lead that works alone was named or chosen that way.
    let no_default = pairings(available).is_empty();
    let lacks_luna = plan_lacks_luna(selection, available);
    let saved = saved.filter(|m| (no_default || lacks_luna) && runnable(m));
    let suggested = suggest(available, selection.plan_models(), prices)
        .filter(|_| sidekick.is_some() || !no_default)
        .and_then(|s| {
            Some(Pairing {
                // Only the sidekick is missing here, so keep the person's lead.
                lead: if lacks_luna && runnable(lead) {
                    lead.clone()
                } else {
                    s.lead
                },
                sidekick: saved.or(s.sidekick)?,
                label: None,
            })
        })
        .filter(|pair| pair.lead != pair.sidekick);
    let recommended = suggested.is_some();
    if let Some(first) = suggested {
        pairs.retain(|p| (&p.lead, &p.sidekick) != (&first.lead, &first.sidekick));
        pairs.insert(0, first);
    }
    let mut used = vec![Destination::of(lead)];
    let mut active = None;
    if let Some(sidekick) = sidekick {
        used = places(lead, &sidekick);
        let index = pairs
            .iter()
            .position(|p| p.lead == *lead && p.sidekick == sidekick);
        active = Some(index.unwrap_or_else(|| {
            pairs.push(Pairing {
                lead: lead.clone(),
                sidekick,
                label: None,
            });
            pairs.len() - 1
        }));
    }
    let mut rows = Vec::new();
    let mut marked = None;
    for (i, pair) in pairs.into_iter().enumerate() {
        let (Some(lead_rates), Some(sidekick_rates)) = (
            list_rates(prices, &pair.lead),
            list_rates(prices, &pair.sidekick),
        ) else {
            continue;
        };
        let title = format!(
            "{} ✦ {}",
            model_name(&pair.lead),
            model_name(&pair.sidekick)
        );
        let destinations = places(&pair.lead, &pair.sidekick);
        let mut label = format!(
            "{title:<21}    {lead_rates} ✦ {sidekick_rates}    {}",
            names(&destinations)
        );
        let first = i == 0 && recommended;
        if first {
            label.push_str("    recommended");
        }
        if Some(i) == active {
            marked = Some(rows.len());
            if in_use {
                label.push_str(if first { " · in use" } else { "    in use" });
            }
        }
        let new: Vec<_> = destinations
            .into_iter()
            .filter(|d| !used.contains(d))
            .collect();
        let warning = (!new.is_empty()).then(|| {
            shown_safely(&format!(
                "{title} sends code to {} as well as {}.",
                names(&new),
                names(&used)
            ))
        });
        rows.push(Offer {
            pair,
            label: shown_safely(&label),
            warning,
        });
    }
    (rows, marked)
}

fn row(label: &str) -> Row {
    Row {
        label: label.into(),
        detail: None,
        not_offered: None,
    }
}

fn defaults_question(
    offers: &[Offer],
    marked: Option<usize>,
    path: &str,
    note: Option<&str>,
) -> Question {
    let mut rows: Vec<_> = offers.iter().map(|r| row(&r.label)).collect();
    rows.push(row("Not now"));
    let mut text: Vec<_> = note.map(shown_safely).into_iter().collect();
    text.extend([
        "Pick the models new sessions start with. The lead plans and reviews; the".into(),
        "sidekick does the delegated work. Rates are list prices per million tokens,".into(),
        "input/output.".into(),
    ]);
    Question {
        text,
        footer: format!(
            "Enter saves the marked row to {path}. ↑ ↓ or 1 to {} move.",
            rows.len()
        ),
        rows,
        marked,
    }
}

fn destination_question(warning: &str) -> Question {
    Question {
        text: vec![warning.into()],
        rows: vec![row("Save it and use it"), row("Back")],
        marked: None,
        footer: "No row is marked. Press ↑ ↓ or 1 to 2, then Enter.".into(),
    }
}

pub(crate) async fn ask_defaults(
    io: &mut impl Prompts,
    ctx: &Interactive<'_>,
    models: &Models,
    available: &BTreeSet<ProviderId>,
    prices: &PriceTable,
) -> Result<Option<Pairing>, u8> {
    // As in the launch question, reject every folder candidate. Resolve a
    // sidekick even for a solo session, solely for the list of future defaults.
    let choices = ModelChoices {
        session_sidekick: None,
        resuming: false,
        flags: (None, None),
        settings: ctx.settings,
        env: &ctx.launch.env,
        available,
    };
    let own = |delegate| {
        choices
            .choose_models(delegate, None, &mut Skipped::default())
            .ok()
    };
    let saved = choices
        .choose_role(AgentRole::Sidekick, None, &mut Vec::new())
        .ok()
        .filter(|c| matches!(c.source, ModelSource::File(Scope::FusorUser, _)))
        .and_then(|c| Some(c.model?.model));
    let lead = if models.lead_source.folder().is_some() {
        let Some(personal) = own(false) else {
            return Ok(None);
        };
        personal.lead.model
    } else {
        models.lead.model.clone()
    };
    let sidekick = models.sidekick.clone().or_else(|| own(true)?.sidekick);
    let in_use = models.lead_source.folder().is_none();
    let (offers, marked) = offers(
        ctx.selection,
        available,
        prices,
        &lead,
        sidekick,
        saved,
        in_use,
    );
    if offers.is_empty() {
        return Ok(None);
    }
    if let Some(file) = models.lead_source.folder() {
        io.say(&format!(
            "This folder's model ({file}) runs this session and is not offered as a default."
        ));
    }
    let paths = &ctx.launch.paths;
    let path = shown_path(&paths.fusor_dir.join("settings.json"), &paths.home);
    let note = plan_note(ctx.selection, available);
    let chosen = choose(io, &offers, marked, &path, note.as_deref()).await;
    // No key prompt follows either question, so the terminal echoes again from here,
    // whatever the answer was.
    io.show_typing();
    let Some(offer) = chosen? else {
        io.say("No default saved. Fusor will ask again next time.");
        return Ok(None);
    };
    let pair = &offer.pair;
    let line = match write_pairing(&paths.fusor_dir, &pair.lead, &pair.sidekick) {
        Ok(()) => format!(
            "Saved to {path}: lead {}, sidekick {}. /model changes the lead.",
            pair.lead, pair.sidekick
        ),
        Err(NotSaved::NotAnObject(_)) => format!(
            "Not saved: {path} is not a JSON object. Fix it, and Fusor will ask again next time."
        ),
        Err(NotSaved::KeyNotAnObject(_, key)) => format!(
            "Not saved: {key} in {path} is not an object. Fix or remove it, and Fusor will ask \
             again next time."
        ),
        Err(NotSaved::Io(_, e)) if e.kind() == io::ErrorKind::TimedOut => {
            format!("Not saved: {e}. Fusor will ask again next time.")
        }
        Err(NotSaved::Io(_, e)) => {
            format!("Not saved: {path}: {e}. Fusor will ask again next time.")
        }
    };
    io.say(&shown_safely(&line));
    Ok(Some(pair.clone()))
}

/// The row chosen, after the second question where the row needs one. `None` is Not now
/// or Esc at the list.
async fn choose<'a>(
    io: &mut impl Prompts,
    offers: &'a [Offer],
    marked: Option<usize>,
    path: &str,
    note: Option<&str>,
) -> Result<Option<&'a Offer>, u8> {
    loop {
        let offer = match io
            .question(defaults_question(offers, marked, path, note))
            .await
        {
            Answer::Interrupt => return Err(exit::INTERRUPTED),
            Answer::Row(index) => offers.get(index),
            Answer::Esc => None,
        };
        let Some(offer) = offer else {
            return Ok(None);
        };
        if let Some(warning) = &offer.warning {
            match io.question(destination_question(warning)).await {
                Answer::Interrupt => return Err(exit::INTERRUPTED),
                Answer::Row(0) => {}
                _ => continue,
            }
        }
        return Ok(Some(offer));
    }
}

#[cfg(test)]
mod tests {
    use fusor_protocol::{ModelRef, ProviderId};
    use fusor_provider::pairing::default_pairing;
    use serde_json::Value;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    use super::{NotSaved, Personal, write_pairing, write_personal};

    #[test]
    fn a_busy_settings_directory_times_out_and_preserves_the_file() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_owned();
        let file = home.join("settings.json");
        let original = r#"{"maxBudgetUsd":0}"#;
        fs::write(&file, original).unwrap();
        let lock = fs::File::open(&home).unwrap();
        lock.lock_shared().unwrap();
        let (done, finished) = mpsc::channel();
        let writer = std::thread::spawn(move || {
            let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
            let start = Instant::now();
            let result = write_pairing(&home, &pair.lead, &pair.sidekick);
            let _ = done.send((start.elapsed(), result));
        });
        // Release the lock even if the writer regresses to an unbounded wait.
        let result = finished.recv_timeout(Duration::from_secs(8));
        drop(lock);
        writer.join().unwrap();
        let (elapsed, result) = result.expect("the writer must time out");
        assert!(elapsed >= Duration::from_secs(5));
        let Err(NotSaved::Io(path, e)) = result else {
            panic!("expected a busy error, got {result:?}");
        };
        assert_eq!(path, dir.path());
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
        let message = e.to_string();
        assert!(
            message.contains("waited 5 seconds for the lock on"),
            "{message}"
        );
        assert!(
            message.contains(&dir.path().display().to_string()),
            "{message}"
        );
        assert!(!message.contains("remove"), "{message}");
        assert_eq!(fs::read_to_string(file).unwrap(), original);
    }

    #[test]
    fn another_settings_writer_waits_for_the_same_directory_lock() {
        use std::sync::mpsc;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_owned();
        let lock = fs::File::open(&home).unwrap();
        lock.lock().unwrap();
        let (ready, start) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let writer = std::thread::spawn(move || {
            let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
            ready.send(()).unwrap();
            write_pairing(&home, &pair.lead, &pair.sidekick).unwrap();
            done.send(()).unwrap();
        });
        start.recv().unwrap();
        assert_eq!(
            finished.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        let file = dir.path().join("settings.json");
        fs::write(&file, r#"{"maxBudgetUsd":0}"#).unwrap();
        drop(lock);
        writer.join().unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
        assert_eq!(saved["maxBudgetUsd"], 0);
        assert!(saved["lead"]["model"].is_string());
    }

    #[test]
    fn a_new_settings_file_is_0600_and_an_existing_one_keeps_its_mode() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap();
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o600);
        for mode in [0o644, 0o664] {
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
            write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap();
            assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, mode);
        }
    }

    #[test]
    fn the_writer_makes_the_directory_0700() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".fusor");
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        write_pairing(&home, &pair.lead, &pair.sidekick).unwrap();
        assert_eq!(fs::metadata(&home).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn the_writer_leaves_a_file_that_is_not_an_object() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        for text in ["[]", "{not json"] {
            fs::write(&file, text).unwrap();
            let error = write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap_err();
            assert!(matches!(error, NotSaved::NotAnObject(_)));
            assert_eq!(fs::read(&file).unwrap(), text.as_bytes());
        }
    }

    #[test]
    fn a_failed_write_leaves_the_old_settings_whole() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        let original = r#"{"lead":{"other":true},"other":10}"#;
        fs::write(&file, original).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        // Occupy write_whole's temporary name with a directory, even when run as root.
        fs::create_dir(
            dir.path()
                .join(format!(".settings.json.{}", std::process::id())),
        )
        .unwrap();
        let error = write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap_err();
        assert!(matches!(error, NotSaved::Io(..)));
        assert_eq!(fs::read(&file).unwrap(), original.as_bytes());
    }

    // A link that names nothing yet is replaced by a new file, as `fusor setup` has
    // always done: the write goes beside the link and is renamed over it. The file the
    // link named is not made.
    #[test]
    fn a_dangling_link_is_replaced_by_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".fusor");
        fs::create_dir(&home).unwrap();
        let target = dir.path().join("nowhere/settings.json");
        let file = home.join("settings.json");
        std::os::unix::fs::symlink(&target, &file).unwrap();
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        write_pairing(&home, &pair.lead, &pair.sidekick).unwrap();
        let meta = fs::symlink_metadata(&file).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(meta.mode() & 0o777, 0o600);
        assert!(!target.exists());
        let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(saved["lead"]["model"], pair.lead.to_string());
        assert_eq!(saved["sidekick"]["model"], pair.sidekick.to_string());
    }

    // A `lead` or `sidekick` that is there and is not an object is the person's own
    // text, and is not replaced.
    #[test]
    fn the_writer_leaves_a_file_whose_lead_or_sidekick_is_not_an_object() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        for text in [
            r#"{"lead":"opus","sidekick":["haiku"]}"#,
            r#"{"lead":{"model":"opus"},"sidekick":42}"#,
            r#"{"lead":null}"#,
        ] {
            fs::write(&file, text).unwrap();
            let error = write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap_err();
            assert!(matches!(error, NotSaved::KeyNotAnObject(..)), "{text}");
            assert_eq!(fs::read(&file).unwrap(), text.as_bytes());
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        let error = write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap_err();
        assert!(matches!(error, NotSaved::KeyNotAnObject(_, "lead")));
        fs::write(&file, r#"{"sidekick":[]}"#).unwrap();
        let error = write_pairing(dir.path(), &pair.lead, &pair.sidekick).unwrap_err();
        assert!(matches!(error, NotSaved::KeyNotAnObject(_, "sidekick")));
    }

    // A role the caller does not change keeps its stored text, an alias included, and
    // whatever else is under it. Its shape is not looked at either.
    #[test]
    fn a_role_that_is_not_written_is_left_as_stored() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let pair = default_pairing(&[ProviderId::Anthropic].into()).unwrap();
        let sidekick = pair.sidekick.to_string();
        let sidekick = Personal {
            sidekick: Some(&sidekick),
            ..Personal::default()
        };
        fs::write(&file, r#"{"lead":{"model":"opus","x":1},"b":2}"#).unwrap();
        write_personal(dir.path(), &sidekick).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!(
            saved,
            serde_json::json!({
                "lead": {"model": "opus", "x": 1},
                "b": 2,
                "sidekick": {"model": pair.sidekick.to_string()},
            })
        );
        // The file's own order of keys is kept.
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.find("\"lead\"").unwrap() < text.find("\"b\"").unwrap());
        assert!(text.find("\"b\"").unwrap() < text.find("\"sidekick\"").unwrap());
        fs::write(&file, r#"{"lead":"opus"}"#).unwrap();
        write_personal(dir.path(), &sidekick).unwrap();
        let lead = Personal {
            lead: Some(&pair.lead),
            ..Personal::default()
        };
        write_personal(dir.path(), &lead).unwrap_err();
    }

    #[test]
    fn a_critic_is_saved_beside_its_personal_limits_and_left_alone_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        fs::write(&file, r#"{"critic":{"rounds":2},"b":1}"#).unwrap();
        let read = || -> Value { serde_json::from_slice(&fs::read(&file).unwrap()).unwrap() };
        for choice in ["auto", "none", "openai:gpt-6.3-astra"] {
            let critic = Personal {
                critic: Some(choice),
                ..Personal::default()
            };
            write_personal(dir.path(), &critic).unwrap();
            let expected = serde_json::json!({"critic":{"rounds":2,"model":choice},"b":1});
            assert_eq!(read(), expected);
            write_personal(dir.path(), &Personal::default()).unwrap();
            assert_eq!(read(), expected);
        }
    }

    #[test]
    fn the_writer_saves_none_and_pair_effort_and_leaves_omitted_keys() {
        use fusor_protocol::Effort;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let original = r#"{"lead":{"model":"opus"},"sidekick":{"model":"luna","x":1},"effortLevel":"max","b":2}"#;
        fs::write(&file, original).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        let read = || -> Value { serde_json::from_slice(&fs::read(&file).unwrap()).unwrap() };
        let none = Personal {
            sidekick: Some("none"),
            ..Personal::default()
        };
        write_personal(dir.path(), &none).unwrap();
        let mut expected = json!({"lead":{"model":"opus"},"sidekick":{"model":"none","x":1},"effortLevel":"max","b":2});
        assert_eq!(read(), expected);
        for (effort, name) in [(Effort::High, "high"), (Effort::XHigh, "xhigh")] {
            let effort = Personal {
                pair_effort: Some(effort),
                ..Personal::default()
            };
            write_personal(dir.path(), &effort).unwrap();
            expected["pairEffort"] = json!(name);
            assert_eq!(read(), expected);
        }
        // Another choice, and no choice at all, leave the saved effort alone.
        write_personal(dir.path(), &none).unwrap();
        write_personal(dir.path(), &Personal::default()).unwrap();
        assert_eq!(read(), expected);
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o640);
    }

    #[test]
    fn a_failed_write_leaves_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("settings.json");
        let choices = Personal {
            sidekick: Some("none"),
            pair_effort: Some(fusor_protocol::Effort::Low),
            ..Personal::default()
        };
        // Neither a sidekick that is the person's own text nor a file that cannot be
        // replaced loses anything, and the effort is not saved without the sidekick.
        for (original, blocked) in [(r#"{"sidekick":"luna"}"#, false), (r#"{"b":2}"#, true)] {
            fs::write(&file, original).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
            if blocked {
                let staged = format!(".settings.json.{}", std::process::id());
                fs::create_dir(dir.path().join(staged)).unwrap();
            }
            write_personal(dir.path(), &choices).unwrap_err();
            assert_eq!(fs::read(&file).unwrap(), original.as_bytes());
        }
    }

    #[test]
    fn the_writer_keeps_other_keys_and_writes_through_a_link() {
        let dir = tempfile::TempDir::new().unwrap();
        let shared = dir.path().join("shared.json");
        fs::write(
            &shared,
            r#"{"output": {"capChars": 1234}, "lead":{"other":true}}"#,
        )
        .unwrap();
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
        let saved: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(saved["output"]["capChars"], 1234);
        assert_eq!(saved["lead"]["other"], true);
        assert_eq!(saved["sidekick"]["model"], "openai:gpt-6-luna");
    }

    #[test]
    fn the_writer_replaces_the_file_whole_and_leaves_no_temporary_file() {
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

    use std::collections::{BTreeMap, VecDeque};
    use std::path::{Path, PathBuf};
    use std::time::Instant;

    use fusor_config::{ConfigPaths, MergedSettings, StdFs, TrustState, load_settings};
    use fusor_protocol::ProviderId::{Anthropic, OpenAi, OpenRouter};
    use fusor_provider::pricing::PriceTable;
    use fusor_tui::ask::Answer::{Esc, Interrupt, Row};
    use fusor_tui::ask::{Answer, Asking, Question};
    use serde_json::json;

    use crate::headless::{Models, key_var};
    use crate::launch::keys_and_scanner;
    use crate::launch_plan::{Answered, Interactive, Prompts, plan, with_defaults};
    use crate::setup::KeyOutcome;

    const SETTINGS: &str = ".fusor/settings.json";
    const CLAUDE: &str = ".claude/settings.json";
    const OPUS: &str = "anthropic:claude-opus-5-5";
    const HAIKU: &str = "anthropic:claude-haiku-5-5";
    const LUNA: &str = "openai:gpt-6-luna";
    const FABLE: &str = "anthropic:claude-fable-5-2";

    #[derive(Default)]
    struct Script {
        answers: VecDeque<Answer>,
        questions: Vec<Question>,
        lines: Vec<String>,
        models: Option<Answered>,
        edit: Option<PathBuf>,
        /// Questions asked since the terminal was last told to echo.
        hidden: usize,
    }

    impl Prompts for Script {
        async fn question(&mut self, question: Question) -> Answer {
            if let Some(file) = self.edit.take() {
                fs::write(
                    file,
                    r#"{"launchBanner":"static","lead":{"model":"haiku"}}"#,
                )
                .unwrap();
            }
            self.questions.push(question);
            self.hidden += 1;
            self.answers.pop_front().expect("unexpected question")
        }

        fn show_typing(&mut self) {
            self.hidden = 0;
        }

        fn models(&mut self) -> &mut Option<Answered> {
            &mut self.models
        }

        async fn keys(
            &mut self,
            _: &Path,
            _: &MergedSettings,
            _: crate::setup::KeyStep,
        ) -> Result<KeyOutcome, u8> {
            panic!("unexpected key step")
        }

        fn say(&mut self, line: &str) {
            self.lines.push(line.to_owned());
        }
    }

    struct Chat {
        home: tempfile::TempDir,
        launch: crate::Launch,
        io: Script,
        prices: Result<PriceTable, String>,
        flags: (Option<&'static str>, Option<&'static str>),
        recorded: Option<ModelRef>,
        delegate: bool,
        first_chat: bool,
        draws: bool,
        selection: crate::access::Selection,
    }

    impl Chat {
        fn new(keys: &[ProviderId]) -> Self {
            let home = tempfile::tempdir().unwrap();
            let mut env = BTreeMap::from([("HOME".into(), home.path().display().to_string())]);
            for &key in keys {
                env.insert(key_var(key).0.into(), format!("{key}-test-key"));
            }
            let fs = StdFs::new(&env);
            let repo = home.path().join("repo");
            fs::create_dir(&repo).unwrap();
            let mut paths = ConfigPaths::from_env(&env, &repo, &fs);
            paths.managed_dir = None;
            Self {
                home,
                prices: crate::stats::prices(&paths.fusor_dir),
                launch: crate::Launch { env, paths, fs },
                io: Script::default(),
                flags: (None, None),
                recorded: None,
                delegate: true,
                first_chat: true,
                draws: true,
                selection: crate::access::tests::scripted(
                    crate::access::Snapshot::missing(),
                    keys.contains(&OpenAi),
                    &[],
                ),
            }
        }

        fn file(&self, name: &str, contents: Value) {
            let file = self.home.path().join(name);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, contents.to_string()).unwrap();
        }

        fn saved(&self) -> Value {
            serde_json::from_slice(&fs::read(self.home.path().join(SETTINGS)).unwrap()).unwrap()
        }

        async fn run(&mut self, answers: impl IntoIterator<Item = Answer>) -> Result<Models, u8> {
            let launch = &self.launch;
            let mut access = keys_and_scanner(launch);
            let (settings, _) = load_settings(&launch.paths, &launch.fs, TrustState::Trusted, None);
            let selection = &self.selection;
            let ctx = Interactive {
                selection,
                launch,
                settings: &settings,
                flags: self.flags,
                prices: &self.prices,
                may_delegate: self.delegate,
                sidekick_refusal: None,
                scout_only: false,
                recorded: self.recorded.as_ref(),
                recorded_sidekick: None,
                draws: self.draws,
            };
            self.io.answers = answers.into_iter().collect();
            let settled = with_defaults(
                &mut self.io,
                ctx,
                &mut access,
                |keys| {
                    plan(
                        &ctx,
                        &selection.available(keys),
                        &mut crate::headless::Skipped::default(),
                        |p| {
                            keys.get(p)
                                .map(|_| ())
                                .ok_or_else(|| format!("missing {p}"))
                        },
                    )
                    .map_err(|_| 2)
                },
                self.first_chat,
            )
            .await;
            // Every question turns echo off, and none here leads to a key prompt.
            assert_eq!(self.io.hidden, 0, "echo was left off");
            let (models, _) = settled?;
            assert!(self.io.answers.is_empty(), "expected another question");
            Ok(models)
        }
    }

    fn screen(q: Question) -> String {
        // The reader draws the question's own text above its rows.
        let asking = Asking::new(q, Instant::now());
        let text: Vec<String> = asking.lines(true).iter().map(ToString::to_string).collect();
        assert!(asking.fits(80, 24));
        assert!(asking.lines(true).iter().all(|line| line.width() <= 80));
        text.join("\n")
    }

    #[tokio::test]
    async fn the_recommended_pair_is_first_and_the_mark_is_on_the_pair_in_use() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file(SETTINGS, json!({"lead":{"model":FABLE}}));
        chat.run([Esc]).await.unwrap();
        let q = chat.io.questions.pop().unwrap();
        assert_eq!(q.marked, Some(2));
        assert_eq!(q.rows.len(), 4);
        assert!(q.rows[0].label.starts_with("Opus 5.5 ✦ GPT-6 Luna"));
        assert!(q.rows[0].label.ends_with("recommended"));
        assert!(q.rows[2].label.starts_with("Fable 5.2 ✦ GPT-6 Luna"));
        assert!(q.rows[2].label.ends_with("in use"));
    }

    #[tokio::test]
    async fn every_row_shows_list_rates_and_where_code_goes() {
        let mut chat = Chat::new(&[Anthropic, OpenAi, OpenRouter]);
        let price = &mut chat
            .prices
            .as_mut()
            .unwrap()
            .models
            .get_mut(LUNA)
            .unwrap()
            .base;
        price.input = "1.20".parse().unwrap();
        price.output = "3.125".parse().unwrap();
        chat.run([Esc]).await.unwrap();
        assert_eq!(screen(chat.io.questions.pop().unwrap()),
"Pick the models new sessions start with. The lead plans and reviews; the
sidekick does the delegated work. Rates are list prices per million tokens,
input/output.

❯ 1. Opus 5.5 ✦ GPT-6 Luna    $4/$20 ✦ $1.20/$3.125    Anthropic, OpenAI    recommended · in use
  2. Opus 5.5 ✦ GPT-6 Luna    $4/$20 ✦ $0.10/$0.50    Anthropic through OpenRouter, OpenAI through OpenRouter
  3. Opus 5.5 ✦ Haiku 5.5     $4/$20 ✦ $0.10/$0.50    Anthropic
  4. Not now

Enter saves the marked row to ~/.fusor/settings.json. ↑ ↓ or 1 to 4 move.");
    }

    #[tokio::test]
    async fn a_pair_at_a_new_destination_asks_again_before_it_is_saved() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file(SETTINGS, json!({"sidekick":{"model":HAIKU}}));
        for back in [Row(1), Esc] {
            let models = chat.run([Row(0), back, Esc]).await.unwrap();
            assert_eq!(models.sidekick.unwrap().to_string(), HAIKU);
            assert_eq!(chat.saved(), json!({"sidekick":{"model":HAIKU}}));
            let mut questions = std::mem::take(&mut chat.io.questions).into_iter();
            let first = screen(questions.next().unwrap());
            let second = questions.next().unwrap();
            assert_eq!(second.marked, None);
            assert_eq!(
                screen(second),
                "Opus 5.5 ✦ GPT-6 Luna sends code to OpenAI as well as Anthropic.

  1. Save it and use it
  2. Back

No row is marked. Press ↑ ↓ or 1 to 2, then Enter."
            );
            assert_eq!(first, screen(questions.next().unwrap()));
        }
        let models = chat.run([Row(0), Row(0)]).await.unwrap();
        assert_eq!(models.sidekick.unwrap().to_string(), LUNA);
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":OPUS},"sidekick":{"model":LUNA}})
        );
        assert_eq!(
            chat.io.lines.last().unwrap(),
            "Saved to ~/.fusor/settings.json: lead anthropic:claude-opus-5-5, sidekick openai:gpt-6-luna. /model changes the lead."
        );
    }

    #[tokio::test]
    async fn a_pick_within_the_same_destinations_asks_nothing_more() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file(SETTINGS, json!({"lead":{"model":FABLE}}));
        chat.io.edit = Some(chat.home.path().join(SETTINGS));
        let models = chat.run([Row(1)]).await.unwrap();
        assert_eq!(chat.io.questions.len(), 1);
        assert_eq!(models.lead.model.to_string(), OPUS);
        assert_eq!(models.sidekick.unwrap().to_string(), HAIKU);
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":OPUS},"sidekick":{"model":HAIKU},"launchBanner":"static"})
        );
    }

    #[tokio::test]
    async fn not_now_saves_nothing_and_the_next_launch_asks_again() {
        let mut chat = Chat::new(&[Anthropic]);
        for answer in [Row(1), Esc] {
            chat.io = Script::default();
            let models = chat.run([answer]).await.unwrap();
            assert_eq!(models.lead.model.to_string(), OPUS);
            assert!(!chat.home.path().join(SETTINGS).exists());
            assert_eq!(
                chat.io.lines,
                ["No default saved. Fusor will ask again next time."]
            );
        }
    }

    #[tokio::test]
    async fn a_saved_lead_alone_does_not_end_the_offer_of_a_sidekick() {
        let mut chat = Chat::new(&[Anthropic]);
        chat.file(SETTINGS, json!({"lead":{"model":FABLE}}));
        chat.run([Row(1)]).await.unwrap();
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":FABLE},"sidekick":{"model":HAIKU}})
        );
        chat.io = Script::default();
        chat.run([]).await.unwrap();
        assert!(chat.io.questions.is_empty());
    }

    #[tokio::test]
    async fn either_spelling_of_a_saved_fusor_lead_completes_the_personal_pair() {
        for mut settings in [json!({"model":"astra"}), json!({"lead":{"model":"astra"}})] {
            let mut chat = Chat::new(&[Anthropic, OpenAi]);
            settings["sidekick"] = json!({"model":LUNA});
            chat.file(SETTINGS, settings.clone());
            chat.file(
                "repo/.claude/settings.local.json",
                json!({"model":"sonnet"}),
            );
            let models = chat.run([]).await.unwrap();
            assert_eq!(models.lead.model.model, "gpt-6.3-astra");
            assert!(chat.io.questions.is_empty());
            assert_eq!(chat.saved(), settings);
        }
    }

    #[tokio::test]
    async fn a_model_in_the_claude_settings_file_is_not_a_default() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file(CLAUDE, json!({"model":"fable"}));
        chat.run([Row(0)]).await.unwrap();
        let q = &chat.io.questions[0];
        assert_eq!(q.marked, Some(0));
        assert!(!q.rows.iter().any(|row| row.label.contains("Fable")));
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":OPUS},"sidekick":{"model":LUNA}})
        );
        assert_eq!(
            fs::read_to_string(chat.home.path().join(CLAUDE)).unwrap(),
            r#"{"model":"fable"}"#
        );
    }

    #[tokio::test]
    async fn a_session_that_cannot_delegate_is_still_asked() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file(SETTINGS, json!({"sidekick":{"model":HAIKU}}));
        chat.delegate = false;
        let models = chat.run([Row(1)]).await.unwrap();
        assert_eq!(chat.io.questions[0].marked, Some(1));
        assert!(models.sidekick.is_none());
        assert_eq!(chat.saved()["sidekick"]["model"], HAIKU);
    }

    #[tokio::test]
    async fn no_row_comes_from_a_folders_settings() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.run([Esc]).await.unwrap();
        chat.io.questions.clear();
        chat.file("repo/.fusor/settings.json", json!({"lead":{"model":"astra"},"sidekick":{"model":HAIKU},"permissions":{"allow":["Bash(*)"]}}));
        chat.file("repo/.claude/settings.json", json!({"model":LUNA}));
        let models = chat.run([]).await.unwrap();
        assert!(chat.io.questions.is_empty());
        assert_eq!(models.lead.model.model, "gpt-6.3-astra");
        assert_eq!(models.sidekick.unwrap().to_string(), HAIKU);
        assert!(!chat.home.path().join(SETTINGS).exists());
    }

    #[tokio::test]
    async fn a_claude_folder_model_is_neither_in_use_nor_saved_as_a_default() {
        let mut chat = Chat::new(&[Anthropic, OpenAi, OpenRouter]);
        chat.file(SETTINGS, json!({"lead":{"model":FABLE}}));
        chat.file("repo/.claude/settings.json", json!({"model":"sonnet"}));
        let models = chat.run([Row(3)]).await.unwrap();
        let q = chat.io.questions.pop().unwrap();
        assert_eq!(q.marked, Some(3));
        let drawn = screen(q);
        assert!(!drawn.contains("Sonnet"));
        assert!(drawn.contains("in use"), "{drawn}");
        assert!(drawn.contains("recommended"), "{drawn}");
        assert_eq!(models.lead.model.to_string(), FABLE);
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":FABLE},"sidekick":{"model":LUNA}})
        );
    }

    #[tokio::test]
    async fn a_named_model_or_a_resume_is_not_asked() {
        let mut chat = Chat::new(&[Anthropic]);
        chat.flags.0 = Some(OPUS);
        chat.run([]).await.unwrap();
        chat.flags = (None, Some(HAIKU));
        chat.run([]).await.unwrap();
        chat.flags = (None, None);
        chat.recorded = Some(default_pairing(&[Anthropic].into()).unwrap().lead);
        chat.run([]).await.unwrap();
        chat.recorded = None;
        chat.first_chat = false;
        chat.run([]).await.unwrap();
        // A terminal that cannot draw the question (TERM unset, empty or `dumb`).
        chat.first_chat = true;
        chat.draws = false;
        let models = chat.run([]).await.unwrap();
        assert_eq!(models.sidekick.unwrap().to_string(), HAIKU);
        assert!(chat.io.lines.is_empty());
        assert!(chat.io.questions.is_empty());
        assert!(!chat.home.path().join(SETTINGS).exists());
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_written_keeps_the_pick_for_this_session_and_says_so() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.file(SETTINGS, json!([]));
        let models = chat.run([Row(1)]).await.unwrap();
        assert_eq!(models.sidekick.unwrap().to_string(), HAIKU);
        assert_eq!(chat.saved(), json!([]));
        assert_eq!(
            chat.io.lines,
            [
                "Not saved: ~/.fusor/settings.json is not a JSON object. Fix it, and Fusor will ask again next time."
            ]
        );

        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.launch.paths.fusor_dir = chat.home.path().join("my\nsettings");
        fs::create_dir_all(chat.launch.paths.fusor_dir.join("settings.json")).unwrap();
        let models = chat.run([Row(1)]).await.unwrap();
        assert_eq!(models.sidekick.unwrap().to_string(), HAIKU);
        assert_eq!(chat.io.lines.len(), 1);
        let line = &chat.io.lines[0];
        assert!(line.starts_with("Not saved: ~/my?settings/settings.json: "));
        assert!(line.ends_with(". Fusor will ask again next time."));
    }

    #[tokio::test]
    async fn a_lead_or_sidekick_that_is_not_an_object_is_left_and_the_pick_runs() {
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        let original = r#"{"lead":"opus","sidekick":["haiku"]}"#;
        fs::create_dir_all(chat.home.path().join(".fusor")).unwrap();
        fs::write(chat.home.path().join(SETTINGS), original).unwrap();
        let models = chat.run([Row(1)]).await.unwrap();
        assert_eq!(models.lead.model.to_string(), OPUS);
        assert_eq!(models.sidekick.unwrap().to_string(), HAIKU);
        assert_eq!(
            fs::read_to_string(chat.home.path().join(SETTINGS)).unwrap(),
            original
        );
        assert_eq!(
            chat.io.lines,
            [
                "Not saved: lead in ~/.fusor/settings.json is not an object. Fix or remove it, and Fusor will ask again next time."
            ]
        );
    }

    #[tokio::test]
    async fn interrupt_at_either_question_saves_nothing() {
        let mut chat = Chat::new(&[Anthropic, OpenAi, OpenRouter]);
        for answers in [vec![Interrupt], vec![Row(1), Interrupt]] {
            assert_eq!(chat.run(answers).await.err(), Some(130));
            assert!(!chat.home.path().join(SETTINGS).exists());
        }
        let text = screen(chat.io.questions.pop().unwrap());
        assert!(text.starts_with("Opus 5.5 ✦ GPT-6 Luna sends code to Anthropic through OpenRouter, OpenAI through OpenRouter as well as Anthropic, OpenAI."));
    }

    #[tokio::test]
    async fn a_new_upstream_vendor_at_openrouter_needs_confirmation() {
        let mut chat = Chat::new(&[OpenRouter]);
        chat.file(
            SETTINGS,
            json!({"sidekick":{"model":"openrouter:anthropic/claude-haiku-5.5"}}),
        );
        let models = chat.run([Row(0), Row(0)]).await.unwrap();
        assert_eq!(
            chat.io.questions[1].text,
            [
                "Opus 5.5 ✦ GPT-6 Luna sends code to OpenAI through OpenRouter as well as Anthropic through OpenRouter."
            ]
        );
        assert_eq!(
            models.sidekick.unwrap().to_string(),
            "openrouter:openai/gpt-6-luna"
        );
        assert_eq!(
            chat.saved()["lead"]["model"],
            "openrouter:anthropic/claude-opus-5.5"
        );
    }

    #[tokio::test]
    async fn no_question_when_no_pair_has_keys_and_prices() {
        let mut chat = Chat::new(&[Anthropic]);
        chat.delegate = false;
        chat.prices
            .as_mut()
            .unwrap()
            .models
            .remove("claude-haiku-5-5");
        chat.run([]).await.unwrap();
        let mut chat = Chat::new(&[OpenAi]);
        chat.file(SETTINGS, json!({"lead":{"model":LUNA}}));
        chat.run([]).await.unwrap();
    }

    #[tokio::test]
    async fn only_listed_plan_models_can_be_saved_as_defaults() {
        use crate::access::tests::{scripted, signed_in};
        for listed in [false, true] {
            let mut chat = Chat::new(&[Anthropic, OpenRouter]);
            chat.delegate = false;
            chat.selection = scripted(
                signed_in(),
                false,
                if listed { &["gpt-6-luna"] } else { &[] },
            );
            let answers = std::iter::once(Row(0)).chain((!listed).then_some(Row(0)));
            assert!(chat.run(answers).await.unwrap().sidekick.is_none());
            let rows = &chat.io.questions[0].rows;
            assert_eq!(rows.len(), if listed { 4 } else { 3 });
            assert_eq!(rows[0].label.contains("through OpenRouter"), !listed);
            let (lead, sidekick) = if listed {
                (OPUS, LUNA)
            } else {
                (
                    "openrouter:anthropic/claude-opus-5.5",
                    "openrouter:openai/gpt-6-luna",
                )
            };
            assert_eq!(
                chat.saved(),
                json!({"lead":{"model":lead},"sidekick":{"model":sidekick}})
            );
        }
    }

    #[tokio::test]
    async fn a_session_choice_replaces_an_unavailable_lead_in_the_list() {
        let mut chat = Chat::new(&[Anthropic]);
        chat.file(SETTINGS, json!({"lead":{"model":LUNA}}));
        chat.delegate = false;
        chat.run([Row(0), Row(0)]).await.unwrap();
        let q = &chat.io.questions[1];
        assert_eq!(q.marked, Some(0));
        assert_eq!(q.rows.len(), 2);
        assert!(!q.rows[0].label.contains("Luna"));
        assert_eq!(
            chat.saved(),
            json!({"lead":{"model":OPUS},"sidekick":{"model":HAIKU}})
        );
    }

    const TERRA: &str = "openai:gpt-6.1-terra";
    const ASTRA: &str = "openai:gpt-6.3-astra";

    fn on_plan(keys: &[ProviderId], listed: &[&str]) -> Chat {
        use crate::access::tests::{scripted, signed_in};
        let mut chat = Chat::new(keys);
        chat.selection = scripted(signed_in(), keys.contains(&OpenAi), listed);
        chat
    }

    #[tokio::test]
    async fn openai_alone_can_save_the_suggested_pair_after_choosing_it() {
        for (mut chat, enter) in [
            (Chat::new(&[OpenAi]), true),
            (Chat::new(&[OpenAi]), false),
            (on_plan(&[], &["gpt-6.3-astra", "gpt-6.1-terra"]), true),
        ] {
            let models = chat
                .run([Row(0), if enter { Row(0) } else { Esc }])
                .await
                .unwrap();
            assert_eq!(models.lead.model.to_string(), ASTRA);
            assert_eq!(models.sidekick.unwrap().to_string(), TERRA);
            let q = &chat.io.questions[1];
            assert_eq!(q.marked, Some(0));
            assert_eq!(q.rows.len(), 2);
            assert!(q.rows[0].label.starts_with("GPT-6.3 Astra ✦ GPT-6.1 Terra"));
            assert!(q.rows[0].label.contains("$8/$40 ✦ $1/$5"));
            assert_eq!(chat.home.path().join(SETTINGS).exists(), enter);
            if enter {
                assert_eq!(
                    chat.saved(),
                    json!({"lead":{"model":ASTRA},"sidekick":{"model":TERRA}})
                );
            }
        }
    }

    #[tokio::test]
    async fn a_solo_answer_with_openai_alone_is_not_offered_a_pair_to_save() {
        let mut chat = Chat::new(&[OpenAi]);
        let models = chat.run([Row(1)]).await.unwrap();
        assert_eq!(models.lead.model.to_string(), LUNA);
        assert!(models.sidekick.is_none());
        assert_eq!(chat.io.questions.len(), 1);
        assert!(!chat.home.path().join(SETTINGS).exists());
    }

    #[tokio::test]
    async fn a_plan_without_luna_offers_terra_and_waits_for_an_answer() {
        const GAP: &str = "Your ChatGPT plan does not list GPT-6 Luna.";
        for lead in [OPUS, FABLE] {
            // A spare OpenAI key and an OpenRouter key change nothing.
            let mut chat = on_plan(
                &[Anthropic, OpenAi, OpenRouter],
                &["gpt-6.3-astra", "gpt-6.1-terra"],
            );
            let own = (lead == FABLE).then(|| json!({"lead":{"model":lead}}));
            if let Some(own) = &own {
                chat.file(SETTINGS, own.clone());
            }
            let models = chat.run([Esc]).await.unwrap();
            assert_eq!(models.lead.model.to_string(), lead);
            assert!(models.sidekick.is_none() && models.scout_failure.is_some());
            assert_eq!(chat.home.path().join(SETTINGS).exists(), own.is_some());
            let q = &chat.io.questions[0];
            assert_eq!(q.text[0], GAP);
            assert_eq!(q.marked, None);
            let name = if lead == OPUS {
                "Opus 5.5"
            } else {
                "Fable 5.2"
            };
            assert!(
                q.rows[0]
                    .label
                    .starts_with(&format!("{name} ✦ GPT-6.1 Terra"))
            );
            assert!(q.rows[0].label.ends_with("recommended"));
            assert!(q.rows[1..].iter().all(|r| !r.label.contains("recommended")));

            // OpenAI is a new destination here, so it is confirmed before it is saved.
            let models = chat.run([Row(0), Row(0)]).await.unwrap();
            assert_eq!(models.lead.model.to_string(), lead);
            assert_eq!(models.sidekick.unwrap().to_string(), TERRA);
            assert!(models.scout_failure.is_none());
            assert_eq!(
                chat.saved(),
                json!({"lead":{"model":lead},"sidekick":{"model":TERRA}})
            );
        }
    }

    #[tokio::test]
    async fn a_plan_without_either_sidekick_or_with_a_failed_check_keeps_opus_alone() {
        use crate::access::tests::{failed, signed_in};
        for check_failed in [false, true] {
            let mut chat = on_plan(&[Anthropic, OpenAi], &["gpt-6.3-astra"]);
            if check_failed {
                chat.selection = failed(signed_in(), true);
            }
            let models = chat.run([]).await.unwrap();
            assert_eq!(models.lead.model.to_string(), OPUS);
            assert!(models.sidekick.is_none());
            assert!(chat.io.questions.is_empty());
            assert!(!chat.home.path().join(SETTINGS).exists());
            let [line] = &chat.io.lines[..] else {
                panic!("{:?}", chat.io.lines);
            };
            let why = if check_failed {
                "Could not check the ChatGPT plan model list."
            } else {
                "Your ChatGPT plan does not list GPT-6 Luna."
            };
            assert!(line.starts_with(why), "{line}");
            assert!(line.ends_with(" Opus 5.5 works alone."), "{line}");
            // Nothing is said on a later chat, or about a sidekick the person turned off.
            chat.io.lines.clear();
            chat.first_chat = false;
            chat.run([]).await.unwrap();
            chat.first_chat = true;
            chat.file(SETTINGS, json!({"sidekick":{"model":"none"}}));
            chat.run([]).await.unwrap();
            assert!(chat.io.lines.is_empty(), "{:?}", chat.io.lines);
        }
    }

    #[tokio::test]
    async fn the_save_question_keeps_a_saved_sidekick_in_the_recommended_pair() {
        let mut chat = Chat::new(&[OpenAi]);
        chat.file(SETTINGS, json!({"sidekick":{"model":"luna"}}));
        chat.run([Row(0), Esc]).await.unwrap();
        let q = &chat.io.questions[1];
        assert_eq!((q.marked, q.rows.len()), (Some(0), 2));
        assert!(q.rows[0].label.starts_with("GPT-6.3 Astra ✦ GPT-6 Luna"));
        assert!(q.rows[0].label.ends_with("recommended · in use"));

        // The same holds for a plan without Luna.
        let mut chat = on_plan(&[Anthropic], &["gpt-6.3-astra", "gpt-6.1-terra"]);
        chat.file(SETTINGS, json!({"sidekick":{"model":ASTRA}}));
        chat.run([Esc]).await.unwrap();
        let q = &chat.io.questions[0];
        assert_eq!(q.marked, Some(0));
        assert!(q.rows[0].label.starts_with("Opus 5.5 ✦ GPT-6.3 Astra"));
        assert!(q.rows[0].label.ends_with("recommended · in use"));

        // A saved sidekick that cannot run is not recommended.
        let mut chat = on_plan(&[], &["gpt-6.3-astra", "gpt-6.1-terra"]);
        chat.file(SETTINGS, json!({"sidekick":{"model":LUNA}}));
        chat.run([Row(0), Esc]).await.unwrap();
        let q = &chat.io.questions[1];
        assert!(q.rows[0].label.starts_with("GPT-6.3 Astra ✦ GPT-6.1 Terra"));
    }

    #[tokio::test]
    async fn one_model_is_never_recommended_for_both_roles() {
        for delegate in [true, false] {
            let mut chat = on_plan(&[Anthropic], &["gpt-6.1-terra"]);
            chat.file(SETTINGS, json!({"lead":{"model":TERRA}}));
            chat.delegate = delegate;
            // With no other sidekick on the plan, there is nothing new to ask about.
            let answers = (!delegate).then_some(Esc);
            let models = chat.run(answers).await.unwrap();
            assert_eq!(models.lead.model.to_string(), TERRA);
            for q in &chat.io.questions {
                assert!(q.rows.iter().all(|r| !r.label.contains("recommended")));
                assert!(
                    q.rows
                        .iter()
                        .all(|r| !r.label.contains("Terra ✦ GPT-6.1 Terra"))
                );
            }
            if delegate {
                assert_eq!(
                    chat.io.lines,
                    ["Your ChatGPT plan does not list GPT-6 Luna. GPT-6.1 Terra works alone."]
                );
            }
        }
    }

    #[tokio::test]
    async fn a_failed_plan_check_recommends_no_pair_and_says_why() {
        use crate::access::tests::{failed, signed_in};
        let mut chat = Chat::new(&[Anthropic, OpenAi]);
        chat.selection = failed(signed_in(), true);
        chat.delegate = false;
        chat.run([Esc]).await.unwrap();
        let q = &chat.io.questions[0];
        assert!(q.text[0].starts_with("Could not check the ChatGPT plan model list."));
        assert_eq!(q.rows.len(), 2);
        assert!(q.rows[0].label.starts_with("Opus 5.5 ✦ Haiku 5.5"));
        assert!(!q.rows[0].label.contains("recommended"));
    }
}
