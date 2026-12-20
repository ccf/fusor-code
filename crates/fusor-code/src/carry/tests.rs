use std::fs;

use clap::Parser;
use fusor_config::load_settings;
use fusor_protocol::{CacheIntent, CacheTier, Effort, SessionMeta, Timestamp};

use super::*;
use crate::launch::tests::Fixture;
use fusor_store::SessionStore;

const OPUS: &str = "anthropic:claude-opus-5-5";
const SONNET: &str = "anthropic:claude-sonnet-5-5";
const HAIKU: &str = "anthropic:claude-haiku-5-5";

/// Two previously used repositories sharing one Fusor home.
fn folders(f: &Fixture) -> [Launch; 2] {
    let a = f.process();
    let mut b = f.process();
    b.paths.project_root = b.paths.home.join("second");
    b.paths.cwd = b.paths.project_root.clone();
    fs::create_dir_all(b.paths.cwd.join(".git")).unwrap();
    fs::create_dir_all(&a.paths.claude_dir).unwrap();
    fs::write(
        a.paths.claude_dir.join("settings.json"),
        r#"{"model":"opus"}"#,
    )
    .unwrap();
    let store = SessionStore::open(&a.paths.fusor_dir).unwrap();
    for (p, name) in [(&a, "sonnet"), (&b, "haiku")] {
        let root = &p.paths.project_root;
        fs::create_dir_all(root.join(".claude")).unwrap();
        fs::write(
            root.join(".claude/settings.local.json"),
            json!({"model":name}).to_string(),
        )
        .unwrap();
        store
            .create_session(&SessionMeta {
                created_at: Timestamp::now(),
                cwd: root.clone(),
                project_root: root.clone(),
                model: ModelRef {
                    provider: ProviderId::Anthropic,
                    model: format!("claude-{name}-5-5"),
                },
                effort: Effort::Medium,
                cache_intent: CacheIntent::Long,
                cache_tier: CacheTier::H1,
                unattended: true,
                fusor_version: "0.0.1".into(),
                parent: None,
                role: AgentRole::Lead,
                approve_exec_config: false,
            })
            .unwrap();
    }
    [a, b]
}

fn snapshot(p: &Launch, extra: &[&str]) -> Proposal {
    snapshot_with_fs(p, &p.fs, extra)
}

fn snapshot_with_fs(p: &Launch, fs: &dyn ReadFs, extra: &[&str]) -> Proposal {
    let (settings, _) = load_settings(&p.paths, fs, TrustState::Trusted, None);
    let cli = crate::Cli::parse_from(
        ["fusor", "-p", "hi", "--trust", "--no-delegate"]
            .into_iter()
            .chain(extra.iter().copied()),
    );
    Import {
        launch: p,
        fs,
        scanner: &Scanner::empty(),
        trust: TrustState::Trusted,
        args: Some((&cli.run).into()),
        resuming: false,
    }
    .propose(
        &settings,
        &[ProviderId::Anthropic].into(),
        false,
        |_| Ok(()),
    )
    .unwrap()
}

fn save(proposal: Proposal) {
    let (lines, _) = proposal.upgrade(&Scanner::empty());
    assert!(
        !lines.iter().any(|s| s.contains("Could not save")),
        "{lines:?}"
    );
}

