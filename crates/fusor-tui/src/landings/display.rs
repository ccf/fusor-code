//! The reminder, folder questions and full details use the same reasons.
//! The full question and details keep the names omitted from the reminder.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use fusor_protocol::journal::{FileChange, HoldReason, LandingKind, NotLanded};
use fusor_protocol::task::{Flag, ProtectedClass};
use fusor_secrets::Scanner;
use fusor_supervisor::landing::{ChatChange, LandingInfo, LandingState, Resolution};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};

use crate::app::App;
use crate::card::{Card, Choice};
use crate::delegation::{file_error, plain, redacted, shown_text, task_title};
use crate::{models, words};

fn name(path: &Path, scanner: Option<&Scanner>) -> String {
    shown_text(&path.to_string_lossy(), scanner)
}

fn names(files: &[PathBuf], scanner: Option<&Scanner>, short: bool) -> String {
    if short && files.len() > 3 {
        return format!(
            "{} … and {} more",
            name(&files[0], scanner),
            files.len() - 1
        );
    }
    files
        .iter()
        .map(|p| name(p, scanner))
        .collect::<Vec<_>>()
        .join(", ")
}

// Scan before cleaning diagnostics, then scan the result in case the
// diagnostic contained escaped text. Keep literal filenames out of plain().
fn diagnostic(error: &str, files: &[PathBuf], scanner: Option<&Scanner>) -> String {
    let raw = redacted(error, scanner);
    let text = if files.is_empty() {
        plain(&raw)
    } else {
        file_error(&raw, files)
    };
    shown_text(&text, scanner)
}

fn marked(value: String) -> Span<'static> {
    Span::styled(value, Modifier::BOLD | Modifier::UNDERLINED)
}

const RECHECK: &str = "Names in your folder may have changed. Fusor checks again when applying.";

// Planning can raise these flags after following a rename, before there
// is an intent to recover on resume.
fn destination(flag: &Flag) -> Option<&Path> {
    match flag {
        Flag::ProtectedPath {
            path,
            class: ProtectedClass::Instructions | ProtectedClass::GitMeta,
        }
        | Flag::Submodule { path } => Some(path),
        _ => None,
    }
}

fn possible<'a>(
    l: &'a LandingInfo,
    files: &'a ChatChange,
) -> (BTreeMap<&'a Path, Option<&'a FileChange>>, bool) {
    let changes = files.comparison.as_deref().unwrap_or_default();
    let plan = files.plan.as_deref().unwrap_or_default();
    let mut paths: BTreeMap<_, _> = l
        .flags
        .iter()
        .filter_map(destination)
        .map(|p| (p, None))
        .collect();
    for c in changes.iter().chain(plan) {
        paths.insert(c.path.as_path(), Some(c));
    }
    let different =
        paths.len() != changes.len() || files.plan.is_some() && paths.len() != plan.len();
    (paths, different)
}

/// Review reasons can survive a rebase. Even a path that still occurs
/// in the comparison need no longer change mode, become a link or go away.
fn earlier(flag: &Flag, changes: &[FileChange]) -> bool {
    // A capture refusal can itself explain why a path is missing.
    if matches!(
        flag,
        Flag::CaptureRefused { .. }
            | Flag::SecretName { .. }
            | Flag::Oversize { .. }
            | Flag::CrossDevice { .. }
            | Flag::EmbeddedRepo { .. }
            | Flag::CaseCollision { .. }
            | Flag::Filtered { .. }
    ) {
        return false;
    }
    fusor_supervisor::flags::paths_of(flag)
        .into_iter()
        .any(|path| {
            let Some(change) = changes.iter().find(|c| c.path == path) else {
                return destination(flag).is_none();
            };
            let before = change.before.as_ref().map(|s| s.0);
            let after = change.after.as_ref().map(|s| s.0);
            match flag {
                Flag::ModeChange { .. } => !matches!(
                    (before, after),
                    (Some(0o100644), Some(0o100755)) | (Some(0o100755), Some(0o100644))
                ),
                Flag::Symlink { .. } => after != Some(0o120000),
                Flag::RemovedTest { .. } => after.is_some(),
                Flag::Submodule { .. } => !fusor_supervisor::landing::gitlink(change),
                _ => false,
            }
        })
}

