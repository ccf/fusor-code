//! Friendly model names and the lead model picker.

use std::cell::Cell;
use std::collections::{BTreeSet, HashSet};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use fusor_protocol::ProviderId::{Anthropic, Local, OpenAi, OpenRouter};
use fusor_protocol::{CacheTier, ModelRef, ProviderId};
use fusor_provider::Destination;
use fusor_provider::pricing::{ModelPrice, PriceTable};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget};
use rust_decimal::Decimal;
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::banner;
use crate::commands::{self, Change, Controls, change_time};
use crate::render::{LIVE_HEIGHT, draw_lines, wrap};

pub(crate) const PICKER_FLOOR: u16 = 10;
/// The picker's area is never taller than this: a longer list scrolls. Closing the picker
/// over a full screen leaves its rows past the chat's own blank, so they are kept few.
pub(crate) const PICKER_CAP: u16 = 14;
const MAX_WIDTH: u16 = 96;

type NameRow = (ProviderId, &'static str, (&'static str, &'static str));

const NAMES: &[NameRow] = &[
    (Anthropic, "claude-fable-5-2", ("Fable 5.2", "Most capable")),
    (
        Anthropic,
        "claude-fable-5-1",
        ("Fable 5.1", "Earlier Fable"),
    ),
    (
        Anthropic,
        "claude-opus-5-5",
        ("Opus 5.5", "For long coding work"),
    ),
    (
        Anthropic,
        "claude-sonnet-5-5",
        ("Sonnet 5.5", "Routine work, lower price"),
    ),
    (
        Anthropic,
        "claude-haiku-5-5",
        ("Haiku 5.5", "Fast and cheap"),
    ),
    (OpenAi, "gpt-6-luna", ("GPT-6 Luna", "Fast and affordable")),
    (
        OpenRouter,
        "anthropic/claude-opus-5.5",
        ("Opus 5.5", "For long coding work"),
    ),
    (
        OpenRouter,
        "openai/gpt-6-luna",
        ("GPT-6 Luna", "Fast and affordable"),
    ),
    (
        OpenRouter,
        "anthropic/claude-haiku-5.5",
        ("Haiku 5.5", "Fast and cheap"),
    ),
];

/// Models a newer one of the same line has replaced. The picker leaves them out unless
/// one is in use or waits; they keep their names and prices, and can still be typed.
const SUPERSEDED: &[(ProviderId, &str)] = &[
    // By claude-fable-5-2.
    (Anthropic, "claude-fable-5-1"),
];

fn label(model: &ModelRef) -> (&str, &'static str) {
    for &(provider, id, text) in NAMES {
        if provider == model.provider && id == model.model {
            return text;
        }
    }
    (&model.model, "")
}

pub fn name(model: &ModelRef) -> String {
    label(model).0.to_owned()
}

fn provider_name(provider: ProviderId) -> &'static str {
    match provider {
        Anthropic => "Anthropic",
        OpenAi => "OpenAI",
        OpenRouter => "OpenRouter",
        Local => "Local",
    }
}

const PROVIDERS: [ProviderId; 4] = [Anthropic, OpenAi, OpenRouter, Local];

fn models_text(count: usize) -> String {
    if count == 1 {
        "1 model".to_owned()
    } else {
        format!("{count} models")
    }
}

fn vendor_name(vendor: &str) -> &str {
    match vendor {
        "anthropic" => "Anthropic",
        "openai" => "OpenAI",
        other => other,
    }
}

pub fn sent_to(destination: &Destination) -> String {
    if destination.vendor.is_empty() {
        provider_name(destination.provider).to_owned()
    } else {
        format!("{} through OpenRouter", vendor_name(&destination.vendor))
    }
}

struct Group {
    provider: ProviderId,
    no_key: bool,
    models: Vec<ModelRef>,
}

/// Names first, including ones without a price. Sort the remaining ids after removing
/// the provider prefix, so a bare Anthropic key and a qualified one count only once.
///
/// A superseded model is listed only when it is the lead or the change that waits, so
/// the check mark and the arrow always have a row.
fn groups(prices: &PriceTable, lead: &ModelRef, waiting: Option<&ModelRef>) -> Vec<Group> {
    let mut priced = std::collections::BTreeMap::<_, BTreeSet<_>>::new();
    for key in prices.models.keys() {
        // A colon in a bare id is part of the id: only a provider's name is a prefix.
        let (prefix, id) = key
            .split_once(':')
            .filter(|(prefix, _)| PROVIDERS.iter().any(|p| p.as_str() == *prefix))
            .unwrap_or((Anthropic.as_str(), key));
        priced.entry(prefix).or_default().insert(id);
    }
    let mut groups = Vec::new();
    for provider in [Anthropic, OpenAi, OpenRouter] {
        let Some(mut extra) = priced.remove(provider.as_str()) else {
            continue;
        };
        let mut models = Vec::new();
        for &(p, id, _) in NAMES {
            if p == provider {
                models.push(id);
                extra.remove(id);
            }
        }
        models.extend(extra);
        let models = models
            .into_iter()
            .map(|id| ModelRef {
                provider,
                model: id.to_owned(),
            })
            .filter(|m| {
                !SUPERSEDED.contains(&(provider, &m.model)) || m == lead || Some(m) == waiting
            })
            .collect();
        groups.push(Group {
            provider,
            models,
            no_key: false,
        });
    }
    groups
}

