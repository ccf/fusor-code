//! `/extensions`: the skills and commands by source, a switch for each, and a refresh.

use std::path::Path;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent};
use fusor_agent::extensions::{Entry, Kind, Reach, Scope, State, View};
use fusor_secrets::Scanner;
use ratatui::buffer::CellWidth;
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};

use crate::app::App;
use crate::approvals::folder_name;
use crate::models::{PICKER_CAP, counted, limit_rows, shorten};
use crate::palette::Palette;
use crate::words::{self, Typed};

/// What a chat does to turn a name on or off for this person, in their settings file.
pub type SwitchExtension = Arc<dyn Fn(&str, bool) -> Result<(), String> + Send + Sync>;

/// What to use in a window too short for the screen.
pub(crate) const ELSEWHERE: &str = "fusor config";

/// The gap above the title, the title and the keys.
const FRAME: usize = 3;

#[derive(Default)]
pub(crate) struct Screen {
    cursor: usize,
    /// The entry under the cursor, which a refresh can move.
    at: Option<String>,
    /// What the last key did, until the next one.
    said: Option<String>,
    /// The last key was a refresh. The title says so, over the same details.
    refreshed: bool,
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
fn detail(
    e: &Entry,
    width: usize,
    most: usize,
    home: &Path,
    scanner: Option<&Scanner>,
) -> Vec<Line<'static>> {
    let safe = |text: &str| Typed::Command.show(text, scanner);
    let path = |file: &Path| safe(&folder_name(file, home));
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
        State::Overridden(by) => format!("{} is used instead.", path(by)),
        State::Elsewhere => {
            "For another folder of the project. It comes on when the lead works there.".to_owned()
        }
        State::Skipped(why) => format!("Skipped: {why}."),
    };
    let tools = cut(&safe(&e.tools), width, most.saturating_sub(2));
    let room = most.saturating_sub(1 + tools.len()).max(1);
    let mut rows = cut(&safe(text.trim()), width, room);
    rows.extend(tools);
    let mut rows: Vec<_> = rows.into_iter().map(Line::from).collect();
    let source = path(Path::new(&safe(&e.source)));
    let file = file_rows(&source, width, most.saturating_sub(rows.len()));
    if e.state == State::On && matches!(e.reach, Some(Reach::Listed) | None) {
        let who = "On for you and the lead";
        let both = format!("{who} · {source}");
        if words::width(&both) <= width {
            rows.push(Line::styled(both, Palette::DIM));
            return rows;
        }
        if rows.len() + file.len() < most && who.len() <= width {
            rows.push(Line::styled(who, Palette::DIM));
        }
    }
    rows.extend(file);
    rows
}

/// Keep the file with as many parent folders as fit. A very short
/// window keeps the end, so similarly named folders stay distinct.
fn file_rows(source: &str, width: usize, room: usize) -> Vec<Line<'static>> {
    let path = |s: &str| Line::styled(s.to_owned(), Palette::DIM);
    if words::width(source) <= width {
        return vec![path(source)];
    }
    let mut split = source.len();
    let mut used = 0;
    for part in source.split_inclusive('/').rev() {
        used += words::width(part);
        if used > width {
            break;
        }
        split -= part.len();
    }
    let (prefix, file) = source.split_at(split);
    let mut rows = words::wrap_code(&path(prefix), width as u16);
    if !file.is_empty() {
        rows.push(path(file));
    }
    if rows.len() > room {
        return vec![path(&tail(source, width))];
    }
    rows
}

/// `text` in at most this many rows.
fn cut(text: &str, width: usize, most: usize) -> Vec<String> {
    if text.is_empty() || most == 0 {
        return Vec::new();
    }
    let rows = words::wrap_line(&Line::from(text), width as u16);
    limit_rows(rows.iter().map(Line::to_string).collect(), most, width)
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

/// Show the kind down to a one-cell name. Below that, spend its space
/// on the state and the name. A description gets what the names leave.
struct Columns {
    state: usize,
    name: usize,
    kind: bool,
}

impl Columns {
    fn new(entries: &[&Entry], width: usize) -> Self {
        // Four cells for the cursor and dot. Two between fields.
        let kind = width >= 19;
        let room = width.saturating_sub(6 + if kind { 9 } else { 0 });
        let state = entries
            .iter()
            .map(|e| label(e).len())
            .max()
            .unwrap_or(0)
            .max(3)
            .min(room.saturating_sub(1));
        let name = entries
            .iter()
            .map(|e| words::width(&e.name) + usize::from(e.scope.is_some()))
            .max()
            .unwrap_or(0)
            .min(room.saturating_sub(state));
        Self { state, name, kind }
    }

    fn row(
        &self,
        e: &Entry,
        selected: bool,
        width: usize,
        act: Style,
        scanner: Option<&Scanner>,
    ) -> Line<'static> {
        let mark = if selected {
            Span::styled("❯", act).bold()
        } else {
            Span::raw(" ")
        };
        let mut line = Line::from(mark);
        if width < 3 {
            return line;
        }
        line.push_span(" ");
        let on = e.state == State::On;
        let dot = match (on, act.fg) {
            (true, Some(_)) => Span::raw("●").fg(Color::Green),
            (true, None) => Span::raw("●"),
            (false, _) => Span::styled("○", Palette::DIM),
        };
        line.push_span(dot);
        let status = if on { Style::new() } else { Palette::DIM };
        if self.name == 0 || width < 10 {
            if width > 4 {
                line.push_span(Span::styled(
                    format!(" {}", shorten(label(e), width - 4)),
                    status,
                ));
            }
            return line;
        }
        let state = shorten(label(e), self.state);
        line.push_span(Span::styled(
            format!(" {state:<w$}  ", w = self.state),
            status,
        ));
        // Something with no usable name is shown as the file it is.
        let slash = if e.scope.is_some() { "/" } else { "" };
        let name = Typed::Command.show(&format!("{slash}{}", e.name), scanner);
        let name = shorten(&name, self.name);
        let pad = self.name.saturating_sub(words::width(&name));
        let style = if selected {
            Style::new().bold()
        } else {
            status
        };
        line.push_span(Span::styled(name, style));
        if self.kind {
            line.push_span(" ".repeat(pad + 2));
            line.push_span(Span::styled(e.kind.name(), Palette::DIM));
            let gap = 9 - e.kind.name().len();
            let room = width.saturating_sub(words::line_width(&line) + gap);
            if room > 0 && !e.description.is_empty() {
                let text = Typed::Command.show(&e.description, scanner);
                line.push_span(" ".repeat(gap));
                line.push_span(Span::styled(shorten(&text, room), Palette::DIM));
            }
        }
        line
    }
}

