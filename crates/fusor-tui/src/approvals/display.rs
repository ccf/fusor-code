//! What an approval says. The original request remains with its waiters.

use fusor_agent::{
    ApprovalCause, ApprovalCoverage, ApprovalRequest, Asker, SkillCommand, command_parts,
};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use super::{asker_label, subject};
use crate::app::App;
use crate::card::{Card, Choice};
use crate::{diff, shown_safely};

/// Locate the cause in the original command before replacing controls. A
/// hard line break is always a separate row, even an empty one.
pub(super) fn command(req: &ApprovalRequest) -> Vec<Line<'static>> {
    if req.tool == "Merge" || diff::has_diff(&req.tool) {
        return Vec::new();
    }
    let text = subject(req);
    if req.tool != "Bash" {
        return vec![Line::from(shown_safely(&text))];
    }
    let mut rows = Vec::new();
    let parts = command_parts(&text);
    let chained = parts.len() > 1;
    for part in parts {
        let underline = chained && part.index.is_some() && part.index == req.details.part;
        let mut source = part.text;
        if !rows.is_empty() {
            source = source.trim_start_matches(' ');
            source = source.strip_prefix('\n').unwrap_or(source);
        }
        for line in source.split('\n') {
            let value = shown_safely(&line.replace('\t', "    "));
            let mut row = Line::default();
            if underline {
                let name = value.trim();
                if !name.is_empty() {
                    let start = value.len() - value.trim_start().len();
                    row.push_span(value[..start].to_owned());
                    row.push_span(Span::styled(name.to_owned(), Modifier::UNDERLINED));
                    row.push_span(value[start + name.len()..].to_owned());
                }
            } else {
                row.push_span(value);
            }
            rows.push(row);
        }
        if part.and
            && let Some(last) = rows.last_mut()
        {
            last.push_span("&&");
        }
    }
    rows
}

pub(super) fn folder(req: &ApprovalRequest) -> String {
    if req.details.private_copy
        && let Asker::Sidekick { task, .. } = req.asker
    {
        return format!("Fusor's private copy for {task}");
    }
    folder_name(&req.cwd, &req.details.home)
}

pub(crate) fn folder_name(root: &std::path::Path, home: &std::path::Path) -> String {
    if home.is_absolute()
        && let Some(rest) = root
            .strip_prefix(home)
            .ok()
            .or_else(|| root.strip_prefix(home.canonicalize().ok()?).ok())
    {
        return if rest.as_os_str().is_empty() {
            "~".into()
        } else {
            format!("~/{}", rest.display())
        };
    }
    root.display().to_string()
}

fn why(req: &ApprovalRequest, preview: Option<&diff::Preview>) -> Line<'static> {
    let details = &req.details;
    let mut why = Line::default();
    let (mut policy, name) = details.explanation_with_name(&req.reason);
    if details.acceptance {
        why.push_span("Fusor may run this check more than once in fresh copies. ");
    }
    if let Some(skill) = &details.skill
        && skill.project
    {
        why.push_span(format!("This command comes from this project, and it is new or changed. Its output becomes part of the {}.", skill.kind));
        if details.cause == ApprovalCause::Project {
            return why;
        }
        why.push_span(" Yes approves the project command until that file changes. ");
    }
    if let Some(file) = preview {
        policy = match (&details.cause, file.verb) {
            (ApprovalCause::Edit, "create") => "It creates a file in your folder.".into(),
            (ApprovalCause::Edit, "delete") => "It deletes a file in your folder.".into(),
            (ApprovalCause::Edit, "delete the symlink") => {
                "It deletes a symlink in your folder.".into()
            }
            (ApprovalCause::Outside, "delete the symlink") => {
                "It deletes a symlink outside your folder.".into()
            }
            _ => policy,
        };
        if !policy.ends_with(['.', '?', '!']) {
            policy.push('.');
        }
        policy.push_str(if file.masked {
            " The change holds a secret and cannot be shown in full."
        } else if file.available {
            " The change is above."
        } else {
            " The preview is unavailable."
        });
    }
    if let Some(range) = name {
        why.push_span(policy[..range.start].to_owned());
        why.push_span(Span::styled(
            policy[range.clone()].to_owned(),
            Modifier::BOLD | Modifier::UNDERLINED,
        ));
        why.push_span(policy[range.end..].to_owned());
    } else {
        why.push_span(policy);
    }
    why
}

