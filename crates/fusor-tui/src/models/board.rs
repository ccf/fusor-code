//! The model screen: a column each for the lead, the sidekick and the critic, and one effort
//! scale under them. It knows only the rows and efforts it is given, what the person has
//! picked and what its owner's keys do. A running chat and the screen before the first chat
//! both use it.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fusor_protocol::{Effort, ModelRef};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

#[cfg(test)]
use super::limit_rows;
use crate::palette::Palette;

use super::{counted, marked, shorten_name};
use crate::words::{self as cells, Typed};

/// The title can grow wider than the model columns.
pub(super) const BOARD_WIDTH: u16 = 100;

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
/// The scale's stops. A higher effort comes only from a flag or settings.
pub(crate) const STOPS: [Effort; 3] = [Effort::Low, Effort::Medium, Effort::High];
/// What stands between the label and the stops, and between two stops, widest first.
const SCALES: [(&str, &str); 3] = [("Effort ", " ───── "), ("Effort ", " "), ("", " ")];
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

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Lead => "Lead",
            Self::Sidekick => "Sidekick",
            Self::Critic => "Critic",
        }
    }
}

/// Where the keys go: one of the columns, or the scale under them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Focus {
    Column(Role),
    Effort,
}

impl Focus {
    /// In Tab's order.
    const ALL: [Self; 4] = [
        Self::Column(Role::Lead),
        Self::Column(Role::Sidekick),
        Self::Column(Role::Critic),
        Self::Effort,
    ];

    /// The stop `by` places on, around the end.
    fn turn(self, by: usize) -> Self {
        let at = Self::ALL.iter().position(|f| *f == self).unwrap_or(0);
        Self::ALL[(at + by) % Self::ALL.len()]
    }
}

impl From<Role> for Focus {
    fn from(role: Role) -> Self {
        Self::Column(role)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Nothing yet: no row is marked, and the person has to pick one.
    Open,
    None,
    Auto,
    Model(ModelRef),
}

/// Whose screen it is, which decides what its keys do and say.
pub(super) enum Host {
    /// Enter uses the picks in a running chat, and a question follows where one is due.
    Chat,
    /// Before the first chat Enter takes every marked model, picked or not.
    First {
        /// Where Enter saves.
        file: String,
        /// Esc starts the chat without an answer. Otherwise it quits.
        starts: bool,
    },
    /// In `fusor setup`, where no chat follows. Enter takes every marked model there too.
    Setup {
        /// Where Enter saves.
        file: String,
    },
}

impl Host {
    fn takes_marks(&self) -> bool {
        matches!(self, Self::First { .. } | Self::Setup { .. })
    }

    /// `lead` is whether the cursor is in a lead column that can be changed.
    fn subtitle(&self, lead: bool, width: usize) -> String {
        let file = match self {
            Self::Chat => {
                let typed = LEAD_SUBTITLES.iter().filter(|_| lead);
                let typed = typed.copied().find(|form| form.width() <= width);
                return typed
                    .unwrap_or_else(|| first_fit(&SUBTITLES, width))
                    .to_owned();
            }
            Self::First { file, .. } | Self::Setup { file } => file,
        };
        let forms = if matches!(self, Self::Setup { .. }) {
            [
                format!("Enter only saves, to {file}. Esc leaves your models as they are."),
                format!("Enter only saves, to {file}."),
                "Enter only saves your picks.".to_owned(),
            ]
        } else {
            [
                format!("Enter saves your picks to {file}. s uses them for this run only."),
                format!("Enter saves to {file}. s: this run only."),
                "Enter saves your picks. s: this run only.".to_owned(),
            ]
        };
        let fits = forms.iter().position(|form| form.width() <= width);
        forms[fits.unwrap_or(2)].clone()
    }

