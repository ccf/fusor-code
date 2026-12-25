//! A merge question is about the reviewed files. The folder is only a
//! label here. Nothing in its checkout supplies the preview.

use fusor_agent::approval::MergeCause;
use fusor_agent::{ApprovalRequest, Asker};
use fusor_protocol::task::ProtectedClass;
use fusor_secrets::Scanner;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use crate::card::{Card, Choice};
use crate::delegation::{shown_text, task_title};

fn why(cause: &MergeCause, scanner: Option<&Scanner>) -> String {
    use ProtectedClass::*;
    match cause {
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
            if file.causes.is_empty() {
                explain(&file.path, "needs your approval before the merge.");
            }
            for cause in &file.causes {
                explain(&file.path, &why(cause, scanner));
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
    card.answers.push(Choice::new("n", "No", "no"));
    card.answers
        .push(Choice::new("Tab", "No, and say why", "no, and why"));
    card
}

pub(super) fn paths(req: &ApprovalRequest) -> impl Iterator<Item = &str> {
    req.input["paths"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
}
