//! A merge question is about the reviewed files. The folder is only a
//! label here. Nothing in its checkout supplies the preview.

use fusor_agent::approval::{MergeCause, MergeDiff, MergeFile};
use fusor_agent::{ApprovalRequest, Asker};
use fusor_protocol::task::ProtectedClass;
use fusor_secrets::Scanner;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use crate::card::{Card, Choice};
use crate::delegation::{redacted, shown_text, task_title};
use crate::diff;
use crate::palette::Palette;
use crate::transcript::{Kind, Row};

const LINK: u32 = 0o120000;
const SUBMODULE: u32 = 0o160000;

/// A link target belongs to its tree entry even if the blob is unchanged.
/// A submodule points at a commit, so it has no blob to preview.
fn link_change(file: &MergeFile, scanner: Option<&Scanner>) -> String {
    let target = |value: &str| format!("“{}”", shown_text(value, scanner));
    let entry = |mode, text: Option<&str>| match (mode, text) {
        (LINK, Some(t)) => format!("symbolic link to {}", target(t)),
        (LINK, None) => "symbolic link".to_owned(),
        (SUBMODULE, _) => "Git submodule".to_owned(),
        (0o100755, _) => "executable file".to_owned(),
        _ => "file".to_owned(),
    };
    let (before, after) = match &file.diff {
        MergeDiff::Text { before, after } => (Some(before.as_str()), Some(after.as_str())),
        _ => (None, None),
    };
    match (file.before_mode, file.after_mode) {
        (Some(LINK), Some(LINK)) => match (before, after) {
            (Some(old), Some(new)) => format!(
                "Changes symbolic link from {} to {}",
                target(old),
                target(new)
            ),
            _ => "Changes symbolic link".to_owned(),
        },
        (Some(SUBMODULE), Some(SUBMODULE)) => "Updates Git submodule".to_owned(),
        (Some(old), Some(new)) => {
            format!("Replaces {} with {}", entry(old, before), entry(new, after))
        }
        (Some(old), None) => format!("Deletes {}", entry(old, before)),
        (None, Some(new)) => format!("Creates {}", entry(new, after)),
        (None, None) => unreachable!(),
    }
}

pub(super) fn preview(
    req: &ApprovalRequest,
    scanner: Option<&Scanner>,
    c: &Palette,
) -> diff::Preview {
    let merge = req.details.merge.as_ref();
    let mut preview = diff::for_merge(merge, paths(req), scanner, c);
    let Some(details) = merge else {
        return preview;
    };
    // The shared renderer emits one header per file followed by its diff
    // rows. Keep one shared line budget and preserve ordinary file edits.
    let mut rows = std::mem::take(&mut preview.rows).into_iter().peekable();
    for file in &details.files {
        let Some(header) = rows.next() else { break };
        let modes = [file.before_mode, file.after_mode];
        let regular = modes
            .into_iter()
            .flatten()
            .any(|m| !matches!(m, LINK | SUBMODULE));
        let has_diff = rows.peek().is_some_and(|row| row.diff.is_some());
        if modes.contains(&Some(LINK)) || modes.contains(&Some(SUBMODULE)) {
            let mut header = Line::from(vec![
                Span::raw("  "),
                Span::styled(shown_text(&file.path, scanner), Modifier::BOLD),
                Span::raw(format!(
                    "  {}",
                    shown_text(&link_change(file, scanner), scanner)
                )),
            ]);
            let note = match &file.diff {
                MergeDiff::Text { before, after } if regular && !has_diff && before != after => {
                    if redacted(before, scanner) == redacted(after, scanner) {
                        "The text change is hidden by redaction."
                    } else {
                        "The diff is too large to show."
                    }
                }
                MergeDiff::Text { .. } => "",
                MergeDiff::Unavailable if !regular && !modes.contains(&Some(LINK)) => "",
                MergeDiff::Unavailable => "Fusor could not read the diff.",
                MergeDiff::Withheld => "Fusor withheld this diff to protect private content.",
                MergeDiff::Binary => "This file is binary. No text diff is available.",
                MergeDiff::TooLarge => "The diff is too large to show.",
            };
            if !note.is_empty() {
                header.push_span(Span::styled(format!("  {note}"), c.muted()));
            }
            preview.rows.push(Row::styled(Kind::Prompt, header));
        } else if regular {
            // A path retained only from an earlier version is explained on the card.
            preview.rows.push(header);
            if has_diff
                && let Some(cause) = file
                    .causes
                    .iter()
                    .find(|c| matches!(c, MergeCause::PermissionsOnly { .. }))
            {
                preview
                    .rows
                    .push(Row::styled(Kind::Prompt, why(cause, scanner)));
            }
        }
        while let Some(row) = rows.next_if(|row| row.diff.is_some()) {
            if regular {
                preview.rows.push(row);
            }
        }
    }
    preview
}