    /// What Enter and Esc do, for the keys' row.
    fn hints(&self) -> (&'static str, &'static str) {
        match self {
            Self::Chat => ("Enter use", "Esc cancel"),
            Self::First { starts: true, .. } => ("Enter save · s just once", "Esc start"),
            Self::First { starts: false, .. } => ("Enter save · s just once", "Esc quit"),
            Self::Setup { .. } => ("Enter save", "Esc leave as is"),
        }
    }

    fn nothing_picked(&self, row: &Row) -> String {
        let name = &row.name;
        let takes = match self {
            Self::Setup { .. } => "Enter takes",
            _ => "Enter and s take",
        };
        match self {
            Self::Chat => {
                format!("Nothing is picked yet. Space picks {name}, then Enter uses it.")
            }
            _ if row.usable => format!("{takes} the models marked ✓. Space picks {name}."),
            _ => format!("{takes} the models marked ✓. Move to one first."),
        }
    }
}

impl Choice {
    /// The name a typed command takes. Nothing picked yet has none.
    pub fn typed(&self) -> Option<String> {
        match self {
            Self::Open => None,
            Self::None => Some("none".to_owned()),
            Self::Auto => Some("auto".to_owned()),
            Self::Model(model) => Some(model.to_string()),
        }
    }
}

pub(super) struct Row {
    pub choice: Choice,
    pub name: String,
    pub price: String,
    /// Takes the price's place, a word or two. The detail explains it.
    pub reason: &'static str,
    /// For an available model the account and exact model precede any notes.
    /// Other choices and refusals have a standalone explanation instead.
    pub account: Option<String>,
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
        let none = if self.mark == Choice::Open {
            "not picked"
        } else {
            "None"
        };
        let name = row.map_or(none, |r| &r.name);
        match self.waits.filter(|_| self.mark == self.now) {
            Some(when) => format!("{name} ({when})"),
            None => name.to_owned(),
        }
    }
}

pub(super) type Columns = [Column; 3];

/// The efforts in force, and what the scale may do to them.
pub(crate) struct Scale {
    pub lead: Effort,
    pub sidekick: Option<Effort>,
    /// The person chose this one in the chat, so picking it again does nothing.
    pub chosen: Option<Effort>,
    pub usable: bool,
    pub detail: String,
}

impl Scale {
    /// The stop that says what both roles ask for, when one does.
    fn in_force(&self) -> Option<Effort> {
        let same = self.sidekick.is_none_or(|e| e == self.lead);
        Some(self.lead).filter(|e| same && STOPS.contains(e))
    }

    fn values(&self) -> String {
        let lead = format!("Lead {}", self.lead.as_str());
        match self.sidekick {
            Some(sidekick) => format!("{lead} · Sidekick {}", sidekick.as_str()),
            None => lead,
        }
    }
}

/// What a key asks of the screen's owner.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Act {
    Stay,
    Close,
    Apply,
}

pub(crate) struct Board {
    host: Host,
    focus: Focus,
    /// The column last visited, which stays the one with prices while the scale has the keys.
    column: Role,
    /// The row last visited in each column.
    cursors: [Option<Choice>; 3],
    picks: [Option<Choice>; 3],
    /// The stop picked, `None` while the scale is untouched or back at the one in force.
    effort: Option<Effort>,
    /// Why the last choice made here was refused, until the next key.
    pub(crate) refusal: Option<String>,
}

impl Board {
    pub(crate) fn open(focus: impl Into<Focus>) -> Self {
        Self::hosted(Host::Chat, focus)
    }

    pub(super) fn hosted(host: Host, focus: impl Into<Focus>) -> Self {
        let focus = focus.into();
        Self {
            host,
            focus,
            column: match focus {
                Focus::Column(role) => role,
                Focus::Effort => Role::Lead,
            },
            cursors: [const { None }; 3],
            picks: [const { None }; 3],
            effort: None,
            refusal: None,
        }
    }

    pub(crate) fn focus(&self) -> Focus {
        self.focus
    }

    fn go(&mut self, focus: Focus) {
        self.focus = focus;
        if let Focus::Column(role) = focus {
            self.column = role;
        }
    }

