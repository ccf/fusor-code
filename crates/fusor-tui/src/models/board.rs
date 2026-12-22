//! The model screen: a column each for the lead, the sidekick and the critic. It knows
//! only the rows it is given and what the person has picked, and nothing of the chat.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fusor_protocol::ModelRef;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::menu::words;
use super::{counted, fit, shorten};

/// From here every column shows its prices.
const EVERY_PRICE: usize = 90;
/// From here all three columns are side by side.
const SIDE_BY_SIDE: usize = 66;
/// The widest catalogue name and price beside the marks, with a space after them.
const PRICED: usize = 30;
/// The cursor, the mark and a space.
const MARKS: usize = 3;
/// Rows of the list kept when the detail is long.
const LEAST_ROWS: usize = 3;

const TITLES: [&str; 3] = [
    "Choose models · List rates in USD per million tokens, input/output",
    "Choose models · USD per million tokens, in/out",
    "Choose models",
];
const SUBTITLES: [&str; 3] = [
    "Enter uses your picks in this chat. /model save keeps them for new chats.",
    "Enter: this chat. /model save: new chats.",
    "Enter: this chat only",
];
/// Only `/model NAME` changes the lead, so only its column says it.
const LEAD_SUBTITLES: [&str; 2] = [
    "Enter uses your picks in this chat. /model save keeps them. Type /model NAME for others.",
    "Enter: this chat. /model save: new chats. Type /model NAME for others.",
];
/// The reason beside the lead in use while another waits. Its price goes to the detail.
pub(super) const IN_USE: &str = "in use";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Lead,
    Sidekick,
    Critic,
}

impl Role {
    const ALL: [Self; 3] = [Self::Lead, Self::Sidekick, Self::Critic];

    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Lead => "Lead",
            Self::Sidekick => "Sidekick",
            Self::Critic => "Critic",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    None,
    Auto,
    Model(ModelRef),
}

impl Choice {
    /// The name a typed command takes.
    pub(super) fn typed(&self) -> String {
        match self {
            Self::None => "none".to_owned(),
            Self::Auto => "auto".to_owned(),
            Self::Model(model) => model.to_string(),
        }
    }
}

pub(super) struct Row {
    pub choice: Choice,
    pub name: String,
    pub price: String,
    /// Takes the price's place, a word or two. The detail explains it.
    pub reason: &'static str,
    pub detail: String,
    /// Space and Enter work here.
    pub usable: bool,
    pub dim: bool,
}

pub(super) struct Column {
    pub rows: Vec<Row>,
    /// What stays in effect without a pick.
    pub now: Choice,
    /// The draft: a pick that can be used, or else `now`.
    pub mark: Choice,
    /// The mark was picked, and using it changes something though it equals `now`.
    pub again: bool,
    /// When `now` takes effect, if it waits.
    pub waits: Option<&'static str>,
}

impl Column {
    /// A pick whose row is gone or cannot be used any more is no draft.
    pub fn new(rows: Vec<Row>, now: Choice, pick: Option<&Choice>) -> Self {
        let usable = |pick: &&Choice| rows.iter().any(|r| r.usable && r.choice == **pick);
        let mark = pick.filter(usable).unwrap_or(&now).clone();
        Self {
            rows,
            now,
            mark,
            again: false,
            waits: None,
        }
    }

    pub fn change(&self) -> Option<&Choice> {
        (self.again || self.mark != self.now).then_some(&self.mark)
    }

    /// The marked row's name, for a line that shows no more of the column.
    fn marked(&self) -> String {
        let row = self.rows.iter().find(|r| r.choice == self.mark);
        let name = row.map_or("None", |r| &r.name);
        match self.waits.filter(|_| self.mark == self.now) {
            Some(when) => format!("{name} ({when})"),
            None => name.to_owned(),
        }
    }
}

pub(super) type Columns = [Column; 3];

/// What a key asks of the screen's owner.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Act {
    Stay,
    Close,
    Apply,
}

pub(crate) struct Board {
    focus: Role,
    /// The row last visited in each column.
    cursors: [Option<Choice>; 3],
    picks: [Option<Choice>; 3],
    /// Why the last choice made here was refused, until the next key.
    pub(crate) refusal: Option<String>,
}

