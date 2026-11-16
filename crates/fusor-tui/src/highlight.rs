//! Syntax highlighting by file extension, with `syntect`'s bundled grammars and its
//! pure-Rust regex engine.

use std::path::Path;
use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme, ThemeSet};
use syntect::parsing::{SyntaxReference, SyntaxSet};

/// A piece of a line and how it is drawn.
pub type Span = (Style, String);

fn syntaxes() -> &'static SyntaxSet {
    static SET: OnceLock<SyntaxSet> = OnceLock::new();
    SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn theme() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(|| {
        ThemeSet::load_defaults()
            .themes
            .remove("base16-ocean.dark")
            .unwrap_or_default()
    })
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
/// comment, a string) is coloured across them.
pub struct Highlighter {
    lines: Option<HighlightLines<'static>>,
}

impl Highlighter {
    /// A highlighter for the file at `path`; a file of a kind it does not know is plain.
    pub fn for_path(path: &str) -> Self {
        Self {
            lines: syntax_for(path).map(|s| HighlightLines::new(s, theme())),
        }
    }

    /// A highlighter for a fenced code block's language, such as `rust` or `py`; a language
    /// it does not know is plain.
    pub fn for_lang(lang: &str) -> Self {
        let syntax = syntaxes()
            .find_syntax_by_token(lang)
            .filter(|s| s.name != "Plain Text");
        Self {
            lines: syntax.map(|s| HighlightLines::new(s, theme())),
        }
    }

    /// Whether it draws every line plain, knowing no grammar for it.
    pub fn is_plain(&self) -> bool {
        self.lines.is_none()
    }

    /// `line`, the next line of the file, without its newline, as styled pieces. Plain text
    /// is one piece with the default style.
    pub fn line(&mut self, line: &str) -> Vec<Span> {
        let plain = || vec![(Style::default(), line.to_owned())];
        let Some(h) = &mut self.lines else {
            return plain();
        };
        let with_newline = format!("{line}\n");
        let Ok(ranges) = h.highlight_line(&with_newline, syntaxes()) else {
            return plain();
        };
        ranges
            .into_iter()
            .filter_map(|(style, text)| {
                let text = text.trim_end_matches(['\n', '\r']);
                (!text.is_empty()).then(|| (convert(style), text.to_owned()))
            })
            .collect()
    }
}

impl std::fmt::Debug for Highlighter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Highlighter")
            .field("plain", &self.is_plain())
            .finish()
    }
}

/// A `syntect` style as a terminal style: its foreground and its bold, italic and underline.
fn convert(s: syntect::highlighting::Style) -> Style {
    let mut out = Style::new().fg(Color::Rgb(s.foreground.r, s.foreground.g, s.foreground.b));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_extension_is_coloured() {
        let spans = Highlighter::for_path("src/lib.rs").line("fn main() {}");
        assert!(spans.len() > 1, "{spans:?}");
        assert!(spans.iter().all(|(s, _)| s.fg.is_some()));
        let text: String = spans.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(text, "fn main() {}");
    }

    #[test]
    fn unknown_extension_renders_plain() {
        for path in ["notes.zzqq", "README", "a.txt"] {
            let spans = Highlighter::for_path(path).line("fn main() {}");
            assert_eq!(
                spans,
                [(Style::default(), "fn main() {}".to_owned())],
                "{path}"
            );
        }
    }
}