/// A clause after "because", including the full stop. Highlight the
/// relevant name, independently of other words that might match it.
fn flag_line(
    flag: &Flag,
    scanner: Option<&Scanner>,
    short: bool,
    changes: Option<&ChatChange>,
) -> Line<'static> {
    let literal = |s: &str| shown_text(s, scanner);
    let file = |prefix: &str, path: &Path, suffix: &str| {
        Line::from(vec![
            Span::raw(prefix.to_owned()),
            marked(name(path, scanner)),
            Span::raw(suffix.to_owned()),
        ])
    };
    let comparison = changes.and_then(|f| f.comparison.as_deref());
    let old = comparison.is_some_and(|list| earlier(flag, list))
        && changes
            .and_then(|f| f.plan.as_deref())
            .is_none_or(|list| earlier(flag, list));
    let mut line = match flag {
        Flag::ProtectedPath { path, .. } if old => {
            file("an earlier version changed the protected file ", path, ".")
        }
        Flag::Symlink { path } if old => file(
            "an earlier version created or updated a symbolic link at ",
            path,
            ".",
        ),
        Flag::ModeChange { path } if old => {
            file("an earlier version changed permission to run ", path, ".")
        }
        Flag::Symlink { path } if comparison.is_none() => file(
            "a reviewed version created or updated a symbolic link at ",
            path,
            ".",
        ),
        Flag::ModeChange { path } if comparison.is_none() => {
            file("a reviewed version changed permission to run ", path, ".")
        }
        Flag::ProtectedPath { path, .. } => file("", path, " is a protected file."),
        Flag::RemovedTest { path } => file("the test file ", path, " was removed."),
        Flag::OutsideBrief { path } => file("", path, " is outside the task's requested files."),
        Flag::InTreeProgram { path, setting } => {
            file("", path, &format!(" may run through {}.", literal(setting)))
        }
        Flag::SecretName { path } => {
            file("the name ", path, " suggests the file may hold secrets.")
        }
        Flag::SecretContent { path, .. } => file("", path, " may contain a secret."),
        Flag::Symlink { path } => file(
            "the change creates or updates a symbolic link at ",
            path,
            ".",
        ),
        Flag::ModeChange { path } => file("permission to run ", path, " changed."),
        Flag::LockfileChanged { path } => file("the dependency lockfile ", path, " changed."),
        Flag::Manifest { path } => file("the package manifest ", path, " changed."),
        Flag::CaptureRefused { path, reason } => file(
            "Fusor could not save ",
            path,
            &format!(" ({}).", diagnostic(reason, &[], scanner)),
        ),
        Flag::Oversize { path } => file("", path, " was too large to save."),
        Flag::CrossDevice { path } => file("", path, " is on another file system."),
        Flag::EmbeddedRepo { path } => file("", path, " contains another repository."),
        Flag::Submodule { path } => file(
            "",
            path,
            " involves a Git submodule. Fusor cannot write submodule links.",
        ),
        Flag::CaseCollision { paths } => Line::from(vec![
            marked(names(paths, scanner, short)),
            Span::raw(" have the same name when case is ignored."),
        ]),
        Flag::Filtered { path, attr } => file(
            "a file rule may affect ",
            path,
            &format!(" ({}).", literal(attr)),
        ),
        Flag::AcceptancePassesOnBase { command } => Line::from(format!(
            "the check {} passed even before this change.",
            literal(command)
        )),
        Flag::NotesTruncated => Line::from("the notes were cut short."),
        Flag::SelfReviewed => Line::from("the lead reviewed its own work."),
        Flag::Ungated => Line::from("there were no checks to run."),
        Flag::GateOverride => Line::from("one or more checks were overridden."),
        Flag::BuiltOnSuperseded { step } => Line::from(format!(
            "this work relies on a replaced result from step {step}."
        )),
    };
    if old
        && !matches!(
            flag,
            Flag::ProtectedPath { .. } | Flag::Symlink { .. } | Flag::ModeChange { .. }
        )
    {
        line.spans.insert(0, Span::raw("in an earlier version, "));
    }
    line
}

fn reasons(
    reason: &HoldReason,
    scanner: Option<&Scanner>,
    short: bool,
    changes: Option<&ChatChange>,
) -> Vec<Line<'static>> {
    let mut lines = vec![];
    let flags = match reason {
        HoldReason::Flagged(flags) if flags.is_empty() => {
            return vec![Line::from("this change needs review.")];
        }
        HoldReason::Flagged(flags) => flags,
        HoldReason::GateOverride => {
            return vec![flag_line(&Flag::GateOverride, scanner, short, changes)];
        }
        HoldReason::TreeMoved { paths, .. } => {
            return vec![if paths.is_empty() {
                Line::from("files changed in your folder.")
            } else {
                Line::from(vec![
                    marked(names(paths, scanner, short)),
                    Span::raw(" changed in your folder."),
                ])
            }];
        }
        HoldReason::WriteFailed { error, paths, .. } => {
            let what = if paths.is_empty() {
                "the change".into()
            } else {
                names(paths, scanner, short)
            };
            return vec![Line::from(format!(
                "Fusor could not write {what} ({}).",
                diagnostic(error, paths, scanner)
            ))];
        }
        HoldReason::SnapshotFailed { reason } => {
            return vec![Line::from(format!(
                "the snapshot of your folder failed ({}).",
                diagnostic(reason, &[], scanner)
            ))];
        }
        HoldReason::BranchChanged { .. } => {
            return vec![Line::from(
                "the original folder or branch could not be verified.",
            )];
        }
        HoldReason::Requested => return vec![Line::from("a pause before writing was requested.")],
        HoldReason::Reconciled { flags, not_landed } => {
            lines.push(Line::from(match not_landed {
                None => "Fusor recovered the merge.",
                Some(NotLanded::FinalGatesFailed) => {
                    "the final checks failed and the run ended before they passed."
                }
                Some(NotLanded::FinalRefused) => "Fusor could not verify the final change.",
                Some(NotLanded::Interrupted) => "the run was interrupted.",
            }));
            flags
        }
    };
    let limit = if short { 2 } else { flags.len() };
    lines.extend(
        flags
            .iter()
            .take(limit)
            .map(|f| flag_line(f, scanner, short, changes)),
    );
    lines
}

