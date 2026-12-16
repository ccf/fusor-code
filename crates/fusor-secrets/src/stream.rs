//! Redaction over bytes that arrive in chunks.

use std::borrow::Cow;

use crate::{Found, Hit, Known, Scanner, rules};

/// With a fixed set of secrets, any chunking gives the same output and hits as
/// [`Scanner::redact`] over the whole. Each push uses the current set, so a value added
/// with [`Scanner::learn`] is redacted in bytes pushed afterwards. Bytes already returned
/// cannot be recalled. The look-back for each chunk is the larger of
/// [`crate::MAX_SECRET_BYTES`] and the longest known value.
///
/// A match runs on over any match (known value or format token) that
/// starts inside it and ends past it, so no tail of a secret is left; it emits the marker at
/// the match's start and drops bytes until it ends. A PEM header that starts inside a match
/// turns the match into a PEM block from its start. Inside a PEM block it emits the marker
/// at the header and drops bytes until the footer, keeping only enough to recognise a footer
/// split across chunks.
///
/// Made by [`Scanner::stream_without_hits`], it records no hit, so its memory is bounded by
/// the look-back and the chunk however many secrets it redacts.
pub struct StreamRedactor {
    scanner: Scanner,
    known_only: bool,
    /// Input not yet decided.
    buf: Vec<u8>,
    /// The input offset of `buf[0]`.
    offset: usize,
    /// The last input bytes before `buf[0]`, up to `rules::LEFT_MAX`, for the rules' left
    /// boundary.
    before: Vec<u8>,
    /// The match being decided, while inside one: it ends at `end` unless a match that
    /// starts before then runs further.
    span: Option<Span>,
    /// The open PEM block, while inside one.
    pem: Option<Pem>,
    /// Whether hits are recorded; when not, `hits` stays empty.
    record: bool,
    hits: Vec<Hit>,
}

impl StreamRedactor {
    pub(crate) fn new(scanner: &Scanner, known_only: bool, record: bool) -> StreamRedactor {
        StreamRedactor {
            scanner: scanner.clone(),
            known_only,
            buf: Vec::new(),
            offset: 0,
            before: Vec::new(),
            span: None,
            pem: None,
            record,
            hits: Vec::new(),
        }
    }

    /// The hits recorded so far and held until [`StreamRedactor::finish`]: always 0 for a
    /// stream made by [`Scanner::stream_without_hits`].
    pub fn hits_held(&self) -> usize {
        self.hits.len()
    }