/// The groups the picker lists for this session, with the waiting change read once for
/// the draw or key that lists them.
fn listed(ctl: &Controls, waiting: Option<&ModelRef>) -> Vec<Group> {
    let mut groups = groups(ctl.switch.prices(), &ctl.model, waiting);
    for group in &mut groups {
        group.no_key = !ctl.usable(group.provider);
    }
    groups
}

fn expanded_height(groups: &[Group]) -> u16 {
    let count = groups
        .iter()
        .map(|g| if g.no_key { 1 } else { 1 + g.models.len() })
        .sum::<usize>();
    let height = count + groups.len().saturating_sub(1) + 7;
    u16::try_from(height)
        .unwrap_or(PICKER_CAP)
        .clamp(PICKER_FLOOR, PICKER_CAP)
}

/// The chat sizes its area from this before the draw, with its own read of the waiting
/// change: one that changes in between leaves the area a row off for that frame, and
/// [`render`] fits the picker to the area it is given.
pub(crate) fn picker_rows(ctl: &Controls) -> u16 {
    expanded_height(&listed(ctl, ctl.waiting().as_ref()))
}

enum Cursor {
    Provider(ProviderId),
    Model(ModelRef),
}

pub(crate) struct Picker {
    cursor: Cursor,
    folded: HashSet<ProviderId>,
    filter: String,
    filter_open: bool,
    /// Why the last choice made here was refused, shown on the detail line until the
    /// next key. The chat's notice is the session's, and the picker leaves it alone.
    pub(crate) refusal: Option<String>,
}

#[derive(Clone, Copy)]
enum Row<'a> {
    Provider(&'a Group),
    Model(usize, &'a ModelRef),
}

impl Row<'_> {
    fn cursor(self) -> Cursor {
        match self {
            Self::Provider(group) => Cursor::Provider(group.provider),
            Self::Model(_, model) => Cursor::Model(model.clone()),
        }
    }
}

impl Picker {
    pub(crate) fn open(ctl: &Controls) -> Self {
        let groups = listed(ctl, ctl.waiting().as_ref());
        let mut models = groups.iter().flat_map(|g| &g.models);
        let current = models
            .clone()
            .find(|m| **m == ctl.model)
            .or_else(|| models.next());
        Self {
            cursor: current.map_or(Cursor::Provider(ctl.model.provider), |m| {
                Cursor::Model(m.clone())
            }),
            folded: HashSet::new(),
            filter: String::new(),
            filter_open: false,
            refusal: None,
        }
    }

    /// Filtering and folding leave the area at the height of the full list.
    fn visible_groups(&self, ctl: &Controls, waiting: Option<&ModelRef>) -> (Vec<Group>, u16) {
        let mut groups = listed(ctl, waiting);
        let height = expanded_height(&groups);
        if !self.filter.is_empty() {
            let text = self.filter.to_lowercase();
            for group in &mut groups {
                group.models.retain(|model| {
                    label(model).0.to_lowercase().contains(&text)
                        || model.model.to_lowercase().contains(&text)
                });
            }
            groups.retain(|g| !g.models.is_empty());
        }
        (groups, height)
    }

    fn folded(&self, group: &Group) -> bool {
        group.no_key || (self.filter.is_empty() && self.folded.contains(&group.provider))
    }

    /// Keep the new selection if a later edit brings the old row back.
    fn refilter(&mut self, ctl: &Controls) {
        let (groups, _) = self.visible_groups(ctl, ctl.waiting().as_ref());
        let rows = self.rows(&groups);
        if let Some(row) = rows.get(self.position(&rows, &ctl.model)) {
            self.cursor = row.cursor();
        }
    }

    /// A copied id often comes with a space or a newline around it.
    pub(crate) fn paste(&mut self, ctl: &Controls, text: &str) {
        if self.filter_open {
            let text: String = text.chars().filter(|&c| filter_text(c)).collect();
            self.filter.push_str(text.trim());
            self.refilter(ctl);
        }
    }

    /// The keys and the screen use the same rows. Blank lines are never stops.
    fn rows<'a>(&self, groups: &'a [Group]) -> Vec<Row<'a>> {
        let mut rows = Vec::new();
        let mut number = 0;
        for group in groups {
            rows.push(Row::Provider(group));
            if !self.folded(group) {
                for model in &group.models {
                    number += 1;
                    rows.push(Row::Model(number, model));
                }
            }
        }
        rows
    }

    /// A superseded row can go when it stops being in use or waiting. The cursor goes to the
    /// model in use, where Enter changes nothing, or else to the first model.
    fn position(&self, rows: &[Row<'_>], lead: &ModelRef) -> usize {
        let model = |wanted: &ModelRef| {
            rows.iter()
                .position(|row| matches!(row, Row::Model(_, m) if *m == wanted))
        };
        rows.iter()
            .position(|row| match (&self.cursor, row) {
                (Cursor::Provider(p), Row::Provider(g)) => *p == g.provider,
                (Cursor::Model(m), Row::Model(_, reference)) => m == *reference,
                _ => false,
            })
            .or_else(|| model(lead))
            .or_else(|| rows.iter().position(|row| matches!(row, Row::Model(..))))
            .unwrap_or(0)
    }
}

/// Not control characters, nor the zero-width and bidirectional format characters, which
/// would give "No match" for a filter that looks right.
fn filter_text(c: char) -> bool {
    !c.is_control()
        && !matches!(
            c,
            '\u{ad}'
                | '\u{61c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}'
                | '\u{feff}'
        )
}