pub(crate) fn shown_reason(reason: &HoldReason, scanner: Option<&Scanner>) -> String {
    reason_text(reason, scanner, None)
}

fn reason_text(
    reason: &HoldReason,
    scanner: Option<&Scanner>,
    changes: Option<&ChatChange>,
) -> String {
    let lines = reasons(reason, scanner, false, changes);
    shown_text(
        &lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" Also, "),
        scanner,
    )
}

fn protected_kind(class: ProtectedClass) -> &'static str {
    match class {
        ProtectedClass::Tests => "tests",
        ProtectedClass::Snapshots => "test snapshots",
        ProtectedClass::LintConfig => "code style checks",
        ProtectedClass::BuildScripts => "build scripts",
        ProtectedClass::Ci => "automated checks",
        ProtectedClass::AgentConfig => "agent settings",
        ProtectedClass::Instructions => "instructions",
        ProtectedClass::GitMeta => "Git settings",
        ProtectedClass::ToolConfig => "tool settings",
        ProtectedClass::TestRunnerConfig => "test settings",
    }
}

/// Both v and /land retain the individual names, diagnostic details and
/// categories without exposing the journal's field names.
pub(super) fn details(
    l: &LandingInfo,
    written: bool,
    scanner: Option<&Scanner>,
    chat: Option<&ChatChange>,
) -> Vec<String> {
    let label = match &l.kind {
        LandingKind::Merge { task, .. } => format!("{} ({task})", l.id),
        LandingKind::Final { .. } => format!("{} (final)", l.id),
        LandingKind::Revert { of, .. } => format!("{} (revert of {of})", l.id),
    };
    let state = match &l.state {
        LandingState::Queued => "queued".into(),
        LandingState::Held(h) => format!("held: {}", reason_text(h, scanner, chat)),
        LandingState::Landed => "landed".into(),
        LandingState::Reverted => "reverted".into(),
        LandingState::Interrupted => {
            "interrupted while writing. Fusor needs to check the files before continuing.".into()
        }
    };
    let mut out = vec![format!("{label} {state}")];
    let mut files = |label: &str, paths: &[PathBuf]| {
        for p in paths {
            out.push(format!("    {label} {}", name(p, scanner)));
        }
    };
    if let LandingState::Held(reason) = &l.state {
        match reason {
            HoldReason::TreeMoved {
                paths,
                landed_paths,
            } => {
                files("Changed in your folder:", paths);
                files("landed", landed_paths);
            }
            HoldReason::WriteFailed {
                paths,
                landed_paths,
                ..
            } => {
                files("not written", paths);
                files("landed", landed_paths);
            }
            HoldReason::BranchChanged { landed_paths } => files("landed", landed_paths),
            HoldReason::GateOverride
            | HoldReason::Requested
            | HoldReason::Flagged(_)
            | HoldReason::Reconciled { .. }
            | HoldReason::SnapshotFailed { .. } => {}
        }
        let (flags, described) = match reason {
            HoldReason::Flagged(flags) | HoldReason::Reconciled { flags, .. } => (flags, true),
            _ => (&l.flags, false),
        };
        for f in flags {
            if !described {
                out.push(format!("    Also, {}", flag_line(f, scanner, false, chat)));
            }
            match f {
                Flag::ProtectedPath { path, class } => out.push(format!(
                    "    Protected file ({}): {}",
                    protected_kind(*class),
                    name(path, scanner)
                )),
                Flag::SecretContent { path, kind } => out.push(format!(
                    "    Possible secret in {} ({})",
                    name(path, scanner),
                    secret_kind(kind, scanner)
                )),
                _ => {}
            }
        }
    }
    if written {
        let changes = chat.and_then(|f| f.comparison.as_deref());
        let (paths, different) = chat.map(|f| possible(l, f)).unwrap_or_default();
        if changes.is_none() {
            out.push("    The complete file list is unavailable.".into());
        }
        if different {
            out.push(format!("    {RECHECK}"));
        } else if changes.is_some() {
            out.push(if paths.is_empty() {
                "    No files changed in this comparison.".into()
            } else {
                "    Fusor checks your folder again when applying and may follow renames.".into()
            });
        }
        for (path, change) in paths {
            let action = match change {
                Some(c) if fusor_supervisor::landing::gitlink(c) => "Submodule, not written",
                Some(c) if l.landed.contains(&c.path) => continue,
                Some(c) if c.after.is_none() && different => "Possible deletion",
                Some(c) if c.after.is_none() => "To delete",
                _ if different => "Possible file",
                _ => "To apply",
            };
            out.push(format!("    {action}: {}", name(path, scanner)));
        }
        for path in &l.landed {
            out.push(format!("    written {}", name(path, scanner)));
        }
    }
    out.into_iter()
        .map(|line| shown_text(&line, scanner))
        .collect()
}