fn project_yes(skill: &SkillCommand) -> Choice {
    let yes = if skill.lasts {
        "Yes, and don't ask again until that file changes"
    } else {
        "Yes, and approve this project's command until that file changes"
    };
    if skill.placeholders.is_empty() {
        return if skill.lasts {
            Choice::new("y", yes, yes)
        } else {
            Choice::new(
                "y",
                format!("{yes}. It may still ask next time."),
                "approve until file changes. It may still ask next time.",
            )
        };
    }
    let names = skill.placeholders.join(", ");
    let warning = format!("Other values of {names} may still ask.");
    let packed = if skill.lasts {
        format!("yes until changed. {warning}")
    } else {
        format!("approve until file changes. Other {names} values may ask.")
    };
    Choice::new("y", format!("{yes}. {warning}"), packed)
}

fn grant(req: &ApprovalRequest) -> (Choice, Option<String>) {
    use ApprovalCoverage::{LeadOnly, Partial, Stripped, Unnamed};
    let lead = req.asker == Asker::Lead;
    let session = lead || req.details.session_only;
    let mut still = String::new();
    let mut title = None;
    let coverage = super::coverage(req);
    let omitted = match coverage {
        Stripped | LeadOnly { stripped: true } => " Rules omit wrappers, redirects or assignments.",
        _ => "",
    };
    let (which, packed) = match coverage {
        LeadOnly { .. } => {
            let task = super::asker_task(&req.asker);
            let which = if req.details.multiple {
                "line"
            } else {
                "command"
            };
            let effect =
                format!("in the project root this session. {task} will still ask.{omitted}");
            let scope = format!("the lead about this {which} {effect}");
            let packed = format!("yes, don't ask the lead {effect}");
            return (
                Choice::new("a", format!("Yes, and stop asking {scope}"), packed),
                Some(format!("Stop asking {scope}")),
            );
        }
        Unnamed | Stripped => {
            let (scope, brief) = if session {
                (" this session.", "allow each this session.")
            } else {
                (". You choose where.", "choose where for all.")
            };
            let warning = format!("{omitted} Some may still ask.");
            let text =
                format!("Yes, and allow each command on this line from now on{scope}{warning}");
            let packed = format!("{brief}{warning}");
            title = (!lead).then(|| format!("Allow each command on this line.{warning}"));
            return (Choice::new("a", text, packed), title);
        }
        Partial { covered, still_ask } => {
            let names = covered.join(", ");
            let which = if covered.len() == 1 {
                format!("this {names} command")
            } else {
                format!("these commands ({names})")
            };
            still = match still_ask.as_slice() {
                [] => String::new(),
                [one] => format!(" {one} still asks."),
                many => format!(" {} still ask.", many.join(", ")),
            };
            title = (!lead).then(|| format!("Stop asking about {which}.{still}"));
            let packed = match (session, covered.len()) {
                (false, _) => format!("yes, choose where for {names}"),
                (true, 1) => format!("yes, and allow this {names} all session"),
                (true, _) => format!("yes, allow {names} all session"),
            };
            (which, packed)
        }
        _ => {
            let which = if req.details.multiple {
                title = (!lead).then(|| "Stop asking about each command, even separately".into());
                "each command on this line separately"
            } else {
                "this command"
            };
            let packed = match (session, req.details.multiple) {
                (true, true) => "yes, allow each command all session",
                (false, true) => "yes, choose where for all commands",
                (true, false) => "yes, allow all session",
                (false, false) => "yes, choose where",
            };
            (which.into(), packed.into())
        }
    };
    let scope = match (session, still.is_empty()) {
        (true, true) => " this session",
        (true, false) => " this session.",
        (false, _) => ". You choose where.",
    };
    let text = format!("Yes, and stop asking about {which}{scope}{still}");
    (Choice::new("a", text, packed), title)
}

impl App {
    pub(crate) fn prepare_preview(&mut self) {
        let palette = self.palette();
        if let Some(p) = self.approvals.items.front_mut()
            && p.preview.is_none()
        {
            let req = p.request();
            if req.tool == "Merge" {
                p.preview = Some(super::merge::preview(
                    req,
                    self.scanner.as_deref(),
                    &palette,
                ));
            } else if diff::has_diff(&req.tool) {
                p.preview = Some(diff::for_approval(req, self.scanner.as_deref(), &palette));
            }
        }
    }