    /// Takes the next chunk; returns the redacted bytes that are now decided.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let known = self.scanner.snapshot();
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        self.run(&known, false, false, &mut out);
        out
    }

    /// Ends the input; returns the rest of the redacted bytes and every hit, in order (none
    /// for a stream without hits). A PEM block with no footer runs to the end.
    pub fn finish(mut self) -> (Vec<u8>, Vec<Hit>) {
        let known = self.scanner.snapshot();
        let mut out = Vec::new();
        self.run(&known, true, false, &mut out);
        if let Some(pem) = self.pem.take() {
            let end = self.offset + self.buf.len();
            self.hit(pem.kind, pem.start, end);
        }
        (out, self.hits)
    }

    /// Ends the input at a cut, where more would have followed but will never be seen:
    /// returns the rest of the redacted bytes up to the first position where a match could
    /// still begin and run past the cut, and drops the bytes from there. So no first part of
    /// a secret the cut falls inside is ever emitted, and bytes nothing could make part of a
    /// secret all are. What it returns, after what `push` returned, is a prefix of the
    /// redaction of the input with any continuation.
    pub fn finish_cut(mut self) -> Vec<u8> {
        let known = self.scanner.snapshot();
        let mut out = Vec::new();
        self.run(&known, true, true, &mut out);
        out
    }

    fn run(&mut self, known: &Known, eof: bool, cut: bool, out: &mut Vec<u8>) {
        loop {
            if self.pem.is_some() && !self.close_pem(known, eof) {
                return;
            }
            if !self.scan(known, eof, cut, out) {
                return;
            }
        }
    }

    /// Records a hit, if this stream records them.
    fn hit(&mut self, kind: String, start: usize, end: usize) {
        if self.record {
            self.hits.push(Hit { kind, start, end });
        }
    }

    /// Decides every position it can; returns whether it stopped at a PEM header. At a `cut`
    /// (with `eof`) it also stops, outside a match, at the first position where a match could
    /// still begin and run past the end.
    fn scan(&mut self, known: &Known, eof: bool, cut: bool, out: &mut Vec<u8>) -> bool {
        let hold = known.hold();
        let mut i = 0;
        let mut opened = false;
        while i < self.buf.len() && (eof || self.buf.len() - i >= hold) {
            let at = self.offset + i;
            if self.span.as_ref().is_some_and(|span| at >= span.end) {
                self.close_span();
            }
            let left = if i >= rules::LEFT_MAX {
                Cow::Borrowed(&self.buf[i - rules::LEFT_MAX..i])
            } else {
                Cow::Owned([&self.before[..], &self.buf[..i]].concat())
            };
            if cut
                && self.span.is_none()
                && known.may_continue(&self.buf, i, &left, self.known_only)
            {
                break;
            }
            let found = known.found_at(&self.buf, i, &left, self.known_only);
            if let Some(span) = &mut self.span {
                // Inside a match: the same matching as outside, with the real left context,
                // so a match that starts here and runs past the end extends it.
                match found {
                    Some(Found::Token(len, _)) => span.end = span.end.max(at + len),
                    Some(Found::PemHeader(len)) => {
                        // The marker is out already; the block runs from the match's start
                        // to its footer, and on to the match's end if that is later.
                        let span = self.span.take().expect("inside a match");
                        self.pem = Some(Pem {
                            kind: span.kind,
                            start: span.start,
                            floor: span.end,
                        });
                        i += len;
                        opened = true;
                        break;
                    }
                    None => {}
                }
                i += 1;
                continue;
            }
            match found {
                Some(Found::Token(len, kind)) => {
                    out.extend_from_slice(format!("[redacted: {kind}]").as_bytes());
                    self.span = Some(Span {
                        kind: kind.to_owned(),
                        start: at,
                        end: at + len,
                    });
                    i += 1;
                }
                Some(Found::PemHeader(len)) => {
                    out.extend_from_slice(format!("[redacted: {}]", rules::PEM_RULE).as_bytes());
                    self.pem = Some(Pem {
                        kind: rules::PEM_RULE.to_owned(),
                        start: at,
                        floor: at,
                    });
                    i += len;
                    opened = true;
                    break;
                }
                None => {
                    out.push(self.buf[i]);
                    i += 1;
                }
            }
        }
        if self
            .span
            .as_ref()
            .is_some_and(|span| self.offset + i >= span.end)
        {
            self.close_span();
        }
        self.consume(i);
        opened
    }

    /// Records the match that has ended as a hit.
    fn close_span(&mut self) {
        let span = self.span.take().expect("inside a match");
        self.hit(span.kind, span.start, span.end);
    }

    /// Inside a PEM block: drops bytes up to and through the footer. Returns whether the
    /// block closed; if not, keeps only the bytes a footer split across chunks could start
    /// with. A block that a match turned into one and whose footer comes before that match's
    /// end goes on as a match to that end.
    fn close_pem(&mut self, known: &Known, eof: bool) -> bool {
        let mut j = 0;
        while j < self.buf.len() && (eof || self.buf.len() - j >= rules::PEM_LINE_MAX) {
            if known.starts[usize::from(self.buf[j])]
                && let Some(len) = rules::pem_footer_at(&self.buf, j)
            {
                let pem = self.pem.take().expect("inside a PEM block");
                let end = self.offset + j + len;
                if end < pem.floor {
                    self.span = Some(Span {
                        kind: pem.kind,
                        start: pem.start,
                        end: pem.floor,
                    });
                } else {
                    self.hit(pem.kind, pem.start, end);
                }
                self.consume(j + len);
                return true;
            }
            j += 1;
        }
        self.consume(j);
        false
    }

    /// Drops the first `n` bytes of `buf`, which are decided.
    fn consume(&mut self, n: usize) {
        if n == 0 {
            return;
        }
        self.before
            .extend_from_slice(&self.buf[n.saturating_sub(rules::LEFT_MAX)..n]);
        let excess = self.before.len().saturating_sub(rules::LEFT_MAX);
        self.before.drain(..excess);
        self.offset += n;
        self.buf.drain(..n);
    }
}

/// A match whose end is not yet decided.
struct Span {
    kind: String,
    start: usize,
    end: usize,
}

/// An open PEM block: its marker's kind, its start, and the least end it may have (the end
/// of the match it grew from, if any).
struct Pem {
    kind: String,
    start: usize,
    floor: usize,
}
