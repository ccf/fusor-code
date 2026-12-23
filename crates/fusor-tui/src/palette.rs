//! What each colour means. Everything else is the terminal's own text colour.
//!
//! - [`Palette::need`], orange: Fusor needs the person. Nothing else is orange.
//! - [`Palette::act`], blue: where the person can act, such as a key, the prompt mark, the
//!   marked row or a name they can type.
//! - [`Palette::err`], red, and green: how something ended.
//!
//! A colour is never the only sign: each of these also has its mark or its word.

use ratatui::style::{Color, Modifier, Style};

const SKY: Color = Color::Rgb(59, 157, 255);
const ORANGE: Color = Color::Rgb(255, 154, 60);
// Contrast on white: 7.29:1 and 6.90:1 respectively.
const DEEP_BLUE: Color = Color::Rgb(0, 85, 170);
const DARK_AMBER: Color = Color::Rgb(140, 72, 0);

/// The colours of the syntax highlighter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Code {
    /// None: without true colour the theme's own colours cannot be drawn.
    #[default]
    Plain,
    Dark,
    Light,
}

/// The styles for one terminal. The default has no colours.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Palette {
    pub need: Style,
    pub act: Style,
    pub err: Style,
    /// Names of facts, and what separates them.
    pub dim: Style,
    pub plain: Style,
    pub spark: Style,
    pub code: Code,
}

impl Palette {
    pub fn new(enabled: bool, true_colour: bool, light: bool, spark: Color) -> Self {
        if !enabled {
            return Self::default();
        }
        let style = |rgb, ansi| Style::new().fg(if true_colour { rgb } else { ansi });
        // Like the banner, the colours assume a dark background when the terminal does not
        // report one. ANSI hues depend on its theme, and it has no orange.
        Self {
            need: style(if light { DARK_AMBER } else { ORANGE }, Color::Yellow),
            act: style(if light { DEEP_BLUE } else { SKY }, Color::Blue),
            err: Style::new().fg(Color::Red),
            dim: Style::new().add_modifier(Modifier::DIM),
            plain: Style::new(),
            // Sun yellow cannot be read on white, and ANSI yellow stands for orange.
            spark: if true_colour && !light {
                Style::new().fg(spark)
            } else {
                Style::new()
            },
            code: match (true_colour, light) {
                (false, _) => Code::Plain,
                (true, false) => Code::Dark,
                (true, true) => Code::Light,
            },
        }
    }
}
