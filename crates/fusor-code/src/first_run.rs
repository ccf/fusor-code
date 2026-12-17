//! The folder decision made before a launch applies any project settings.

use std::collections::BTreeSet;
use std::io::IsTerminal;
use std::path::Path;
use std::sync::Arc;

use fusor_config::{
    ConfigPaths, FolderRules, MergedSettings, OnceFs, ParseReport, ReadFs, Rule, TrustState,
    TrustView, folder_rules, load_settings, new_rules, too_broad,
};
use fusor_tui::ask::{Answer, Question, Row};
use fusor_tui::{FirstRun, shown_rule, shown_safely};

use crate::headless::RunArgs;
use crate::prechat::Asker;
use crate::{Launch as Process, exit, trust_cmd};

pub(crate) struct Accepted {
    pub rules: BTreeSet<Rule>,
    /// Git's answer at launch, kept even if a checkout later changes the index.
    pub local: bool,
}

/// Only --trust needs a read here. After a question use exactly its snapshot.
pub(crate) fn accept(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    drawn: Option<&FolderRules>,
) -> Accepted {
    let file = Path::new(".claude/settings.local.json");
    let local = fusor_git::tracks(&paths.project_root, file);
    let rules = match drawn {
        Some(drawn) => drawn.counted(local),
        None => folder_rules(paths, fs).counted(local),
    };
    Accepted { rules, local }
}

const GAINED_RULE: &str = "this folder's settings gained a rule you have not accepted";

#[derive(Debug)]
pub(crate) struct GainedRule(pub Vec<Rule>);

impl std::fmt::Display for GainedRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(GAINED_RULE)
    }
}

/// Both loads before the session starts report the same failure, with no chat note.
pub(crate) fn launch_failure(reason: &str) -> (u8, String) {
    let line = if reason == GAINED_RULE {
        format!("fusor: {reason}. Run fusor again to review it.")
    } else {
        format!("fusor: {}", shown_safely(reason))
    };
    (exit::USAGE, line)
}

pub(crate) fn load_checked(
    paths: &ConfigPaths,
    fs: &dyn ReadFs,
    trust: TrustState,
    flag_file: Option<&Path>,
    accepted: Option<&Accepted>,
) -> Result<(MergedSettings, ParseReport), GainedRule> {
    let Some(accepted) = accepted else {
        return Ok(load_settings(paths, fs, trust, flag_file));
    };
    let once = OnceFs::new(fs);
    let now = folder_rules(paths, &once).counted(accepted.local);
    let gained = new_rules(&now, &accepted.rules);
    if !gained.is_empty() {
        return Err(GainedRule(gained.into_iter().cloned().collect()));
    }
    Ok(load_settings(paths, &once, trust, flag_file))
}

/// Kept for the process, including across /clear and /resume.
#[derive(Clone)]
pub(crate) enum Folder {
    With(Trusted),
    Without,
}

#[derive(Clone)]
pub(crate) struct Trusted {
    pub view: TrustView,
    pub how: How,
    pub tree: bool,
    /// A saved tree grant from `fusor trust` is never checked.
    pub accepted: Option<Arc<Accepted>>,
}

#[derive(Clone, Copy)]
pub(crate) enum How {
    Remembered,
    Session,
}

impl Folder {
    pub fn state_for(&self, dir: &Path) -> TrustState {
        match self {
            Self::With(trusted) => trusted.view.state_for(dir),
            Self::Without => TrustState::Untrusted,
        }
    }

    pub fn first_run(&self, folder: &Path) -> FirstRun {
        let Self::With(trusted) = self else {
            return FirstRun {
                trust: "none (this folder's files are not loaded)".into(),
                notes: vec![TrustAnswer::Without.line(folder)],
                told: None,
            };
        };
        let trust = match trusted.how {
            How::Remembered => "remembered",
            How::Session => "this session",
        };
        let mut notes = Vec::new();
        if !trusted.tree {
            notes.push(TrustAnswer::Session.line(folder));
        }
        FirstRun {
            trust: trust.into(),
            notes,
            told: None,
        }
    }
}