fn footer(current: Option<&Entry>, width: usize, act: Style) -> Line<'static> {
    let space = match current.and_then(switch) {
        Some(true) => "Space turn on · ",
        Some(false) => "Space turn off · ",
        None => "",
    };
    let text = [
        format!("↑↓ move · {space}r look for changes · Esc close"),
        format!("{space}r refresh · Esc close"),
        "r refresh · Esc close".to_owned(),
    ]
    .into_iter()
    .find(|text| words::width(text) <= width)
    .unwrap_or_else(|| "Esc".to_owned());
    let mut line = Line::default();
    for part in text.split(" · ") {
        if !line.spans.is_empty() {
            line.push_span(Span::styled(" · ", Palette::DIM));
        }
        let (key, action) = part.split_once(' ').unwrap_or((part, ""));
        line.push_span(Span::styled(key.to_owned(), act).bold());
        if !action.is_empty() {
            line.push_span(Span::styled(format!(" {action}"), Palette::DIM));
        }
    }
    line
}

impl Screen {
    pub(crate) fn rows_wanted(&self) -> u16 {
        PICKER_CAP + 1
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
        home: &Path,
        scanner: Option<&Scanner>,
    ) -> Vec<Line<'static>> {
        let width = usize::from(width);
        let height = usize::from(height);
        let entries = sorted(view);
        let index = self.index(&entries);
        let current = entries.get(index).copied();
        let most = height.saturating_sub(FRAME + 1);
        let about = if self.said.is_none()
            && let Some(e) = current
        {
            detail(e, width, most, home, scanner)
        } else {
            let said = self.said.as_deref().unwrap_or(
                "None found. A skill is a folder with a SKILL.md in ~/.claude/skills \
                 or .claude/skills. A command is a .md file in a commands folder beside it.",
            );
            cut(&Typed::Command.show(said, scanner), width, most)
                .into_iter()
                .map(Line::from)
                .collect()
        };

        // Give up blank rows before scrolling the list. Only format visible
        // entries, even for a catalog of hundreds of commands.
        let capacity = height.saturating_sub(FRAME + about.len());
        enum Row {
            Group(&'static str),
            Entry(usize),
        }
        let mut rows = Vec::new();
        let mut cursor = 0;
        for (i, e) in entries.iter().enumerate() {
            if i == 0 || group(entries[i - 1]) != group(e) {
                rows.push(Row::Group(group(e).1));
            }
            if i == index {
                cursor = rows.len();
            }
            rows.push(Row::Entry(i));
        }
        let spare = capacity.saturating_sub(rows.len());
        let mut heading = Line::from(Span::raw("Skills and commands").bold());
        let mut count = counts(view, |n| n.to_string());
        let mut shorter = Vec::new();
        if self.refreshed {
            count = format!("Read again: {count}");
            shorter.push("Read again".to_owned());
        }
        if rows.len() > capacity {
            let position = format!("{} of {}", index + 1, entries.len());
            count = format!("{position} · {count}");
            for form in &mut shorter {
                *form = format!("{position} · {form}");
            }
            shorter.push(position);
        }
        let room = width.saturating_sub(heading.width() + 1);
        if words::width(&count) > room {
            let last = shorter.pop().unwrap_or_default();
            let fits = |form: &String| words::width(form) <= room;
            count = shorter.into_iter().find(fits).unwrap_or(last);
        }
        counted(&mut heading, count, width);
        let mut lines = vec![Line::default(), heading];
        let columns = Columns::new(&entries, width);
        let first = (cursor + 1).saturating_sub(capacity);
        let mut gaps = spare.saturating_sub(2);
        for row in rows.into_iter().skip(first).take(capacity) {
            match row {
                Row::Group(label) => {
                    if gaps > 0 {
                        lines.push(Line::default());
                        gaps -= 1;
                    }
                    lines.push(Line::styled(format!("  {label}"), Palette::DIM));
                }
                Row::Entry(i) => {
                    lines.push(columns.row(entries[i], i == index, width, style, scanner));
                }
            }
        }
        if spare >= 1 {
            lines.push(Line::default());
        }
        lines.extend(about);
        if spare >= 2 {
            lines.push(Line::default());
        }
        lines.push(footer(current, width, style));
        lines
            .into_iter()
            .map(|line| words::menu_line(line, width, scanner))
            .collect()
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
    screen.refreshed = key.code == KeyCode::Char('r');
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
pub(crate) mod tests;
