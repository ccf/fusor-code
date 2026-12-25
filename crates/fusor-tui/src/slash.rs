//! The editor's slash menu. Navigation follows the displayed order even
//! when several commands share a row. Selection follows the name on resize.

use std::cell::{Cell, RefCell};
use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use crossterm::event::KeyCode;
use fusor_agent::extensions::{Entry, View};
use ratatui::text::{Line, Span};

use crate::app::App;
use crate::{commands, words};

type Builtin = (&'static str, &'static str, &'static str);

// Short menu copy. /help keeps the full usage and aliases.
const BUILTINS: &[Builtin] = &[
    ("/model", "[name]", "Choose the lead, sidekick and critic."),
    ("/effort", "[level]", "Choose low, medium or high effort."),
    (
        "/permissions",
        "[mode]",
        "See or switch what runs without asking.",
    ),
    (
        "/extensions",
        "",
        "Turn your skills and commands on or off.",
    ),
    (
        "/status",
        "",
        "Models, context, cost and where your code goes.",
    ),
    ("/sidekick", "", "Bring back the ChatGPT plan prompt."),
    ("/resume", "", "End this session and open an earlier one."),
    ("/land", "", "Changes held back from your folder, and why."),
    ("/cost", "", "What this session has cost, for each model."),
    ("/stats", "", "Tokens and cost for each model."),
    ("/clear", "", "End this session and start a new one."),
    ("/help", "", "List every command."),
    ("/quit", "", "End the session."),
];

#[derive(Default)]
pub(crate) struct Slash {
    dismissed: bool,
    // Only an arrow key changes the meaning of Enter or Tab.
    moved: Option<String>,
    packed: Cell<bool>,
    // What the marked name stood for, once the frame being drawn shows it whole.
    painted: RefCell<Option<Vec<Entry>>>,
    // Set after the synchronized frame reaches the terminal, never by a key.
    visible: Option<(Instant, Vec<Entry>)>,
}

impl Slash {
    pub fn dismiss(&mut self) {
        *self = Self {
            dismissed: true,
            ..Self::default()
        };
    }

    pub fn disarm(&mut self) {
        self.painted.take();
        self.visible = None;
    }

    pub fn drawn(&mut self) {
        let Some(shown) = self.painted.take() else {
            return self.disarm();
        };
        if self.visible.as_ref().is_none_or(|(_, old)| *old != shown) {
            self.visible = Some((Instant::now(), shown));
        }
    }

    pub fn selecting_model(&self) -> bool {
        self.moved.as_deref() == Some("/model")
    }
}

impl App {
    fn menu_prefix(&self) -> Option<&str> {
        let prefix = self.editor.text().strip_prefix('/')?;
        if self.slash.dismissed
            || prefix.contains(char::is_whitespace)
            || self.showing_card()
            || self.quit_dialog.is_some()
            || self.has_overlay()
            || self.plan_prompt.in_front()
            || self.files.open()
        {
            return None;
        }
        Some(prefix)
    }

    /// The menu omits unavailable entries. A typed name still has
    /// its usual completion, help entry and explanation.
    pub fn popup(&self) -> Vec<(&'static str, &'static str)> {
        if self.menu_prefix().is_none() {
            return Vec::new();
        }
        commands::popup(self)
            .into_iter()
            .filter(|(name, _)| !matches!(*name, "/compact" | "/sandbox"))
            .collect()
    }

    /// Whether Esc closes the menu. A moved mark can outlast the last match.
    pub(crate) fn menu_open(&self) -> bool {
        Menu::new(self).len() > 0 || self.slash.moved.is_some()
    }

    /// Called only when the editor owns the keys. Leave ordinary Enter
    /// and Tab (including ambiguous prefix completion) to the editor.
    pub(crate) fn slash_key(&mut self, code: KeyCode, read: Instant) -> bool {
        use KeyCode::{Down, Enter, Esc, Tab, Up};
        if !matches!(code, Up | Down | Esc | Tab | Enter) {
            return false;
        }
        let mut menu = Menu::new(self);
        if matches!(code, Tab | Enter) {
            let Some(name) = &self.slash.moved else {
                return false;
            };
            // Don't fall back to the typed prefix on a stale, clipped or
            // covered selection. It may itself name a different command.
            // Another definition can also have taken the name since the draw.
            let shown = self.slash.visible.as_ref();
            if shown.is_none_or(|(at, was)| read < *at || *was != menu.definitions(name))
                || menu.find(name).is_none()
            {
                return true;
            }
            if code == Tab {
                self.editor.set(&format!("{name} "));
            } else {
                self.editor.set(name);
            }
            self.slash = Slash::default();
            return code == Tab;
        }
        if code == Esc && self.menu_open() {
            self.slash.dismiss();
            return true;
        }
        if menu.len() == 0 {
            return false;
        }
        if self.slash.packed.get() {
            menu.packed_order();
        }
        let current = menu.cursor(self);
        let next = if code == Up {
            current.saturating_sub(1)
        } else {
            (current + 1).min(menu.len() - 1)
        };
        if next != current {
            self.slash.moved = Some(menu.entry(next).0);
            self.slash.disarm();
        }
        true
    }
}

/// Keep the catalog snapshot and just the matching slice. A large project
/// need not copy every description on each frame or cut off the last match.
#[derive(Default)]
pub(crate) struct Menu {
    view: Option<Arc<View>>,
    yours: Range<usize>,
    fusor: Vec<Builtin>,
}

impl Menu {
    pub fn new(app: &App) -> Self {
        let Some(prefix) = app.menu_prefix() else {
            return Self::default();
        };
        let available = app.popup();
        let fusor = BUILTINS
            .iter()
            .copied()
            .filter(|(name, ..)| available.iter().any(|(n, _)| n == name))
            .collect();
        let view = commands::view(app);
        let yours = view.as_ref().map_or(0..0, |v| {
            let first = v.typable.partition_point(|t| t.name.as_str() < prefix);
            let count = v.typable[first..].partition_point(|t| t.name.starts_with(prefix));
            first..first + count
        });
        Self { view, yours, fusor }
    }

    fn len(&self) -> usize {
        self.yours.len() + self.fusor.len()
    }

    pub fn rows_wanted(&self) -> usize {
        let groups = usize::from(!self.yours.is_empty()) + usize::from(!self.fusor.is_empty());
        self.len() + 2 * groups
    }

    fn entry(&self, i: usize) -> (String, &str, &str) {
        if i < self.yours.len() {
            let t = &self.view.as_ref().unwrap().typable[self.yours.start + i];
            (
                format!("/{}", t.name),
                t.hint.as_deref().unwrap_or(""),
                &t.description,
            )
        } else {
            let (name, hint, what) = self.fusor[i - self.yours.len()];
            (name.to_owned(), hint, what)
        }
    }

    fn find(&self, name: &str) -> Option<usize> {
        let bare = name.strip_prefix('/')?;
        if let Some(view) = &self.view
            && let Ok(i) =
                view.typable[self.yours.clone()].binary_search_by(|t| t.name.as_str().cmp(bare))
        {
            return Some(i);
        }
        self.fusor
            .iter()
            .position(|v| v.0 == name)
            .map(|i| i + self.yours.len())
    }

    /// Every file that defines `name`, with the one in use. None for a built-in.
    fn definitions(&self, name: &str) -> Vec<Entry> {
        let entries = self.view.iter().flat_map(|v| &v.entries);
        entries
            .filter(|e| name.strip_prefix('/') == Some(e.name.as_str()))
            .cloned()
            .collect()
    }

    fn cursor(&self, app: &App) -> usize {
        // An exact built-in might follow longer personal matches.
        self.find(app.slash.moved.as_deref().unwrap_or(app.editor.text()))
            .unwrap_or(0)
    }

    fn packed_order(&mut self) {
        self.fusor.sort_by_key(|(name, ..)| match *name {
            "/land" | "/clear" => 1,
            "/help" => 2,
            "/stats" => 3,
            "/quit" => 4,
            _ => 0,
        });
    }

    /// Join adjacent names in order of priority. Each keeps two
    /// cells for its own marker, so moving through a row never shifts it.
    fn pack(&self, width: usize, target: usize) -> Vec<Range<usize>> {
        let mut rows: Vec<_> = (self.yours.len()..self.len()).map(|i| i..i + 1).collect();
        for priority in 0..=2 {
            if rows.len() <= target {
                break;
            }
            // Treat help, stats and quit as one group whenever they fit.
            let mut i = 0;
            while (priority == 0 || rows.len() > target) && i + 1 < rows.len() {
                let joined = rows[i].start..rows[i + 1].end;
                let names =
                    &self.fusor[joined.start - self.yours.len()..joined.end - self.yours.len()];
                let cost: usize = names.iter().map(|(name, ..)| name.len() + 4).sum();
                let rank = names
                    .iter()
                    .map(|(name, ..)| match *name {
                        "/help" | "/stats" | "/quit" => 0,
                        "/clear" | "/land" => 2,
                        _ => 1,
                    })
                    .max()
                    .unwrap_or(0);
                if rank <= priority && cost - 2 <= width {
                    rows[i] = joined;
                    rows.remove(i + 1);
                } else {
                    i += 1;
                }
            }
        }
        rows
    }

    /// Keep the built-ins in view when a long list of personal commands
    /// scrolls. Below that size, slide the window over both groups.
    fn window(
        &self,
        mut builtins: Vec<Range<usize>>,
        cursor: usize,
        capacity: usize,
    ) -> Vec<Range<usize>> {
        let own = self.yours.len();
        let above = capacity.saturating_sub(builtins.len());
        let start = (cursor + 1)
            .saturating_sub(above.max(1))
            .min(own.saturating_sub(above));
        if above == 0 {
            let first = builtins
                .iter()
                .position(|r| r.contains(&cursor))
                .map_or(0, |i| (i + 1).saturating_sub(capacity));
            builtins.drain(..first);
        }
        let end = if above > 0 {
            (start + above).min(own)
        } else {
            own
        };
        (start..end)
            .map(|i| i..i + 1)
            .chain(builtins)
            .take(capacity)
            .collect()
    }

    pub fn lines(mut self, app: &App, width: usize, room: usize) -> Vec<Line<'static>> {
        if self.len() == 0 || room == 0 {
            return Vec::new();
        }
        let compact = self.rows_wanted() > room;
        app.slash.packed.set(compact);
        if compact {
            self.packed_order();
        }
        let cursor = self.cursor(app);
        let own = self.yours.len();
        let groups = usize::from(own > 0) + usize::from(!self.fusor.is_empty());
        let builtins = self.pack(width, room.saturating_sub(own + 2 * groups));
        let total = own + builtins.len();
        let count = usize::from(total > room && room > 1);
        let spare = if total <= room {
            room - total
        } else {
            (room - count).saturating_sub(groups)
        };
        let headings = spare >= groups;
        let gaps = spare >= 2 * groups;
        let capacity = room - count - groups * (usize::from(headings) + usize::from(gaps));
        // In a single row a partial list and its count have to share.
        let one = room == 1 && total > 1;
        let rows = if one {
            std::iter::once(cursor..cursor + 1).collect()
        } else {
            self.window(builtins, cursor, capacity)
        };
        let hidden = self.len() - rows.iter().map(Range::len).sum::<usize>();

        let c = app.palette();
        let dim = c.muted();
        let scanner = app.scanner.as_deref();
        let fit = |line| words::menu_line(line, width, scanner);
        // Measure only single-command rows, including any argument hint.
        let column = rows
            .iter()
            .filter(|r| r.len() == 1)
            .map(|r| {
                let (name, hint, _) = self.entry(r.start);
                2 + name.len() + hint_width(width, &name, hint) + 2
            })
            .max()
            .unwrap_or(0);
        let mut lines = Vec::new();
        let mut last_group = None;
        for row in rows {
            let group = if row.start < own { "Yours" } else { "Fusor" };
            if last_group != Some(group) {
                if gaps && last_group.is_some() {
                    lines.push(Line::default());
                }
                if headings {
                    lines.push(fit(Line::styled(format!("  {group}"), dim)));
                }
                last_group = Some(group);
            }
            lines.push(self.command_row(app, row, cursor, width, column, one.then_some(hidden)));
        }
        if hidden > 0 && count > 0 {
            let mut more = format!("+{hidden}");
            if more.len() + 5 <= width {
                more.push_str(" more");
                if more.len() + ", type to narrow".len() <= width {
                    more.push_str(", type to narrow");
                }
            }
            lines.push(fit(Line::styled(more, dim)));
        }
        if gaps {
            lines.push(Line::default());
        }
        lines
    }

    fn command_row(
        &self,
        app: &App,
        row: Range<usize>,
        cursor: usize,
        width: usize,
        column: usize,
        beside: Option<usize>,
    ) -> Line<'static> {
        let c = app.palette();
        let dim = c.muted();
        let scanner = app.scanner.as_deref();
        let typed = app.editor.text();
        let mut line = Line::default();
        let mut marked = None;
        for i in row.clone() {
            if i > row.start {
                line.push_span("  ");
            }
            let (name, hint, what) = self.entry(i);
            if i == cursor {
                marked = Some((words::line_width(&line), name.clone()));
                line.push_span(Span::styled("❯ ", c.act.bold()));
            } else {
                line.push_span("  ");
            }
            let safe = words::Typed::Command.show(&name, scanner);
            let shown = crate::models::shorten(&safe, width.saturating_sub(2));
            let tail = if typed.len() > 1 && shown.starts_with(typed) {
                line.push_span(Span::styled(typed.to_owned(), c.plain.bold().underlined()));
                &shown[typed.len()..]
            } else {
                &shown
            };
            line.push_span(Span::styled(tail.to_owned(), c.act));
            if let Some(hidden) = beside {
                let count = format!("  +{hidden}");
                if words::line_width(&line) + count.len() <= width {
                    line.push_span(Span::styled(count, dim));
                }
            } else if row.len() == 1 && column < width {
                if hint_width(width, &name, hint) > 0 {
                    line.push_span(Span::styled(format!(" {}", crate::shown_safely(hint)), dim));
                }
                let text = words::Typed::Command.show(what, scanner);
                line.push_span(" ".repeat(column.saturating_sub(words::line_width(&line))));
                line.push_span(crate::models::shorten(&text, width - column));
            }
        }
        let line = words::menu_line(line, width, scanner);
        // Only ASCII and spaces precede the mark on a shared row.
        if let Some((at, name)) = marked
            && app.slash.moved.as_ref() == Some(&name)
            && line
                .to_string()
                .get(at..)
                .and_then(|s| s.strip_prefix("❯ "))
                .and_then(|s| s.split_whitespace().next())
                == Some(name.as_str())
        {
            app.slash.painted.replace(Some(self.definitions(&name)));
        }
        line
    }
}

/// Keep a long argument example from crowding out every description.
fn hint_width(width: usize, name: &str, hint: &str) -> usize {
    if width <= 60 || hint.is_empty() {
        return 0;
    }
    let cells = 1 + words::width(hint);
    if 4 + name.len() + cells <= width / 2 {
        cells
    } else {
        0
    }
}

#[cfg(test)]
mod tests;