#[test]
fn attribution_preview_shows_the_legacy_key_and_both_empty_values_once() {
    let fixture = Fixture::new();
    let p = fixture.process();
    fs::create_dir_all(&p.paths.claude_dir).unwrap();
    let file = p.paths.claude_dir.join("settings.json");
    let original = r#"{"includeCoAuthoredBy":false,"attribution":{"pr":""}}"#;
    fs::write(&file, original).unwrap();
    let (settings, _) = load_settings(&p.paths, &p.fs, TrustState::Untrusted, None);
    let suggest = || {
        Proposal::personal(&p, &p.fs, &settings, &[ProviderId::Anthropic].into(), false).unwrap()
    };
    let proposal = suggest();
    assert!(proposal.asks());
    assert_eq!(
        proposal.preview(),
        [
            "From ~/.claude/settings.json    Save in ~/.fusor/settings.json",
            r#"includeCoAuthoredBy  false  →  attribution.commit  """#,
            r#"attribution.pr  ""  →  attribution.pr  """#,
        ]
    );
    assert!(proposal.save(None, None, None).unwrap());
    let saved = p.paths.fusor_dir.join("settings.json");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&saved).unwrap()).unwrap(),
        json!({"attribution":{"commit":"","pr":""}})
    );
    assert_eq!(fs::read_to_string(file).unwrap(), original);
    fs::remove_file(saved).unwrap();
    assert!(suggest().is_empty());
}

#[test]
fn attribution_upgrade_imports_only_personal_opt_outs_and_names_their_source() {
    for (source, expected, key) in [
        (
            json!({"includeCoAuthoredBy":false}),
            json!({"commit":""}),
            "includeCoAuthoredBy",
        ),
        (
            json!({"includeCoAuthoredBy":false,"attribution":{"commit":"","pr":"Other tool"}}),
            json!({"commit":""}),
            "attribution.commit",
        ),
        (
            json!({"attribution":{"commit":"Other: tool","pr":""}}),
            json!({"pr":""}),
            "attribution.pr",
        ),
        (
            json!({"includeCoAuthoredBy":true,"attribution":{"commit":"Other: tool","pr":"Other tool"}}),
            Value::Null,
            "",
        ),
        // Claude Code's text outranks its deprecated switch: this person kept attribution on.
        (
            json!({"includeCoAuthoredBy":false,"attribution":{"commit":"Co-Authored-By: Claude <noreply@anthropic.com>"}}),
            Value::Null,
            "",
        ),
        (
            json!({"includeCoAuthoredBy":false,"attribution":{"commit":"Co-Authored-By: Claude <noreply@anthropic.com>","pr":""}}),
            json!({"pr":""}),
            "attribution.pr",
        ),
    ] {
        let fixture = Fixture::new();
        let p = fixture.process();
        fs::create_dir_all(&p.paths.claude_dir).unwrap();
        let file = p.paths.claude_dir.join("settings.json");
        fs::write(&file, source.to_string()).unwrap();
        let run = snapshot(&p, &[]);
        let (lines, saved) = run.upgrade(&Scanner::empty());
        assert!(saved, "{lines:?}");
        let own = p.paths.fusor_dir.join("settings.json");
        if expected.is_null() {
            assert!(lines.is_empty() && !own.exists());
        } else {
            let target = if expected.get("pr").is_some() {
                "attribution.pr"
            } else {
                "attribution.commit"
            };
            assert_eq!(
                lines,
                [
                    format!("Your {target} was off from ~/.claude/settings.json ({key})."),
                    format!("Saved {target} in ~/.fusor/settings.json."),
                ]
            );
            assert_eq!(run.settings().value["attribution"], expected);
            assert_eq!(
                serde_json::from_slice::<Value>(&fs::read(&own).unwrap()).unwrap(),
                json!({"attribution":expected})
            );
            fs::remove_file(own).unwrap();
        }
        fs::write(file, r#"{"attribution":{"commit":"","pr":""}}"#).unwrap();
        assert!(snapshot(&p, &[]).is_empty());
    }
}

#[test]
fn an_import_record_written_before_attribution_still_carries_the_opt_out_once() {
    let fixture = Fixture::new();
    let p = fixture.process();
    for dir in [&p.paths.claude_dir, &p.paths.fusor_dir] {
        fs::create_dir_all(dir).unwrap();
    }
    // The record exactly as the release before attribution wrote it.
    let state = p.paths.fusor_dir.join(STATE);
    fs::write(
        &state,
        r#"{"version":1,"dynamic_lead":false,"personal":[],"folders":{},"imported_lead":null,"defaults_chosen":true}"#,
    )
    .unwrap();
    fs::write(
        p.paths.claude_dir.join("settings.json"),
        r#"{"includeCoAuthoredBy":false}"#,
    )
    .unwrap();
    let own = p.paths.fusor_dir.join("settings.json");
    let (lines, saved) = snapshot(&p, &[]).upgrade(&Scanner::empty());
    assert!(saved, "{lines:?}");
    assert_eq!(
        lines,
        [
            "Your attribution.commit was off from ~/.claude/settings.json (includeCoAuthoredBy).",
            "Saved attribution.commit in ~/.fusor/settings.json.",
        ]
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&own).unwrap()).unwrap(),
        json!({"attribution":{"commit":""}})
    );
    let record: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    assert_eq!(record["version"], 1);
    // The next launch imports nothing, and nor does one after the person deletes the value.
    let next = snapshot(&p, &[]);
    assert!(next.is_empty());
    save(next);
    fs::write(&own, "{}").unwrap();
    for _ in 0..2 {
        let later = snapshot(&p, &[]);
        assert!(later.is_empty());
        save(later);
    }
    assert_eq!(fs::read_to_string(&own).unwrap(), "{}");
}

