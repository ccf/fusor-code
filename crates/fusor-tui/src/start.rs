//! The details under the first wordmark. Keep a display snapshot across chats,
//! independent of colour, terminal width and the settings only /status shows.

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
                    route.push_str(" via ");
                    route.push_str(&host);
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
            rows.push(Row::styled(Kind::Start(12), line));
        }
        rows.push(Row::new(Kind::Blank, ""));
        let mut route = Line::raw(format!("  {}", self.destinations));
        if self.private_edits {
            route.push_span(Span::styled(
                " The sidekick edits in a private copy.",
                quiet,
            ));
        }
        rows.push(Row::styled(Kind::Start(2), route));
        rows
    }

    pub(super) fn rows(&self, palette: Palette) -> Vec<Row> {
        let mut rows = self.role_rows(palette);
        let quiet = palette.muted();
        let (skills, commands) = self.counts;
        let plural = |n| if n == 1 { "" } else { "s" };
        rows.push(Row::styled(
            Kind::Start(2),
            Line::from(vec![
                Span::styled(
                    format!(
                        "  {skills} skill{} and {commands} command{} are on: ",
                        plural(skills),
                        plural(commands)
                    ),
                    quiet,
                ),
                Span::styled("/extensions", palette.act),
            ]),
        ));
        rows
    }
}

impl FirstRun {
    /// A resume always shows its own choices and becomes the baseline for
    /// the next clear. A change made mid-chat only counts if it carries over.
    pub fn begin(&mut self, last: &mut Option<Start>, after_clear: bool) {
        self.after_clear = after_clear;
        if after_clear && self.start == *last {
            self.start = None;
        } else {
            last.clone_from(&self.start);
        }
    }
}

impl App {
    pub(super) fn start_note(&mut self, note: &str) {
        let note = crate::delegation::redacted(note, self.scanner.as_deref());
        self.transcript.block(
            note.lines()
                .map(|text| Row::new(Kind::Start(2), format!("  {text}"))),
        );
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
        Kind::Start(indent) => {
            let line = row
                .line
                .clone()
                .unwrap_or_else(|| Line::styled(row.text.clone(), palette.muted()));
            (indent, check(line))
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
    for line in words::wrap_indented(&line, width, indent) {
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