impl Board {
    pub(crate) fn open(focus: Role) -> Self {
        Self {
            focus,
            cursors: [const { None }; 3],
            picks: [const { None }; 3],
            refusal: None,
        }
    }

    pub(crate) fn focus(&self) -> Role {
        self.focus
    }

    pub(super) fn pick(&self, role: Role) -> Option<&Choice> {
        self.picks[role as usize].as_ref()
    }

    /// The cursor's row, or the marked one when that row is gone.
    fn position(&self, role: Role, column: &Column) -> usize {
        let at = |choice: &Choice| column.rows.iter().position(|r| r.choice == *choice);
        let cursor = self.cursors[role as usize].as_ref();
        cursor
            .and_then(at)
            .or_else(|| at(&column.mark))
            .or_else(|| column.rows.iter().position(|r| r.usable))
            .unwrap_or(0)
    }

    pub(super) fn on_key(&mut self, key: KeyEvent, columns: &Columns) -> Act {
        self.refusal = None;
        if key.code == KeyCode::Esc {
            return Act::Close;
        }
        // A terminal reports Shift+Tab with the modifier or without it.
        let back = key.code == KeyCode::BackTab;
        if !(key.modifiers.is_empty() || back && key.modifiers == KeyModifiers::SHIFT) {
            return Act::Stay;
        }
        let column = &columns[self.focus as usize];
        let i = self.position(self.focus, column);
        let row = &column.rows[i];
        let to = |i: usize| column.rows.get(i).map(|r| r.choice.clone());
        let at = self.focus as usize;
        match key.code {
            KeyCode::Up if i > 0 => self.cursors[at] = to(i - 1),
            KeyCode::Down if i + 1 < column.rows.len() => self.cursors[at] = to(i + 1),
            KeyCode::Left => self.focus = Role::ALL[at.saturating_sub(1)],
            KeyCode::Right => self.focus = Role::ALL[(at + 1).min(2)],
            KeyCode::Tab => self.focus = Role::ALL[(at + 1) % 3],
            KeyCode::BackTab => self.focus = Role::ALL[(at + 2) % 3],
            KeyCode::Char(' ') if row.usable => {
                self.cursors[at] = Some(row.choice.clone());
                self.picks[at] = Some(row.choice.clone());
            }
            // It uses the picks of every column, whatever row the cursor is on.
            KeyCode::Enter if changed(columns) => return Act::Apply,
            KeyCode::Enter if row.usable => {
                if row.choice == column.mark {
                    return Act::Close;
                }
                // Moving picks nothing, so closing here would look like a change.
                self.refusal = Some(format!(
                    "Nothing is picked yet. Space picks {}, then Enter uses it.",
                    row.name
                ));
            }
            _ => {}
        }
        Act::Stay
    }

    fn widths(&self, width: usize) -> [usize; 3] {
        if width >= EVERY_PRICE {
            let one = (PRICED + 1).min(width / 3);
            [one, one, width - 2 * one]
        } else if width >= SIDE_BY_SIDE {
            let mut widths = [(width - PRICED) / 2; 3];
            widths[self.focus as usize] = PRICED;
            widths
        } else {
            let mut widths = [0; 3];
            widths[self.focus as usize] = width;
            widths
        }
    }

    pub(super) fn lines(
        &self,
        columns: &Columns,
        width: usize,
        height: usize,
        style: Style,
    ) -> Vec<Line<'static>> {
        let widths = self.widths(width);
        let focus = self.focus as usize;
        let priced = |i: usize| width >= EVERY_PRICE || i == focus;
        let grids: Vec<_> = (0..3)
            .map(|i| Grid::new(&columns[i], widths[i], priced(i)))
            .collect();
        let at = self.position(self.focus, &columns[focus]);
        let row = &columns[focus].rows[at];