/// `quiet` is whether no key came within the pause before this one: only then can it
/// answer the warning.
pub(crate) fn on_key(app: &mut App, key: KeyEvent, quiet: bool) {
    if let (Some(warning), Some(ctl)) = (&app.warning, &app.ctl) {
        if key.code == KeyCode::Esc {
            app.warning = None;
            app.wait_out(key);
            return;
        }
        // A key that follows another was not pressed to accept a cost: the rest of a
        // typed line, a held Enter, the second of a doubled answer to a prompt. Nor was
        // one pressed before the question was on screen with where it sends the
        // conversation.
        if !quiet || !warning.drawn {
            return;
        }
        let facts = warning.facts(ctl);
        let answer = match key.code {
            KeyCode::Enter if key.modifiers.is_empty() && facts.limit.is_none() => {
                let now = facts.estimate.map(|est| est.dollars);
                Change::Enter(warning.shown.get().unwrap_or(now))
            }
            KeyCode::Char('c' | 'C') if (key.modifiers - KeyModifiers::SHIFT).is_empty() => {
                Change::Compact
            }
            _ => return,
        };
        commands::request_change(app, warning.target.clone(), answer);
        if app.warning.is_none() {
            app.wait_out(key);
        }
        return;
    }
    let (Some(picker), Some(ctl)) = (&mut app.picker, &app.ctl) else {
        return;
    };
    picker.refusal = None;
    if key.code == KeyCode::Esc {
        if picker.filter_open || !picker.filter.is_empty() {
            picker.filter_open = false;
            picker.filter.clear();
            picker.refilter(ctl);
        } else {
            app.close_overlay_by(key);
        }
        return;
    }
    if picker.filter_open
        && let KeyCode::Char(c) = key.code
    {
        if (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT) && filter_text(c) {
            picker.filter.push(c);
            picker.refilter(ctl);
        }
        return;
    }
    if !key.modifiers.is_empty() {
        return;
    }
    if picker.filter_open {
        match key.code {
            KeyCode::Up | KeyCode::Down => {}
            KeyCode::Enter => {
                picker.filter_open = false;
                // Its repeat would choose the highlighted row.
                app.wait_out_enter();
                return;
            }
            KeyCode::Backspace => {
                picker.filter.pop();
                picker.refilter(ctl);
                return;
            }
            _ => return,
        }
    } else if key.code == KeyCode::Char('/') {
        picker.filter_open = true;
        return;
    }
    let (groups, _) = picker.visible_groups(ctl, ctl.waiting().as_ref());
    let rows = picker.rows(&groups);
    if rows.is_empty() {
        return;
    }
    let i = picker.position(&rows, &ctl.model);
    match (key.code, rows[i]) {
        (KeyCode::Up, _) if i > 0 => picker.cursor = rows[i - 1].cursor(),
        (KeyCode::Down, _) if i + 1 < rows.len() => picker.cursor = rows[i + 1].cursor(),
        (KeyCode::Char(digit @ '1'..='9'), _) => {
            let target = digit as usize - '0' as usize;
            if let Some(row) = rows
                .iter()
                .find(|r| matches!(r, Row::Model(n, _) if *n == target))
            {
                picker.cursor = row.cursor();
            }
        }
        (KeyCode::Left, Row::Model(_, model)) if picker.filter.is_empty() => {
            picker.folded.insert(model.provider);
            picker.cursor = Cursor::Provider(model.provider);
        }
        (KeyCode::Left | KeyCode::Right | KeyCode::Enter, Row::Provider(group))
            if !group.no_key && picker.filter.is_empty() =>
        {
            let provider = group.provider;
            if key.code == KeyCode::Left
                || (key.code == KeyCode::Enter && !picker.folded.contains(&provider))
            {
                picker.folded.insert(provider);
            } else {
                picker.folded.remove(&provider);
            }
        }
        (KeyCode::Enter, Row::Model(_, model))
            if ctl.switch.prices().lookup_ref(model).is_some() =>
        {
            // As the typed command does before it runs.
            app.notice = None;
            commands::change_model(app, model.clone());
            if app.picker.is_none() {
                app.close_overlay_by(key);
            }
        }
        _ => {}
    }
}

/// Read a consistent set of marks and history size for just this draw.
struct Facts<'a> {
    ctl: &'a Controls,
    waiting: Option<ModelRef>,
    size: u64,
}

struct Columns {
    name: usize,
    description: bool,
    price: bool,
}

impl<'a> Facts<'a> {
    /// `waiting` is the session's waiting change, read once for the draw.
    fn new(ctl: &'a Controls, waiting: Option<ModelRef>) -> Self {
        Self {
            ctl,
            waiting,
            size: ctl.switch.size(),
        }
    }

