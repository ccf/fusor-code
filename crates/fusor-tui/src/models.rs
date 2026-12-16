//! Friendly model names and the lead model picker.

use crossterm::event::{KeyCode, KeyEvent};
use fusor_protocol::ProviderId::{Anthropic, OpenAi, OpenRouter};
use fusor_protocol::{ModelRef, ProviderId};
use ratatui::Frame;
use ratatui::style::Stylize;
use ratatui::text::Line;

use crate::app::App;
use crate::render::draw_lines;

pub(crate) const PICKER_FLOOR: u16 = 10;
pub(crate) const PICKER_ROWS: u16 = 12;

#[derive(Default)]
pub(crate) struct Picker {}

pub(crate) fn on_key(app: &mut App, key: KeyEvent) {
    if key.code == KeyCode::Esc {
        app.close_overlay_by(key);
    }
}

pub(crate) fn render(app: &App, frame: &mut Frame) {
    let area = frame.area();
    let mut lines = app.panel.lines(area.width, std::time::SystemTime::now());
    lines.truncate(usize::from(area.height.saturating_sub(PICKER_ROWS)));
    let subtitle = if area.width < 80 {
        "enter: this session"
    } else {
        "Enter uses your pick for this session only."
    };
    lines.extend([
        Line::from("Select lead").bold(),
        Line::from(subtitle).dim(),
        Line::default(),
        Line::from("esc close").dim(),
    ]);
    draw_lines(&lines, frame.buffer_mut());
}

const NAMES: &[(ProviderId, &str, &str)] = &[
    (Anthropic, "claude-fable-5-2", "Fable 5.2"),
    (Anthropic, "claude-fable-5-1", "Fable 5.1"),
    (Anthropic, "claude-opus-5-5", "Opus 5.5"),
    (Anthropic, "claude-sonnet-5-5", "Sonnet 5.5"),
    (Anthropic, "claude-haiku-5-5", "Haiku 5.5"),
    (OpenAi, "gpt-6-luna", "GPT-6 Luna"),
    (OpenRouter, "anthropic/claude-opus-5.5", "Opus 5.5"),
    (OpenRouter, "openai/gpt-6-luna", "GPT-6 Luna"),
    (OpenRouter, "anthropic/claude-haiku-5.5", "Haiku 5.5"),
];

pub(crate) fn name(model: &ModelRef) -> String {
    for &(provider, id, name) in NAMES {
        if provider == model.provider && id == model.model {
            return name.to_owned();
        }
    }
    model.model.clone()
}

#[cfg(test)]
mod tests;