    pub(super) fn effort(&self) -> Option<Effort> {
        self.effort
    }

    /// The stop in brackets.
    fn stop(&self, scale: &Scale) -> Option<Effort> {
        self.effort.or(scale.in_force())
    }

    /// Whether Space picks the stop in brackets, though it may be in force already: picked,
    /// it also holds for a sidekick chosen later, and `/model save` keeps it.
    fn can_pick(&self, scale: &Scale) -> bool {
        let stop = self.stop(scale);
        scale.usable && stop.is_some() && stop != scale.chosen && self.effort.is_none()
    }

    fn changed(&self, columns: &Columns) -> bool {
        self.effort.is_some() || columns.iter().any(|c| c.change().is_some())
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

    pub(super) fn on_key(&mut self, key: KeyEvent, columns: &Columns, scale: &Scale) -> Act {
        self.refusal = None;
        if key.code == KeyCode::Esc {
            return Act::Close;
        }
        // A terminal reports Shift+Tab with the modifier or without it.
        let back = key.code == KeyCode::BackTab;
        if !(key.modifiers.is_empty() || back && key.modifiers == KeyModifiers::SHIFT) {
            return Act::Stay;
        }
        match key.code {
            KeyCode::Tab => self.go(self.focus.turn(1)),
            KeyCode::BackTab => self.go(self.focus.turn(Focus::ALL.len() - 1)),
            // It uses every pick, wherever the cursor is.
            KeyCode::Enter if self.changed(columns) => return Act::Apply,
            code => match self.focus {
                Focus::Column(role) => return self.on_column(code, role, &columns[role as usize]),
                Focus::Effort => return self.on_scale(code, scale),
            },
        }
        Act::Stay
    }

    fn on_scale(&mut self, code: KeyCode, scale: &Scale) -> Act {
        let now = self.stop(scale);
        let at = now.and_then(|now| STOPS.iter().position(|s| *s == now));
        let next = match (code, at) {
            (KeyCode::Up, _) => {
                self.go(self.column.into());
                None
            }
            (KeyCode::Enter, _) => return Act::Close,
            (KeyCode::Char(' '), _) if self.can_pick(scale) => {
                self.effort = now;
                None
            }
            (KeyCode::Left, Some(at)) => at.checked_sub(1),
            (KeyCode::Right, Some(at)) => Some(at + 1),
            // From no stop, the first press takes the one nearest the lead's effort.
            (KeyCode::Left | KeyCode::Right, None) => {
                let lead = STOPS.iter().position(|s| *s == scale.lead);
                Some(lead.unwrap_or(STOPS.len() - 1))
            }
            _ => None,
        };
        if let Some(stop) = next.and_then(|i| STOPS.get(i)).filter(|_| scale.usable) {
            self.effort = Some(*stop).filter(|stop| Some(*stop) != scale.in_force());
        }
        Act::Stay
    }

    fn on_column(&mut self, code: KeyCode, role: Role, column: &Column) -> Act {
        let i = self.position(role, column);
        let row = &column.rows[i];
        let to = |i: usize| column.rows.get(i).map(|r| r.choice.clone());
        let at = role as usize;
        match code {
            KeyCode::Up if i > 0 => self.cursors[at] = to(i - 1),
            KeyCode::Down if i + 1 < column.rows.len() => self.cursors[at] = to(i + 1),
            KeyCode::Left => self.go(Role::ALL[at.saturating_sub(1)].into()),
            KeyCode::Right => self.go(Role::ALL[(at + 1).min(2)].into()),
            KeyCode::Char(' ') if row.usable => {
                self.cursors[at] = Some(row.choice.clone());
                self.picks[at] = Some(row.choice.clone());
            }
            KeyCode::Enter if self.enters(row) => {
                if row.choice == column.mark {
                    return Act::Close;
                }
                // Moving picks nothing, so closing here would look like a change.
                self.refusal = Some(self.host.nothing_picked(row));
            }
            _ => {}
        }
        Act::Stay
    }

    /// Whether Enter does or says something on this row though nothing is picked.
    fn enters(&self, row: &Row) -> bool {
        row.usable || self.host.takes_marks()
    }

    /// The fewest rows that keep `facts` whole, with three rows of the list, the scale and
    /// a row of detail.
    pub(super) fn least(facts: usize, width: usize) -> usize {
        5 + LEAST_ROWS + usize::from(width < SIDE_BY_SIDE) + facts
    }

    /// Reserve every column and explanation before first run. The reader
    /// makes this area once, before the person starts moving between roles.
    pub(super) fn first_rows(
        &self,
        columns: &Columns,
        scale: &Scale,
        facts: usize,
        width: usize,
    ) -> usize {
        let widths = self.widths(width);
        let all = columns.iter().map(|c| c.rows.len()).max().unwrap_or(1);
        let mut detail = cells::wrap_line(&Line::from(scale.detail.as_str()), width as u16).len();
        for (i, column) in columns.iter().enumerate() {
            let grid = Grid::new(
                column,
                widths[i],
                width >= EVERY_PRICE || i == self.column as usize,
            );
            for row in &column.rows {
                detail = detail.max(grid.detail(row, width, usize::MAX, None).len());
            }
        }
        // The subtitle, four gaps and the actual list and detail replace
        // the minimum allocation of three choices and one detail row.
        Self::least(facts, width) - LEAST_ROWS - 1 + 5 + all + detail
    }

    /// In chat the viewport can follow a change of column or detail.
    /// Only ask for rows the open column can fill.
    pub(super) fn chat_rows(
        &self,
        columns: &Columns,
        scale: &Scale,
        width: usize,
        scanner: Option<&fusor_secrets::Scanner>,
    ) -> usize {
        let widths = self.widths(width);
        let focus = self.column as usize;
        let column = &columns[focus];
        let row = &column.rows[self.position(self.column, column)];
        let grid = Grid::new(column, widths[focus], true);
        let detail = self.explanation(row, &grid, scale, width, usize::MAX, scanner);
        let detail = self.detail_rows(column, &grid, width, detail.len(), scanner);
        // Title, subtitle, column headings, scale and keys, plus three gaps. A detail of one
        // row leaves a fourth above the keys, and a longer one is shown in its place.
        8 + usize::from(width < SIDE_BY_SIDE) + visible_rows(columns, widths) + detail.max(2)
    }

    /// The rows kept for the detail. In chat the longest one in the open column counts, so
    /// moving the mark moves neither the list nor the area. Elsewhere the area is made once.
    fn detail_rows(
        &self,
        column: &Column,
        grid: &Grid,
        width: usize,
        shown: usize,
        scanner: Option<&fusor_secrets::Scanner>,
    ) -> usize {
        let rows = column.rows.iter();
        let rows = rows.filter(|_| matches!(self.host, Host::Chat));
        rows.map(|row| grid.detail(row, width, usize::MAX, scanner).len())
            .fold(shown, usize::max)
    }

    fn explanation(
        &self,
        row: &Row,
        grid: &Grid,
        scale: &Scale,
        width: usize,
        room: usize,
        scanner: Option<&fusor_secrets::Scanner>,
    ) -> Vec<Line<'static>> {
        if let Some(why) = self
            .refusal
            .as_deref()
            .or_else(|| (self.focus == Focus::Effort).then_some(scale.detail.as_str()))
        {
            let safe = Typed::Command.show(why, scanner);
            cells::wrap_line(&Line::from(safe), width as u16)
        } else {
            grid.detail(row, width, room, scanner)
        }
    }