    fn mark(&self, model: &ModelRef) -> &'static str {
        if *model == self.ctl.model {
            " ✓"
        } else if Some(model) == self.waiting.as_ref() {
            " →"
        } else {
            ""
        }
    }

    fn price(&self, model: &ModelRef) -> Option<&ModelPrice> {
        self.ctl.switch.prices().lookup_ref(model)
    }

    /// Never the model in use: Enter there changes nothing, so nothing is compacted for it.
    fn too_large(&self, model: &ModelRef, price: &ModelPrice) -> Option<u64> {
        if *model == self.ctl.model {
            return None;
        }
        (self.ctl.compact_at)(model)
            .or(price.context_window)
            .filter(|&limit| self.size >= limit)
    }

    fn detail(&self, model: &ModelRef) -> String {
        self.detail_with(model, |price| {
            price.context_window.map_or_else(
                || "window unknown".to_owned(),
                |n| format!("{}k window", separated(n / 1_000)),
            )
        })
    }

    fn detail_with(&self, model: &ModelRef, info: fn(&ModelPrice) -> String) -> String {
        let id = &model.model;
        let Some(price) = self.price(model) else {
            return format!("{id} · no price · add it to ~/.fusor/prices.json");
        };
        // What Enter does, or what already waits, comes straight after the id: the line is
        // cut from the right when it does not fit.
        let waits = (Some(model) == self.waiting.as_ref()).then(|| self.ctl.change_time(model));
        if let Some(limit) = self.too_large(model, price) {
            let large = format!(
                "too large ({} of {} tokens)",
                separated(self.size),
                separated(limit)
            );
            // A waiting change was asked for with its compaction, so Enter adds nothing.
            return if let Some(when) = waits {
                format!("{id} · waits for the {when} · {large}")
            } else {
                format!("{id} · {large} · compacted first")
            };
        }
        let info = info(price);
        let dest = Destination::of(model);
        let destination = sent_to(&dest);
        // Where and when come before the window or the rates: a line too long for a
        // narrow picker is cut in those.
        if let Some(when) = waits {
            format!("{id} · waits for the {when} · sent to {destination} · {info}")
        } else if dest != Destination::of(&self.ctl.model) {
            format!("{id} · sent to {destination}, from the next turn · {info}")
        } else {
            format!("{id} · sent to {destination}, as now · {info}")
        }
    }

    fn price_text(&self, model: &ModelRef, show_rates: bool) -> String {
        let Some(price) = self.price(model) else {
            return "no price".to_owned();
        };
        let mut text = if show_rates {
            rates(price)
        } else {
            String::new()
        };
        if self.too_large(model, price).is_some() {
            if show_rates {
                text.push_str("  ");
            }
            text.push_str("too large");
        }
        text
    }

    /// Measure the whole list, including rows outside the scrolling window and rows the
    /// filter hides, so the columns stay where they are while a filter is typed. The
    /// name column already includes its gap before the next column.
    fn columns(&self, width: usize) -> Columns {
        let mut name = 18;
        let mut with_description = 0;
        let mut price = 0;
        for group in groups(
            self.ctl.switch.prices(),
            &self.ctl.model,
            self.waiting.as_ref(),
        ) {
            for model in &group.models {
                let (text, description) = label(model);
                name = name.max(text.width() + self.mark(model).width() + 2);
                let suffix = self.price_text(model, true).width();
                with_description = with_description.max(description.width() + 2 + suffix);
                price = price.max(suffix);
            }
        }
        let name = name.min(32);
        let room = width.saturating_sub(7 + name);
        Columns {
            name,
            description: with_description <= room,
            price: price <= room,
        }
    }

    fn model_line(
        &self,
        cursor: Span<'static>,
        number: usize,
        model: &ModelRef,
        columns: &Columns,
        width: usize,
    ) -> Line<'static> {
        let prefix = if number <= 9 {
            format!("   {number}. ")
        } else {
            "      ".to_owned()
        };
        let (name, description) = label(model);
        let mark = self.mark(model);
        let suffix = self.price_text(model, columns.price);
        // Even when rates go, leave room for the reason at the right.
        let gap = if suffix.is_empty() { 0 } else { 2 };
        let column = columns
            .name
            .min(width.saturating_sub(7 + suffix.width() + gap));
        let mut text = shorten(name, column.saturating_sub(mark.width()));
        text.push_str(mark);
        let mut line = Line::from(vec![cursor, Span::raw(prefix)]);
        if columns.description {
            text.push_str(&" ".repeat(column.saturating_sub(text.width())));
            line.push_span(text);
            line.push_span(Span::raw(description).dim());
        } else {
            line.push_span(text);
        }
        if !suffix.is_empty() {
            right(&mut line, Span::raw(suffix), width);
        }
        if self.price(model).is_none() {
            line.dim()
        } else {
            line
        }
    }
}

fn rates(price: &ModelPrice) -> String {
    format!(
        "{} in / {} out",
        rate(price.base.input),
        rate(price.base.output)
    )
}

fn rate(value: Decimal) -> String {
    let value = value.normalize();
    match value.scale() {
        1 => format!("${value:.2}"),
        _ => format!("${value}"),
    }
}

fn separated(n: u64) -> String {
    let mut digits = n.to_string();
    let mut i = digits.len();
    while i > 3 {
        i -= 3;
        digits.insert(i, ',');
    }
    digits
}

pub(crate) fn shorten(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    let mut out = String::new();
    let mut room = width.saturating_sub(1);
    let span = Span::raw(text);
    for grapheme in span.styled_graphemes(Style::new()) {
        let w = grapheme.symbol.width();
        if w > room {
            break;
        }
        out.push_str(grapheme.symbol);
        room -= w;
    }
    out.push('…');
    out
}

