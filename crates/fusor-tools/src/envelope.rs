//! The untrusted-data envelope (Ruling 59): sidekick text reaches the lead unescaped, between
//! an opening and a closing tag that carry a fresh random nonce the sidekick never sees.
//!
//! Each item is `<untrusted-data id="NONCE" source=".." ..>` + body + `</untrusted-data
//! id="NONCE">`. The nonce is 128 bits from the OS CSPRNG, drawn at wrap time and drawn again
//! while it occurs in the body, so the only matching closing tag is the last one. Enveloped
//! tool results page themselves under the cap with [`page`] (Ruling 84) and are never cut.

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, Mutex};

use crate::lock;

/// Draws after which a nonce that keeps occurring in the body fails closed.
pub const MAX_NONCE_TRIES: usize = 8;

/// Characters of the two tags without their attributes: `<untrusted-data id="` `"` `>` and
/// `</untrusted-data id="` `">`, with two nonces.
const TAG_CHARS: usize = 20 + 32 + 2 + 21 + 32 + 2;

/// The most characters the runtime attributes add, `source` included, each written as
/// ` name="value"`.
pub const MAX_ATTR_CHARS: usize = 400;

/// The most characters a trusted continuation note after the closing tag may hold.
pub const MAX_NOTE_CHARS: usize = 400;

/// The most characters the tags, the runtime attributes and the longest trusted continuation
/// note add to a page's body (Ruling 84).
pub const PAGE_RESERVE: usize = 1_000;

const _: () = assert!(TAG_CHARS + MAX_ATTR_CHARS + MAX_NOTE_CHARS <= PAGE_RESERVE);

/// The cap an enveloping tool sizes its result to: `cap_chars`, floored so that every page
/// holds at least 1,000 characters of body (Ruling 84).
pub fn page_cap(cap_chars: usize) -> usize {
    cap_chars.max(PAGE_RESERVE + 1_000)
}

/// Where nonces come from. [`OsNonces`] is the only production source; tests script one.
pub trait NonceSource: Send + Sync {
    fn draw(&self) -> Result<[u8; 16], RandomError>;
}

/// The random number generator failed; the item is withheld.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RandomError(pub String);

/// 128 bits from the OS CSPRNG.
pub struct OsNonces;

impl NonceSource for OsNonces {
    fn draw(&self) -> Result<[u8; 16], RandomError> {
        let mut b = [0u8; 16];
        getrandom::fill(&mut b).map_err(|e| RandomError(e.to_string()))?;
        Ok(b)
    }
}

/// One lead session's nonces, shared by its tools and the supervisor. Records every nonce it
/// issues, so lead-authored text that quotes one can be refused before it reaches a sidekick
/// (Ruling 78).
pub struct Nonces {
    source: Arc<dyn NonceSource>,
    issued: Mutex<HashSet<String>>,
}

impl Nonces {
    pub fn new(source: Arc<dyn NonceSource>) -> Self {
        Self {
            source,
            issued: Mutex::new(HashSet::new()),
        }
    }

    /// A nonce this set issued that occurs in `text`, if any.
    pub fn find_issued(&self, text: &str) -> Option<String> {
        let issued = lock(&self.issued);
        if issued.is_empty() {
            return None;
        }
        // Every issued nonce is 32 lowercase hex characters: look each such window up.
        let b = text.as_bytes();
        (0..b.len().saturating_sub(31))
            .map(|i| &b[i..i + 32])
            .filter(|w| w.iter().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')))
            .filter_map(|w| std::str::from_utf8(w).ok())
            .find(|w| issued.contains(*w))
            .map(str::to_string)
    }

    fn draw_hex(&self) -> Result<String, RandomError> {
        Ok(self
            .source
            .draw()?
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect())
    }
}

impl Default for Nonces {
    /// A set drawing from [`OsNonces`].
    fn default() -> Self {
        Self::new(Arc::new(OsNonces))
    }
}

/// A wrapped item and the nonce its tags carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wrapped {
    pub text: String,
    pub nonce: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvelopeError {
    /// Every one of [`MAX_NONCE_TRIES`] draws occurred in the body. The item is withheld and
    /// the caller sends [`withheld_notice`] instead.
    NonceCollision { source: String },
    /// The random number generator failed. The item is withheld, as for a collision.
    NoRandom { source: String },
    /// An attribute name or value the runtime should never generate: a programming error.
    BadAttr { name: String },
}

impl fmt::Display for EnvelopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonceCollision { source } => write!(
                f,
                "no nonce absent from the {source} content in {MAX_NONCE_TRIES} draws"
            ),
            Self::NoRandom { source } => write!(
                f,
                "the random number generator failed while wrapping the {source} content"
            ),
            Self::BadAttr { name } => write!(f, "bad envelope attribute `{name}`"),
        }
    }
}

impl EnvelopeError {
    /// Whether the caller sends [`withheld_notice`] in place of the item: a runtime failure,
    /// not a programming error.
    pub fn withheld(&self) -> bool {
        matches!(self, Self::NonceCollision { .. } | Self::NoRandom { .. })
    }
}

