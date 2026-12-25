//! What each colour means. Everything else is the terminal's own text colour.
//!
//! - [`Palette::need`], orange: Fusor needs the person. Nothing else is orange.
//! - [`Palette::act`], blue: where the person can act, such as a key, the prompt mark, the
//!   marked row or a name they can type.
//! - [`Palette::err`], red, and green: how something ended.
//!
//! A colour is never the only sign: each of these also has its mark or its word.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;

use crate::{background, banner};

const SKY: Color = Color::Rgb(59, 157, 255);
const ORANGE: Color = Color::Rgb(255, 154, 60);
// Contrast on white: 7.29:1 and 6.90:1 respectively.
const DEEP_BLUE: Color = Color::Rgb(0, 85, 170);
const DARK_AMBER: Color = Color::Rgb(140, 72, 0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Background {
    #[default]
    Unknown,
    Dark,
    Light,
}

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
    /// Only a measured true-colour background can take a tint.
    pub background: Background,
}

impl Palette {
    pub const DIM: Style = Style::new().add_modifier(Modifier::DIM);

    pub fn resting_spark(&self) -> Style {
        if self.code == Code::Dark {
            Style::new().fg(banner::RESTING_SPARK.1)
        } else {
            self.muted()
        }
    }

    /// Inline and fenced code share a tint only on a measured true-colour background.
    pub fn code_background(&self) -> Option<Color> {
        match self.background {
            Background::Dark => Some(Color::Rgb(23, 29, 38)),
            Background::Light => Some(Color::Rgb(243, 245, 248)),
            Background::Unknown => None,
        }
    }

    /// Text that remains dim even with colours off. Labels in `dim` go plain then.
    pub fn muted(&self) -> Style {
        match self.background {
            Background::Unknown => Self::DIM,
            Background::Dark => Style::new().fg(Color::Rgb(139, 148, 158)),
            Background::Light => Style::new().fg(Color::Rgb(89, 99, 110)),
        }
    }

    pub fn input_rule(&self) -> Style {
        match self.background {
            Background::Unknown => self.dim,
            Background::Dark => Style::new().fg(Color::Rgb(75, 83, 93)),
            Background::Light => Style::new().fg(Color::Rgb(175, 184, 193)),
        }
    }

    /// Stored rows and picker layouts can outlive the palette that built them.
    /// Resolve dim markers on both whole lines and individual spans at draw time.
    pub fn resolve(&self, mut lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
        let Some(grey) = self.muted().fg else {
            return lines;
        };
        for line in &mut lines {
            for style in
                std::iter::once(&mut line.style).chain(line.spans.iter_mut().map(|s| &mut s.style))
            {
                if style.add_modifier.contains(Modifier::DIM) {
                    style.add_modifier.remove(Modifier::DIM);
                    style.fg = Some(grey);
                }
            }
        }
        lines
    }

    pub fn terminal() -> Self {
        Self::new(
            banner::colour_enabled(),
            banner::true_colour(),
            banner::light_background(),
            background::current(),
            Color::Reset,
        )
    }

    pub fn new(
        enabled: bool,
        true_colour: bool,
        hint: bool,
        background: Background,
        spark: Color,
    ) -> Self {
        if !enabled {
            return Self::default();
        }
        let style = |rgb, ansi| Style::new().fg(if true_colour { rgb } else { ansi });
        let light = match background {
            Background::Light => true,
            Background::Dark => false,
            Background::Unknown => hint,
        };
        let mut colours = Self {
            need: style(if light { DARK_AMBER } else { ORANGE }, Color::Yellow),
            act: style(if light { DEEP_BLUE } else { SKY }, Color::Blue),
            err: Style::new().fg(Color::Red),
            dim: Self::DIM,
            plain: Style::new(),
            // Sun yellow cannot be read on white, and ANSI yellow stands for orange.
            spark: if true_colour && !light {
                Style::new().fg(spark)
            } else {
                Style::new()
            },
            background: if true_colour {
                background
            } else {
                Background::Unknown
            },
            code: match (true_colour, light) {
                (false, _) => Code::Plain,
                (true, false) => Code::Dark,
                (true, true) => Code::Light,
            },
        };
        colours.dim = colours.muted();
        colours
    }
}
