//! The folder decision made before a launch applies any project settings.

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

impl Trusted {
    pub fn first_run(&self, folder: &Path) -> FirstRun {
        let trust = match self.how {
            How::Remembered => "remembered",
            How::Session => "this session",
        };
        let mut notes = Vec::new();
        if !self.tree {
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
         `fusor trust {r}` to trust it, or pass --trust to trust it for this run only."
    );
    exit::UNTRUSTED
}

fn existing(process: &Process, args: &RunArgs) -> Result<Option<Folder>, u8> {
    let paths = &process.paths;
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

fn broad_refusal(folder: &Path, home: &Path) -> Option<(u8, String)> {
    too_broad(folder, home).then(|| {
        let path = shown_safely(&folder.to_string_lossy());
        let line = format!(
            "fusor: Fusor never trusts {path} itself, since that would cover \
            everything below it. Start it in a project folder."
        );
        (exit::UNTRUSTED, line)
    })
}

fn check_rules(rules: &FolderRules) -> Result<(), &'static str> {
    rules.shown().is_empty().then_some(()).ok_or(
        "fusor: its settings approve commands or set a permission mode, so Fusor does not \
         ask about it here yet. Read its settings files first; --trust uses them for one run.",
    )
}

pub(crate) async fn attended(
    process: &Process,
    args: &RunArgs,
    asker: Asker<'_>,
) -> Result<Folder, u8> {
    if args.trust {
        return unattended(process, args);
    }
    let paths = &process.paths;
    let (folder, home) = trust_cmd::canonical_paths(paths)?;
    if let Some((code, line)) = broad_refusal(&folder, &home) {
        eprintln!("{line}");
        return Err(code);
    }
    if let Some(trust) = existing(process, args)? {
        return Ok(trust);
    }
    if let Err(line) = check_rules(&folder_rules(paths, &process.fs)) {
        let code = refused(&folder);
        eprintln!("{line}");
        return Err(code);
    }
    let question = trust_question(&folder, &paths.cwd);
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
        rows: ["Yes, for this session only", "Quit"]
            .map(|label| Row {
                label: label.into(),
                detail: None,
                not_offered: None,
            })
            .into(),
        marked: Some(0),
        footer: "Enter chooses the marked row. ↑ ↓ or 1 to 2 move.".into(),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TrustAnswer {
    Session,
    Quit,
}

pub(crate) fn after(row: Answer) -> TrustAnswer {
    match row {
        Answer::Row(0) => TrustAnswer::Session,
        Answer::Row(_) | Answer::Esc | Answer::Interrupt => TrustAnswer::Quit,
    }
}

impl TrustAnswer {
    fn line(&self, folder: &Path) -> String {
        let path = shown_safely(&folder.to_string_lossy());
        match self {
            Self::Session => format!("Trusted {path} for this session."),
            Self::Quit => format!("Not started: {path} is not trusted."),
        }
    }

    fn finish(self, folder: &Path) -> Result<Folder, u8> {
        eprintln!("{}", self.line(folder));
        match self {
            Self::Session => Ok(Folder::With(Trusted {
                view: TrustView::run_grant_only(folder),
                how: How::Session,
                tree: false,
            })),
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
        let question = trust_question(folder, cwd);
        let mut lines = question.text.clone();
        lines.push(String::new());
        let asking = Asking::new(question, Instant::now());
        lines.extend(asking.lines(true).iter().map(ToString::to_string));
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
  2. Quit

Enter chooses the marked row. ↑ ↓ or 1 to 2 move."
        );
    }

    #[test]
    fn the_trust_question_fits_80_columns_and_24_rows() {
        let root = Path::new("/Users/you/src/app");
        let q = trust_question(root, &root.join("web"));
        let intro = q.text.len() + 1;
        assert!(q.text.iter().all(|line| line.chars().count() <= 80));
        let asking = Asking::new(q, Instant::now());
        assert!(asking.fits(80, 24));
        assert!(intro + usize::from(asking.height(80)) <= 24);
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
        for answer in [Answer::Row(1), Answer::Esc, Answer::Interrupt] {
            let chosen = after(answer);
            assert_eq!(chosen, TrustAnswer::Quit);
            assert!(matches!(chosen.finish(Path::new("/x")), Err(3)));
        }
    }

    #[test]
    fn session_trust_covers_one_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let Folder::With(trusted) = after(Answer::Row(0)).finish(root).unwrap();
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
                so Fusor does not ask about it here yet. Read its settings files first; --trust uses them for one run."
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
    fn the_home_directory_the_root_and_above_home_get_one_line_and_exit_3() {
        let home = Path::new("/Users/you");
        for folder in ["/Users/you", "/", "/Users"] {
            assert_eq!(
                broad_refusal(Path::new(folder), home),
                Some((
                    3,
                    format!(
                        "fusor: Fusor never trusts {folder} itself, since that would cover everything below it. Start it in a project folder."
                    )
                ))
            );
        }
        assert_eq!(broad_refusal(&home.join("project"), home), None);
    }
}
