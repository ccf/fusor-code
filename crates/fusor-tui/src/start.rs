//! The details under the first wordmark. Keep a display snapshot across chats,
//! independent of colour, terminal width and the settings only /status shows.

use std::collections::HashSet;

use fusor_agent::extensions::{State, View};
use fusor_protocol::{Access, ModelRef, ProviderId};
use fusor_provider::Destination;
use fusor_secrets::Scanner;
use ratatui::text::{Line, Span};

use crate::app::App;
use crate::palette::Palette;
use crate::transcript::{Kind, Row};
use crate::{FirstRun, commands::payer, model_name, sent_to, shown_safely, words};

#[derive(Clone, PartialEq, Eq)]
struct Role {
    name: Option<String>,
    detail: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Start {
    roles: [Role; 3],
    destinations: String,
    private_edits: bool,
    counts: (usize, usize),
    extension_warning: bool,
}

fn extension_details(view: &View) -> ((usize, usize), bool) {
    let counts = crate::extensions::enabled(view);
    let check = counts == (0, 0)
        && view
            .entries
            .iter()
            .any(|e| matches!(e.state, State::Skipped(_)));
    (counts, check)
}

impl Start {
    /// Roles in display order, after any launch fallback. A configured gateway
    /// supplies only its host and optional port, never the rest of the URL.
    pub fn new(
        models: [Option<(&ModelRef, Access)>; 3],
        origins: [String; 3],
        gateway: impl Fn(ProviderId) -> Option<String>,
        private_edits: bool,
        counts: (usize, usize),
        scanner: &Scanner,
    ) -> Self {
        let safe = |text: &str| {
            scanner
                .redact(&shown_safely(&scanner.redact(text).text))
                .text
        };
        let mut routes = Vec::new();
        let roles = std::array::from_fn(|i| {
            let mut detail = String::new();
            let name = models[i].map(|(model, access)| {
                let mut route = sent_to(&Destination::of(model));
                detail = format!("{route} {}", payer(access));
                if let Some(host) = gateway(model.provider) {
                    // The configured URL replaces the provider's endpoint. We
                    // know the API being used, not where the host forwards it.
                    route = format!("{host} (configured for {route})");
                }
                if !routes.contains(&route) {
                    routes.push(route);
                }
                safe(&model_name(model))
            });
            if !origins[i].is_empty() {
                if !detail.is_empty() {
                    detail.push_str("  ");
                }
                detail.push_str(&origins[i]);
            }
            Role {
                name,
                detail: safe(&detail),
            }
        });
        let destinations = match routes.split_last() {
            Some((last, [])) => last.clone(),
            Some((last, others)) => format!("{} and {last}", others.join(", ")),
            None => unreachable!("the lead always has a destination"),
        };
        Self {
            roles,
            destinations: safe(&format!("Your code goes to {destinations}.")),
            private_edits: private_edits && models[1].is_some(),
            counts,
            extension_warning: false,
        }
    }