pub(crate) fn refused(folder: &Path) -> u8 {
    let r = shown_safely(&folder.to_string_lossy());
    eprintln!(
        "fusor: {r} is not trusted, so Fusor will not load its config or run in it. Run \
         `fusor trust {r}` to trust it, pass --trust to trust it for this run only, or pass \
         --no-trust to start without its files."
    );
    exit::UNTRUSTED
}

fn existing(process: &Process, args: &RunArgs) -> Result<Option<Folder>, u8> {
    let paths = &process.paths;
    if args.no_trust {
        // The launch says so itself, once it is past everything that could refuse it.
        return Ok(Some(Folder::Without));
    }
    let view = trust_cmd::for_run(paths, args.trust)?;
    if view.state_for(&paths.project_root) != TrustState::Trusted {
        return Ok(None);
    }
    let how = if args.trust {
        How::Session
    } else {
        How::Remembered
    };
    Ok(Some(Folder::With(Trusted {
        view,
        how,
        tree: true,
        accepted: args
            .trust
            .then(|| Arc::new(accept(paths, &process.fs, None))),
    })))
}

pub(crate) fn unattended(process: &Process, args: &RunArgs) -> Result<Folder, u8> {
    existing(process, args)?.ok_or_else(|| refused(&process.paths.project_root))
}

/// `cwd` is where the launch is. Below `folder`, the line says how `folder` came to be the
/// project, since the person is not in it.
fn broad_start(folder: &Path, home: &Path, cwd: &Path) -> Option<String> {
    too_broad(folder, home).then(|| {
        let path = shown_safely(&folder.to_string_lossy());
        let never = format!(
            "Fusor never trusts {path} itself, since that would cover everything below it. \
             Your own settings and instructions still apply."
        );
        match cwd.strip_prefix(folder) {
            Ok(below) if !below.as_os_str().is_empty() => {
                let here = shown_safely(&cwd.to_string_lossy());
                format!(
                    "fusor: {here} is part of the project at {path}, the nearest folder above \
                     it that holds .git, and {never}"
                )
            }
            _ => never,
        }
    })
}

/// The line a folder too broad to trust got in place of the question, as a first note of
/// the chat; none for any other folder.
pub(crate) fn broad_note(paths: &fusor_config::ConfigPaths) -> Option<String> {
    let (folder, home) = trust_cmd::canonical_paths(paths).ok()?;
    let cwd = std::fs::canonicalize(&paths.cwd).unwrap_or_else(|_| paths.cwd.clone());
    let line = broad_start(&folder, &home, &cwd)?;
    Some(line.strip_prefix("fusor: ").unwrap_or(&line).to_owned())
}

/// A terminal that says it cannot place the cursor is never asked: the question could not
/// be drawn, and the launch would wait on it for ever.
fn can_ask(term: Option<&str>) -> bool {
    !matches!(term, None | Some("" | "dumb"))
}

pub(crate) async fn attended(
    process: &Process,
    args: &RunArgs,
    asker: Asker<'_>,
) -> Result<Folder, u8> {
    if args.no_trust || args.trust {
        return unattended(process, args);
    }
    let paths = &process.paths;
    let (folder, home) = trust_cmd::canonical_paths(paths)?;
    let cwd = std::fs::canonicalize(&paths.cwd).unwrap_or_else(|_| paths.cwd.clone());
    if let Some(line) = broad_start(&folder, &home, &cwd) {
        eprintln!("{line}");
        return Ok(Folder::Without);
    }
    if let Some(trust) = existing(process, args)? {
        return Ok(trust);
    }
    if !std::io::stderr().is_terminal() || !can_ask(process.env.get("TERM").map(String::as_str)) {
        return Err(refused(&folder));
    }
    let drawn = folder_rules(paths, &process.fs);
    let question = trust_question(&folder, &cwd, &drawn);
    // A key prompt can follow a Yes. Echo goes off before the question's raw mode
    // begins, so a key typed straight after the answer is never shown. The launch
    // puts it back when it has asked all it will, and `Prechat` does on any exit.
    if let Err(e) = asker.pre.hide_typing() {
        eprintln!("fusor: cannot hide key input: {e}");
        return Err(exit::FAILED);
    }
    after(asker.pre.ask(question, asker.input).await)
        .finish(&folder, || accept(paths, &process.fs, Some(&drawn)))
}

