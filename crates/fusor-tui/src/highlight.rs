//! Syntax highlighting by file extension, with `syntect`'s bundled grammars and its
//! pure-Rust regex engine.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use ratatui::style::{Color, Modifier, Style};
use syntect::highlighting::{
    FontStyle, HighlightIterator, HighlightState, Highlighter as Rules, Theme, ThemeSet,
};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

use crate::palette::Code;

/// A piece of a line and how it is drawn.
pub type Span = (Style, String);

fn syntaxes() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

/// The theme for a dark or a light background, or `None` for code without colours.
fn theme(code: Code) -> Option<&'static Theme> {
    static THEMES: OnceLock<[Theme; 2]> = OnceLock::new();
    let [dark, light] = THEMES.get_or_init(|| {
        let mut all = ThemeSet::load_defaults().themes;
        ["base16-ocean.dark", "InspiredGitHub"].map(|name| all.remove(name).unwrap_or_default())
    });
    match code {
        Code::Plain => None,
        Code::Dark => Some(dark),
        Code::Light => Some(light),
    }
}

/// The grammar for the file at `path`, by its extension or else its name. `None` for a file
/// it does not know, and for plain text, which is drawn plain.
fn syntax_for(path: &str) -> Option<&'static SyntaxReference> {
    let p = Path::new(path);
    let set = syntaxes();
    let by = |s: Option<&std::ffi::OsStr>| {
        s.and_then(|s| s.to_str())
            .and_then(|s| set.find_syntax_by_extension(s))
    };
    by(p.extension())
        .or_else(|| by(p.file_name()))
        .filter(|s| s.name != "Plain Text")
}

/// Highlights the lines of one file in order, so a construct that spans lines (a block
/// comment, a string) is coloured across them. A live preview clones just the parser
/// state, sharing the rules, so it doesn't advance the committed line's highlighter.
#[derive(Clone)]
pub struct Highlighter {
    lines: Option<(Arc<Rules<'static>>, ParseState, HighlightState)>,
    code: Code,
}

impl Highlighter {
    /// A highlighter for the file at `path`; a file of a kind it does not know is plain.
    pub fn for_path(path: &str, code: Code) -> Self {
        Self::new(syntax_for(path), code)
    }

    /// A highlighter for a fenced code block's language, such as `rust` or `py`; a language
    /// it does not know is plain.
    pub fn for_lang(lang: &str, code: Code) -> Self {
        let syntax = syntaxes()
            .find_syntax_by_token(lang)
            .filter(|s| s.name != "Plain Text");
        Self::new(syntax, code)
    }

    fn new(syntax: Option<&'static SyntaxReference>, code: Code) -> Self {
        Self {
            lines: syntax.zip(theme(code)).map(|(s, theme)| {
                let rules = Arc::new(Rules::new(theme));
                let state = HighlightState::new(&rules, ScopeStack::new());
                (rules, ParseState::new(s), state)
            }),
            code,
        }
    }

    /// `line`, the next line of the file, without its newline, as styled pieces. Plain text
    /// is one piece with the default style.
    pub fn line(&mut self, line: &str) -> Vec<Span> {
        let plain = || vec![(Style::default(), line.to_owned())];
        let Some((rules, parser, state)) = &mut self.lines else {
            return plain();
        };
        let with_newline = format!("{line}\n");
        let Ok(changes) = parser.parse_line(&with_newline, syntaxes()) else {
            return plain();
        };
        let code = self.code;
        HighlightIterator::new(state, &changes, &with_newline, rules)
            .filter_map(|(style, text)| {
                let text = text.trim_end_matches(['\n', '\r']);
                (!text.is_empty()).then(|| (convert(style, code), text.to_owned()))
            })
            .collect()
    }
}

impl std::fmt::Debug for Highlighter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Highlighter")
            .field("plain", &self.lines.is_none())
            .field("code", &self.code)
            .finish()
    }
}

/// A `syntect` style as a terminal style: its foreground and its bold, italic and underline.
/// Ordinary code, which has the theme's own foreground, takes the terminal's text colour.
fn convert(s: syntect::highlighting::Style, code: Code) -> Style {
    let c = s.foreground;
    let ordinary = theme(code).and_then(|t| t.settings.foreground) == Some(c);
    let mut out = Style::new();
    if !ordinary {
        let rgb = [c.r, c.g, c.b];
        let [r, g, b] = if code == Code::Light {
            on_white(rgb)
        } else {
            rgb
        };
        out = out.fg(Color::Rgb(r, g, b));
    }
    for (font, m) in [
        (FontStyle::BOLD, Modifier::BOLD),
        (FontStyle::ITALIC, Modifier::ITALIC),
        (FontStyle::UNDERLINE, Modifier::UNDERLINED),
    ] {
        if s.font_style.contains(font) {
            out = out.add_modifier(m);
        }
    }
    out
}

/// `rgb`, darkened until it stands out from white by [`READABLE`]. The light theme draws
/// comments in a grey too faint to read.
fn on_white(mut rgb: [u8; 3]) -> [u8; 3] {
    while 1.05 / (luminance(rgb) + 0.05) < READABLE {
        rgb = rgb.map(|v| v - v.div_ceil(20));
    }
    rgb
}

/// Contrast as WCAG measures it, a little over the 4.5 it asks of text.
const READABLE: f64 = 5.0;

/// WCAG's relative luminance.
pub(super) fn luminance(rgb: [u8; 3]) -> f64 {
    let [r, g, b] = rgb.map(|v| {
        let v = f64::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_extension_is_coloured() {
        for code in [Code::Dark, Code::Light] {
            let spans = Highlighter::for_path("src/lib.rs", code).line("fn main() {}");
            assert!(spans[0].0.fg.is_some(), "{spans:?}");
            let text: String = spans.iter().map(|(_, t)| t.as_str()).collect();
            assert_eq!(text, "fn main() {}");
            // Punctuation is ordinary code, in the terminal's own text colour.
            assert_eq!(spans.last().unwrap().0.fg, None, "{spans:?}");
        }
        let spans = Highlighter::for_path("src/lib.rs", Code::Plain).line("fn main() {}");
        assert_eq!(spans, [(Style::default(), "fn main() {}".to_owned())]);
    }

    #[test]
    fn unknown_extension_renders_plain() {
        for path in ["notes.zzqq", "README", "a.txt"] {
            let spans = Highlighter::for_path(path, Code::Dark).line("fn main() {}");
            assert_eq!(
                spans,
                [(Style::default(), "fn main() {}".to_owned())],
                "{path}"
            );
        }
    }
}