fn secret_kind(kind: &str, scanner: Option<&Scanner>) -> String {
    match kind {
        "aws_access_key_id" => "AWS access key ID",
        "github_token" => "GitHub token",
        "anthropic_api_key" => "Anthropic API key",
        "openai_api_key" => "OpenAI API key",
        "openrouter_api_key" => "OpenRouter API key",
        "slack_token" => "Slack token",
        "google_api_key" => "Google API key",
        "npm_token" => "npm token",
        "pypi_token" => "PyPI token",
        "stripe_live_key" => "Stripe live key",
        "private_key" => "private key",
        _ => return shown_text(kind, scanner),
    }
    .into()
}

fn before_write(reason: &HoldReason) -> bool {
    matches!(
        reason,
        HoldReason::Flagged(_)
            | HoldReason::Requested
            | HoldReason::GateOverride
            | HoldReason::Reconciled { .. }
    )
}

impl App {
    fn folder_subject(&self, l: &LandingInfo) -> Option<String> {
        let files = self.landings.changes(l.id)?;
        let [change] = files.comparison.as_deref()? else {
            return None;
        };
        if possible(l, files).1
            || fusor_supervisor::landing::gitlink(change)
            || !l.landed.is_empty()
        {
            return None;
        }
        let file = name(&change.path, self.scanner.as_deref());
        (words::width(&file) <= 32).then(|| format!("the {file} change"))
    }

