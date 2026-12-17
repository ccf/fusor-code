//! The folder decision made before a launch applies any project settings.

use std::io::IsTerminal;
use std::path::Path;

use fusor_config::{FolderRules, TrustState, TrustView, folder_rules, too_broad};
use fusor_tui::ask::{Answer, Question, Row};
use fusor_tui::{FirstRun, shown_safely};

use crate::headless::RunArgs;
use crate::prechat::Asker;
use crate::{Launch as Process, exit, trust_cmd};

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
/// be drawn, and the launch would wait on it for ever. The launch question and the
/// defaults question keep to this too.
pub(crate) fn can_ask(term: Option<&str>) -> bool {
    !matches!(term, None | Some("" | "dumb"))
}

/// Why the folder gets no question, one line each; none when it is asked. A settings file
/// that is there and was not read at all (no permission, over the cap, not a regular
/// file, not a JSON object) is one reason: the question would say what the folder's
/// settings approve, and Fusor has not seen them. A rule or a mode in a file that was read
/// is another, and one does not hide the other. With `--trust` a load skips the file it
/// cannot read and applies the rest, and the lines say no more than that.
fn refusal_lines(rules: &FolderRules) -> Vec<String> {
    let mut lines: Vec<String> = rules
        .unread
        .iter()
        .map(|(file, error)| {
            let error = shown_safely(error);
            format!(
                "fusor: {file} in this folder could not be read ({error}), so Fusor does not \
                 ask about this folder here. Fix or remove that file; --trust starts without \
                 that file's settings for one run."
            )
        })
        .collect();
    lines.extend(check_rules(rules).err().map(str::to_owned));
    lines
}

fn check_rules(rules: &FolderRules) -> Result<(), &'static str> {
    rules.shown().is_empty().then_some(()).ok_or(
        "fusor: its settings approve commands or set a permission mode, so Fusor does not \
         ask about it here yet. Read its settings files first; --trust uses them for one run, \
         and --no-trust starts without them.",
    )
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
    let lines = refusal_lines(&folder_rules(paths, &process.fs));
    if !lines.is_empty() {
        let code = refused(&folder);
        for line in lines {
            eprintln!("{line}");
        }
        return Err(code);
    }
    let question = trust_question(&folder, &paths.cwd);
    // A key prompt can follow a Yes. Echo goes off before the question's raw mode
    // begins, so a key typed straight after the answer is never shown. The launch
    // puts it back when it has asked all it will, and `Prechat` does on any exit.
    if let Err(e) = asker.pre.hide_typing() {
        eprintln!("fusor: cannot hide key input: {e}");
        return Err(exit::FAILED);
    }
    after(asker.pre.ask(question, asker.input).await).finish(&folder)
}