/// `shorten` for a line of spans, which keep their styles.
pub(crate) fn fit(line: Line<'static>, width: usize) -> Line<'static> {
    if line.width() <= width {
        return line;
    }
    let mut room = width.saturating_sub(1);
    let mut spans = Vec::new();
    let mut last = "";
    for span in &line.spans {
        let mut text = String::new();
        for grapheme in span.styled_graphemes(Style::new()) {
            let w = grapheme.symbol.width();
            if w > room {
                // A name already cut to nothing is not marked twice.
                if last != "…" {
                    text.push('…');
                }
                spans.push(Span::styled(text, span.style));
                return Line { spans, ..line };
            }
            text.push_str(grapheme.symbol);
            last = grapheme.symbol;
            room -= w;
        }
        spans.push(Span::styled(text, span.style));
    }
    Line { spans, ..line }
}

/// The title's count keeps a space before it, or is left out.
fn counted(title: &mut Line<'static>, count: String, width: usize) {
    if title.width() + 1 + count.width() <= width {
        right(title, Span::raw(count).dim(), width);
    }
}

fn right(line: &mut Line<'static>, suffix: Span<'static>, width: usize) {
    let gap = width.saturating_sub(line.width() + suffix.width());
    line.push_span(" ".repeat(gap));
    line.push_span(suffix);
}

impl Picker {
    fn subtitle(&self, width: usize) -> String {
        if self.filter_open {
            // Keep the slash and the cursor's cell, scrolling the text from the left.
            let mut skip = (self.filter.width() + 2).saturating_sub(width);
            let mut start = 0;
            let span = Span::raw(&self.filter);
            for grapheme in span.styled_graphemes(Style::new()) {
                if skip == 0 {
                    break;
                }
                skip = skip.saturating_sub(grapheme.symbol.width());
                start += grapheme.symbol.len();
            }
            format!("/{}", &self.filter[start..])
        } else if !self.filter.is_empty() {
            shorten(&format!("Filter: {}", self.filter), width)
        } else if width < 80 {
            shorten("enter: this session", width)
        } else {
            "Enter uses your pick for this session only.".to_owned()
        }
    }

    fn footer(&self, hint: &str, width: usize) -> String {
        let (enter, esc) = if self.filter_open {
            // Enter keeps the filter with no match too.
            ("enter keep · ", "esc clear")
        } else if self.filter.is_empty() {
            (hint, "esc close")
        } else {
            (hint, "esc clear filter")
        };
        let Some(mut room) = width.checked_sub(enter.width() + esc.width()) else {
            return match width {
                _ if enter.is_empty() => "esc",
                11.. => "enter · esc",
                9.. => "enter esc",
                5.. => "↵ esc",
                _ => "↵esc",
            }
            .to_owned();
        };
        // Reserve hints in order of importance, then print them in keyboard order.
        let mut fit = |text: &'static str| {
            if let Some(left) = room.checked_sub(text.width()) {
                room = left;
                text
            } else {
                ""
            }
        };
        let arrows = fit("↑↓ move · ");
        if self.filter_open {
            let typing = fit("type to filter · ");
            return format!("{typing}{arrows}{enter}{esc}");
        }
        let fold = if self.filter.is_empty() {
            fit("←→ fold · ")
        } else {
            ""
        };
        let filter = fit("/ filter · ");
        let jump = fit("1-9 jump · ");
        format!("{arrows}{fold}{jump}{filter}{enter}{esc}")
    }

    /// `groups` and `facts` come from the same read of the waiting change.
    fn lines(
        &self,
        groups: &[Group],
        facts: &Facts<'_>,
        width: u16,
        height: u16,
        style: Style,
    ) -> Vec<Line<'static>> {
        let width = usize::from(width.min(MAX_WIDTH));
        let rows = self.rows(groups);
        let index = self.position(&rows, &facts.ctl.model);
        let columns = facts.columns(width);

        let roomy = rows.len() + groups.len().saturating_sub(1) + 7 <= usize::from(height);
        let capacity = usize::from(height.saturating_sub(4));
        let first = (index + 1).saturating_sub(capacity);
        let last = (first + capacity).min(rows.len());
        let mut title = Line::from(Span::raw("Select lead").bold());
        if self.filter_open || !self.filter.is_empty() {
            let n = groups
                .iter()
                .filter(|g| !g.no_key)
                .map(|g| g.models.len())
                .sum::<usize>();
            let count = if n == 1 {
                "1 match".to_owned()
            } else {
                format!("{n} matches")
            };
            counted(&mut title, count, width);
        } else if rows.len() > capacity {
            let count = format!("{}-{last} of {}", first + 1, rows.len());
            counted(&mut title, count, width);
        }
        let mut lines = vec![title, Line::from(self.subtitle(width)).dim()];
        if roomy {
            lines.push(Line::default());
        }
        if rows.is_empty() {
            lines.push(Line::from("No match").dim());
        }
        for (i, row) in rows.iter().enumerate().take(last).skip(first) {
            let cursor = if i == index {
                Span::styled("❯", style)
            } else {
                Span::raw(" ")
            };
            match row {
                Row::Provider(group) => {
                    if roomy && i != 0 {
                        lines.push(Line::default());
                    }
                    let name = provider_name(group.provider);
                    let text = if self.folded(group) {
                        format!(" ▸ {name} ({})", models_text(group.models.len()))
                    } else {
                        format!(" ▾ {name}")
                    };
                    let mut line = Line::from(vec![cursor, Span::raw(text)]);
                    if group.no_key {
                        right(&mut line, Span::raw("no key"), width);
                        line = line.dim();
                    }
                    lines.push(line);
                }
                Row::Model(n, model) => {
                    lines.push(facts.model_line(cursor, *n, model, &columns, width))
                }
            }
        }
        let (detail, hint) = match rows.get(index) {
            None => (String::new(), ""),
            Some(Row::Provider(group)) if group.no_key => {
                let name = provider_name(group.provider);
                let reason = (facts.ctl.providers.build)(group.provider)
                    .err()
                    .unwrap_or_default();
                (format!("{name} · no key · {reason}"), "")
            }
            Some(Row::Provider(group)) => {
                let name = provider_name(group.provider);
                let hint = if !self.filter.is_empty() {
                    ""
                } else if self.folded(group) {
                    "enter open · "
                } else {
                    "enter fold · "
                };
                (
                    format!("{name} · {}", models_text(group.models.len())),
                    hint,
                )
            }
            Some(Row::Model(_, model)) => {
                let hint = if facts.price(model).is_some() {
                    "enter use this session · "
                } else {
                    ""
                };
                let detail = if columns.price {
                    facts.detail(model)
                } else {
                    facts.detail_with(model, rates)
                };
                (detail, hint)
            }
        };
        if roomy {
            lines.push(Line::default());
        }
        let detail = self.refusal.as_deref().unwrap_or(&detail);
        lines.push(Line::from(shorten(detail, width)));
        if roomy {
            lines.push(Line::default());
        }
        lines.push(Line::from(self.footer(hint, width)).dim());
        // Never cut silently: a line that does not fit ends in `…`.
        lines.into_iter().map(|line| fit(line, width)).collect()
    }
}