    #[cfg(test)]
    pub(crate) fn folder_reminder(&self, width: u16) -> Vec<Line<'static>> {
        self.reminder_in(width, usize::MAX)
    }

    pub(crate) fn reminder_in(&self, width: u16, height: usize) -> Vec<Line<'static>> {
        let c = self.palette();
        if let Some((id, action)) = self.landings.running {
            let verb = match action {
                Resolution::Apply => "applying",
                Resolution::Revert => "reverting",
            };
            return words::wrap_line(&Line::from(format!("{id}: {verb}…")), width);
        }
        let Some(l) = self.landings.current().filter(|_| !self.landings.open()) else {
            return vec![];
        };
        let LandingState::Held(reason) = &l.state else {
            return vec![];
        };
        let scanner = self.scanner.as_deref();
        let title = if !l.landed.is_empty() {
            let count = l.landed.len();
            let unit = if count == 1 { "file" } else { "files" };
            format!(
                "Fusor already wrote {count} {unit} from {} to your folder",
                l.id
            )
        } else if before_write(reason) {
            let what = self
                .folder_subject(l)
                .map_or_else(|| "This change".into(), |s| s.replacen("the ", "The ", 1));
            format!("{what} is not in your folder yet")
        } else {
            format!("Check your folder before applying {}", l.id)
        };
        let reasons = reasons(reason, scanner, true, self.landings.changes(l.id));
        let mut why = format!("Held as {}, because {}", l.id, reasons[0]);
        if reasons.len() > 1 {
            why.push_str(" More reasons on Tab.");
        }
        let room = width.saturating_sub(2).max(2);
        let tab = Span::styled("Tab", c.act.add_modifier(Modifier::BOLD));
        let mut rows = vec![];
        let add = |rows: &mut Vec<Line<'static>>, line: Line<'static>| {
            for body in words::wrap_line(&line, room) {
                let mut row = Line::from(Span::styled("│", c.need));
                row.push_span(" ");
                row.spans.extend(body.spans);
                rows.push(row);
            }
        };
        add(
            &mut rows,
            Line::from(Span::styled(shown_text(&title, scanner), Modifier::BOLD)),
        );
        let title_rows = rows.len();
        let why = models::shorten(&shown_text(&why, scanner), 2 * usize::from(room));
        add(&mut rows, Line::from(Span::styled(why.clone(), c.muted())));
        add(
            &mut rows,
            Line::from(vec![
                tab.clone(),
                Span::raw(" to answer: view, apply, revert or later"),
            ]),
        );
        if rows.len() <= height {
            return rows;
        }
        if height > title_rows + 1 && width >= 24 {
            // Try the whole reason before shortening it. Let the key
            // share the last line when its full hint would wrap.
            rows.truncate(title_rows);
            add(
                &mut rows,
                Line::from(vec![
                    Span::styled(why.clone(), c.muted()),
                    Span::raw("  "),
                    tab.clone(),
                    Span::raw(" to answer"),
                ]),
            );
            if rows.len() <= height {
                return rows;
            }
        }
        // Keep the reason and Tab together if the full hint would
        // cost a task row or the last line of a live answer.
        let mut compact = Line::from(Span::styled("│", c.need));
        let hint = if width >= 24 { " to answer" } else { "" };
        let space = usize::from(width).saturating_sub(7 + hint.len());
        if width > 4 {
            compact.push_span(" ");
        }
        if space >= 4 {
            compact.push_span(Span::styled(models::shorten(&why, space), c.muted()));
            compact.push_span("  ");
        }
        compact.push_span(tab);
        compact.push_span(hint);
        rows.truncate(title_rows.min(height.saturating_sub(1)));
        rows.push(compact);
        rows
    }

    /// A confirmation can share one line with its answers only if
    /// there are no other facts about writes or warnings to show.
    pub(crate) fn compact_revert(&self, width: u16) -> Option<Vec<Line<'static>>> {
        if !self.landings.confirming_revert()
            || self.approvals.current().is_some()
            || self.notice.is_some()
            || self
                .landings
                .list
                .iter()
                .any(|l| l.state == LandingState::Queued)
        {
            return None;
        }
        let l = self.landings.current()?;
        if !l.landed.is_empty()
            || !matches!(&l.state, LandingState::Held(reason) if before_write(reason))
        {
            return None;
        }
        let count = match &l.kind {
            LandingKind::Merge { .. } => 1,
            LandingKind::Final { tasks, .. } => tasks.len(),
            LandingKind::Revert { .. } => return None,
        };
        let unit = if count == 1 { "task" } else { "tasks" };
        let c = self.palette();
        let line = Line::from(vec![
            Span::styled(
                format!("Revert {}?", l.id),
                c.need.add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(
                " {count} {unit} in Fusor's private copy. Not in your folder. "
            )),
            Span::styled("[y]es [n]o", c.act.add_modifier(Modifier::BOLD)),
        ]);
        let mut rows = words::wrap_line(&line, width.saturating_sub(2));
        for row in &mut rows {
            row.spans.insert(0, Span::styled("▌ ", c.need));
        }
        Some(rows)
    }

    pub(crate) fn folder_card(&self) -> Option<Card> {
        if !self.landings.open() {
            return None;
        }
        let l = self.landings.current()?;
        let LandingState::Held(reason) = &l.state else {
            return None;
        };
        let scanner = self.scanner.as_deref();
        let revert = self.landings.confirming_revert();
        let files = self.landings.changes(l.id);
        let subject = self.folder_subject(l);
        let (paths, different) = files
            .filter(|_| !revert && subject.is_none())
            .map(|f| possible(l, f))
            .unwrap_or_default();
        let what = subject.as_deref().unwrap_or("this change");
        let title = if revert {
            format!("Revert {what}?")
        } else if !different && paths.len() > 1 {
            format!("Apply this {}-file change to your folder?", paths.len())
        } else {
            format!("Put {what} in your folder?")
        };
        let mut card = Card {
            title: shown_text(&title, scanner),
            ..Default::default()
        };
        let tasks = match &l.kind {
            LandingKind::Merge { task, .. } => std::slice::from_ref(task),
            LandingKind::Final { tasks, .. } => tasks.as_slice(),
            LandingKind::Revert { .. } => &[],
        };
        if revert {
            // The first card names every task. The confirmation must fit
            // even when the final change includes the whole session.
            let label = match (&l.kind, tasks) {
                (LandingKind::Revert { of, .. }, _) => format!("{} · Revert of {of}", l.id),
                (_, [one]) => format!("{} · 1 task ({one})", l.id),
                (_, [one, two]) => format!("{} · 2 tasks ({one}, {two})", l.id),
                _ => format!("{} · {} tasks", l.id, tasks.len()),
            };
            card.facts.push((
                "Change",
                Line::styled(shown_text(&label, scanner), Modifier::BOLD),
            ));
        } else if tasks.is_empty() {
            let label = match l.kind {
                LandingKind::Revert { of, .. } => format!("Revert of {of}"),
                _ => format!("Final change {}", l.id),
            };
            card.facts
                .push(("Change", Line::styled(label, Modifier::BOLD)));
        } else {
            for (i, task) in tasks.iter().enumerate() {
                let mut text = shown_text(&task.to_string(), scanner);
                if let Some(title) = self.panel.title(*task) {
                    text.push_str("  ");
                    text.push_str(&task_title(title, scanner));
                }
                card.facts.push((
                    if i == 0 { "Change" } else { "" },
                    Line::styled(shown_text(&text, scanner), Modifier::BOLD),
                ));
            }
        }
        let folder = self.ctl.as_ref().map_or_else(
            || "Your folder".into(),
            |ctl| {
                let policy = &ctl.policy;
                let raw = policy.project_root.to_string_lossy();
                let safe = shown_text(&raw, scanner);
                if safe != raw {
                    safe
                } else {
                    crate::approvals::folder_name(&policy.project_root, &policy.home)
                }
            },
        );
        let location = if revert {
            let does = match l.kind {
                LandingKind::Merge { .. } => "Undoes the merge in Fusor's private copy",
                _ => "Undoes the change in Fusor's private copy",
            };
            card.facts.push(("Does", Line::from(does)));
            card.answers = vec![
                Choice::new("y", "Yes, revert it", "yes, revert"),
                Choice::new("n", "No. Esc does the same.", "no"),
            ];
            // At 60 columns each fact has 50 cells after its label. Keep
            // room for punctuation and use a count for longer lists.
            let folder = if words::width(&folder) <= 48 {
                &folder
            } else {
                "Your folder"
            };
            if l.landed.is_empty() {
                if before_write(reason) {
                    format!("{folder}. Nothing from this change was written here.")
                } else {
                    format!("{folder}. No files to restore for this change.")
                }
            } else {
                let mut files = names(&l.landed, scanner, true);
                if words::width(&files) > 48 {
                    files = match l.landed.len() {
                        1 => "the file it wrote".into(),
                        n => format!("the {n} files it wrote"),
                    };
                }
                format!("{folder}. Fusor will try to restore {files}.")
            }
        } else {
            for (i, mut line) in reasons(reason, scanner, false, files)
                .into_iter()
                .enumerate()
            {
                let (label, prefix) = if i == 0 {
                    ("Why", "Fusor held it because ")
                } else {
                    ("", "Also, ")
                };
                line.spans.insert(0, Span::raw(prefix));
                let text = line.to_string();
                let safe = shown_text(&text, scanner);
                card.facts
                    .push((label, if safe == text { line } else { Line::from(safe) }));
            }
            let listed = !paths.is_empty();
            if listed {
                let text = paths
                    .into_keys()
                    .map(|p| name(p, scanner))
                    .collect::<Vec<_>>();
                card.facts
                    .push(("Files", Line::from(shown_text(&text.join(", "), scanner))));
            }
            if different {
                card.facts.push(("", Line::from(RECHECK)));
            } else if listed {
                // A hold can come before the plan that looks for renames.
                card.facts.push((
                    "",
                    Line::from("The change follows a file that you renamed."),
                ));
            }
            let apply = if matches!(l.kind, LandingKind::Final { .. })
                && matches!(
                    reason,
                    HoldReason::Reconciled {
                        not_landed: Some(NotLanded::FinalRefused),
                        ..
                    }
                ) {
                card.facts.push(("", Line::from("Fusor cannot apply this change here. Review the saved change in a fresh session.")));
                Choice::new("a", "Ask to apply it", "ask to apply")
            } else {
                Choice::new("a", "Apply it to your folder", "apply")
            };
            card.answers = vec![
                Choice::new("v", "View the change", "view"),
                apply,
                Choice::new("r", "Revert it. Fusor asks once more first.", "revert?"),
                Choice::new(
                    "l",
                    format!("Later. It stays held as {}, and /land shows it.", l.id),
                    "later",
                ),
                Choice::new("Esc", "Back to typing", "back"),
            ];
            if !l.landed.is_empty() {
                format!(
                    "{folder}. Fusor already wrote {}.",
                    names(&l.landed, scanner, false)
                )
            } else if before_write(reason) {
                format!("{folder}, not changed yet")
            } else {
                format!("{folder}. No files recorded as written.")
            }
        };
        card.facts
            .push(("Folder", Line::from(shown_text(&location, scanner))));
        if super::LandingView::queued(&self.landings.list, l.id)
            .next()
            .is_some()
        {
            card.facts
                .push(("", Line::from("Other queued changes may now be written.")));
        }
        Some(card)
    }
}