fn why(cause: &MergeCause, scanner: Option<&Scanner>) -> String {
    use ProtectedClass::*;
    match cause {
        MergeCause::ChangedAfterApproval => {
            "is not the version you said yes to, so Fusor asks again."
        }
        MergeCause::PermissionsOnly {
            approved_text: true,
        } => "The text differs from the one you said yes to. This merge changes only permissions.",
        MergeCause::PermissionsOnly {
            approved_text: false,
        } => "The text as it is now. This merge changes only permissions.",
        MergeCause::Protected(BuildScripts) => "can run commands on your computer, so you decide.",
        MergeCause::Protected(Ci) => "can change what runs in automated checks.",
        MergeCause::Protected(AgentConfig) => "can change what a coding agent runs.",
        MergeCause::Protected(GitMeta) => "can change how Git handles your files.",
        MergeCause::Protected(ToolConfig) => "can change which commands your tools run.",
        MergeCause::Protected(_) => "is a protected file.",
        MergeCause::InTreeProgram(setting) => {
            return format!(
                "can run when Git uses its {} setting.",
                shown_text(setting, scanner)
            );
        }
    }
    .into()
}

pub(super) fn card(req: &ApprovalRequest, folder: &str, scanner: Option<&Scanner>) -> Card {
    let merge = req.details.merge.as_ref();
    let mut card = Card {
        title: "Fusor wants to merge a sidekick's change".into(),
        ..Default::default()
    };
    if let Asker::Runtime { task } = req.asker {
        let mut change = shown_text(&task.to_string(), scanner);
        if let Some(details) = merge
            && !details.title.is_empty()
        {
            change.push_str("  ");
            change.push_str(&task_title(&details.title, scanner));
        }
        card.facts.push((
            "Change",
            Line::from(Span::styled(shown_text(&change, scanner), Modifier::BOLD)),
        ));
    }
    let mut label = "Why";
    let mut explain = |path: &str, reason: &str| {
        let value = Line::from(vec![
            Span::styled(
                shown_text(path, scanner),
                Modifier::BOLD | Modifier::UNDERLINED,
            ),
            Span::raw(format!(" {reason}")),
        ]);
        let text = value.to_string();
        let safe = shown_text(&text, scanner);
        card.facts.push((
            label,
            if safe == text {
                value
            } else {
                Line::from(safe)
            },
        ));
        label = "";
    };
    if let Some(details) = merge {
        for file in &details.files {
            if file.before_mode.is_none() && file.after_mode.is_none() {
                explain(
                    &file.path,
                    "changed in an earlier version. It is unchanged in this one.",
                );
            }
            if file.causes.is_empty() {
                explain(&file.path, "needs your approval before the merge.");
            }
            for cause in &file.causes {
                if !matches!(cause, MergeCause::PermissionsOnly { .. }) {
                    explain(&file.path, &why(cause, scanner));
                }
            }
        }
    } else {
        // A request without display details only proves the listed paths.
        for path in paths(req) {
            explain(path, "needs your approval before the merge.");
        }
    }
    let raw = req.cwd.to_string_lossy();
    let mut location = shown_text(&raw, scanner);
    if location == raw {
        location = shown_text(folder, scanner);
    }
    if merge.is_some() {
        location.push_str(". It stays as it is: this merges in Fusor's private copy.");
        card.answers
            .push(Choice::new("y", "Yes, merge it there", "yes, merge"));
    } else {
        card.answers
            .push(Choice::new("y", "Yes, merge it", "yes, merge"));
    }
    card.facts.push(("Folder", Line::from(location)));
    if let Some(details) = merge {
        if !details.other_files.is_empty() {
            card.facts
                .push(("Shown", Line::from("Files that need your approval.")));
        }
        card.other_files = details
            .other_files
            .iter()
            .map(|s| shown_text(s, scanner))
            .collect();
    }
    card.answers.push(Choice::new("n", "No", "no"));
    card.answers
        .push(Choice::new("Tab", "No, and say why", "no, and why"));
    card
}

/// Keep the count even at the narrowest width. A long path need not
/// crowd out a shorter one that would still fit.
pub(crate) fn other_files(files: &[String], width: u16) -> String {
    use crate::words::width as cells;
    let count = files.len();
    let noun = if count == 1 { "file" } else { "files" };
    let mut text = format!("This merge includes {count} other {noun}");
    let mut room = usize::from(width).saturating_sub(cells(&text));
    let mut shown = 0;
    for name in files {
        let sep = if shown == 0 { " — " } else { ", " };
        let used = cells(sep) + cells(name);
        let ellipsis = if shown + 1 < count { 2 } else { 0 };
        if used + ellipsis <= room {
            text.push_str(sep);
            text.push_str(name);
            room -= used;
            shown += 1;
        }
    }
    if shown > 0 && shown < count {
        text.push_str(" …");
    }
    text
}