pub(crate) fn trust_question(folder: &Path, cwd: &Path) -> Question {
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
    text.extend([
        String::new(),
        "Fusor will load this folder's instruction files, including ones added later,".into(),
        "and the model reads them as your own instructions. Its settings approve no".into(),
        "command and set no permission mode today.".into(),
    ]);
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
        marked: Some(0),
        footer: "Enter chooses the marked row. ↑ ↓ or 1 to 3 move.".into(),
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

    fn finish(self, folder: &Path) -> Result<Folder, u8> {
        // A session without the folder's files says it started once the launch has.
        if self != Self::Without {
            eprintln!("{}", self.line(folder));
        }
        match self {
            Self::Session => Ok(Folder::With(Trusted {
                view: TrustView::run_grant_only(folder),
                how: How::Session,
                tree: false,
            })),
            Self::Without => Ok(Folder::Without),
            Self::Quit => Err(exit::UNTRUSTED),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use fusor_tui::ask::Asking;

    use super::*;

    fn screen(folder: &Path, cwd: &Path) -> String {
        let asking = Asking::new(trust_question(folder, cwd), Instant::now());
        let lines: Vec<String> = asking.lines(true).iter().map(ToString::to_string).collect();
        lines.join("\n")
    }

    #[test]
    fn a_folder_with_no_rules_gets_the_question_with_a_row_marked() {
        let root = Path::new("/Users/you/src/app");
        assert_eq!(
            screen(root, root),
            "Do you trust the files in this folder?

  /Users/you/src/app

Fusor will load this folder's instruction files, including ones added later,
and the model reads them as your own instructions. Its settings approve no
command and set no permission mode today.

❯ 1. Yes, for this session only
  2. No, start without this folder's files
  3. Quit

Enter chooses the marked row. ↑ ↓ or 1 to 3 move."
        );
    }

    #[test]
    fn the_trust_question_fits_80_columns_and_24_rows() {
        let root = Path::new("/Users/you/src/app");
        let q = trust_question(root, &root.join("web"));
        assert!(q.text.iter().all(|line| line.chars().count() <= 80));
        let asking = Asking::new(q, Instant::now());
        // The height counts the text above the rows too.
        assert_eq!(asking.height(80), 14);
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
    }

    #[test]
    fn each_row_means_what_it_says() {
        assert_eq!(after(Answer::Row(0)), TrustAnswer::Session);
        for answer in [Answer::Row(2), Answer::Esc, Answer::Interrupt] {
            let chosen = after(answer);
            assert_eq!(chosen, TrustAnswer::Quit);
            assert!(matches!(chosen.finish(Path::new("/x")), Err(3)));
        }
    }

    #[test]
    fn session_trust_covers_one_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let Folder::With(trusted) = after(Answer::Row(0)).finish(root).unwrap() else {
            panic!("the first row must trust this folder");
        };
        assert!(!trusted.tree);
        assert!(matches!(trusted.how, How::Session));
        assert_eq!(trusted.view, TrustView::run_grant_only(root));
    }

    fn may_ask(json: &str) -> Result<(), &'static str> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join(".git")).unwrap();
        fs::create_dir(root.join(".claude")).unwrap();
        fs::write(root.join(".claude/settings.local.json"), json).unwrap();
        let fs = fusor_config::StdFs::new(&Default::default());
        let paths = fusor_config::ConfigPaths::from_env(&Default::default(), root, &fs);
        check_rules(&fusor_config::folder_rules(&paths, &fs))
    }

    #[test]
    fn a_folder_with_an_allow_rule_or_a_mode_is_not_asked_and_gets_the_added_line() {
        for json in [
            r#"{"permissions":{"allow":["Bash(touch *)"]}}"#,
            r#"{"permissions":{"defaultMode":"plan"}}"#,
        ] {
            assert_eq!(
                may_ask(json),
                Err(
                    "fusor: its settings approve commands or set a permission mode, \
                so Fusor does not ask about it here yet. Read its settings files first; --trust uses them for one run, and --no-trust starts without them."
                )
            );
        }
        assert_eq!(may_ask("{}"), Ok(()));
    }

    #[test]
    fn a_folders_env_alone_does_not_stop_the_question() {
        assert_eq!(may_ask(r#"{"env":{"X":"CANARY"}}"#), Ok(()));
    }

    #[test]
    fn the_question_has_three_rows_and_no_means_without() {
        let root = Path::new("/work");
        let question = trust_question(root, root);
        assert_eq!(question.rows.len(), 3);
        assert_eq!(after(Answer::Row(0)), TrustAnswer::Session);
        assert_eq!(after(Answer::Row(2)), TrustAnswer::Quit);
        let answer = after(Answer::Row(1));
        assert_eq!(answer, TrustAnswer::Without);
        assert_eq!(
            answer.line(root),
            "Started without this folder's files. The lead works alone here."
        );
        let folder = answer.finish(root).unwrap();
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

    /// The lines `attended` adds to the refusal once `make` has written the folder's files.
    /// None means the question is asked.
    fn refusals(make: impl FnOnce(&Path)) -> Vec<String> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for d in [".git", ".claude", ".fusor"] {
            fs::create_dir(root.join(d)).unwrap();
        }
        make(root);
        let fs = fusor_config::StdFs::new(&Default::default());
        let paths = fusor_config::ConfigPaths::from_env(&Default::default(), root, &fs);
        refusal_lines(&fusor_config::folder_rules(&paths, &fs))
    }

    fn unread(file: &str, error: &str) -> String {
        format!(
            "fusor: {file} in this folder could not be read ({error}), so Fusor does not ask \
             about this folder here. Fix or remove that file; --trust starts without that \
             file's settings for one run."
        )
    }

    const APPROVES: &str = "fusor: its settings approve commands or set a permission mode, so \
                            Fusor does not ask about it here yet. Read its settings files first; \
                            --trust uses them for one run, and --no-trust starts without them.";

    #[test]
    fn a_settings_file_that_could_not_be_read_whole_is_not_asked_about_and_is_named() {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(refusals(|_| {}), Vec::<String>::new());
        let ok = |root: &Path| {
            fs::write(root.join(".claude/settings.json"), r#"{"env":{"X":"1"}}"#).unwrap();
        };
        assert_eq!(refusals(ok), Vec::<String>::new());

        let no_permission = |root: &Path| {
            let file = root.join(".claude/settings.json");
            fs::write(&file, "{}").unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o000)).unwrap();
        };
        assert_eq!(
            refusals(no_permission),
            [unread(
                ".claude/settings.json",
                "Permission denied (os error 13)"
            )]
        );
        let too_large = |root: &Path| {
            fs::write(root.join(".fusor/settings.json"), vec![b' '; (1 << 20) + 1]).unwrap();
        };
        assert_eq!(
            refusals(too_large),
            [unread(".fusor/settings.json", "larger than 1 MiB")]
        );
        let pipe = |root: &Path| {
            let file = root.join(".claude/settings.local.json");
            let made = std::process::Command::new("mkfifo").arg(file).status();
            assert!(made.unwrap().success());
        };
        assert_eq!(
            refusals(pipe),
            [unread(".claude/settings.local.json", "not a regular file")]
        );
        let not_json = |root: &Path| {
            fs::write(
                root.join(".claude/settings.json"),
                "{\"permissions\": \x1b[31m",
            )
            .unwrap();
        };
        let lines = refusals(not_json);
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
            refusals(not_an_object),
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
        assert_eq!(refusals(skipped), [APPROVES]);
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
        let lines = refusals(both);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].starts_with(
                "fusor: .claude/settings.local.json in this folder could not be read (invalid \
                 JSON: "
            ),
            "{lines:?}"
        );
        assert!(
            lines[0].ends_with("--trust starts without that file's settings for one run."),
            "{lines:?}"
        );
        assert_eq!(lines[1], APPROVES);
    }

    // Read, of the wrong shape, and dropped by a trusted load too: nothing to refuse.
    #[test]
    fn a_permissions_value_of_the_wrong_shape_is_asked_about() {
        for json in [
            r#"{"permissions":"x"}"#,
            r#"{"permissions":{"allow":"Bash"}}"#,
        ] {
            let wrong = |root: &Path| fs::write(root.join(".claude/settings.json"), json).unwrap();
            assert_eq!(refusals(wrong), Vec::<String>::new(), "{json}");
        }
    }
}
