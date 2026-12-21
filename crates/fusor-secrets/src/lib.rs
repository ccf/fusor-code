//! The secret scanner (Ruling S9): finds known secret values and published token formats in
//! text and bytes, and redacts them, with no I/O.
//!
//! - **Known values** are the values of secret-named variables in Fusor's own environment
//!   ([`fusor_config::is_secret_name`]), named extras such as the provider key, and values
//!   added with [`Scanner::learn`], each at least [`MIN_KNOWN_LEN`] characters.
//!   They are matched exactly, anywhere in the text, as
//!   written and, when that differs, trimmed of leading and trailing ASCII whitespace (a value
//!   read from a file keeps its newline). After a value is learned, all clones redact its
//!   occurrences that begin in bytes a stream has not yet returned. Bytes already returned
//!   cannot be recalled.
//! - **Formats** are the token shapes in `rules.rs`, each citing the public page its shape
//!   comes from, and PEM private-key blocks.
//!
//! A hit is replaced by `[redacted: <kind>]`, where the kind is the rule's name or the
//! variable's name, never the value. Matches are leftmost, then longest, and never overlap;
//! at one position a known value wins a tie with a format, and a PEM header wins over both
//! and runs to its footer. A match also runs over any match that starts inside it and ends
//! past it, so no tail of a secret is left, and a PEM header that starts inside a match
//! turns it into a PEM block from the match's start. With a fixed set of secrets,
//! [`StreamRedactor`] gives the same result over any chunking of the same bytes.
//! Matching is exact: an encoded, split or otherwise transformed copy is not
//! caught. The scanner prevents accidents, not deliberate exfiltration.

mod rules;
mod stream;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock};

pub use stream::StreamRedactor;

/// A known value shorter than this many characters is not tracked: it would match too much
/// ordinary text.
pub const MIN_KNOWN_LEN: usize = 8;

/// The stream redactor's least look-back, which covers every format rule's widest match.
pub const MAX_SECRET_BYTES: usize = 512;

/// The known secret values, each with the name it is reported under. Its `Debug` shows the
/// names only.
#[derive(Clone, Default)]
pub struct KnownSecrets {
    /// `(name, value)`, longest value first, so the first that matches at a position is the
    /// longest there; each value once.
    entries: Vec<(String, Vec<u8>)>,
}

impl KnownSecrets {
    /// The values of the variables in `env` that [`fusor_config::is_secret_name`] matches,
    /// then the named `extra` values (such as the provider key). Each value is kept as written
    /// and trimmed of leading and trailing ASCII whitespace, each form when it is at least
    /// [`MIN_KNOWN_LEN`] characters long, both under the variable's name. A value seen under
    /// two names is reported under the first: `env` in name order, then `extra` in order.
    pub fn from_env(env: &BTreeMap<String, String>, extra: &[(&str, &str)]) -> KnownSecrets {
        let named = env
            .iter()
            .filter(|(name, _)| fusor_config::is_secret_name(name))
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .chain(extra.iter().copied());
        let mut known = KnownSecrets::default();
        for (name, written) in named {
            known.insert(name, written);
        }
        known
    }

    /// Keep the first name for each value and the first-seen order for equal lengths.
    fn insert(&mut self, name: &str, written: &str) -> bool {
        let before = self.entries.len();
        for value in [written, written.trim_ascii()] {
            if value.chars().count() < MIN_KNOWN_LEN
                || self.entries.iter().any(|(_, v)| v == value.as_bytes())
            {
                continue;
            }
            let at = self
                .entries
                .partition_point(|(_, v)| v.len() >= value.len());
            self.entries
                .insert(at, (name.to_owned(), value.as_bytes().to_vec()));
        }
        self.entries.len() != before
    }

    /// Whether there are no known values.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The longest value's length, which sets the stream's look-back.
    fn longest(&self) -> usize {
        self.entries.first().map_or(0, |(_, v)| v.len())
    }
}

impl fmt::Debug for KnownSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.entries.iter().map(|(name, _)| name))
            .finish()
    }
}

/// One secret found: its kind (a rule name or a variable name) and its byte range in the
/// scanned input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub kind: String,
    pub start: usize,
    pub end: usize,
}

/// Text with every hit replaced by its marker, and the hits, whose ranges are in the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Redacted {
    pub text: String,
    pub hits: Vec<Hit>,
}

/// The scanner: known values and format rules. Cheap to clone. Its `Debug` shows the known
/// values' names only.
#[derive(Clone)]
pub struct Scanner {
    current: Arc<RwLock<Arc<Known>>>,
}

/// One snapshot keeps the start table in step with the values throughout a chunk.
struct Known {
    known: KnownSecrets,
    /// Bytes that can start a match, known values' first bytes included.
    starts: [bool; 256],
}

impl fmt::Debug for Scanner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scanner")
            .field("known", &self.snapshot().known)
            .field("rules", &rules::names())
            .finish()
    }
}

/// The names of every format rule, each once.
pub fn rule_names() -> Vec<&'static str> {
    rules::names()
}

/// What a scanner finds at one position.
pub(crate) enum Found<'a> {
    /// A whole token or known value, its length and kind.
    Token(usize, &'a str),
    /// A PEM private-key header, its length; the block runs to its footer.
    PemHeader(usize),
}