    fn widths(&self, width: usize) -> [usize; 3] {
        if width >= EVERY_PRICE {
            let one = (PRICED + 1).min(width / 3);
            // Use the extra space at 100 columns around the two longer
            // columns, keeping the lead and sidekick anchored.
            let middle = one + width.saturating_sub(96) / 2;
            [one, middle, width - one - middle]
        } else if width >= SIDE_BY_SIDE {
            let mut widths = [(width - PRICED) / 2; 3];
            widths[self.column as usize] = PRICED;
            widths
        } else {
            let mut widths = [0; 3];
            widths[self.column as usize] = width;
            widths
        }
    }

    /// `facts` are rows that stay whole, down to the height that [`Board::least`] gives.
    pub(super) fn lines(
        &self,
        columns: &Columns,
        scale: &Scale,
        facts: Vec<String>,
        (width, height): (usize, usize),
        style: Style,
        scanner: Option<&fusor_secrets::Scanner>,
    ) -> Vec<Line<'static>> {
        let title_width = width;
        let width = width.min(usize::from(BOARD_WIDTH));
        let widths = self.widths(width);
        let on_scale = self.focus == Focus::Effort;
        let focus = self.column as usize;
        let priced = |i: usize| width >= EVERY_PRICE || i == focus;
        let grids: Vec<_> = (0..3)
            .map(|i| Grid::new(&columns[i], widths[i], priced(i)))
            .collect();
        let at = self.position(self.column, &columns[focus]);
        let row = &columns[focus].rows[at];