pub(super) fn paths(req: &ApprovalRequest) -> impl Iterator<Item = &str> {
    req.input["paths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
}

#[cfg(test)]
fn mode_recheck_request() -> ApprovalRequest {
    use fusor_agent::approval::{ApprovalDetails, MergeDetails};
    use fusor_protocol::AskClass;
    use fusor_protocol::task::TaskId;

    ApprovalRequest {
        tool: "Merge".into(),
        input: serde_json::json!({"task":"t1", "paths":["build.sh"]}),
        cwd: "/repo".into(),
        reason: "approval required".into(),
        asker: Asker::Runtime { task: TaskId(1) },
        class: AskClass::Person,
        details: ApprovalDetails {
            merge: Some(MergeDetails {
                title: "Make the build script executable".into(),
                files: vec![MergeFile {
                    path: "build.sh".into(),
                    causes: vec![
                        MergeCause::ChangedAfterApproval,
                        MergeCause::Protected(ProtectedClass::BuildScripts),
                    ],
                    before_mode: Some(0o100644),
                    after_mode: Some(0o100755),
                    diff: MergeDiff::Unavailable,
                }],
                other_files: vec![],
            }),
            ..Default::default()
        },
    }
}

#[test]
fn a_mode_recheck_labels_the_text_above_the_diff_without_colour() {
    let (mut app, _rx) = crate::tests::app(&crate::tests::env());
    app.set_colours(false, false, false);
    let changed =
        "The text differs from the one you said yes to. This merge changes only permissions.";
    for (before, approved_text, label) in [
        ("old\n", true, changed),
        ("", true, changed),
        (
            "",
            false,
            "The text as it is now. This merge changes only permissions.",
        ),
    ] {
        let mut req = mode_recheck_request();
        let file = &mut req.details.merge.as_mut().unwrap().files[0];
        file.causes
            .push(MergeCause::PermissionsOnly { approved_text });
        file.diff = MergeDiff::Text {
            before: before.into(),
            after: "now\n".into(),
        };
        let rows = preview(&req, None, &app.palette()).rows;
        assert!(rows[0].text.contains("Becomes executable"));
        assert_eq!(rows[1].text.trim(), label);
        assert!(rows[2].diff.is_some());
        assert!(
            !card(&req, "/repo", None)
                .facts
                .iter()
                .any(|(_, line)| line.to_string().contains(label))
        );
        for width in [60, 100] {
            let lines = crate::render::row_lines(&rows[1..2], width, &app);
            assert!(lines.len() <= if width == 60 { 2 } else { 1 });
            assert!(lines.iter().all(|line| line.width() <= usize::from(width)));
            let text = lines
                .iter()
                .map(|l| l.to_string().trim().to_owned())
                .collect::<Vec<_>>();
            assert_eq!(text.join(" "), label);
        }
    }
}

#[test]
fn a_withheld_recheck_says_why_in_place_of_the_text() {
    let mut req = mode_recheck_request();
    req.details.merge.as_mut().unwrap().files[0].diff = MergeDiff::Withheld;
    let rows = preview(&req, None, &Palette::default()).rows;
    assert_eq!(rows.len(), 1);
    assert!(rows[0].text.contains("Becomes executable"));
    assert!(
        rows[0]
            .text
            .contains("Fusor withheld this diff to protect private content.")
    );
}

#[test]
fn a_second_merge_question_explains_what_changed_alongside_the_original_reason() {
    let mut req = mode_recheck_request();
    let facts = card(&req, "/repo", None).facts;
    for reason in [
        "build.sh is not the version you said yes to, so Fusor asks again.",
        "build.sh can run commands on your computer, so you decide.",
    ] {
        assert!(facts.iter().any(|(_, line)| line.to_string() == reason));
    }

    let scanner = Scanner::empty();
    scanner.learn("TOKEN", "orchard moonlight");
    let render = |req: &ApprovalRequest| {
        preview(req, Some(&scanner), &Palette::default())
            .rows
            .into_iter()
            .map(|row| row.text)
            .collect::<Vec<_>>()
            .join("\n")
    };
    req.details.merge.as_mut().unwrap().files[0].diff = MergeDiff::Text {
        before: "run old orchard moonlight\n".into(),
        after: "run new orchard moonlight\n".into(),
    };
    let shown = render(&req);
    assert!(shown.contains("Becomes executable"), "{shown}");
    assert!(shown.contains("-run old [redacted: TOKEN]"), "{shown}");
    assert!(shown.contains("+run new [redacted: TOKEN]"), "{shown}");
    assert!(!shown.contains("moonlight"));

    req.details.merge.as_mut().unwrap().files[0].diff = MergeDiff::Text {
        before: String::new(),
        after: "large\n".repeat(diff::DIFF_CAP + 1),
    };
    let shown = render(&req);
    assert!(shown.contains("Becomes executable"), "{shown}");
    assert!(shown.contains("too large to show"), "{shown}");
    assert!(!shown.contains("+large"));
}
