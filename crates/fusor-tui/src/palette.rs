//! The banner's letter blue, first-frame glow, warm U and resting spark.
//! Values use a bright, slightly cool grey against those accents.

use ratatui::style::{Color, Style};

pub(crate) const SKY: Color = Color::Rgb(59, 157, 255);
pub(crate) const SKY_SOFT: Color = Color::Rgb(177, 216, 255);
pub(crate) const SUN: Color = Color::Rgb(255, 209, 102);
pub(crate) const SUN_DEEP: Color = Color::Rgb(255, 154, 60);
pub(crate) const SUN_PALE: Color = Color::Rgb(255, 243, 176);
pub(crate) const TEXT: Color = Color::Rgb(230, 234, 240);

pub(crate) struct Palette {
    pub separator: Style,
    pub label: Style,
    pub ready: Style,
    pub active: Style,
    pub attention: Style,
    pub value: Style,
}

impl Palette {
    pub fn new(enabled: bool, true_colour: bool) -> Self {
        let style = |rgb, ansi| {
            if enabled {
                Style::new().fg(if true_colour { rgb } else { ansi })
            } else {
                Style::new()
            }
        };
        Self {
            separator: style(SKY, Color::Blue),
            label: style(SKY_SOFT, Color::LightCyan),
            ready: style(SUN, Color::LightYellow),
            active: style(SUN_DEEP, Color::Yellow),
            attention: style(SUN_PALE, Color::LightYellow),
            value: style(TEXT, Color::Gray),
        }
    }
}