        let others = usize::from(width < SIDE_BY_SIDE);
        // The title, the headings, the other picks, the facts and the keys.
        let frame = 3 + others + facts.len();
        let mut detail = self.explanation(
            row,
            &grids[focus],
            scale,
            width,
            height.saturating_sub(frame + 1),
            scanner,
        );
        // The scale gives way last, and only to a reason that would be cut to keep it. A stop
        // that the first Enter would save stays in view.
        let kept = self.host.takes_marks() && self.effort.is_some();
        let scaled = on_scale || kept || frame + 2 + detail.len() <= height;
        let frame = frame + usize::from(scaled);
        let most = height.saturating_sub(frame + 1).max(1);
        if detail.len() > most {
            detail.truncate(most);
            let last = &mut detail[most - 1];
            *last = Line::from(marked(&last.to_string(), width));
        }
        let all = visible_rows(columns, widths);
        // Rows kept for a longer detail never come from the list.
        let longest =
            self.detail_rows(&columns[focus], &grids[focus], width, detail.len(), scanner);
        let reserved = longest
            .min(height.saturating_sub(frame + all))
            .max(detail.len());
        let spare = height.saturating_sub(frame + all + reserved);
        let subtitle = spare >= 1;
        let top = spare >= 2;
        let blanks = spare.saturating_sub(2).min(3);
        let room = height.saturating_sub(frame + reserved).max(1);
        let shown = all.min(room);