#[cfg(test)]
mod tests {
    use super::shown_reason;
    use fusor_protocol::journal::{HoldReason, NotLanded};
    use fusor_protocol::task::{Flag, ProtectedClass, StepId};
    use fusor_secrets::Scanner;

    #[test]
    fn the_reasons_read_as_sentences_instead_of_record_names() {
        let path = || "main".into();
        let cases = [
            (
                Flag::ProtectedPath {
                    path: path(),
                    class: ProtectedClass::BuildScripts,
                },
                "main is a protected file",
            ),
            (Flag::RemovedTest { path: path() }, "test file main"),
            (
                Flag::OutsideBrief { path: path() },
                "main is outside the task",
            ),
            (
                Flag::InTreeProgram {
                    path: path(),
                    setting: "editor".into(),
                },
                "editor",
            ),
            (Flag::SecretName { path: path() }, "name"),
            (
                Flag::SecretContent {
                    path: path(),
                    kind: "TEST".into(),
                },
                "secret",
            ),
            (Flag::Symlink { path: path() }, "symbolic link"),
            (Flag::ModeChange { path: path() }, "permission to run"),
            (Flag::LockfileChanged { path: path() }, "lockfile"),
            (Flag::Manifest { path: path() }, "manifest"),
            (
                Flag::CaptureRefused {
                    path: path(),
                    reason: "unreadable".into(),
                },
                "unreadable",
            ),
            (Flag::Oversize { path: path() }, "too large"),
            (Flag::CrossDevice { path: path() }, "another file system"),
            (Flag::EmbeddedRepo { path: path() }, "another repository"),
            (Flag::Submodule { path: path() }, "submodule"),
            (
                Flag::CaseCollision {
                    paths: vec![path(), "Main".into()],
                },
                "Main",
            ),
            (
                Flag::Filtered {
                    path: path(),
                    attr: "filter".into(),
                },
                "filter",
            ),
            (
                Flag::AcceptancePassesOnBase {
                    command: "test -f main".into(),
                },
                "test -f main",
            ),
            (Flag::NotesTruncated, "notes"),
            (Flag::SelfReviewed, "own work"),
            (Flag::Ungated, "no checks"),
            (Flag::GateOverride, "overridden"),
            (Flag::BuiltOnSuperseded { step: StepId(2) }, "step s2"),
        ];
        for (flag, expected) in cases {
            let needs_name = !fusor_supervisor::flags::paths_of(&flag).is_empty();
            let text = shown_reason(&HoldReason::Flagged(vec![flag]), None);
            assert!(
                text.contains(expected) && (!needs_name || text.contains("main")),
                "{text}"
            );
            assert!(text.ends_with('.') && !text.contains('_'), "{text}");
        }
    }