impl Scanner {
    pub fn new(known: KnownSecrets) -> Scanner {
        Scanner {
            current: Arc::new(RwLock::new(Arc::new(Known::new(known)))),
        }
    }

    fn snapshot(&self) -> Arc<Known> {
        let current = self.current.read().unwrap_or_else(|e| e.into_inner());
        Arc::clone(&current)
    }

    /// Cache key for a scan by this scanner or one of its clones. Learning
    /// only adds values, so a change always increases this revision.
    pub fn revision(&self) -> usize {
        self.snapshot().known.entries.len()
    }

    /// Add a named value for all clones and open streams, using the same trimming
    /// and minimum length as [`KnownSecrets::from_env`]. The first name wins.
    pub fn learn(&self, name: &str, value: &str) {
        let mut current = self.current.write().unwrap_or_else(|e| e.into_inner());
        let mut known = current.known.clone();
        if known.insert(name, value) {
            *current = Arc::new(Known::new(known));
        }
    }

    /// A scanner with no known values. The format rules still apply.
    pub fn empty() -> Scanner {
        Scanner::new(KnownSecrets::default())
    }

    /// Every hit in `text`, known values and formats.
    pub fn scan(&self, text: &str) -> Vec<Hit> {
        self.redact(text).hits
    }

    /// Known values only: for the request backstop and the input refusal, which refuse on a
    /// known value and never on a format.
    pub fn known_hits(&self, text: &str) -> Vec<Hit> {
        let mut redactor = StreamRedactor::new(self, true, true);
        redactor.push(text.as_bytes());
        redactor.finish().1
    }

    /// `text` with every hit replaced by `[redacted: <kind>]`.
    pub fn redact(&self, text: &str) -> Redacted {
        let mut redactor = self.stream();
        let mut out = redactor.push(text.as_bytes());
        let (tail, hits) = redactor.finish();
        out.extend(tail);
        // Every match begins and ends on a character boundary: formats are ASCII, a PEM
        // block ends at its ASCII footer or the end, and a known value is whole UTF-8.
        let text = String::from_utf8(out)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
        Redacted { text, hits }
    }

    /// A redactor for bytes that arrive in chunks. It keeps every hit until it finishes, so
    /// its memory grows with the hits: for output of no set size, use
    /// [`Scanner::stream_without_hits`].
    pub fn stream(&self) -> StreamRedactor {
        StreamRedactor::new(self, false, true)
    }

    /// A redactor for bytes that arrive in chunks that gives the same bytes as
    /// [`Scanner::stream`] and records no hit, so its memory stays bounded however many
    /// secrets the stream holds: for command output and logs, whose hits nobody reads.
    pub fn stream_without_hits(&self) -> StreamRedactor {
        StreamRedactor::new(self, false, false)
    }
}

impl Known {
    fn new(known: KnownSecrets) -> Self {
        let mut starts = [false; 256];
        for b in 0..=255u8 {
            starts[usize::from(b)] = rules::may_start(b);
        }
        for (_, value) in &known.entries {
            starts[usize::from(value[0])] = true;
        }
        Self { known, starts }
    }

    /// The look-back a stream keeps: enough to decide any match at a position.
    pub(crate) fn hold(&self) -> usize {
        MAX_SECRET_BYTES.max(self.known.longest())
    }

    /// Whether a match could begin at `data[i..]` and run past its end, were more input to
    /// follow: `data[i..]` is a proper prefix of a known value, or could be the start of a
    /// format token or a PEM header. It errs towards yes.
    pub(crate) fn may_continue(
        &self,
        data: &[u8],
        i: usize,
        left: &[u8],
        known_only: bool,
    ) -> bool {
        if !self.starts[usize::from(data[i])] {
            return false;
        }
        let rest = &data[i..];
        if self
            .known
            .entries
            .iter()
            .any(|(_, v)| rest.len() < v.len() && v.starts_with(rest))
        {
            return true;
        }
        !known_only && rules::may_continue(rest, left)
    }

    /// The match at `data[i..]`, if any. `left` is the input before `i` (its last
    /// `rules::LEFT_MAX` bytes are enough); the end of `data` is the end of the input.
    /// Decides from at most [`Known::hold`] bytes.
    pub(crate) fn found_at(
        &self,
        data: &[u8],
        i: usize,
        left: &[u8],
        known_only: bool,
    ) -> Option<Found<'_>> {
        if !self.starts[usize::from(data[i])] {
            return None;
        }
        let rest = &data[i..];
        let known = self
            .known
            .entries
            .iter()
            .find(|(_, v)| rest.starts_with(v))
            .map(|(name, v)| (v.len(), name.as_str()));
        if known_only {
            return known.map(|(n, k)| Found::Token(n, k));
        }
        if let Some(n) = rules::pem_header_at(data, i) {
            return Some(Found::PemHeader(n));
        }
        match (known, rules::token_at(data, i, left)) {
            (Some(k), Some(t)) if t.0 > k.0 => Some(Found::Token(t.0, t.1)),
            (Some(k), _) => Some(Found::Token(k.0, k.1)),
            (None, Some(t)) => Some(Found::Token(t.0, t.1)),
            (None, None) => None,
        }
    }
}