/// The picker stays in place behind a warning opened from its list.
pub(crate) struct Warning {
    target: ModelRef,
    /// Set only after the terminal successfully draws the question and, for a target at
    /// another destination, its `Sent to` row with it: Enter and `c` answer nothing else.
    pub(crate) drawn: bool,
    /// Whether the last frame rendered could be answered, as [`WarningLayout::answerable`]
    /// says. The chat clears it before each draw, so only that draw's frame sets it.
    named: Cell<bool>,
    /// The Estimate row last written above the area, for a warning too tall for it.
    announced: Option<String>,
    /// The estimate a person can see, in the area or above it: the one Enter records,
    /// though the history may have grown since it was drawn.
    shown: Cell<Option<Option<Decimal>>>,
}

struct Estimate {
    rate: Decimal,
    dollars: Decimal,
    long: bool,
}

/// The request that follows also carries the new message and any tool results, and past
/// the threshold the long-prompt rate prices all of it. So "up to" uses that rate from a
/// tenth under the threshold.
fn estimate(price: &ModelPrice, tier: CacheTier, size: u64) -> Option<Estimate> {
    let (rates, long) = match &price.long_prompt {
        Some((threshold, rates)) if size.saturating_add(size / 10) > *threshold => (rates, true),
        _ => (&price.base, false),
    };
    let rate = *rates.cache_write.get(&tier)?;
    Some(Estimate {
        rate,
        dollars: Decimal::from(size) * rate / Decimal::from(1_000_000),
        long,
    })
}

/// One draw or key, using the same size for the limit and the estimate.
struct WarningFacts<'a> {
    lead: &'a ModelRef,
    target: &'a ModelRef,
    size: u64,
    tier: CacheTier,
    estimate: Option<Estimate>,
    limit: Option<u64>,
    /// Another change that waits, which Esc leaves waiting.
    waiting: Option<ModelRef>,
    /// The answer keys wait for a pause, and the answer row says so.
    waits: bool,
}

impl Warning {
    pub(crate) fn new(target: ModelRef) -> Self {
        Self {
            target,
            drawn: false,
            named: Cell::new(false),
            announced: None,
            shown: Cell::new(None),
        }
    }

    /// Before a draw: a frame that does not render the question leaves it unanswerable.
    pub(crate) fn before_draw(&self) {
        self.named.set(false);
    }

    /// Whether the frame just drawn showed everything an answer confirms.
    pub(crate) fn answerable(&self) -> bool {
        self.named.get()
    }

    /// Show the full question again, including the short form's rows above the area.
    pub(crate) fn reset(&mut self) {
        *self = Self::new(self.target.clone());
    }

    fn facts<'a>(&'a self, ctl: &'a Controls) -> WarningFacts<'a> {
        self.facts_with(ctl, ctl.waiting())
    }

    fn facts_with<'a>(&'a self, ctl: &'a Controls, waiting: Option<ModelRef>) -> WarningFacts<'a> {
        let facts = Facts::new(ctl, waiting);
        let target = &self.target;
        let tier = fusor_provider::cache::family(target.provider, &target.model)
            .resolve((ctl.cache_intent)(target));
        let price = facts.price(target);
        WarningFacts {
            lead: &ctl.model,
            target,
            size: facts.size,
            tier,
            estimate: if target.provider == ProviderId::OpenAi
                && ctl.openai_label() == crate::OpenAiLabel::Plan
            {
                None
            } else {
                price.and_then(|p| estimate(p, tier, facts.size))
            },
            limit: price.and_then(|p| facts.too_large(target, p)),
            waiting: facts.waiting,
            waits: false,
        }
    }
}

