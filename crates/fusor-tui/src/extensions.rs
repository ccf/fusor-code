//! `/extensions`: the skills and commands by source, a switch for each, and a refresh.

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent};
use fusor_agent::extensions::{Entry, Kind, Reach, Scope, State, View};
use ratatui::buffer::CellWidth;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::palette::Palette;

use crate::app::App;
use crate::models::{
    MAX_WIDTH, PICKER_CAP, counted, fit, limit_rows, right, shorten, shorten_name, words,
};

/// What a chat does to turn a name on or off for this person, in their settings file.
pub type SwitchExtension = Arc<dyn Fn(&str, bool) -> Result<(), String> + Send + Sync>;

/// What to use in a window too short for the screen.
pub(crate) const ELSEWHERE: &str = "fusor config";

/// Rows around the list: the title and the keys.
const FRAME: usize = 2;
const MAX_DETAIL: usize = 4;
const LABEL: usize = 16;

#[derive(Default)]
pub(crate) struct Screen {
    cursor: usize,
    /// The entry under the cursor, which a refresh can move.
    at: Option<String>,
    /// What the last key did, until the next one.
    said: Option<String>,
}

fn group(e: &Entry) -> (u8, &'static str) {
    match e.scope {
        Some(Scope::Managed | Scope::Flag) => (0, "Managed"),
        Some(Scope::User | Scope::FusorUser) => (1, "Personal"),
        Some(_) => (2, "This project"),
        None => (3, "Not usable"),
    }
}

/// The entries in the order of the screen, by where they come from.
fn sorted(view: &View) -> Vec<&Entry> {
    let mut entries: Vec<_> = view.entries.iter().collect();
    entries.sort_by_key(|e| group(e).0);
    entries
}

fn label(e: &Entry) -> &'static str {
    match (&e.state, e.reach) {
        (State::On, Some(Reach::Search)) => "on, not listed",
        (State::On, Some(Reach::Next)) => "on, new",
        (State::On, Some(Reach::PersonOnly)) => "on, you only",
        (State::On, Some(Reach::LeadOnly)) => "on, lead only",
        (State::On, _) => "on",
        (State::Off, _) => "off",
        (State::Overridden(_), _) => "overridden",
        (State::Elsewhere, _) => "other folder",
        (State::Skipped(_), _) => "skipped",
    }
}

/// What an entry is, what it runs without asking and its file, which always keeps a row.
fn detail(e: &Entry, width: usize, most: usize) -> Vec<String> {
    let text = match &e.state {
        State::On => {
            let reach = match e.reach {
                Some(Reach::Search) => {
                    "Left out of the lead's list for space. It can still find it by search. "
                }
                Some(Reach::Next) => "The lead hears of it with your next message. ",
                Some(Reach::PersonOnly) => "The lead cannot use it. ",
                Some(Reach::LeadOnly) => "You cannot run it, only the lead can. ",
                Some(Reach::Listed) | None => "",
            };
            format!("{reach}{}", e.description)
        }
        State::Off => "Turned off in your settings, for you and the lead.".to_owned(),
        State::Overridden(by) => format!("{} is used instead.", by.display()),
        State::Elsewhere => {
            "For another folder of the project. It comes on when the lead works there.".to_owned()
        }
        State::Skipped(why) => format!("Skipped: {why}."),
    };
    let tools = cut(&e.tools, width, most.saturating_sub(2));
    let room = most.saturating_sub(1 + tools.len()).max(1);
    let mut rows = cut(text.trim(), width, room);
    rows.extend(tools);
    if rows.len() < most {
        rows.push(tail(&e.source, width));
    }
    rows
}

/// `text` in at most this many rows.
fn cut(text: &str, width: usize, most: usize) -> Vec<String> {
    if text.is_empty() || most == 0 {
        return Vec::new();
    }
    limit_rows(words(text, width), most, width)
}