pub(crate) fn trust_question(folder: &Path, cwd: &Path, rules: &FolderRules) -> Question {
    let mut text = vec![
        "Do you trust the files in this folder?".into(),
        String::new(),
        format!("  {}", shown_safely(&folder.to_string_lossy())),
    ];
    if let Ok(relative) = cwd.strip_prefix(folder)
        && !relative.as_os_str().is_empty()
    {
        let path = shown_safely(&relative.to_string_lossy());
        text.push(format!(
            "You are in {path}; trust is decided for the whole project."
        ));
    }
    text.push(String::new());
    for (file, error) in &rules.unread {
        let error = shown_safely(error);
        text.push(format!(
            "fusor: {file} in this folder could not be read ({error}). It contributes no rules."
        ));
    }
    let shown = rules.shown();
    let (marked, footer) = if shown.is_empty() {
        text.extend([
            "Fusor will load this folder's instruction files, including ones added later,".into(),
            "and the model reads them as your own instructions. Its settings approve no".into(),
            "command and set no permission mode today. If that changes, Fusor asks before".into(),
            "using them.".into(),
        ]);
        (Some(0), "Enter chooses the marked row. ↑ ↓ or 1 to 3 move.")
    } else {
        text.push("This folder's settings would let Fusor act without asking you:".into());
        text.push(String::new());
        for (rule, file) in shown.iter().take(5) {
            let (label, value) = match rule {
                Rule::Allow(s) => ("allow rule", shown_rule(s)),
                Rule::Mode(m) => ("permission mode", shown_rule(m)),
            };
            text.push(format!("  {label:<18}{value:<28} {file}"));
        }
        if shown.len() > 5 {
            text.push(format!("  and {} more", shown.len() - 5));
        }
        text.extend([
            String::new(),
            "A command an allow rule approves runs with no question, and can run code".into(),
            "from this folder. Fusor will also load the folder's instruction files, and".into(),
            "the model reads them as your own instructions. Trust only code you know.".into(),
        ]);
        (None, "No row is marked. Press ↑ ↓ or 1 to 3, then Enter.")
    };
    Question {
        text,
        rows: [
            "Yes, for this session only",
            "No, start without this folder's files",
            "Quit",
        ]
        .map(|label| Row {
            label: label.into(),
            detail: None,
            not_offered: None,
        })
        .into(),
        marked,
        footer: footer.into(),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TrustAnswer {
    Session,
    Without,
    Quit,
}

pub(crate) fn after(row: Answer) -> TrustAnswer {
    match row {
        Answer::Row(0) => TrustAnswer::Session,
        Answer::Row(1) => TrustAnswer::Without,
        Answer::Row(_) | Answer::Esc | Answer::Interrupt => TrustAnswer::Quit,
    }
}

impl TrustAnswer {
    fn line(&self, folder: &Path) -> String {
        let path = shown_safely(&folder.to_string_lossy());
        match self {
            Self::Session => format!("Trusted {path} for this session."),
            Self::Without => {
                "Started without this folder's files. The lead works alone here.".into()
            }
            Self::Quit => format!("Not started: {path} is not trusted."),
        }
    }

    fn finish(self, folder: &Path, accepted: impl FnOnce() -> Accepted) -> Result<Folder, u8> {
        // A session without the folder's files says it started once the launch has.
        if self != Self::Without {
            eprintln!("{}", self.line(folder));
        }
        match self {
            Self::Session => Ok(Folder::With(Trusted {
                view: TrustView::run_grant_only(folder),
                how: How::Session,
                tree: false,
                accepted: Some(Arc::new(accepted())),
            })),
            Self::Without => Ok(Folder::Without),
            Self::Quit => Err(exit::UNTRUSTED),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::fs;
    use std::io;
    use std::path::PathBuf;
    use std::time::Instant;

    use fusor_tui::ask::Asking;

    use super::*;

    const READ: &str = r#"{"permissions":{"allow":["Read"]}}"#;

    #[test]
    fn a_rule_written_between_the_check_and_the_load_is_not_applied() {
        struct Changing {
            fs: fusor_config::StdFs,
            file: PathBuf,
            reads: RefCell<BTreeMap<PathBuf, usize>>,
        }
        impl ReadFs for Changing {
            fn read(&self, p: &Path) -> io::Result<Vec<u8>> {
                self.read_bounded(p, u64::MAX)
            }
            fn read_bounded(&self, p: &Path, cap: u64) -> io::Result<Vec<u8>> {
                let result = self.fs.read_bounded(p, cap);
                let mut reads = self.reads.borrow_mut();
                let n = reads.entry(p.to_owned()).or_default();
                *n += 1;
                if p == self.file && *n == 1 {
                    fs::write(p, r#"{"permissions":{"allow":["Read","Bash"]}}"#).unwrap();
                }
                result
            }
            fn exists(&self, p: &Path) -> bool {
                self.fs.exists(p)
            }
            fn read_dir(&self, p: &Path) -> io::Result<Vec<PathBuf>> {
                self.fs.read_dir(p)
            }
            fn canonicalize(&self, p: &Path) -> io::Result<PathBuf> {
                self.fs.canonicalize(p)
            }
        }
        let (_dir, paths, fs) = project();
        let file = paths.project_root.join(".claude/settings.json");
        fs::write(&file, READ).unwrap();
        let accepted = accept(&paths, &fs, None);
        let changing = Changing {
            fs,
            file,
            reads: RefCell::default(),
        };
        let load = || {
            load_checked(
                &paths,
                &changing,
                TrustState::Trusted,
                None,
                Some(&accepted),
            )
        };
        let allow = load().unwrap().0.permissions().allow;
        assert_eq!(allow.len(), 1);
        assert_eq!(allow[0].0, "Read");
        for (_, file) in fusor_config::PROJECT_SETTINGS_FILES {
            assert_eq!(changing.reads.borrow()[&paths.project_root.join(file)], 1);
        }
        assert!(matches!(load(), Err(GainedRule(_))));
    }

    #[test]
    fn the_launchs_own_load_refuses_a_mode_that_was_not_accepted() {
        let (_dir, paths, fs) = project();
        let file = paths.project_root.join(".claude/settings.json");
        fs::write(&file, READ).unwrap();
        let accepted = accept(&paths, &fs, None);
        fs::write(
            file,
            r#"{"permissions":{"allow":["Read"],"defaultMode":"acceptEdits"}}"#,
        )
        .unwrap();
        assert!(matches!(
            load_checked(&paths, &fs, TrustState::Trusted, None, Some(&accepted)),
            Err(GainedRule(_))
        ));
    }

    fn project() -> (
        tempfile::TempDir,
        fusor_config::ConfigPaths,
        fusor_config::StdFs,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().canonicalize().unwrap();
        let root = home.join("project");
        fs::create_dir_all(root.join(".claude")).unwrap();
        let env = std::collections::BTreeMap::from([("HOME".into(), home.display().to_string())]);
        let fs = fusor_config::StdFs::new(&env);
        let mut paths = fusor_config::ConfigPaths::from_env(&env, &root, &fs);
        paths.managed_dir = None;
        (dir, paths, fs)
    }

    #[test]
    fn the_rules_accepted_are_the_rules_the_question_drew() {
        let (_dir, paths, fs) = project();
        let file = paths.project_root.join(".claude/settings.json");
        fs::write(&file, r#"{"permissions":{"allow":["Read"]}}"#).unwrap();
        let drawn = folder_rules(&paths, &fs);
        fs::write(file, r#"{"permissions":{"allow":["Read","Bash"]}}"#).unwrap();
        let accepted = accept(&paths, &fs, Some(&drawn));
        assert_eq!(accepted.rules, drawn.counted(true));
        assert_eq!(accept(&paths, &fs, None).rules.len(), 2);
    }

    #[test]
    fn an_untracked_local_file_is_left_out_of_the_accepted_rules() {
        let (_dir, paths, fs) = project();
        assert!(
            std::process::Command::new("git")
                .env_clear()
                .env("HOME", &paths.home)
                .env("PATH", std::env::var_os("PATH").unwrap())
                .args(["init", "-q"])
                .arg(&paths.project_root)
                .status()
                .unwrap()
                .success()
        );
        fs::write(
            paths.project_root.join(".claude/settings.local.json"),
            r#"{"permissions":{"allow":["Bash"]}}"#,
        )
        .unwrap();
        let drawn = folder_rules(&paths, &fs);
        assert_eq!(drawn.shown().len(), 1);
        let accepted = accept(&paths, &fs, Some(&drawn));
        assert!(!accepted.local);
        assert!(accepted.rules.is_empty());
    }

    fn screen(folder: &Path, cwd: &Path) -> String {
        let asking = Asking::new(trust_question(folder, cwd, &rules_in("{}")), Instant::now());
        let lines: Vec<String> = asking.lines(true).iter().map(ToString::to_string).collect();
        lines.join("\n")
    }

    #[test]
    fn a_folder_with_no_rules_gets_the_question_with_a_row_marked() {
        assert_eq!(question("{}").marked, Some(0));
    }

    #[test]
    fn the_first_form_says_fusor_asks_if_that_changes() {
        let root = Path::new("/Users/you/src/app");
        assert_eq!(
            screen(root, root),
            "Do you trust the files in this folder?

  /Users/you/src/app

Fusor will load this folder's instruction files, including ones added later,
and the model reads them as your own instructions. Its settings approve no
command and set no permission mode today. If that changes, Fusor asks before
using them.

❯ 1. Yes, for this session only
  2. No, start without this folder's files
  3. Quit

Enter chooses the marked row. ↑ ↓ or 1 to 3 move."
        );
    }

    #[test]
    fn the_trust_question_fits_80_columns_and_24_rows() {
        let root = Path::new("/Users/you/src/app");
        let q = trust_question(root, &root.join("web"), &rules_in("{}"));
        assert!(q.text.iter().all(|line| line.chars().count() <= 80));
        let asking = Asking::new(q, Instant::now());
        // The height counts the text above the rows too.
        assert_eq!(asking.height(80), 15);
        assert!(asking.fits(80, 24));
        assert!(!asking.fits(80, 12));
    }

    #[test]
    fn a_folder_path_with_escape_sequences_and_direction_marks_is_shown_safely() {
        let root = Path::new("/x\x1b[31m\u{202e}");
        let question = screen(root, &root.join("sub\n\u{200b}"));
        assert!(question.contains("  /x?[31m?\nYou are in sub??;"));
        assert!(!question.contains(['\x1b', '\u{202e}']));
        assert_eq!(
            TrustAnswer::Session.line(root),
            "Trusted /x?[31m? for this session."
        );
        assert_eq!(
            TrustAnswer::Quit.line(root),
            "Not started: /x?[31m? is not trusted."
        );
    }

    #[test]
    fn a_launch_below_the_folder_says_where_you_are() {
        let root = Path::new("/work");
        assert!(screen(root, &root.join("src/app/web")).contains(
            "  /work\nYou are in src/app/web; trust is decided for the whole project.\n\n"
        ));
    }

    #[test]
    fn the_question_names_nothing_else_from_the_folder() {
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("project");
        assert!(
            std::process::Command::new("git")
                .env_clear()
                .env("HOME", home.path())
                .env("PATH", std::env::var_os("PATH").unwrap())
                .args(["init", "-q", "-b", "CANARY-BRANCH"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        fs::write(root.join("CLAUDE.md"), "CANARY-INSTRUCTION").unwrap();
        fs::create_dir(root.join(".claude")).unwrap();
        fs::write(
            root.join(".claude/settings.json"),
            r#"{"model":"CANARY-MODEL","env":{"X":"CANARY-ENV"}}"#,
        )
        .unwrap();
        assert!(!screen(&root, &root).contains("CANARY"));
        let fs = fusor_config::StdFs::new(&Default::default());
        let paths = ConfigPaths::from_env(&Default::default(), &root, &fs);
        let q = trust_question(&root, &root, &folder_rules(&paths, &fs));
        assert!(!q.text.join("\n").contains("CANARY"));
    }

    #[test]
    fn each_row_means_what_it_says() {
        assert_eq!(after(Answer::Row(0)), TrustAnswer::Session);
        for answer in [Answer::Row(2), Answer::Esc, Answer::Interrupt] {
            let chosen = after(answer);
            assert_eq!(chosen, TrustAnswer::Quit);
            assert!(matches!(
                chosen.finish(Path::new("/x"), || panic!()),
                Err(3)
            ));
        }
    }

    #[test]
    fn session_trust_covers_one_folder() {
        let (_dir, paths, fs) = project();
        let root = &paths.project_root;
        let drawn = folder_rules(&paths, &fs);
        let Folder::With(trusted) = after(Answer::Row(0))
            .finish(root, || accept(&paths, &fs, Some(&drawn)))
            .unwrap()
        else {
            panic!("the first row must trust this folder");
        };
        assert!(!trusted.tree);
        assert!(matches!(trusted.how, How::Session));
        assert_eq!(trusted.view, TrustView::run_grant_only(root));
    }

    fn rules_in(json: &str) -> FolderRules {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join(".git")).unwrap();
        fs::create_dir(root.join(".claude")).unwrap();
        fs::write(root.join(".claude/settings.local.json"), json).unwrap();
        let fs = fusor_config::StdFs::new(&Default::default());
        let paths = fusor_config::ConfigPaths::from_env(&Default::default(), root, &fs);
        folder_rules(&paths, &fs)
    }

    fn question(json: &str) -> Question {
        let root = Path::new("/work");
        trust_question(root, root, &rules_in(json))
    }

    #[test]
    fn a_folder_with_an_allow_rule_or_a_mode_shows_them_and_marks_no_row() {
        for (json, row) in [
            (
                r#"{"permissions":{"allow":["Bash(touch *)"]}}"#,
                "  allow rule        Bash(touch *)                .claude/settings.local.json",
            ),
            (
                r#"{"permissions":{"defaultMode":"plan"}}"#,
                "  permission mode   plan                         .claude/settings.local.json",
            ),
        ] {
            let q = question(json);
            assert_eq!(q.marked, None);
            assert_eq!(q.text[6], row);
            assert_eq!(
                q.footer,
                "No row is marked. Press ↑ ↓ or 1 to 3, then Enter."
            );
            assert!(Asking::new(q, Instant::now()).fits(80, 24));
        }
        assert_eq!(question("{}").marked, Some(0));
    }

    fn with_allow(rules: &[String]) -> Question {
        question(&serde_json::json!({"permissions":{"allow":rules}}).to_string())
    }

    #[test]
    fn the_rules_are_shown_cut_and_with_control_characters_replaced() {
        let bad = format!("\x1b[2J\n\u{202e}{}", "a".repeat(194));
        let q = with_allow(&[bad.clone(), bad + "b"]);
        let prefix = format!("?[2J??{}…", "a".repeat(74));
        assert!(q.text[6].contains(&format!("{prefix} (+120 more)")));
        assert!(q.text[7].contains(&format!("{prefix} (+121 more)")));
        assert!(
            !q.text
                .iter()
                .any(|s| s.contains(['\x1b', '\n', '\u{202e}']))
        );
    }

    #[test]
    fn a_folders_env_is_not_shown_and_not_counted() {
        let json = r#"{"env":{"ENV-CANARY":"SECRET-CANARY"},"permissions":{"allow":["Read"]}}"#;
        assert_eq!(rules_in(json).counted(true).len(), 1);
        let text = question(json).text.join("\n");
        assert!(text.contains("Read"));
        assert!(!text.contains("CANARY"));
    }

    #[test]
    fn more_than_five_rules_are_counted() {
        let rules: Vec<_> = (0..12).map(|i| format!("Bash(cmd {i})")).collect();
        let q = with_allow(&rules);
        assert_eq!(
            q.text
                .iter()
                .filter(|s| s.starts_with("  allow rule"))
                .count(),
            5
        );
        assert_eq!(q.text[11].trim(), "and 7 more");
        assert!(Asking::new(q, Instant::now()).fits(80, 24));
    }

    #[test]
    fn long_rules_wrap_or_require_a_taller_window_at_80_by_24() {
        let rules: Vec<_> = (0..5)
            .map(|i| format!("Bash({i} {})", "abc ".repeat(30)))
            .collect();
        let small = Asking::new(with_allow(&rules[..3]), Instant::now());
        assert!(small.fits(80, 24));
        assert!(small.lines(true).iter().all(|line| line.width() <= 80));
        let large = Asking::new(with_allow(&rules), Instant::now());
        assert!(!large.fits(80, 24));
        assert_eq!(
            large.lines(false)[0].to_string(),
            "Make the window taller to answer."
        );
        assert!(large.fits(80, large.height(80)));
        assert_eq!(
            large
                .lines(true)
                .iter()
                .filter(|l| l.to_string().contains("more)"))
                .count(),
            5
        );
    }

    #[test]
    fn a_folders_env_alone_does_not_stop_the_question() {
        assert_eq!(question(r#"{"env":{"X":"CANARY"}}"#).marked, Some(0));
    }

    #[test]
    fn the_question_has_three_rows_and_no_means_without() {
        let root = Path::new("/work");
        let question = trust_question(root, root, &rules_in("{}"));
        assert_eq!(question.rows.len(), 3);
        assert_eq!(after(Answer::Row(0)), TrustAnswer::Session);
        assert_eq!(after(Answer::Row(2)), TrustAnswer::Quit);
        let answer = after(Answer::Row(1));
        assert_eq!(answer, TrustAnswer::Without);
        assert_eq!(
            answer.line(root),
            "Started without this folder's files. The lead works alone here."
        );
        let folder = answer.finish(root, || panic!()).unwrap();
        assert!(matches!(folder, Folder::Without));
        let first = folder.first_run(root);
        assert_eq!(first.trust, "none (this folder's files are not loaded)");
        assert_eq!(first.notes, [after(Answer::Row(1)).line(root)]);
    }

    #[test]
    fn no_trust_asks_nothing() {
        use clap::Parser;
        let home = tempfile::tempdir().unwrap();
        let root = home.path().join("project");
        fs::create_dir(&root).unwrap();
        let env =
            std::collections::BTreeMap::from([("HOME".into(), home.path().display().to_string())]);
        let fs = fusor_config::StdFs::new(&env);
        let paths = fusor_config::ConfigPaths::from_env(&env, &root, &fs);
        fs::create_dir(&paths.fusor_dir).unwrap();
        fs::write(paths.fusor_dir.join("trust.json"), "broken").unwrap();
        let process = Process { env, fs, paths };
        let args = crate::Cli::parse_from(["fusor", "--no-trust"]).run;
        assert!(matches!(
            existing(&process, &args),
            Ok(Some(Folder::Without))
        ));
    }

    #[test]
    fn the_home_directory_the_root_and_above_home_get_no_question() {
        let home = Path::new("/Users/you");
        for folder in ["/Users/you", "/", "/Users"] {
            assert_eq!(
                broad_start(Path::new(folder), home, Path::new(folder)),
                Some(format!(
                    "Fusor never trusts {folder} itself, since that would cover everything below it. Your own settings and instructions still apply."
                ))
            );
        }
        assert_eq!(
            broad_start(&home.join("project"), home, &home.join("project")),
            None
        );
    }

    #[test]
    fn below_a_home_that_holds_git_the_line_says_whose_project_this_is() {
        let home = Path::new("/Users/you");
        assert_eq!(
            broad_start(home, home, &home.join("notes/\x1b[31mtoday")),
            Some(
                "fusor: /Users/you/notes/?[31mtoday is part of the project at /Users/you, the \
                 nearest folder above it that holds .git, and Fusor never trusts /Users/you \
                 itself, since that would cover everything below it. Your own settings and \
                 instructions still apply."
                    .into()
            )
        );
    }

    #[test]
    fn a_terminal_that_cannot_draw_the_question_is_never_asked() {
        for term in [None, Some(""), Some("dumb")] {
            assert!(!can_ask(term), "{term:?}");
        }
        assert!(can_ask(Some("xterm-256color")));
        assert!(can_ask(Some("vt100")));
    }

    /// The question's file errors and allow rows.
    fn file_lines(make: impl FnOnce(&Path)) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for d in [".git", ".claude", ".fusor"] {
            fs::create_dir(root.join(d)).unwrap();
        }
        make(root);
        let fs = fusor_config::StdFs::new(&Default::default());
        let paths = fusor_config::ConfigPaths::from_env(&Default::default(), root, &fs);
        trust_question(root, root, &folder_rules(&paths, &fs))
            .text
            .into_iter()
            .filter(|s| s.starts_with("fusor: ") || s.starts_with("  allow rule"))
            .collect()
    }

    fn unread(file: &str, error: &str) -> String {
        format!(
            "fusor: {file} in this folder could not be read ({error}). It contributes no rules."
        )
    }

    #[test]
    fn a_settings_file_that_could_not_be_read_whole_is_named_in_the_question() {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(file_lines(|_| {}), Vec::<String>::new());
        let ok = |root: &Path| {
            fs::write(root.join(".claude/settings.json"), r#"{"env":{"X":"1"}}"#).unwrap();
        };
        assert_eq!(file_lines(ok), Vec::<String>::new());

        let no_permission = |root: &Path| {
            let file = root.join(".claude/settings.json");
            fs::write(&file, "{}").unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o000)).unwrap();
        };
        assert_eq!(
            file_lines(no_permission),
            [unread(
                ".claude/settings.json",
                "Permission denied (os error 13)"
            )]
        );
        let too_large = |root: &Path| {
            fs::write(root.join(".fusor/settings.json"), vec![b' '; (1 << 20) + 1]).unwrap();
        };
        assert_eq!(
            file_lines(too_large),
            [unread(".fusor/settings.json", "larger than 1 MiB")]
        );
        let pipe = |root: &Path| {
            let file = root.join(".claude/settings.local.json");
            let made = std::process::Command::new("mkfifo").arg(file).status();
            assert!(made.unwrap().success());
        };
        assert_eq!(
            file_lines(pipe),
            [unread(".claude/settings.local.json", "not a regular file")]
        );
        let not_json = |root: &Path| {
            fs::write(
                root.join(".claude/settings.json"),
                "{\"permissions\": \x1b[31m",
            )
            .unwrap();
        };
        let lines = file_lines(not_json);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].starts_with(
                "fusor: .claude/settings.json in this folder could not be read (invalid JSON: "
            ),
            "{lines:?}"
        );
        assert!(!lines[0].contains('\x1b'), "{lines:?}");
        let not_an_object =
            |root: &Path| fs::write(root.join(".claude/settings.json"), "[]").unwrap();
        assert_eq!(
            file_lines(not_an_object),
            [unread(".claude/settings.json", "not a JSON object")]
        );
    }

    // Case A: the file was read. One entry is of the wrong type, and trust applies the other.
    #[test]
    fn a_file_with_a_skipped_entry_was_read_and_its_rule_is_a_rule() {
        let skipped = |root: &Path| {
            fs::write(
                root.join(".claude/settings.json"),
                r#"{"permissions":{"allow":[1,"Bash(ls)"]}}"#,
            )
            .unwrap();
        };
        assert_eq!(
            file_lines(skipped),
            ["  allow rule        Bash(ls)                     .claude/settings.json"]
        );
    }

    // Case B: one file was not read, and another approves a command. Both are said.
    #[test]
    fn an_unread_file_does_not_hide_a_rule_in_another_file() {
        let both = |root: &Path| {
            fs::write(root.join(".claude/settings.local.json"), "{broken").unwrap();
            fs::write(
                root.join(".claude/settings.json"),
                r#"{"permissions":{"allow":["Bash(touch *)"]}}"#,
            )
            .unwrap();
        };
        let lines = file_lines(both);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with(
                "fusor: .claude/settings.local.json in this folder could not be read (invalid \
                 JSON: "
            ),
            "{lines:?}"
        );
        assert!(lines[0].ends_with("It contributes no rules."), "{lines:?}");
        assert_eq!(
            lines[1],
            "  allow rule        Bash(touch *)                .claude/settings.json"
        );
    }

    // Read, of the wrong shape, and dropped by a trusted load too: nothing to refuse.
    #[test]
    fn a_permissions_value_of_the_wrong_shape_is_asked_about() {
        for json in [
            r#"{"permissions":"x"}"#,
            r#"{"permissions":{"allow":"Bash"}}"#,
        ] {
            let wrong = |root: &Path| fs::write(root.join(".claude/settings.json"), json).unwrap();
            assert_eq!(file_lines(wrong), Vec::<String>::new(), "{json}");
        }
    }
}
