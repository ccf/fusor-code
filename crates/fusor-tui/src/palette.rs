//! Status accents. Ordinary values inherit the terminal's foreground.

use ratatui::style::{Color, Modifier, Style};

pub(crate) const SKY: Color = Color::Rgb(59, 157, 255);
const SUN: Color = Color::Rgb(255, 209, 102);
const SUN_DEEP: Color = Color::Rgb(255, 154, 60);
// Contrast on white: 7.29:1 and 6.90:1 respectively.
const DEEP_BLUE: Color = Color::Rgb(0, 85, 170);
const DARK_AMBER: Color = Color::Rgb(140, 72, 0);

pub(crate) struct Palette {
    pub separator: Style,
    pub label: Style,
    pub ready: Style,
    pub attention: Style,
    pub value: Style,
    pub spark: Style,
}

impl Palette {
    pub fn new(enabled: bool, true_colour: bool, light: bool, spark: Color) -> Self {
        let style = |rgb, ansi| {
            if enabled {
                Style::new().fg(if true_colour { rgb } else { ansi })
            } else {
                Style::new()
            }
        };
        // Like the banner, the sun colours assume a dark background when
        // the terminal does not report one. ANSI hues depend on its theme.
        let label = style(if light { DEEP_BLUE } else { SKY }, Color::Blue);
        let sun = |rgb| {
            if light {
                style(DARK_AMBER, Color::Yellow)
            } else {
                style(rgb, Color::Yellow)
            }
        };
        Self {
            separator: if enabled {
                label.add_modifier(Modifier::DIM)
            } else {
                Style::new()
            },
            label,
            ready: sun(SUN),
            attention: sun(SUN_DEEP),
            value: Style::new(),
            spark: if true_colour {
                sun(spark)
            } else {
                Style::new()
            },
        }
    }
}