    #[test]
    fn reasons_distinguish_failed_checks_unverified_changes_and_interruptions() {
        for (cause, expected) in [
            (None, "recovered"),
            (Some(NotLanded::FinalGatesFailed), "checks failed"),
            (Some(NotLanded::FinalRefused), "could not verify"),
            (Some(NotLanded::Interrupted), "interrupted"),
        ] {
            let reason = HoldReason::Reconciled {
                flags: vec![Flag::NotesTruncated],
                not_landed: cause,
            };
            let text = shown_reason(&reason, None);
            assert!(text.contains(expected) && text.contains("notes"), "{text}");
        }
        for (reason, expected) in [
            (HoldReason::GateOverride, "overridden"),
            (HoldReason::Requested, "requested"),
            (
                HoldReason::BranchChanged {
                    landed_paths: vec![],
                },
                "folder or branch",
            ),
            (
                HoldReason::TreeMoved {
                    paths: vec!["a".into(), "b".into()],
                    landed_paths: vec![],
                },
                "a, b changed in your folder",
            ),
            (
                HoldReason::WriteFailed {
                    error: "access denied".into(),
                    paths: vec!["data".into()],
                    landed_paths: vec![],
                },
                "access denied",
            ),
            (
                HoldReason::SnapshotFailed {
                    reason: "disk full".into(),
                },
                "disk full",
            ),
        ] {
            let text = shown_reason(&reason, None);
            assert!(text.contains(expected), "{text}");
        }
    }

    #[test]
    fn protect_secrets_before_and_after_formatting_an_error() {
        let scanner = Scanner::empty();
        scanner.learn("LITERAL", "orchard  moonlight");
        scanner.learn("DECODED", "summer snow");
        let reason = HoldReason::SnapshotFailed {
            reason: r#"orchard  moonlight: {"error":"summer\u0020snow","payload":"unwanted"}"#
                .into(),
        };
        let text = shown_reason(&reason, Some(&scanner));
        assert!(
            text.contains("[redacted: LITERAL]") && text.contains("[redacted: DECODED]"),
            "{text}"
        );
        for secret in ["orchard", "summer", "unwanted"] {
            assert!(!text.contains(secret), "{text}");
        }
    }
    fn held(reason: HoldReason) -> fusor_supervisor::landing::LandingInfo {
        use fusor_protocol::journal::{LandingId, LandingKind};
        use fusor_protocol::task::{GitSha, TaskId};
        use fusor_supervisor::landing::{LandingInfo, LandingState};
        LandingInfo {
            id: LandingId(1),
            kind: LandingKind::Merge {
                task: TaskId(1),
                commit: GitSha::try_from("ab".repeat(20)).unwrap(),
            },
            state: LandingState::Held(reason),
            landed: vec![],
            flags: vec![],
        }
    }