        // Measure every detail, so the list stays where it is as the cursor moves.
        let details = columns.iter().zip(&grids).flat_map(|(column, grid)| {
            let rows = column.rows.iter();
            rows.map(|row| words(&grid.detail(row), width).len())
        });
        let longest = details.max().unwrap_or(1);
        let detail = match &self.refusal {
            Some(why) => words(why, width),
            None => words(&grids[focus].detail(row), width),
        };
        let others = usize::from(width < SIDE_BY_SIDE);
        // The title, the headings, the other picks and the keys.
        let frame = 3 + others;
        let most = height.saturating_sub(frame + LEAST_ROWS).max(1);
        let detail = cut(detail, height.saturating_sub(frame + 1).max(1), width);
        let reserved = longest.min(most).max(detail.len());
        let all = columns
            .iter()
            .zip(widths)
            .filter(|(_, w)| *w > 0)
            .map(|(c, _)| c.rows.len())
            .max()
            .unwrap_or(1);
        let spare = height.saturating_sub(frame + all + reserved);
        let subtitle = spare >= 1;
        let blanks = spare.saturating_sub(1).min(2);
        let room = height.saturating_sub(frame + reserved).max(1);
        let shown = all.min(room);

        let own = columns[focus].rows.len();
        let first = window(at, own, shown);
        let count = (own > shown).then(|| format!("{}-{} of {own}", first + 1, first + shown));
        let count_width = count.as_ref().map_or(0, |c| c.width() + 1);
        let mut title = Line::from(first_fit(&TITLES, width.saturating_sub(count_width)).bold());
        if let Some(count) = count {
            counted(&mut title, count, width);
        }
        let mut lines = vec![title];
        if subtitle {
            // A lead that policy fixes cannot be typed either.
            let open = self.focus == Role::Lead && columns[focus].rows.iter().any(|r| r.usable);
            let lead = LEAD_SUBTITLES.iter().filter(|_| open);
            let lead = lead.copied().find(|form| form.width() <= width);
            let text = lead.unwrap_or_else(|| first_fit(&SUBTITLES, width));
            lines.push(Line::from(text).dim());
        }
        if blanks > 0 {
            lines.push(Line::default());
        }
        let mut heading = Line::default();
        for role in Role::ALL {
            let i = role as usize;
            if widths[i] > 0 {
                let text = Span::raw(format!("{:<1$}", role.title(), widths[i]));
                heading.push_span(if i == focus { text.bold() } else { text.dim() });
            }
        }
        lines.push(heading);
        for y in 0..shown {
            let mut line = Line::default();
            for (i, column) in columns.iter().enumerate().filter(|(i, _)| widths[*i] > 0) {
                let cursor = (i == focus).then_some(at);
                let anchor = cursor.unwrap_or_else(|| {
                    let mark = |r: &Row| r.choice == column.mark;
                    column.rows.iter().position(mark).unwrap_or(0)
                });
                let n = window(anchor, column.rows.len(), shown) + y;
                match column.rows.get(n) {
                    Some(row) => {
                        let cursor = (cursor == Some(n)).then_some(style);
                        grids[i].push(&mut line, row, row.choice == column.mark, cursor);
                    }
                    None => line.push_span(" ".repeat(widths[i])),
                }
            }
            lines.push(line);
        }
        if others > 0 {
            let picks = Role::ALL
                .iter()
                .filter(|r| **r != self.focus)
                .map(|r| format!("{} {}", r.title(), columns[*r as usize].marked()));
            let picks = picks.collect::<Vec<_>>().join(" · ");
            lines.push(Line::from(shorten(&picks, width)).dim());
        }
        if blanks > 1 {
            lines.push(Line::default());
        }
        lines.extend(detail.into_iter().map(Line::from));
        lines.push(Line::from(footer(row.usable, changed(columns), width)).dim());
        // Never cut silently: a line that does not fit ends in `…`.
        lines.into_iter().map(|line| fit(line, width)).collect()
    }
}

fn changed(columns: &Columns) -> bool {
    columns.iter().any(|c| c.change().is_some())
}

/// The first row shown so that row `at` is on screen.
fn window(at: usize, rows: usize, shown: usize) -> usize {
    (at + 1)
        .saturating_sub(shown)
        .min(rows.saturating_sub(shown))
}

/// At most `most` rows, saying so when some go.
fn cut(mut rows: Vec<String>, most: usize, width: usize) -> Vec<String> {
    if rows.len() > most {
        rows.truncate(most);
        if let Some(last) = rows.last_mut() {
            *last = shorten(&format!("{last}…"), width);
        }
    }
    rows
}

