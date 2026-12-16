//! Friendly model names and the lead model picker.

use std::collections::{BTreeSet, HashSet};

use crossterm::event::{KeyCode, KeyEvent};
use fusor_protocol::ProviderId::{Anthropic, Local, OpenAi, OpenRouter};
use fusor_protocol::{ModelRef, ProviderId};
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
use crate::commands::{self, Controls};
use crate::render::draw_lines;

pub(crate) const PICKER_FLOOR: u16 = 10;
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

fn label(model: &ModelRef) -> (&str, &'static str) {
    for &(provider, id, text) in NAMES {
        if provider == model.provider && id == model.model {
            return text;
        }
    }
    (&model.model, "")
}

pub(crate) fn name(model: &ModelRef) -> String {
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

fn vendor(id: &str) -> &str {
    id.split_once('/').map_or("", |(vendor, _)| vendor)
}

fn vendor_name(vendor: &str) -> &str {
    match vendor {
        "anthropic" => "Anthropic",
        "openai" => "OpenAI",
        other => other,
    }
}

struct Group {
    provider: ProviderId,
    models: Vec<ModelRef>,
}

/// Names first, including ones without a price. Sort the remaining ids after removing
/// the provider prefix, so a bare Anthropic key and a qualified one count only once.
fn groups(prices: &PriceTable, lead: &ModelRef) -> Vec<Group> {
    let provider = lead.provider;
    let here = |id: &str| provider != OpenRouter || vendor(id) == vendor(&lead.model);
    let mut extra = BTreeSet::new();
    for key in prices.models.keys() {
        // A colon in a bare id is part of the id: only a provider's name is a prefix.
        let (prefix, id) = key
            .split_once(':')
            .filter(|(prefix, _)| PROVIDERS.iter().any(|p| p.as_str() == *prefix))
            .unwrap_or((Anthropic.as_str(), key));
        if prefix == provider.as_str() && here(id) {
            extra.insert(id);
        }
    }
    let reference = |id: &str| ModelRef {
        provider,
        model: id.to_owned(),
    };
    let mut models = Vec::new();
    for &(p, id, _) in NAMES {
        if p == provider && here(id) {
            models.push(reference(id));
            extra.remove(id);
        }
    }
    models.extend(extra.into_iter().map(reference));
    vec![Group { provider, models }]
}

fn expanded_height(groups: &[Group]) -> u16 {
    let count = groups.iter().map(|g| 1 + g.models.len()).sum::<usize>();
    let height = count + groups.len().saturating_sub(1) + 7;
    // Leave room for the task panel and the single spare row in Chat::wanted_height.
    let max = u16::MAX - crate::panel::MAX_ROWS as u16 - 1;
    u16::try_from(height)
        .unwrap_or(max)
        .clamp(PICKER_FLOOR, max)
}

pub(crate) fn picker_rows(ctl: &Controls) -> u16 {
    expanded_height(&groups(ctl.switch.prices(), &ctl.model))
}

enum Cursor {
    Provider(ProviderId),
    Model(ModelRef),
}

pub(crate) struct Picker {
    cursor: Cursor,
    folded: HashSet<ProviderId>,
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
        let groups = groups(ctl.switch.prices(), &ctl.model);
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
        }
    }

    /// The keys and the screen use the same rows. Blank lines are never stops.
    fn rows<'a>(&self, groups: &'a [Group]) -> Vec<Row<'a>> {
        let mut rows = Vec::new();
        let mut number = 0;
        for group in groups {
            rows.push(Row::Provider(group));
            if !self.folded.contains(&group.provider) {
                for model in &group.models {
                    number += 1;
                    rows.push(Row::Model(number, model));
                }
            }
        }
        rows
    }

    fn position(&self, rows: &[Row<'_>]) -> usize {
        rows.iter()
            .position(|row| match (&self.cursor, row) {
                (Cursor::Provider(p), Row::Provider(g)) => *p == g.provider,
                (Cursor::Model(m), Row::Model(_, reference)) => m == *reference,
                _ => false,
            })
            // A typed change at OpenRouter can take effect while the picker is open.
            .or_else(|| rows.iter().position(|row| matches!(row, Row::Model(..))))
            .unwrap_or(0)
    }
}