struct WarningLayout {
    lines: Vec<Line<'static>>,
    /// Every row is in the area.
    fits: bool,
    /// The Estimate row is in the area.
    live: bool,
    /// Enter and `c` can be taken: the area shows where the conversation is sent. False
    /// only for a target at another destination whose title, `Sent to` row and answer
    /// row do not fit the area together.
    answerable: bool,
}

impl WarningFacts<'_> {
    /// What Esc leaves in effect: the model in use, and a change that already waits.
    fn keep(&self) -> String {
        match &self.waiting {
            Some(next) => {
                let when = change_time(self.lead, next);
                format!("esc keep {} ({} {when})", name(self.lead), name(next))
            }
            None if self.limit.is_some() => "esc keep".to_owned(),
            None => format!("esc keep {}", name(self.lead)),
        }
    }

    /// Whether the change sends the conversation somewhere it is not sent now.
    fn crosses(&self) -> bool {
        Destination::of(self.target) != Destination::of(self.lead)
    }

    /// The answer row of an area too small to show where the conversation would be sent:
    /// the longest form that takes one row. Esc still declines.
    fn too_small(&self, width: u16) -> String {
        let forms = [
            format!("window too small to confirm · {}", self.keep()),
            "window too small to confirm · esc".to_owned(),
        ];
        let fits = |text: &String| wrap(text, width).len() == 1;
        let form = forms.into_iter().find(fits);
        form.unwrap_or_else(|| "too small · esc".to_owned())
    }

    fn rows(&self) -> [String; 10] {
        let target = name(self.target);
        let size = separated(self.size);
        let mut history = format!("{size} tokens");
        if let Some(est) = &self.estimate {
            let tier = match self.tier {
                CacheTier::Auto => String::new(),
                tier => format!("{} ", tier.as_str()),
            };
            let long = if est.long { ", long prompt" } else { "" };
            let rate = est.rate.normalize();
            let decimals = rate.scale().max(2) as usize;
            history.push_str(&format!(
                " at ${rate:.decimals$} per million ({tier}cache write{long})"
            ));
        }
        let keep = self.keep();
        let destination = Destination::of(self.target);
        let crosses = self.crosses();
        let (subtitle, cost, answers) = if let Some(limit) = self.limit {
            (
                format!(
                    "About {size} tokens here; {target} takes {}. Compact first.",
                    separated(limit)
                ),
                "not shown: the conversation is compacted first".to_owned(),
                "c compact first, then change · ",
            )
        } else {
            let cost = match &self.estimate {
                None => "cost unknown".to_owned(),
                Some(est) => {
                    let amount = crate::status::usd(est.dollars);
                    let small = amount == "<$0.01";
                    let amount = |about: &str| match small {
                        true => "under $0.01".to_owned(),
                        false => format!("{about} {amount}"),
                    };
                    // A change to another destination waits while the turn goes on and
                    // the history grows, so its figure is no ceiling.
                    if crosses {
                        let amount = amount("about");
                        format!("{amount} at this size; more if this turn adds to it")
                    } else {
                        let amount = amount("up to about");
                        format!("{amount} to re-read this history, then cached reads")
                    }
                }
            };
            (
                format!(
                    "{target} may have no cache here: its first request may re-read everything."
                ),
                cost,
                "enter change · c compact first, then change · ",
            )
        };
        let mut sent = sent_to(&destination);
        let time = change_time(self.lead, self.target);
        let when = if crosses {
            sent.push_str(" as well, from the next turn");
            format!("at the start of the {time}")
        } else {
            sent.push_str(", as now");
            format!("at the {time}")
        };
        [
            format!("Change the lead to {target}?"),
            subtitle,
            String::new(),
            format!("  History    {history}"),
            format!("  Estimate   {cost}"),
            format!("  When       {when}"),
            format!("  Sent to    {sent}"),
            "  Kept       for this session only".into(),
            String::new(),
            format!("{answers}{keep}"),
        ]
    }

    fn layout(&self, width: u16, height: u16) -> WarningLayout {
        let width = width.min(MAX_WIDTH);
        let height = usize::from(height);
        let rows = self.rows();
        let row = |i: usize| {
            wrap(&rows[i], width).into_iter().map(move |text| {
                let line = Line::from(text);
                match i {
                    0 => line.bold(),
                    1 | 9 => line.dim(),
                    _ => line,
                }
            })
        };
        let mut lines = Vec::new();
        for (i, text) in rows[..9].iter().enumerate() {
            if text.is_empty() {
                lines.push(Line::default());
            }
            lines.extend(row(i));
        }
        let dim = |text: &str| wrap(text, width).into_iter().map(|s| Line::from(s).dim());
        let mut answers: Vec<_> = row(9).collect();
        // Shorter than either set of answers, so it never takes more rows than they do.
        let mut wait = format!("keys active in a moment · {}", self.keep());
        if lines.len() + answers.len() > height {
            lines.retain(|line| !line.spans.is_empty());
        }
        let fits = lines.len() + answers.len() <= height;
        let mut live = fits;
        let mut answerable = true;
        if !fits {
            // For a target at another destination the `Sent to` row is the last to go: it
            // stays in the area under the title, ahead of the figures and the pointer.
            let sent: Vec<_> = if self.crosses() {
                row(6).collect()
            } else {
                Vec::new()
            };
            let named = if sent.is_empty() { 0 } else { 1 + sent.len() };
            // Keep the answers even when they wrap over several rows.
            if named + answers.len() > height {
                let keys = if self.limit.is_some() {
                    "c · esc"
                } else {
                    "enter · c · esc"
                };
                answers = dim(keys).collect();
                wait = "wait · esc".to_owned();
            }
            answerable = sent.is_empty() || named + answers.len() <= height;
            if answerable {
                let room = height.saturating_sub(answers.len());
                let pointer: Vec<_> = dim("  (shown in full above)").collect();
                let (history, estimate) = (row(3).count(), row(4).count());
                // Under the title, the figures Enter confirms stay in the area while rows
                // allow, so they are the session's as it is now and not as it was when the
                // rest was written above. History goes before the pointer does.
                let spare = room.saturating_sub(1 + sent.len());
                live = estimate <= spare;
                lines.truncate(1);
                if live {
                    if history + estimate + pointer.len() <= spare {
                        lines.extend(row(3));
                    }
                    lines.extend(row(4));
                }
                lines.extend(sent);
                lines.extend(pointer);
                lines.truncate(room);
            } else {
                // Nothing here can be confirmed, and the answer row says so. What rows
                // are left show where the conversation would be sent.
                answers = dim(&self.too_small(width)).collect();
                live = false;
                lines = sent;
                lines.truncate(height.saturating_sub(answers.len()));
            }
        }
        if self.waits && answerable {
            // In place of the answers and on as many rows, so nothing moves when the keys
            // come alive. Esc never waits.
            let rows = answers.len();
            answers = dim(&wait).collect();
            answers.resize(rows, Line::default());
        }
        lines.extend(answers.into_iter().take(height));
        WarningLayout {
            lines,
            fits,
            live,
            answerable,
        }
    }
}