    pub(crate) fn card(&self) -> Option<Card> {
        let p = self.approvals.items.front()?;
        let req = p.request();
        let details = &req.details;
        let scanner = self.scanner.as_deref();
        if req.tool == "Merge" {
            return Some(super::merge::card(req, &p.folder, scanner));
        }
        let mut card = Card {
            command: if crate::tool_rows::ToolRows::is_delegation(&req.tool, &req.input) {
                vec![Line::from(crate::delegation::shown_json(
                    req.input.clone(),
                    scanner,
                ))]
            } else {
                p.command.clone()
            },
            ..Card::default()
        };
        // Sizing the viewport can itself wait for a cursor reply. Estimate
        // the title here and read the file only once that wait is over.
        let pending = diff::Preview {
            verb: "change",
            available: true,
            masked: false,
            rows: Vec::new(),
        };
        let preview = p
            .preview
            .as_ref()
            .or_else(|| diff::has_diff(&req.tool).then_some(&pending));
        let who = match &req.asker {
            Asker::Lead => "The lead".to_owned(),
            Asker::Sidekick { task, model } => {
                let name = fusor_provider::catalogue::names()
                    .find(|m| m.id == model)
                    .map_or(model.as_str(), |m| m.name);
                let mut value = Line::from(vec![
                    Span::styled(task.to_string(), Modifier::BOLD),
                    Span::raw(format!(" · {name}")),
                ]);
                if let Some(title) = self.panel.title(*task) {
                    let title = crate::delegation::task_title(title, scanner);
                    value.push_span(format!(" · {title}"));
                }
                card.facts.push(("Task", value));
                format!("The sidekick on {task}")
            }
            Asker::Runtime { .. } => "Fusor".into(),
        };
        card.title = if let Some(file) = preview {
            format!("{who} wants to {} {}", file.verb, subject(req))
        } else if let Some(skill) = &details.skill {
            format!("The {} {} wants to run a command", skill.name, skill.kind)
        } else if req.tool == "Bash" {
            format!("{who} wants to run a command")
        } else {
            format!("Allow {}? · {}", req.tool, asker_label(&req.asker))
        };
        card.facts.push(("Why", why(req, preview)));
        if let Some(skill) = &details.skill {
            card.facts
                .push(("From", Line::from(Span::raw(skill.file.clone()))));
            if skill.written != subject(req) {
                for (i, line) in skill.written.split('\n').enumerate() {
                    card.facts.push((
                        if i == 0 { "As" } else { "" },
                        Line::from(Span::raw(line.to_owned())),
                    ));
                }
            }
        }
        card.facts
            .push(("Folder", Line::from(Span::raw(p.folder.clone()))));
        let joined = p.waiters.len() > 1;
        if joined {
            let other = p
                .waiters
                .iter()
                .skip(1)
                .map(|w| asker_label(&w.req.asker))
                .collect::<Vec<_>>()
                .join(", ");
            card.facts.push((
                "Also",
                Line::from(Span::raw(format!("This answer also applies to {other}."))),
            ));
            if req.asker != Asker::Lead && !details.session_only {
                let mut tasks = std::collections::BTreeSet::new();
                let mut lead = false;
                for w in &p.waiters {
                    match &w.req.asker {
                        Asker::Lead => lead = true,
                        Asker::Sidekick { task, .. } | Asker::Runtime { task } => {
                            tasks.insert(*task);
                        }
                    }
                }
                let tasks = tasks
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                let local = if lead {
                    format!("in {tasks}, plus the lead's grant for the whole session")
                } else {
                    format!("in {tasks} only")
                };
                card.scopes = Some((local, "everywhere in this session".into()));
            }
        }
        let yes = if details.acceptance {
            Choice::new(
                "y",
                "Yes, use this check for the task",
                "yes, approve this check",
            )
        } else if let Some(skill) = &details.skill
            && details.cause == ApprovalCause::Project
        {
            project_yes(skill)
        } else if let Some(file) = preview {
            let action = match file.verb {
                "create" => "Yes, create this file",
                "delete" => "Yes, delete this file",
                "delete the symlink" => "Yes, delete this symlink",
                _ => "Yes, make this change",
            };
            Choice::new("y", action, "yes")
        } else if details.multiple && !details.skill.as_ref().is_some_and(|s| s.project) {
            Choice::new("y", "Yes, run the whole line once", "yes, once")
        } else if req.tool == "Bash" {
            Choice::new("y", "Yes, once", "yes, once")
        } else {
            Choice::new("y", "Yes", "yes")
        };
        card.answers.push(yes);
        if self.approvals.offers_grant() {
            let (answer, title) = grant(req);
            card.scope_title = title;
            card.answers.push(answer);
        }
        card.answers.push(Choice::new("n", "No", "no"));
        card.answers
            .push(Choice::new("Tab", "No, and say why", "no, and why"));
        Some(card)
    }

    /// A failed insertion may already have consumed the rows. Rebuild a
    /// merge from the immutable request on retry, never from the checkout.
    pub(crate) fn card_draw_failed(&mut self) {
        self.landings.draw_failed();
        if let Some(p) = self.approvals.items.front_mut()
            && p.request().tool == "Merge"
            && p.shown.is_none()
        {
            p.preview = None;
            p.announced = None;
        }
    }