#[test]
fn attribution_import_respects_personal_choices_and_defers_a_masked_field() {
    let fixture = Fixture::new();
    let p = fixture.process();
    let project = p.paths.project_root.join(".fusor");
    for dir in [&p.paths.claude_dir, &p.paths.fusor_dir, &project] {
        fs::create_dir_all(dir).unwrap();
    }
    let own = p.paths.fusor_dir.join("settings.json");
    let shared = project.join("settings.json");
    fs::write(
        p.paths.claude_dir.join("settings.json"),
        r#"{"attribution":{"commit":"","pr":""}}"#,
    )
    .unwrap();
    fs::write(&own, r#"{"attribution":{"pr":"Personal"}}"#).unwrap();
    fs::write(&shared, r#"{"attribution":{"commit":"From: project"}}"#).unwrap();
    let masked = snapshot(&p, &[]);
    assert!(masked.is_empty());
    save(masked);
    fs::remove_file(shared).unwrap();
    save(snapshot(&p, &[]));
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&own).unwrap()).unwrap(),
        json!({"attribution":{"commit":"","pr":"Personal"}})
    );
    fs::remove_file(own).unwrap();
    assert!(snapshot(&p, &[]).is_empty());
}

/// Check the transition, then several unrelated fresh reads of the same home.
fn check_later_launches(a: &Launch, b: &Launch) {
    for _ in 0..3 {
        for (p, expected) in [(b, HAIKU), (a, SONNET)] {
            let proposal = snapshot(p, &[]);
            assert_eq!(proposal.settings().lead_choice().unwrap().value, expected);
            save(proposal);
            let (saved, _) = load_settings(&p.paths, &p.fs, TrustState::Trusted, None);
            assert_eq!(saved.lead_choice().unwrap().value, expected);
        }
    }
    let (own, _) = load_settings(&a.paths, &a.fs, TrustState::Untrusted, None);
    assert_eq!(own.lead_choice().unwrap().value, OPUS);
}

#[test]
fn overlapping_first_launches_merge_their_completed_folders_and_identical_lead() {
    let fixture = Fixture::new();
    let [a, b] = folders(&fixture);
    let first = snapshot(&a, &[]);
    let second = snapshot(&b, &[]);
    save(first);
    save(second);
    let (pending, _) = Pending::read(&a.paths, &a.fs, &mut vec![]).unwrap();
    assert!(pending.folders.is_empty(), "{:?}", pending.folders);
    check_later_launches(&a, &b);
}