pub(crate) fn on_key(app: &mut App, key: KeyEvent) {
    if key.code == KeyCode::Esc {
        app.close_overlay_by(key);
        return;
    }
    if !key.modifiers.is_empty() {
        return;
    }
    let (Some(picker), Some(ctl)) = (&mut app.picker, &app.ctl) else {
        return;
    };
    let groups = groups(ctl.switch.prices(), &ctl.model);
    let rows = picker.rows(&groups);
    let i = picker.position(&rows);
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
        (KeyCode::Left, Row::Model(_, model)) => {
            picker.folded.insert(model.provider);
            picker.cursor = Cursor::Provider(model.provider);
        }
        (KeyCode::Left | KeyCode::Right | KeyCode::Enter, Row::Provider(group)) => {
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

const WAITS: &str = "waits for the next request";

/// Read a consistent set of marks and history size for just this draw.
struct Facts<'a> {
    ctl: &'a Controls,
    waiting: Option<ModelRef>,
    size: u64,
}

impl<'a> Facts<'a> {
    fn new(ctl: &'a Controls) -> Self {
        Self {
            ctl,
            waiting: ctl.waiting(),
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
        let id = &model.model;
        let Some(price) = self.price(model) else {
            return format!("{id} · no price · add it to ~/.fusor/prices.json");
        };
        // What Enter does, or what already waits, comes straight after the id: the line is
        // cut from the right when it does not fit.
        let waits = Some(model) == self.waiting.as_ref();
        if let Some(limit) = self.too_large(model, price) {
            let large = format!(
                "too large ({} of {} tokens)",
                separated(self.size),
                separated(limit)
            );
            // A waiting change was asked for with its compaction, so Enter adds nothing.
            return if waits {
                format!("{id} · {WAITS} · {large}")
            } else {
                format!("{id} · {large} · enter compacts first")
            };
        }
        let window = price.context_window.map_or_else(
            || "window unknown".to_owned(),
            |n| format!("{}k window", separated(n / 1_000)),
        );
        let destination = match (model.provider, vendor(id)) {
            (OpenRouter, v) if !v.is_empty() => format!("{} through OpenRouter", vendor_name(v)),
            _ => provider_name(model.provider).to_owned(),
        };
        if waits {
            format!("{id} · {WAITS} · {window} · sent to {destination}")
        } else {
            format!("{id} · {window} · sent to {destination}, as the lead is now")
        }
    }

    fn model_line(
        &self,
        cursor: Span<'static>,
        number: usize,
        model: &ModelRef,
        column: usize,
        width: usize,
    ) -> Line<'static> {
        let prefix = if number <= 9 {
            format!("   {number}. ")
        } else {
            "      ".to_owned()
        };
        let (name, description) = label(model);
        let mark = self.mark(model);
        let mut text = shorten(name, column - mark.width());
        text.push_str(mark);
        text.push_str(&" ".repeat(column - text.width()));
        let mut line = Line::from(vec![
            cursor,
            Span::raw(prefix),
            Span::raw(text),
            Span::raw(description).dim(),
        ]);
        if let Some(price) = self.price(model) {
            let mut rates = format!(
                "{} in / {} out",
                rate(price.base.input),
                rate(price.base.output)
            );
            if self.too_large(model, price).is_some() {
                rates.push_str("  too large");
            }
            right(&mut line, Span::raw(rates), width);
            line
        } else {
            right(&mut line, Span::raw("no price"), width);
            line.dim()
        }
    }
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

fn shorten(text: &str, width: usize) -> String {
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

fn right(line: &mut Line<'static>, suffix: Span<'static>, width: usize) {
    let gap = width.saturating_sub(line.width() + suffix.width());
    line.push_span(" ".repeat(gap));
    line.push_span(suffix);
}

impl Picker {
    fn lines(
        &self,
        groups: &[Group],
        ctl: &Controls,
        width: u16,
        height: u16,
        style: Style,
    ) -> Vec<Line<'static>> {
        let width = usize::from(width.min(MAX_WIDTH));
        let rows = self.rows(groups);
        let index = self.position(&rows);
        let facts = Facts::new(ctl);
        let column = rows
            .iter()
            .filter_map(|row| match row {
                Row::Model(_, model) => {
                    Some(label(model).0.width() + facts.mark(model).width() + 2)
                }
                _ => None,
            })
            .max()
            .unwrap_or(0)
            .clamp(18, 32);

        let roomy = rows.len() + groups.len().saturating_sub(1) + 7 <= usize::from(height);
        let capacity = usize::from(height.saturating_sub(4));
        let first = (index + 1).saturating_sub(capacity);
        let last = (first + capacity).min(rows.len());
        let mut title = Line::from(Span::raw("Select lead").bold());
        if rows.len() > capacity {
            let count = format!("{}-{last} of {}", first + 1, rows.len());
            right(&mut title, Span::raw(count).dim(), width);
        }
        let subtitle = if width < 80 {
            "enter: this session"
        } else {
            "Enter uses your pick for this session only."
        };
        let mut lines = vec![title, Line::from(subtitle).dim()];
        if roomy {
            lines.push(Line::default());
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
                    let text = if self.folded.contains(&group.provider) {
                        format!(" ▸ {name} ({})", models_text(group.models.len()))
                    } else {
                        format!(" ▾ {name}")
                    };
                    lines.push(Line::from(vec![cursor, Span::raw(text)]));
                }
                Row::Model(n, model) => {
                    lines.push(facts.model_line(cursor, *n, model, column, width))
                }
            }
        }
        let (detail, hint) = match rows[index] {
            Row::Provider(group) => {
                let name = provider_name(group.provider);
                let hint = if self.folded.contains(&group.provider) {
                    "enter open · "
                } else {
                    "enter fold · "
                };
                (
                    format!("{name} · {}", models_text(group.models.len())),
                    hint,
                )
            }
            Row::Model(_, model) => {
                let hint = if facts.price(model).is_some() {
                    "enter use this session · "
                } else {
                    ""
                };
                (facts.detail(model), hint)
            }
        };
        if roomy {
            lines.push(Line::default());
        }
        // Never cut silently: a line that does not fit ends in `…`.
        lines.push(Line::from(shorten(&detail, width)));
        if roomy {
            lines.push(Line::default());
        }
        lines.push(Line::from(format!("↑↓ move · ←→ fold · 1-9 jump · {hint}esc close")).dim());
        lines
    }
}

pub(crate) fn render(app: &App, frame: &mut Frame) {
    let (Some(picker), Some(ctl)) = (&app.picker, &app.ctl) else {
        return;
    };
    let area = frame.area();
    let groups = groups(ctl.switch.prices(), &ctl.model);
    let height = expanded_height(&groups).min(area.height);
    let mut panel = app.panel.lines(area.width, std::time::SystemTime::now());
    panel.truncate(usize::from(area.height - height));
    draw_lines(&panel, frame.buffer_mut());
    let style = if !app.colour_enabled {
        Style::new()
    } else if app.true_colour {
        Style::new().fg(banner::colour(banner::BLUE))
    } else {
        Style::new().fg(Color::Blue)
    };
    let rect = Rect {
        y: area.y + panel.len() as u16,
        width: area.width.min(MAX_WIDTH),
        height,
        ..area
    };
    let lines = picker.lines(&groups, ctl, rect.width, rect.height, style);
    Paragraph::new(lines).render(rect, frame.buffer_mut());
}

#[cfg(test)]
mod tests;