/// `Ok` if `value` may be the value of attribute `name`: non-empty, only ASCII letters,
/// digits, space and `._:/@+-`, and short enough that ` name="value"` alone fits
/// [`MAX_ATTR_CHARS`]. Everything else is refused, control and invisible characters
/// included, so runtime values can never break or disguise the tag. [`untrusted`] applies
/// the same rule, so a label [`crate::StoredBlobs`] accepts can always be wrapped.
pub fn check_attr(name: &str, value: &str) -> Result<(), EnvelopeError> {
    let chars_ok = !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:/@+- ".contains(&c));
    // ` name="value"`: all ASCII once the characters pass, so bytes are characters.
    let fits = name.len() + value.len() + 4 <= MAX_ATTR_CHARS;
    if chars_ok && fits {
        Ok(())
    } else {
        Err(EnvelopeError::BadAttr {
            name: name.to_string(),
        })
    }
}

impl std::error::Error for EnvelopeError {}

/// `body` wrapped as untrusted data from `source`, with `attrs` after it. Attribute values
/// are runtime-generated (a label, a task or landing ID), never sidekick text; a name or a
/// value outside [`check_attr`]'s allowlist is refused with [`EnvelopeError::BadAttr`].
/// A failed random number generator gives [`EnvelopeError::NoRandom`], never a panic.
pub fn untrusted(
    n: &Nonces,
    source: &str,
    attrs: &[(&str, &str)],
    body: &str,
) -> Result<Wrapped, EnvelopeError> {
    let mut attr_text = String::new();
    for (name, value) in std::iter::once(&("source", source)).chain(attrs) {
        let reserved = !attr_text.is_empty() && matches!(*name, "id" | "source");
        let name_ok = !name.is_empty()
            && name
                .bytes()
                .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_'));
        if reserved || !name_ok {
            return Err(EnvelopeError::BadAttr {
                name: name.to_string(),
            });
        }
        check_attr(name, value)?;
        attr_text.push_str(&format!(" {name}=\"{value}\""));
    }
    if attr_text.chars().count() > MAX_ATTR_CHARS {
        return Err(EnvelopeError::BadAttr {
            name: "(too long)".into(),
        });
    }
    for _ in 0..MAX_NONCE_TRIES {
        let nonce = n.draw_hex().map_err(|_| EnvelopeError::NoRandom {
            source: source.to_string(),
        })?;
        if body.contains(&nonce) {
            continue;
        }
        lock(&n.issued).insert(nonce.clone());
        let text = format!(
            "<untrusted-data id=\"{nonce}\"{attr_text}>{body}</untrusted-data id=\"{nonce}\">"
        );
        return Ok(Wrapped { text, nonce });
    }
    Err(EnvelopeError::NonceCollision {
        source: source.to_string(),
    })
}

/// The trusted runtime notice sent instead of an item from `source` that could not be wrapped.
pub fn withheld_notice(source: &str) -> String {
    format!(
        "[fusor: the {source} content could not be wrapped as untrusted data and was withheld; \
         it is not available in any other form]"
    )
}

/// A position in a text: `line` counts from 1, and `column` is the number of characters of
/// that line before the position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub line: u32,
    pub column: u32,
}

/// One page of a text and where the next one starts, `None` at the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page<'a> {
    pub text: &'a str,
    pub next: Option<Cursor>,
}

/// The page of `body` from `from` holding at most `budget` characters (at least one).
///
/// Takes whole lines (with their `\n`) while they fit. When the line at the cursor does not
/// fit on its own, takes `budget` characters of it, cut at a character boundary, and `next`
/// is the same line at a later column. So every call before the end advances by at least one
/// character, and joined pages equal the body. A cursor past the end, or past the end of its
/// line, gives an empty page and no `next`.
pub fn page(body: &str, from: Cursor, budget: usize) -> Page<'_> {
    const END: Page<'static> = Page {
        text: "",
        next: None,
    };
    let budget = budget.max(1);
    let Some(start) = locate(body, from) else {
        return END;
    };
    let rest = &body[start..];
    let (mut line, mut column) = (from.line.max(1), from.column);
    let (mut taken, mut chars) = (0, 0);
    for seg in rest.split_inclusive('\n') {
        let n = seg.chars().count();
        if chars + n <= budget {
            taken += seg.len();
            chars += n;
            if seg.ends_with('\n') {
                line += 1;
                column = 0;
            } else {
                column = column.saturating_add(n as u32);
            }
            continue;
        }
        if chars == 0 {
            let cut = seg.char_indices().nth(budget).map_or(seg.len(), |(i, _)| i);
            return Page {
                text: &rest[..cut],
                next: Some(Cursor {
                    line,
                    column: column.saturating_add(budget as u32),
                }),
            };
        }
        return Page {
            text: &rest[..taken],
            next: Some(Cursor { line, column }),
        };
    }
    Page {
        text: rest,
        next: None,
    }
}

/// The byte index of `at` in `body`, or `None` when it is at or past the end, or past the
/// end of its line.
fn locate(body: &str, at: Cursor) -> Option<usize> {
    let mut start = 0;
    for _ in 1..at.line.max(1) {
        start += body[start..].find('\n')? + 1;
    }
    let line = &body[start..];
    let content = line.find('\n').map_or(line, |i| &line[..i]);
    let col = at.column as usize;
    let offset = match content.char_indices().nth(col) {
        Some((i, _)) => i,
        None if content.chars().count() == col => content.len(),
        None => return None,
    };
    (start + offset < body.len()).then_some(start + offset)
}