/// A path in one row. Its end tells more than its start.
fn tail(path: &str, width: usize) -> String {
    let mut cells = crate::words::width(path);
    if cells <= width {
        return path.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    // Leave a cell for the leading mark. Measure as the final fit does
    // so it never has to cut the other end off an already shortened path.
    let span = Span::raw(path);
    let mut end = String::from("…");
    for g in span.styled_graphemes(Style::new()) {
        if cells >= width {
            cells -= usize::from(g.symbol.cell_width());
        } else if end != "…" || g.symbol != "…" {
            end.push_str(g.symbol);
        }
    }
    end
}

/// Off or on, for an entry that a switch by name changes.
fn switch(e: &Entry) -> Option<bool> {
    match e.state {
        State::On => Some(false),
        State::Off => Some(true),
        _ => None,
    }
}

pub(crate) fn enabled(view: &View) -> (usize, usize) {
    let on = |kind| {
        let on = view.entries.iter();
        on.filter(|e| e.kind == kind && e.state == State::On)
            .count()
    };
    (on(Kind::Skill), on(Kind::Command))
}

pub(crate) fn counts(view: &View, number: impl Fn(usize) -> String) -> String {
    let (skills, commands) = enabled(view);
    let plural = |n: usize| if n == 1 { "" } else { "s" };
    format!(
        "{} skill{} and {} command{} on",
        number(skills),
        plural(skills),
        number(commands),
        plural(commands)
    )
}

impl Screen {
    pub(crate) fn rows_wanted(&self) -> u16 {
        PICKER_CAP
    }

    fn index(&self, entries: &[&Entry]) -> usize {
        let at = self.at.as_deref();
        let found = at.and_then(|at| entries.iter().position(|e| e.source == at));
        found.unwrap_or(self.cursor.min(entries.len().saturating_sub(1)))
    }

    pub(crate) fn lines(
        &self,
        view: &View,
        (width, height): (u16, u16),
        style: Style,
    ) -> Vec<Line<'static>> {
        let width = usize::from(width.min(MAX_WIDTH));
        let height = usize::from(height);
        let entries = sorted(view);
        let index = self.index(&entries);
        let current = entries.get(index);
        let most = MAX_DETAIL.min(height.saturating_sub(FRAME + 1)).max(1);
        let about = match (&self.said, current) {
            (Some(said), _) => cut(said, width, most),
            (None, Some(e)) => detail(e, width, most),
            (None, None) => cut(
                "None found. A skill is a folder with a SKILL.md in ~/.claude/skills \
                 or .claude/skills. A command is a .md file in a commands folder beside it.",
                width,
                most,
            ),
        };
        // A row for each entry, under the name of its group.
        let mut rows = Vec::new();
        let mut cursor_row = 0;
        let names = entries.iter().map(|e| e.name.width() + 1).max();
        let kind = "command".len();
        let name_width = names
            .unwrap_or(0)
            .min(width.saturating_sub(kind + LABEL + 6));
        for (i, e) in entries.iter().enumerate() {
            if i == 0 || group(entries[i - 1]) != group(e) {
                rows.push(Line::from(group(e).1).style(Palette::DIM));
            }
            let mark = if i == index {
                cursor_row = rows.len();
                Span::styled("❯", style)
            } else {
                Span::raw(" ")
            };
            // Something with no usable name is shown as the file it is.
            let slash = if e.scope.is_some() { "/" } else { "" };
            let name = shorten_name(&format!("{slash}{}", e.name), name_width);
            let pad = name_width.saturating_sub(name.width());
            let mut line = Line::from(vec![
                mark,
                Span::raw(format!(" {name}{}  ", " ".repeat(pad))),
                Span::raw(e.kind.name()).style(Palette::DIM),
            ]);
            // Fit the status separately so a long label cannot hide the type.
            let status = shorten(label(e), width.saturating_sub(line.width()));
            right(&mut line, Span::raw(status), width);
            rows.push(if e.state == State::On {
                line
            } else {
                line.style(Palette::DIM)
            });
        }
        let capacity = height.saturating_sub(FRAME + about.len()).max(1);
        let roomy = rows.len() + about.len() + FRAME + 2 <= height;
        let first = (cursor_row + 1).saturating_sub(capacity);
        // The name of the group stays over its first entry.
        let first = if first > 0 && first == cursor_row && capacity > 1 {
            first - 1
        } else {
            first
        };
        let mut heading = Line::from(Span::raw("Skills and commands").bold());
        if rows.len() > capacity {
            let count = format!("{} of {}", index + 1, entries.len());
            counted(&mut heading, count, width);
        }
        let mut lines = vec![heading];
        lines.extend(rows.into_iter().skip(first).take(capacity));
        if roomy {
            lines.push(Line::default());
        }
        lines.extend(about.into_iter().map(Line::from));
        if roomy {
            lines.push(Line::default());
        }
        let space = match current.and_then(|e| switch(e)) {
            Some(true) => "space turn on · ",
            Some(false) => "space turn off · ",
            None => "",
        };
        let footer = [
            format!("↑↓ move · {space}r look for changes · esc close"),
            format!("{space}r refresh · esc close"),
            "r refresh · esc close".to_owned(),
        ]
        .into_iter()
        .find(|text| text.width() <= width)
        .unwrap_or_else(|| "esc".to_owned());
        lines.push(Line::from(footer).style(Palette::DIM));
        lines.into_iter().map(|line| fit(line, width)).collect()
    }
}

pub(crate) fn on_key(app: &mut App, key: KeyEvent) {
    if key.code == KeyCode::Esc {
        return app.close_overlay_by(key);
    }
    let (Some(screen), Some(ctl)) = (&mut app.extensions, &app.ctl) else {
        return;
    };
    let Some(shared) = ctl.extensions.as_ref().filter(|_| key.modifiers.is_empty()) else {
        return;
    };
    let view = shared.view();
    let entries = sorted(&view);
    let i = screen.index(&entries);
    screen.said = None;
    let to = match key.code {
        KeyCode::Up => i.saturating_sub(1),
        KeyCode::Down => (i + 1).min(entries.len().saturating_sub(1)),
        _ => i,
    };
    screen.cursor = to;
    screen.at = entries.get(to).map(|e| e.source.clone());
    match key.code {
        KeyCode::Char('r') => {
            shared.refresh();
            let on = counts(&shared.view(), |n| n.to_string());
            screen.said = Some(format!("Read again: {on}."));
        }
        KeyCode::Char(' ') => {
            let Some((e, on)) = entries.get(i).and_then(|e| Some((e, switch(e)?))) else {
                return;
            };
            match (ctl.switch_extension)(&e.name, on) {
                Ok(()) => shared.switched(),
                Err(why) => screen.said = Some(format!("Not changed: {why}")),
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests;