    /// A resumed task may send a request before the terminal has opened.
    /// Disclose the same roles and routes then, before copy checks and counts.
    pub fn disclosure(&self, scanner: &Scanner) -> String {
        self.role_rows(Palette::default())
            .into_iter()
            .map(|row| scanner.redact(&row.text).text)
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn role_rows(&self, palette: Palette) -> Vec<Row> {
        let quiet = palette.muted();
        let width = self
            .roles
            .iter()
            .map(|r| words::width(r.name.as_deref().unwrap_or("None")))
            .max()
            .unwrap_or_default();
        let mut rows = Vec::new();
        for (label, role) in ["Lead", "Sidekick", "Critic"].into_iter().zip(&self.roles) {
            let name = role.name.as_deref().unwrap_or("None");
            let mut line = Line::from(vec![
                Span::styled(format!("  {label:<8}  "), quiet),
                Span::styled(
                    name.to_owned(),
                    if role.name.is_some() {
                        palette.plain
                    } else {
                        quiet
                    },
                ),
            ]);
            if !role.detail.is_empty() {
                line.push_span(" ".repeat(width - words::width(name) + 2));
                line.push_span(Span::styled(role.detail.clone(), quiet));
            }
            rows.push(Row::styled(Kind::StartRole, line));
        }
        rows.push(Row::new(Kind::Blank, ""));
        let mut route = Line::raw(format!("  {}", self.destinations));
        if self.private_edits {
            route.push_span(Span::styled(
                " The sidekick edits in a private copy.",
                quiet,
            ));
        }
        rows.push(Row::styled(Kind::StartRoute, route));
        rows
    }

    /// A skipped entry still needs a way into the list when nothing is on.
    pub fn with_extension_warning(mut self, warning: bool) -> Self {
        self.extension_warning = warning && self.counts == (0, 0);
        self
    }

    pub(super) fn set_extensions(&mut self, view: &View) {
        let (counts, check) = extension_details(view);
        self.counts = counts;
        self.extension_warning = check || (counts == (0, 0) && self.extension_warning);
    }

    pub(super) fn rows(&self, palette: Palette) -> Vec<Row> {
        let mut rows = self.role_rows(palette);
        let plural = |n| if n == 1 { "" } else { "s" };
        let label = match self.counts {
            (0, 0) if self.extension_warning => "Check".to_owned(),
            (0, 0) => return rows,
            (1, 0) => "1 skill is on:".to_owned(),
            (0, 1) => "1 command is on:".to_owned(),
            (skills, 0) => format!("{skills} skills are on:"),
            (0, commands) => format!("{commands} commands are on:"),
            (skills, commands) => format!(
                "{skills} skill{} and {commands} command{} are on:",
                plural(skills),
                plural(commands)
            ),
        };
        rows.push(Row::styled(
            Kind::StartNote,
            Line::from(vec![
                Span::styled(format!("  {label} "), palette.muted()),
                Span::styled("/extensions", palette.act),
            ]),
        ));
        rows
    }
}

/// The last block, while it still describes the chat, and the notices shown in this run.
#[derive(Default)]
pub struct StartHistory {
    last: Option<Start>,
    notices: HashSet<String>,
}

impl StartHistory {
    pub(super) fn forget_block(&mut self) {
        self.last = None;
    }

    fn keep(&mut self, text: &str, after_clear: bool) -> bool {
        self.notices.insert(text.to_owned()) || !after_clear
    }