#[test]
fn deleting_state_keeps_a_but_gives_up_the_pending_choice_for_b() {
    let fixture = Fixture::new();
    let [a, b] = folders(&fixture);
    save(snapshot(&a, &[]));
    let file = a.paths.fusor_dir.join("settings.json");
    let saved = fs::read(&file).unwrap();
    fs::remove_file(a.paths.fusor_dir.join(STATE)).unwrap();
    for _ in 0..3 {
        for (p, expected) in [(&b, OPUS), (&a, SONNET)] {
            let next = snapshot(p, &[]);
            assert_eq!(next.settings().lead_choice().unwrap().value, expected);
            save(next);
        }
    }
    assert_eq!(fs::read(file).unwrap(), saved);
}

#[test]
fn matching_a_claude_model_does_not_make_a_personal_lead_an_import() {
    for (personal, alias, file, folder) in [
        (OPUS, "opus", "settings.local.json", "sonnet"),
        (SONNET, "sonnet", "settings.json", "opus"),
    ] {
        let fixture = Fixture::new();
        let [a, _] = folders(&fixture);
        let path = a.paths.fusor_dir.join("settings.json");
        let own = json!({"lead":{"model":personal}}).to_string();
        fs::write(&path, &own).unwrap();
        fs::write(
            a.paths.claude_dir.join("settings.json"),
            json!({"model":alias}).to_string(),
        )
        .unwrap();
        let claude = a.paths.project_root.join(".claude");
        fs::remove_file(claude.join("settings.local.json")).unwrap();
        fs::write(claude.join(file), json!({"model":folder}).to_string()).unwrap();
        for _ in 0..3 {
            let run = snapshot(&a, &[]);
            assert_eq!(
                run.settings().lead_choice().unwrap().value,
                personal,
                "{file}"
            );
            assert!(run.upgrade(&Scanner::empty()).0.is_empty());
            assert_eq!(fs::read_to_string(&path).unwrap(), own);
        }
    }
}

#[test]
fn a_personal_lead_set_after_a_model_flag_is_never_an_import() {
    check_personal_after_mask(false);
}

#[test]
fn a_personal_lead_set_after_a_repository_choice_is_never_an_import() {
    check_personal_after_mask(true);
}