/// Writes a warning too tall for its area above it, once. Where even its Estimate row
/// has no room in the area, the figures are written again whenever that row changes: the
/// figure a person can see when they press Enter is the one recorded.
pub(crate) fn announce(app: &mut App, area: Rect) {
    let height = app.overlay_rows().unwrap_or(LIVE_HEIGHT).min(area.height);
    let (Some(warning), Some(ctl)) = (&mut app.warning, &app.ctl) else {
        return;
    };
    let facts = warning.facts(ctl);
    let layout = facts.layout(area.width, height);
    if layout.fits {
        return;
    }
    let rows = facts.rows();
    let notes = match &warning.announced {
        None => rows.to_vec(),
        Some(estimate) if !layout.live && *estimate != rows[4] => {
            vec![rows[0].clone(), rows[3].clone(), rows[4].clone()]
        }
        Some(_) => return,
    };
    warning
        .shown
        .set(Some(facts.estimate.map(|est| est.dollars)));
    warning.announced = Some(rows[4].clone());
    app.transcript
        .block(notes.into_iter().map(crate::transcript::Row::note));
}

/// The warning's question is answered once its model is the one in use: it closes, and
/// an Enter on its way to it chooses nothing under it.
pub(crate) fn close_answered(app: &mut App) {
    let (Some(warning), Some(ctl)) = (&app.warning, &app.ctl) else {
        return;
    };
    if warning.target != ctl.model {
        return;
    }
    let line = format!(
        "model: {} is in use now, so the question about changing to it is closed",
        ctl.model
    );
    app.warning = None;
    app.wait_out_enter();
    app.transcript.aside_note(&line);
}

pub(crate) fn render(app: &App, frame: &mut Frame) -> Option<u16> {
    let ctl = app.ctl.as_ref()?;
    let area = frame.area();
    // Once for the whole draw, so the rows, the area's height and the marks agree.
    let waiting = ctl.waiting();
    let (groups, height) = app.picker.as_ref().map_or((Vec::new(), LIVE_HEIGHT), |p| {
        p.visible_groups(ctl, waiting.as_ref())
    });
    let height = height.min(area.height);
    let panel = app.panel.lines(
        area.width,
        area.height - height,
        std::time::SystemTime::now(),
        &app.palette(),
    );
    draw_lines(&panel, frame.buffer_mut());
    let rect = Rect {
        y: area.y + panel.len() as u16,
        width: area.width.min(MAX_WIDTH),
        height,
        ..area
    };
    if let Some(warning) = &app.warning {
        let mut facts = warning.facts_with(ctl, waiting);
        facts.waits = !warning.drawn || app.answers_wait(std::time::Instant::now());
        let layout = facts.layout(rect.width, height);
        warning.named.set(layout.answerable);
        if layout.live {
            warning
                .shown
                .set(Some(facts.estimate.map(|est| est.dollars)));
        }
        Paragraph::new(layout.lines).render(rect, frame.buffer_mut());
        return None;
    }
    let picker = app.picker.as_ref()?;
    let style = if !app.colour_enabled {
        Style::new()
    } else if app.true_colour {
        Style::new().fg(banner::colour(banner::BLUE))
    } else {
        Style::new().fg(Color::Blue)
    };
    let facts = Facts::new(ctl, waiting);
    let lines = picker.lines(&groups, &facts, rect.width, rect.height, style);
    if picker.filter_open {
        let col = lines[1].width().min(usize::from(rect.width - 1));
        frame.set_cursor_position((rect.x + col as u16, rect.y + 1));
    }
    Paragraph::new(lines).render(rect, frame.buffer_mut());
    picker.filter_open.then_some(rect.y + 1)
}

#[cfg(test)]
mod tests;