    /// Warnings may arrive together. Remember each logical line, before
    /// wrapping, so a new warning does not repeat its neighbours.
    pub fn notices(&mut self, text: &str, after_clear: bool) -> String {
        text.lines()
            .filter(|line| !line.is_empty() && self.keep(line, after_clear))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

const WARNING_ROWS: usize = 3;

impl FirstRun {
    /// Reports about the session being opened remain relevant on every launch.
    pub fn session_note(&mut self, text: String) {
        self.session_notes.insert(self.notes.len());
        self.notes.push(text);
    }

    /// Resuming always shows the choices of that session. On clear, compare
    /// only the block with the last one, but remember notices across the run.
    /// Return all current file problems for /status, even on a quiet clear.
    pub fn begin(&mut self, history: &mut StartHistory, after_clear: bool) -> Option<String> {
        self.after_clear = after_clear;
        if after_clear && self.start == history.last {
            self.start = None;
        } else {
            history.last.clone_from(&self.start);
        }
        let session = std::mem::take(&mut self.session_notes);
        self.notes = std::mem::take(&mut self.notes)
            .into_iter()
            .enumerate()
            .filter_map(|(i, line)| {
                (session.contains(&i) || history.keep(&line, after_clear)).then_some(line)
            })
            .collect();
        let all = std::mem::take(&mut self.role_notes);
        self.role_notes = history.notices(&all, after_clear);
        self.session_warnings = history.notices(&self.session_warnings, after_clear);
        (!all.is_empty()).then_some(all)
    }
}

impl App {
    /// Where the roles start and the destination ends, while notices still follow them.
    fn roles_to_move(rows: &[Row]) -> Option<(usize, usize)> {
        let lead = rows.iter().position(|r| r.kind == Kind::StartRole)?;
        let route = rows.iter().position(|r| r.kind == Kind::StartRoute)?;
        (route + 1 < rows.len()).then_some((lead, route))
    }

    fn overflows(&self, rows: &[Row], width: u16, room: u16) -> bool {
        crate::row_lines(rows, width, self).len() > usize::from(room)
    }

    /// Whether rows already drawn in their first order would push the roles off this window.
    pub(super) fn roles_would_leave(&self, rows: &[Row], area: ratatui::layout::Rect) -> bool {
        self.start_rows > 0
            && Self::roles_to_move(rows)
                .is_some_and(|(lead, _)| self.overflows(&rows[lead..], area.width, area.y))
    }

    /// Move the notices above the roles when the window cannot hold every row. The rows
    /// keep that order, so a later change of size need not move them again.
    pub(super) fn put_roles_last(&self, rows: &mut Vec<Row>, width: u16) {
        if let Some((lead, route)) = Self::roles_to_move(rows)
            && self.overflows(
                rows,
                width,
                self.rows
                    .saturating_sub(crate::live_height(self.rows, self)),
            )
        {
            let roles: Vec<_> = rows.drain(lead..=route).collect();
            if rows[lead].kind == Kind::Blank {
                rows.remove(lead);
            }
            rows.push(Row::new(Kind::Blank, ""));
            rows.extend(roles);
        }
    }

    /// Only what can change during a chat. A pending switch or a change
    /// undone before /clear leaves the opening accurate.
    pub(super) fn live_start(&self) -> impl PartialEq + use<> {
        self.ctl.as_ref().map(|ctl| {
            let sidekick = ctl.sidekick().map(|m| {
                let access = ctl.access_for(&m);
                let accepting = ctl.sup.as_ref().is_some_and(|s| s.accepting_tasks());
                (m, access, accepting)
            });
            let critic = ctl.active_critic().map(|r| (r.model, r.access));
            let extensions = ctl
                .extensions
                .as_ref()
                .map(|ext| extension_details(&ext.view()));
            (
                (ctl.model.clone(), ctl.lead_access()),
                sidekick,
                critic,
                extensions,
            )
        })
    }

    pub(super) fn start_note_rows(&self, note: &str, kind: Kind) -> Vec<Row> {
        let note = crate::delegation::redacted(note, self.scanner.as_deref());
        note.lines()
            .map(|text| {
                let text = shown_safely(text);
                if kind == Kind::StartDiagnostic {
                    Row::new(kind, text)
                } else {
                    Row::new(kind, format!("  {text}"))
                }
            })
            .collect()
    }

    pub(super) fn start_note(&mut self, note: &str) {
        self.transcript
            .block(self.start_note_rows(note, Kind::StartNote));
    }

    pub(super) fn show_start(
        &mut self,
        first: &FirstRun,
        banner: Option<&crate::banner::Opening>,
        cache: Option<&str>,
    ) {
        if first.after_clear {
            self.transcript.after_scrollback();
            self.transcript.block([Row::new(Kind::NewChat, "New chat")]);
        }
        let mut problems = self.start_note_rows(&first.role_notes, Kind::StartDiagnostic);
        if problems.len() > WARNING_ROWS {
            let more = problems.len() - (WARNING_ROWS - 1);
            problems.truncate(WARNING_ROWS - 1);
            for row in &mut problems {
                row.kind = Kind::StartPreview;
            }
            problems.push(Row::new(
                Kind::StartDiagnostic,
                format!("… {more} more. See /status for all startup warnings."),
            ));
        }
        self.transcript.block(problems);
        if let Some(start) = &first.start {
            if first.after_clear
                && let Some(opening) = banner
            {
                self.transcript.block([opening.heading()]);
            }
            self.transcript.block(start.rows(self.palette()));
        }
        for note in first.notes.iter().map(String::as_str).chain(cache) {
            self.start_note(note);
        }
        self.transcript
            .block(self.start_note_rows(&first.session_warnings, Kind::StartDiagnostic));
    }
}

fn separator(width: u16, palette: Palette) -> Line<'static> {
    let width = usize::from(width);
    let label = "New chat";
    let text = if width >= 12 {
        format!("── {label} {}", "─".repeat(width - 12))
    } else {
        format!("{label:<width$.width$}")
    };
    Line::styled(text, palette.muted())
}

/// Check both the assembled row and the physical lines. A hanging indent
/// or a word break can create a match that was absent before wrapping.
pub(super) fn lines(
    row: &Row,
    width: u16,
    palette: Palette,
    scanner: Option<&Scanner>,
) -> Vec<Line<'static>> {
    let check = |line| match scanner {
        Some(scanner) => words::redact_line(line, scanner),
        None => words::drawn_line(line),
    };
    let (mut indent, mut line) = match row.kind {
        Kind::StartRole | Kind::StartRoute | Kind::StartNote => {
            let indent = if row.kind == Kind::StartRole { 12 } else { 2 };
            let line = row
                .line
                .clone()
                .unwrap_or_else(|| Line::styled(row.text.clone(), palette.muted()));
            (indent, check(line))
        }
        Kind::StartDiagnostic | Kind::StartPreview => {
            (0, check(Line::styled(row.text.clone(), palette.muted())))
        }
        Kind::StartTitle { version, plain } => {
            let path = crate::delegation::redacted(&row.text, scanner);
            // Where even the name and version would wrap, keep the path
            // on the following lines instead of reducing it to an ellipsis.
            let space = if width < crate::banner::MIN_WIDTH {
                u16::MAX
            } else {
                width
            };
            let title = check(crate::banner::title(version, &path, space));
            (
                2,
                if plain {
                    Line::raw(title.to_string())
                } else {
                    title
                },
            )
        }
        Kind::NewChat => {
            let rule = separator(width, palette);
            return if scanner.is_some_and(|s| !s.scan(&rule.to_string()).is_empty()) {
                vec![Line::styled(
                    "─".repeat(usize::from(width)),
                    palette.muted(),
                )]
            } else {
                vec![rule]
            };
        }
        _ => unreachable!(),
    };
    // Drop alignment before splitting a filename, flag or command. Check
    // both the padded and compact forms, since either can contain a match.
    let columns = usize::from(width);
    let longest = line
        .to_string()
        .split_whitespace()
        .map(words::width)
        .max()
        .unwrap_or(0);
    let room = columns.saturating_sub(longest);
    if indent > columns / 2 || indent > room {
        let role = indent > 2;
        indent = words::hang(2, columns).min(room);
        if let Some(prefix) = line.spans.first_mut() {
            let pad = " ".repeat(indent);
            let text = prefix.content.trim_start();
            prefix.content = if role && text.ends_with("  ") {
                format!("{pad}{} ", text.trim_end()).into()
            } else {
                format!("{pad}{text}").into()
            };
        }
        if role && let [_, _, gap, _] = line.spans.as_mut_slice() {
            gap.content = " ".into();
        }
        line = check(line);
    }
    let mut out = Vec::new();
    // A value can itself start with a role name or the routing sentence.
    // Distinguish it from live settings even when colour is off.
    let mark = matches!(row.kind, Kind::StartDiagnostic | Kind::StartPreview) && width >= 4;
    let room = width - 2 * u16::from(mark);
    if row.kind == Kind::StartPreview {
        line = check(crate::models::fit(line, usize::from(room)));
    }
    for mut line in words::wrap_indented(&line, room, indent) {
        if mark {
            line.spans.insert(0, Span::styled("│ ", palette.muted()));
        }
        let checked = check(line);
        if words::line_width(&checked) > columns {
            // A redaction can expand. A lone double-width glyph in a
            // one-column terminal is the only case that still needs a cut.
            out.extend(
                words::wrap_line(&checked, width)
                    .into_iter()
                    .map(|part| crate::models::fit(part, columns)),
            );
        } else {
            out.push(checked);
        }
    }
    out
}

#[cfg(test)]
mod tests;