fn check_personal_after_mask(repository_mask: bool) {
    for (alias, id, folder) in [("sonnet", SONNET, "opus"), ("opus", OPUS, "sonnet")] {
        for stored in [id, alias] {
            let fixture = Fixture::new();
            let [a, _] = folders(&fixture);
            let root = &a.paths.project_root;
            fs::write(
                a.paths.claude_dir.join("settings.json"),
                json!({"model":alias}).to_string(),
            )
            .unwrap();
            fs::remove_file(root.join(".claude/settings.local.json")).unwrap();
            fs::write(
                root.join(".claude/settings.json"),
                json!({"model":folder}).to_string(),
            )
            .unwrap();
            if repository_mask {
                let file = root.join(".fusor/settings.json");
                fs::create_dir(file.parent().unwrap()).unwrap();
                fs::write(&file, r#"{"lead":{"model":"haiku"}}"#).unwrap();
                save(snapshot(&a, &[]));
                fs::remove_file(file).unwrap();
            } else {
                save(snapshot(&a, &["--model", "haiku"]));
            }

            let pending = Pending::from_file(&a.paths, &a.fs).unwrap().unwrap();
            assert!(pending.personal.contains("model"));
            assert!(pending.imported_lead.is_none());
            let path = a.paths.fusor_dir.join("settings.json");
            let own = json!({"lead":{"model":stored}}).to_string();
            fs::write(&path, &own).unwrap();
            for _ in 0..3 {
                let run = snapshot(&a, &[]);
                assert_eq!(
                    run.settings().lead_choice().unwrap().value,
                    stored,
                    "mask from repository: {repository_mask}, Claude: {alias}"
                );
                save(run);
                assert_eq!(fs::read_to_string(&path).unwrap(), own);
                assert!(
                    Pending::from_file(&a.paths, &a.fs)
                        .unwrap()
                        .unwrap()
                        .imported_lead
                        .is_none()
                );
            }
        }
    }
}

#[test]
fn a_failed_initial_freeze_cannot_leave_an_unrecorded_personal_lead() {
    let fixture = Fixture::new();
    let [a, b] = folders(&fixture);
    // Occupy write_whole's temporary with a directory, even when run as root.
    let blocked = a
        .paths
        .fusor_dir
        .join(format!(".{STATE}.{}", std::process::id()));
    fs::create_dir(&blocked).unwrap();
    let first = snapshot(&a, &[]);
    assert_eq!(first.settings().lead_choice().unwrap().value, SONNET);
    assert!(first.commit().is_err());
    assert!(!a.paths.fusor_dir.join("settings.json").exists());
    assert!(!a.paths.fusor_dir.join(STATE).exists());
    fs::remove_dir(blocked).unwrap();
    check_later_launches(&a, &b);
}

#[test]
fn an_identical_leaf_written_after_preview_satisfies_the_pending_import() {
    let fixture = Fixture::new();
    let [a, b] = folders(&fixture);
    fs::write(
        a.paths.claude_dir.join("settings.json"),
        r#"{"model":"opus","maxBudgetUsd":0}"#,
    )
    .unwrap();
    let first = snapshot(&a, &[]);
    // This edit has no accompanying completion record, so the pending
    // leaf must be compared with the value in the file at save time.
    let file = a.paths.fusor_dir.join("settings.json");
    fs::write(&file, r#"{"maxBudgetUsd":0}"#).unwrap();
    save(first);
    let pending = Pending::from_file(&a.paths, &a.fs).unwrap().unwrap();
    assert!(!pending.personal.contains("maxBudgetUsd"));
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(file).unwrap()).unwrap()["maxBudgetUsd"],
        0
    );
    check_later_launches(&a, &b);
}

#[test]
fn a_saved_folder_lead_keeps_an_unusable_personal_candidate_pending() {
    for own in [
        json!({"model":"opus","env":{"ANTHROPIC_DEFAULT_OPUS_MODEL":"my opus"}}),
        json!({"model":"bogus-model"}),
    ] {
        let fixture = Fixture::new();
        let [a, _] = folders(&fixture);
        fs::write(a.paths.claude_dir.join("settings.json"), own.to_string()).unwrap();
        for _ in 0..3 {
            let run = snapshot(&a, &[]);
            assert_eq!(run.settings().lead_choice().unwrap().value, SONNET);
            save(run);
            let pending = Pending::from_file(&a.paths, &a.fs).unwrap().unwrap();
            assert!(pending.personal.contains("model"), "{own}");
            let (saved, _) = load_settings(&a.paths, &a.fs, TrustState::Trusted, None);
            assert_eq!(saved.lead_choice().unwrap().value, SONNET);
        }
    }
}

#[test]
fn a_working_fusor_folder_lead_masks_the_claude_models_under_either_spelling() {
    for choice in [json!({"model":"haiku"}), json!({"lead":{"model":"haiku"}})] {
        let fixture = Fixture::new();
        let [a, _] = folders(&fixture);
        let folder = a.paths.project_root.join(".fusor");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("settings.json"), choice.to_string()).unwrap();
        let run = snapshot(&a, &[]);
        let lead = run.settings().lead_choice().unwrap();
        assert_eq!(lead.value, "haiku");
        assert_eq!(lead.scope, Scope::FusorProject);
        let (lines, _) = run.upgrade(&Scanner::empty());
        assert!(lines.is_empty(), "{lines:?}");
        assert!(!a.paths.fusor_dir.join("settings.json").exists());
    }
}