        let own = columns[focus].rows.len();
        let first = window(at, own, shown);
        let count = (own > shown).then(|| format!("{}-{} of {own}", first + 1, first + shown));
        let count_width = count.as_ref().map_or(0, |c| c.width() + 1);
        let room = title_width.saturating_sub(count_width);
        let mut title = Line::from("Choose models".bold());
        counted(&mut title, "USD per million tokens, in/out".into(), room);
        if let Some(count) = count {
            counted(&mut title, count, title_width);
        }
        let mut lines = Vec::new();
        if top {
            lines.push(Line::default());
        }
        lines.push(title);
        if subtitle {
            // A lead that policy fixes cannot be typed either.
            let open = self.focus == Focus::Column(Role::Lead)
                && columns[focus].rows.iter().any(|r| r.usable);
            lines.push(Line::from(self.host.subtitle(open, width)).style(Palette::DIM));
        }
        if blanks > 0 {
            lines.push(Line::default());
        }
        let mut heading = Line::default();
        for role in Role::ALL {
            let i = role as usize;
            if widths[i] > 0 {
                let text = Span::raw(format!("{:<1$}", role.title(), widths[i]));
                let bold = i == focus && !on_scale;
                heading.push_span(if bold {
                    text.style(style).bold()
                } else {
                    text.style(Palette::DIM)
                });
            }
        }
        lines.push(heading);
        for y in 0..shown {
            let mut line = Line::default();
            for (i, column) in columns.iter().enumerate().filter(|(i, _)| widths[*i] > 0) {
                let cursor = (i == focus && !on_scale).then_some(at);
                let anchor = cursor.unwrap_or_else(|| {
                    let mark = |r: &Row| r.choice == column.mark;
                    column.rows.iter().position(mark).unwrap_or(0)
                });
                let n = window(anchor, column.rows.len(), shown) + y;
                match column.rows.get(n) {
                    Some(row) => {
                        grids[i].push(
                            &mut line,
                            row,
                            row.choice == column.mark,
                            cursor == Some(n),
                            style,
                        );
                    }
                    None => line.push_span(" ".repeat(widths[i])),
                }
            }
            lines.push(line);
        }
        if others > 0 {
            let mut picks = Line::default();
            for role in Role::ALL.into_iter().filter(|r| *r != self.column) {
                if !picks.spans.is_empty() {
                    picks.push_span(Span::styled(" · ", Palette::DIM));
                }
                picks.push_span(Span::styled(format!("{} ", role.title()), Palette::DIM));
                picks.push_span(columns[role as usize].marked());
            }
            // From the critic Tab goes on to the scale, and from the scale to the lead.
            let next = self.focus.turn(1);
            let opens = matches!(next, Focus::Column(role) if role != self.column);
            if opens && cells::line_width(&picks) + " · Tab opens them".width() <= width {
                picks.push_span(Span::styled(" · ", Palette::DIM));
                picks.push_span(Span::styled("Tab", style).bold());
                picks.push_span(Span::styled(" opens them", Palette::DIM));
            }
            lines.push(picks);
        }
        if blanks > 1 {
            lines.push(Line::default());
        }
        if scaled {
            lines.push(self.scale_line(scale, width, style));
        }
        lines.extend(facts.into_iter().map(Line::from));
        let kept = reserved - detail.len();
        lines.extend(detail);
        lines.extend(std::iter::repeat_n(Line::default(), kept));
        if blanks > 2 {
            lines.push(Line::default());
        }
        let changed = self.changed(columns);
        let enters = changed || self.host.takes_marks();
        let footer = if on_scale {
            self.scale_footer(scale.usable, self.can_pick(scale), enters, width)
        } else {
            let enters = changed || self.enters(row);
            self.footer(row.usable, enters, width)
        };
        let mut keys = Line::default();
        for action in footer.split(" · ") {
            if !keys.spans.is_empty() {
                keys.push_span(Span::styled(" · ", Palette::DIM));
            }
            let (key, what) = action.split_once(' ').unwrap_or((action, ""));
            keys.push_span(Span::styled(key.to_owned(), style).bold());
            if !what.is_empty() {
                keys.push_span(Span::styled(format!(" {what}"), Palette::DIM));
            }
        }
        lines.push(keys);
        lines
            .into_iter()
            .map(|line| cells::menu_line(line, title_width, scanner))
            .collect()
    }

    /// Names only the keys that do something: Space on a row that can be picked, and Enter
    /// there or once something is picked.
    fn footer(&self, usable: bool, enters: bool, width: usize) -> String {
        let (enter, esc) = self.host.hints();
        let enter = format!("{enter} · ");
        let enter = if usable || enters { &enter } else { "" };
        let space = if usable { "Space pick · " } else { "" };
        let mut forms = vec![
            format!("↑↓ move · ←→ column · Tab next · {space}{enter}{esc}"),
            // Tab reaches every column and the scale too.
            format!("↑↓ move · Tab next · {space}{enter}{esc}"),
            format!("Tab next · {space}{enter}{esc}"),
            format!("{space}{enter}{esc}"),
        ];
        match self.host {
            Host::Chat if usable => forms.push("Space · Enter · Esc".to_owned()),
            Host::Chat => {}
            Host::First { .. } | Host::Setup { .. } => forms.push(format!("{enter}{esc}")),
        }
        shortest_fit(forms, width)
    }

    /// The scale's keys, by the same rule.
    fn scale_footer(&self, usable: bool, pick: bool, enters: bool, width: usize) -> String {
        let (enter, esc) = self.host.hints();
        let enter = format!("{enter} · ");
        let enter = if enters { &enter } else { "" };
        let arrows = if usable { "←→ effort · " } else { "" };
        let pick = if pick { "Space pick · " } else { "" };
        let forms = vec![
            format!("{arrows}Tab next · {pick}{enter}{esc}"),
            format!("{arrows}{pick}{enter}{esc}"),
            format!("{arrows}{enter}{esc}"),
            format!("{enter}{esc}"),
        ];
        shortest_fit(forms, width)
    }

    /// The scale in the widest form that fits. Without a stop for the efforts in force it
    /// marks none and prints them.
    fn scale_line(&self, scale: &Scale, width: usize, style: Style) -> Line<'static> {
        let on_scale = self.focus == Focus::Effort;
        let stop = self.stop(scale);
        let values = stop.is_none().then(|| scale.values());
        let label = |text: &'static str| {
            let text = Span::raw(text);
            let text = if on_scale {
                text.bold()
            } else {
                text.style(Palette::DIM)
            };
            let cursor = if on_scale {
                Span::styled("❯", style).bold()
            } else {
                Span::raw(" ")
            };
            vec![text, cursor, Span::raw(" ")]
        };
        let plain = |text: String| {
            let text = Span::raw(text);
            if scale.usable {
                text
            } else {
                text.style(Palette::DIM)
            }
        };
        let stops = SCALES.map(|(name, gap)| {
            let mut spans = label(name);
            for (i, at) in STOPS.iter().enumerate() {
                if i > 0 {
                    spans.push(Span::raw(gap));
                }
                spans.push(if Some(*at) == stop {
                    Span::styled(format!("[{}]", at.as_str()), style).bold()
                } else {
                    plain(at.as_str().to_owned())
                });
            }
            if let Some(values) = &values {
                spans.push(Span::raw(format!("   {values}")));
            }
            Line::from(spans)
        });
        // Too narrow for both, the efforts in force matter more than the stops.
        let bare = values.into_iter().flat_map(|values| {
            let short = values.replace("Lead ", "").replace("Sidekick ", "");
            [values, short].map(|text| {
                let mut spans = label("Effort ");
                spans.push(Span::raw(text));
                Line::from(spans)
            })
        });
        let mut forms: Vec<_> = stops.into_iter().chain(bare).collect();
        let fits = forms.iter().position(|line| line.width() <= width);
        forms.swap_remove(fits.unwrap_or(forms.len() - 1))
    }
}