    /// An edit's preview appears once. A later resize may independently
    /// require the complete question to be written above the short form.
    pub(crate) fn announce_prompt(&mut self, width: u16, overflow: bool) {
        if self.approvals.is_empty() {
            if overflow
                && self.landings.announce()
                && let Some(card) = self.folder_card()
            {
                self.transcript.prompt_card(None, card.full(self, width));
            }
            return;
        }
        self.prepare_preview();
        if let Some(p) = self.approvals.items.front_mut()
            && let Some(file) = &mut p.preview
        {
            self.transcript.block(std::mem::take(&mut file.rows));
        }
        if overflow
            && self.approvals.announce(self.notice.as_deref())
            && let Some(card) = self.card()
        {
            // A new notice or a change of callers can repeat the full card.
            // Move the typed line into its first copy only.
            let typed = self.approvals.items.front_mut().and_then(|p| {
                p.waiters
                    .iter_mut()
                    .filter(|w| !w.tx.is_closed())
                    .find_map(|w| w.typed.take())
            });
            let row = typed.map(|text| self.skill_row(&text));
            self.transcript.prompt_card(row, card.full(self, width));
        }
    }
}

#[test]
fn a_single_command_is_bold_but_only_its_name_in_why_is_underlined() {
    use crate::app::PromptInput;
    use crate::panel::tests::sidekick_req;
    use crate::tests::{app, env};

    let e = env();
    let (mut a, _rx) = app(&e);
    let mut req = sidekick_req(&e.root, "Bash", serde_json::json!({"command":"make lint"}));
    req.details.part = Some(0);
    req.details.name = "make".into();
    req.details.cause = ApprovalCause::Uncovered;
    let (tx, _answer) = tokio::sync::oneshot::channel();
    a.on_request(req, tx);
    let card = a.card().unwrap();
    let why = &card
        .facts
        .iter()
        .find(|(label, _)| *label == "Why")
        .unwrap()
        .1;
    assert!(why.spans.iter().any(|s| {
        s.content == "make"
            && s.style
                .add_modifier
                .contains(Modifier::BOLD | Modifier::UNDERLINED)
    }));
    for (prompt, room) in [
        (PromptInput::Choosing, 30),
        (PromptInput::Comment(Default::default()), 30),
        (PromptInput::Lasting { session: false }, 30),
        (PromptInput::Choosing, 4),
    ] {
        a.prompt = prompt;
        let layout = card.layout(&a, 100, room);
        assert_eq!(layout.fits, room == 30);
        let command = layout
            .lines
            .iter()
            .flat_map(|line| &line.spans)
            .find(|s| s.content == "make lint")
            .unwrap();
        assert_eq!(command.style.add_modifier, Modifier::BOLD);
    }
}

#[test]
fn unnamed_answers_describe_what_the_rules_leave_out() {
    use fusor_agent::ApprovalDetails;
    use fusor_policy::{PermissionMode, Policy, ToolCall, evaluate};
    use fusor_protocol::Decision;

    let e = crate::tests::env();
    let policy = Policy::new(
        PermissionMode::Default,
        false,
        &e.root,
        &e.root,
        &e.root.join(".fusor"),
    );
    for (command, omitted) in [
        ("timeout 10 make && git push", "wrapper"),
        ("tee report.txt 2>&1 && git push", "redirect"),
        ("LANG=C make && git push", "assignment"),
    ] {
        let mut req = crate::panel::tests::sidekick_req(
            &e.root,
            "Bash",
            serde_json::json!({"command":command}),
        );
        let call = ToolCall {
            tool: "Bash",
            input: &req.input,
            cwd: &req.cwd,
        };
        let Decision::Ask { reason, .. } = evaluate(&policy, &call) else {
            panic!("{command}")
        };
        req.details = ApprovalDetails::for_call(&policy, &call, &reason);
        for session in [false, true] {
            req.details.session_only = session;
            let (answer, title) = grant(&req);
            assert!(4 + answer.packed.len() <= 100, "{}", answer.packed);
            for text in [&answer.text, &answer.packed, &title.unwrap()] {
                assert!(
                    text.contains("Some may still ask.") && text.contains(omitted),
                    "{text}"
                );
                assert!(!text.contains("stop asking"), "{text}");
            }
            for text in [answer.text, answer.packed] {
                assert_eq!(text.contains("session"), session, "{text}");
                assert_eq!(text.contains("choose where"), !session, "{text}");
            }
        }
    }
}