/// Stop before the settings rename and inspect what the actual commit wrote
/// first. Reuse that state to simulate a crash just after the settings rename.
fn interrupt_lead_import(a: &Launch) {
    let dir = &a.paths.fusor_dir;
    let blocked = dir.join(format!(".settings.json.{}", std::process::id()));
    fs::create_dir(&blocked).unwrap();
    assert!(snapshot(a, &[]).commit().is_err());
    assert!(!dir.join("settings.json").exists());
    let pending = Pending::from_file(&a.paths, &a.fs).unwrap().unwrap();
    assert_eq!(pending.imported_lead.as_deref(), Some(OPUS));
    assert!(pending.personal.contains("model"));
    assert!(pending.folders[&a.paths.project_root].contains("model"));
    fs::remove_dir(blocked).unwrap();

    save(snapshot(a, &[]));
    pending.save(&a.paths).unwrap();
    // Recovery must work even if Claude's model changed after the write.
    fs::write(
        a.paths.claude_dir.join("settings.json"),
        r#"{"model":"fable"}"#,
    )
    .unwrap();
}

#[test]
fn interrupted_settings_then_state_write_does_not_cancel_b() {
    let fixture = Fixture::new();
    let [a, b] = folders(&fixture);
    // Defer both lead imports so a state file already exists when A saves.
    save(snapshot(&a, &["--model", "fable"]));
    interrupt_lead_import(&a);
    check_later_launches(&a, &b);
}

#[test]
fn a_failed_concurrent_save_leaves_the_successful_launch_state_in_place() {
    let fixture = Fixture::new();
    let [a, b] = folders(&fixture);
    let second = snapshot(&b, &[]);
    save(snapshot(&a, &[]));
    let state = a.paths.fusor_dir.join(STATE);
    let completed = fs::read_to_string(&state).unwrap();
    let file = a.paths.fusor_dir.join("settings.json");
    let settings = fs::read(&file).unwrap();
    fs::write(&file, "{").unwrap();
    let (lines, _) = second.upgrade(&Scanner::empty());
    assert!(
        lines.iter().any(|line| line.contains("Could not save")),
        "{lines:?}"
    );
    assert_eq!(fs::read_to_string(state).unwrap(), completed);
    fs::write(file, settings).unwrap();
    check_later_launches(&a, &b);
}

#[test]
fn a_launch_cannot_pair_old_settings_with_another_launchs_new_state() {
    let fixture = Fixture::new();
    let [a, b] = folders(&fixture);
    let (fs, busy) = snapshot_fs(&a).unwrap();
    assert!(busy.is_none());
    let _ = load_settings(&a.paths, &fs, TrustState::Trusted, None);
    save(snapshot(&a, &[]));
    let prior = snapshot_with_fs(&a, &fs, &[]);
    assert_eq!(
        prior.settings().lead_choice().map(|s| s.value),
        Some(SONNET)
    );
    save(prior);
    check_later_launches(&a, &b);
}

#[test]
fn a_late_import_cannot_restore_an_already_saved_then_deleted_leaf() {
    let fixture = Fixture::new();
    let [a, b] = folders(&fixture);
    let late = snapshot(&b, &[]);
    save(snapshot(&a, &[]));
    let file = a.paths.fusor_dir.join("settings.json");
    let mut doc: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    doc.as_object_mut().unwrap().remove("lead");
    fs::write(&file, doc.to_string()).unwrap();
    save(late);
    let saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert!(saved.get("lead").is_none(), "{saved}");
    assert_eq!(
        saved["importedFolders"][b.paths.project_root.to_str().unwrap()]["lead"]["model"],
        HAIKU
    );
}

#[test]
fn interrupted_writes_recover_the_personal_lead_before_revisiting_the_first_folder() {
    let fixture = Fixture::new();
    let [a, b] = folders(&fixture);
    interrupt_lead_import(&a);
    save(snapshot(&a, &[]));
    check_later_launches(&a, &b);
}