    #[test]
    fn one_held_file_has_a_reminder_and_two_distinct_questions() {
        use crate::tests::{app, env};
        use fusor_protocol::task::TaskState;
        use ratatui::style::Modifier;
        let e = env();
        let title = "Add a Makefile with check and lint targets";
        for (colour, rgb, light) in [
            (true, true, true),
            (true, true, false),
            (true, false, false),
            (false, false, false),
        ] {
            let (mut a, _rx) = app(&e);
            a.set_colours(colour, rgb, light);
            let mut task = crate::panel::tests::row(1, TaskState::Merged);
            task.title = title.into();
            a.on_tasks(vec![task], vec![]);
            a.on_landings(vec![held(HoldReason::Flagged(vec![Flag::ProtectedPath {
                path: "Makefile".into(),
                class: ProtectedClass::BuildScripts,
            }]))]);
            a.landings.files.insert(
                fusor_protocol::journal::LandingId(1),
                vec![fusor_protocol::journal::FileChange {
                    path: "Makefile".into(),
                    before: None,
                    after: Some((0o100644, "a".repeat(40))),
                }]
                .into(),
            );
            for width in [60, 100] {
                let reminder = a.folder_reminder(width);
                assert_eq!(
                    reminder.iter().map(ToString::to_string).collect::<Vec<_>>(),
                    [
                        "│ The Makefile change is not in your folder yet",
                        "│ Held as L1, because Makefile is a protected file.",
                        "│ Tab to answer: view, apply, revert or later",
                    ]
                );
                for row in &reminder {
                    assert_eq!(row.spans[0].style, a.palette().need);
                }
                assert!(
                    reminder[0]
                        .spans
                        .iter()
                        .any(|s| s.style.add_modifier.contains(Modifier::BOLD))
                );
                assert!(reminder[2].spans.iter().any(|s| s.content == "Tab"
                    && s.style == a.palette().act.add_modifier(Modifier::BOLD)));
            }
            assert!(a.folder_card().is_none());
            a.landings.focused = true;
            let card = a.folder_card().unwrap();
            assert_eq!(card.title, "Put the Makefile change in your folder?");
            assert_eq!(card.facts[0].1.to_string(), format!("t1  {title}"));
            assert_eq!(
                card.facts[1].1.to_string(),
                "Fusor held it because Makefile is a protected file."
            );
            assert!(card.facts[1].1.spans.iter().any(|s| {
                s.content == "Makefile"
                    && s.style
                        .add_modifier
                        .contains(Modifier::BOLD | Modifier::UNDERLINED)
            }));
            assert_eq!(
                card.answers.iter().map(|a| a.key).collect::<Vec<_>>(),
                ["v", "a", "r", "l", "Esc"]
            );
            for (width, count) in [(60, 12), (100, 11)] {
                let rows = card.full(&a, width);
                assert_eq!(
                    rows.iter()
                        .filter(|r| r.to_string().starts_with('▌'))
                        .count(),
                    count,
                    "{rows:?}"
                );
            }
            a.landings.ask_revert();
            let card = a.folder_card().unwrap();
            assert_eq!(card.title, "Revert the Makefile change?");
            assert_eq!(card.facts[0].1.to_string(), "L1 · 1 task (t1)");
            assert!(
                card.facts[2]
                    .1
                    .to_string()
                    .contains("Nothing from this change was written here.")
            );
            assert_eq!(
                card.answers.iter().map(|a| a.key).collect::<Vec<_>>(),
                ["y", "n"]
            );
        }
    }

    #[test]
    fn a_failed_snapshot_retains_prior_writes_and_every_task() {
        use crate::tests::{app, env};
        use fusor_protocol::journal::LandingKind;
        use fusor_protocol::task::{GitSha, TaskId};
        let mut info = held(HoldReason::SnapshotFailed {
            reason: "disk full".into(),
        });
        info.landed = vec!["大.rs".into(), "界.rs".into()];
        info.kind = LandingKind::Final {
            tip: GitSha::try_from("ab".repeat(20)).unwrap(),
            tasks: vec![TaskId(2), TaskId(4)],
        };
        let (mut a, _rx) = app(&env());
        a.on_landings(vec![info]);
        for width in [4, 9, 60, 100] {
            let rows = a.folder_reminder(width);
            let text: String = rows.iter().map(ToString::to_string).collect();
            assert!(!text.contains("not in your folder"), "{text}");
            assert!(
                rows.iter()
                    .all(|row| crate::words::line_width(row) <= width.into())
            );
        }
        a.landings.focused = true;
        for revert in [false, true] {
            if revert {
                a.landings.ask_revert();
            }
            let card = a.folder_card().unwrap();
            let text = card
                .facts
                .iter()
                .map(|(_, l)| l.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            for term in [
                "t2",
                "t4",
                "大.rs",
                "界.rs",
                if revert {
                    "try to restore"
                } else {
                    "disk full"
                },
            ] {
                assert!(text.contains(term), "{text}");
            }
            assert!(
                !text.contains("Nothing was written")
                    && !text.contains("Nothing from this change")
                    && !text.contains("not changed yet"),
                "{text}"
            );
            for width in [4, 9, 60, 100] {
                assert!(
                    card.full(&a, width)
                        .iter()
                        .all(|line| crate::words::line_width(line) <= width.into())
                );
            }
        }
    }

    #[test]
    fn the_folder_question_explains_limits_on_what_apply_can_do() {
        use crate::tests::{app, env};
        use fusor_protocol::journal::LandingKind;
        use fusor_protocol::task::{GitSha, TaskId};
        for (reason, words) in [
            (
                HoldReason::Flagged(vec![Flag::Submodule {
                    path: "vendor".into(),
                }]),
                "cannot write submodule links",
            ),
            (
                HoldReason::Reconciled {
                    flags: vec![],
                    not_landed: Some(NotLanded::FinalRefused),
                },
                "cannot apply",
            ),
        ] {
            let (mut a, _rx) = app(&env());
            let mut info = held(reason);
            info.kind = LandingKind::Final {
                tip: GitSha::try_from("ab".repeat(20)).unwrap(),
                tasks: vec![TaskId(1)],
            };
            a.on_landings(vec![info]);
            a.landings.focused = true;
            let card = a.folder_card().unwrap();
            let why = card
                .facts
                .iter()
                .map(|(_, l)| l.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(why.contains(words), "{why}");
            assert_eq!(
                card.answers
                    .iter()
                    .map(|answer| answer.key)
                    .collect::<Vec<_>>(),
                ["v", "a", "r", "l", "Esc"]
            );
        }
    }
}