fn visible_rows(columns: &Columns, widths: [usize; 3]) -> usize {
    columns
        .iter()
        .zip(widths)
        .filter(|(_, w)| *w > 0)
        .map(|(column, _)| column.rows.len())
        .max()
        .unwrap_or(1)
}

/// The first row shown so that row `at` is on screen.
fn window(at: usize, rows: usize, shown: usize) -> usize {
    (at + 1)
        .saturating_sub(shown)
        .min(rows.saturating_sub(shown))
}

/// The first form that fits, or a word that always does.
fn shortest_fit(forms: Vec<String>, width: usize) -> String {
    let form = forms.into_iter().find(|form| form.width() <= width);
    form.unwrap_or_else(|| "Esc".to_owned())
}

fn first_fit(forms: &[&'static str; 3], width: usize) -> &'static str {
    let fits = |form: &&&str| form.width() <= width;
    forms.iter().find(fits).unwrap_or(&forms[2])
}

/// How one column fits its width.
struct Grid {
    width: usize,
    /// Cells for a name and its price, clear of the next column.
    inner: usize,
    /// Prices and reasons are shown.
    priced: bool,
    /// Where they start, counted from the names.
    pad: usize,
}

impl Grid {
    fn new(column: &Column, width: usize, priced: bool) -> Self {
        // A priced column narrower than PRICED stands alone.
        let trailing = usize::from(!priced || width >= PRICED);
        let inner = width.saturating_sub(MARKS + trailing);
        // Auto's name can be longer than any other, and it has no price to line up.
        let fits = |row: &&Row| {
            matches!(row.choice, Choice::Model(_))
                && crate::words::width(&row.name) + 2 + side(row).width() <= inner
        };
        let names = column
            .rows
            .iter()
            .filter(fits)
            .map(|r| crate::words::width(&r.name));
        Self {
            width,
            inner,
            priced,
            pad: names.max().unwrap_or(0),
        }
    }

    /// The gap before the price or reason, which is shown whole or not at all. A column
    /// without prices still tells the lead in use from the one that waits.
    fn gap(&self, row: &Row) -> Option<usize> {
        let (name, side) = (crate::words::width(&row.name), side(row).width());
        let gap = 1 + usize::from(self.priced);
        let room = self
            .inner
            .checked_sub(name + side)
            .filter(|room| *room >= gap && side > 0)?;
        match (self.priced, row.reason) {
            (true, _) => Some((self.pad.saturating_sub(name) + gap).min(room)),
            (false, IN_USE) => Some(1),
            (false, _) => None,
        }
    }

    /// A price with no room in the row goes into the detail.
    fn detail(
        &self,
        row: &Row,
        width: usize,
        room: usize,
        scanner: Option<&fusor_secrets::Scanner>,
    ) -> Vec<Line<'static>> {
        let hidden = match row.reason {
            "" => self.gap(row).is_none(),
            // It can be picked, or leads now, so its price still counts.
            reason => row.usable || reason == IN_USE,
        };
        let wrap = |mut line: Line<'static>| {
            line.push_span(row.detail.clone());
            if hidden && !row.price.is_empty() {
                line.push_span(format!(" · {} per million", row.price));
            }
            if let Some(scanner) = scanner {
                line = cells::redact_line(line, scanner);
            }
            cells::wrap_line(&line, width as u16)
        };
        let (Some(account), Choice::Model(model)) = (&row.account, &row.choice) else {
            return wrap(Line::default());
        };
        let account = Typed::Command.show(account, scanner);
        let model = Typed::Command.show(&model.to_string(), scanner);
        let label = match width {
            60.. => "Uses     ",
            40.. => "Uses ",
            _ => "",
        };
        let detail = wrap(Line::from(vec![
            Span::styled(label, Palette::DIM),
            Span::raw(account.clone()),
            Span::styled(format!(" · {model}"), Palette::DIM),
        ]));
        // When neither the grid nor the detail can show the full name,
        // keep the exact reference first as in the compact picker.
        if detail.len() > room && cells::width(&row.name) + MARKS + 1 > self.width {
            return wrap(Line::from(vec![
                Span::styled(model, Palette::DIM),
                Span::raw(format!(" · {account}")),
            ]));
        }
        detail
    }

    fn push(&self, line: &mut Line<'static>, row: &Row, marked: bool, cursor: bool, act: Style) {
        let style = if row.dim { Palette::DIM } else { Style::new() };
        line.push_span(if cursor {
            Span::styled("❯", act).bold()
        } else {
            Span::raw(" ")
        });
        line.push_span(if marked {
            Span::styled("✓ ", act)
        } else {
            Span::raw("  ")
        });
        let name = shorten_name(&row.name, self.width.saturating_sub(MARKS + 1));
        let mut used = MARKS + cells::width(&name);
        line.push_span(Span::styled(
            name,
            if marked { style.bold() } else { style },
        ));
        if let Some(gap) = self.gap(row) {
            let suffix = format!("{}{}", " ".repeat(gap), side(row));
            used += suffix.width();
            line.push_span(Span::styled(suffix, Palette::DIM));
        }
        line.push_span(" ".repeat(self.width.saturating_sub(used)));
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