#[test]
fn a_folder_request_for_the_default_pairing_does_not_pick_up_an_imported_personal_model() {
    let fixture = Fixture::new();
    let [a, b] = folders(&fixture);
    fs::write(
        a.paths.claude_dir.join("settings.json"),
        r#"{"model":"fable"}"#,
    )
    .unwrap();
    fs::write(
        a.paths.project_root.join(".claude/settings.local.json"),
        r#"{"model":"default"}"#,
    )
    .unwrap();
    for _ in 0..3 {
        let run = snapshot(&a, &[]);
        assert!(run.settings().lead_choice().is_none());
        save(run);
        let other = snapshot(&b, &[]);
        assert_eq!(other.settings().lead_choice().unwrap().value, HAIKU);
        save(other);
    }
    let file = a.paths.fusor_dir.join("settings.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(saved["lead"]["model"], "anthropic:claude-fable-5-2");
    assert!(
        saved["importedFolders"]
            .get(a.paths.project_root.to_str().unwrap())
            .is_none()
    );
    saved["lead"]["model"] = json!("sonnet");
    fs::write(file, saved.to_string()).unwrap();
    assert_eq!(
        snapshot(&a, &[]).settings().lead_choice().unwrap().value,
        "sonnet"
    );
}

#[test]
fn a_preversioned_state_retains_completed_keys_when_upgraded() {
    let fixture = Fixture::new();
    let [a, b] = folders(&fixture);
    save(snapshot(&a, &[]));
    save(snapshot(&b, &[]));
    let state = a.paths.fusor_dir.join(STATE);
    let mut old: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    for key in ["version", "dynamic_lead"] {
        old.as_object_mut().unwrap().remove(key);
    }
    fs::write(&state, old.to_string()).unwrap();
    fs::write(
        a.paths.claude_dir.join("settings.json"),
        r#"{"maxBudgetUsd":0}"#,
    )
    .unwrap();
    check_later_launches(&a, &b);
    let updated: Value = serde_json::from_slice(&fs::read(&state).unwrap()).unwrap();
    assert_eq!(updated["version"], 1);
    assert!(updated["personal"].as_array().unwrap().is_empty());
}

#[test]
fn a_confirmed_import_records_the_suggestion_but_an_edited_choice_belongs_to_the_person() {
    for accept in [true, false] {
        let fixture = Fixture::new();
        let [a, _] = folders(&fixture);
        let (settings, _) = load_settings(&a.paths, &a.fs, TrustState::Untrusted, None);
        let proposal =
            Proposal::personal(&a, &a.fs, &settings, &[ProviderId::Anthropic].into(), false)
                .unwrap();
        let mut lead = proposal.lead().unwrap().clone();
        if !accept {
            lead.model = "claude-haiku-5-5".into();
        }
        let dir = &a.paths.fusor_dir;
        let blocked = dir.join(format!(".settings.json.{}", std::process::id()));
        fs::create_dir(&blocked).unwrap();
        assert!(proposal.save(Some(&lead), None, None).is_err());
        let pending = Pending::from_file(&a.paths, &a.fs).unwrap().unwrap();
        assert!(pending.personal.contains("model"));
        assert_eq!(pending.imported_lead.as_deref(), accept.then_some(OPUS));
    }
}

#[test]
fn proposing_imports_leaves_the_existing_session_store_unchanged() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    let [launch, _] = folders(&f);
    let store = &launch.paths.fusor_dir;
    let schema = store.join("store.json");
    let sessions = store.join("sessions");
    fs::write(&schema, r#"{"schema":3}"#).unwrap();
    fs::set_permissions(&sessions, fs::Permissions::from_mode(0o750)).unwrap();
    let proposal = snapshot(&launch, &[]);
    assert_eq!(proposal.settings().lead_choice().unwrap().value, SONNET);
    assert_eq!(fs::read_to_string(&schema).unwrap(), r#"{"schema":3}"#);
    assert_eq!(
        fs::metadata(sessions).unwrap().permissions().mode() & 0o777,
        0o750
    );
}