fn first_fit(forms: &[&'static str; 3], width: usize) -> &'static str {
    let fits = |form: &&&str| form.width() <= width;
    forms.iter().find(fits).unwrap_or(&forms[2])
}

/// Names only the keys that do something: Space on a row that can be picked, and Enter
/// there or once something is picked.
fn footer(usable: bool, changed: bool, width: usize) -> &'static str {
    let forms: &[&str] = if usable {
        &[
            "↑↓ move · ←→ column · Tab next · Space pick · Enter use · Esc cancel",
            "↑↓ move · ←→ column · Space pick · Enter use · Esc cancel",
            "←→ column · Space pick · Enter use · Esc cancel",
            "Space pick · Enter use · Esc cancel",
            "Space · Enter · Esc",
        ]
    } else if changed {
        &[
            "↑↓ move · ←→ column · Tab next · Enter use · Esc cancel",
            "↑↓ move · ←→ column · Enter use · Esc cancel",
            "←→ column · Enter use · Esc cancel",
            "Enter use · Esc cancel",
        ]
    } else {
        &[
            "↑↓ move · ←→ column · Tab next · Esc cancel",
            "↑↓ move · ←→ column · Esc cancel",
            "←→ column · Esc cancel",
            "Esc cancel",
        ]
    };
    let form = forms.iter().find(|form| form.width() <= width);
    form.copied().unwrap_or("Esc")
}

/// How one column fits its width.
struct Grid {
    width: usize,
    /// Prices and reasons are shown.
    priced: bool,
    /// Where they start, counted from the names.
    pad: usize,
}

impl Grid {
    fn new(column: &Column, width: usize, priced: bool) -> Self {
        // A space stays free before the next column.
        let inner = width.saturating_sub(MARKS + 1);
        // Auto's name can be longer than any other, and it has no price to line up.
        let fits = |row: &&Row| {
            matches!(row.choice, Choice::Model(_))
                && row.name.width() + 1 + side(row).width() <= inner
        };
        let names = column.rows.iter().filter(fits).map(|r| r.name.width());
        Self {
            width,
            priced,
            pad: names.max().unwrap_or(0),
        }
    }

    /// The gap before the price or reason, which is shown whole or not at all. A column
    /// without prices still tells the lead in use from the one that waits.
    fn gap(&self, row: &Row) -> Option<usize> {
        let (name, side) = (row.name.width(), side(row).width());
        let room = self
            .width
            .checked_sub(MARKS + 1 + name + side)
            .filter(|room| *room > 0 && side > 0)?;
        match (self.priced, row.reason) {
            (true, _) => Some((self.pad.saturating_sub(name) + 1).min(room)),
            (false, IN_USE) => Some(1),
            (false, _) => None,
        }
    }

    /// A price with no room in the row goes into the detail.
    fn detail(&self, row: &Row) -> String {
        let hidden = match row.reason {
            "" => self.gap(row).is_none(),
            // It can be picked, or leads now, so its price still counts.
            reason => row.usable || reason == IN_USE,
        };
        if hidden && !row.price.is_empty() {
            format!("{} · {} per million", row.detail, row.price)
        } else {
            row.detail.clone()
        }
    }

    fn push(&self, line: &mut Line<'static>, row: &Row, marked: bool, cursor: Option<Style>) {
        let style = if row.dim {
            Style::new().dim()
        } else {
            Style::new()
        };
        line.push_span(match cursor {
            Some(style) => Span::styled("❯", style),
            None => Span::raw(" "),
        });
        let mark = if marked { "✓ " } else { "  " };
        let name = shorten(&row.name, self.width.saturating_sub(MARKS + 1));
        let mut text = format!("{mark}{name}");
        if let Some(gap) = self.gap(row) {
            text.push_str(&" ".repeat(gap));
            text.push_str(side(row));
        }
        let rest = self.width.saturating_sub(1 + text.width());
        line.push_span(Span::styled(text, style));
        line.push_span(" ".repeat(rest));
    }
}

fn side(row: &Row) -> &str {
    if row.reason.is_empty() {
        &row.price
    } else {
        row.reason
    }
}

#[cfg(test)]
mod tests;
