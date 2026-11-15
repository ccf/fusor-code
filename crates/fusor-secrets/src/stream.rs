//! Redaction over bytes that arrive in chunks.

use std::borrow::Cow;

use crate::{Found, Hit, Scanner, rules};

/// Redacts a byte stream: the same output and hits as [`Scanner::redact`] over the whole,
/// whatever the chunking. It holds back the last [`Scanner::hold`] bytes (the larger of
/// [`crate::MAX_SECRET_BYTES`] and the longest known value) until the next chunk or
/// [`StreamRedactor::finish`] can decide them, so it never emits a byte a later chunk could
/// make part of a secret. A match runs on over any match (known value or format token) that
/// starts inside it and ends past it, so no tail of a secret is left; it emits the marker at
/// the match's start and drops bytes until it ends. A PEM header that starts inside a match
/// turns the match into a PEM block from its start. Inside a PEM block it emits the marker
/// at the header and drops bytes until the footer, keeping only enough to recognise a footer
/// split across chunks.
pub struct StreamRedactor {
    scanner: Scanner,
    known_only: bool,
    hold: usize,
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
    hits: Vec<Hit>,
}

impl StreamRedactor {
    pub(crate) fn new(scanner: &Scanner, known_only: bool) -> StreamRedactor {
        StreamRedactor {
            scanner: scanner.clone(),
            known_only,
            hold: scanner.hold(),
            buf: Vec::new(),
            offset: 0,
            before: Vec::new(),
            span: None,
            pem: None,
            hits: Vec::new(),
        }
    }

    /// Takes the next chunk; returns the redacted bytes that are now decided.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        self.run(false, &mut out);
        out
    }

    /// Ends the input; returns the rest of the redacted bytes and every hit, in order. A PEM
    /// block with no footer runs to the end.
    pub fn finish(mut self) -> (Vec<u8>, Vec<Hit>) {
        let mut out = Vec::new();
        self.run(true, &mut out);
        if let Some(pem) = self.pem.take() {
            self.hits.push(Hit {
                kind: pem.kind,
                start: pem.start,
                end: self.offset + self.buf.len(),
            });
        }
        (out, self.hits)
    }

    fn run(&mut self, eof: bool, out: &mut Vec<u8>) {
        loop {
            if self.pem.is_some() && !self.close_pem(eof) {
                return;
            }
            if !self.scan(eof, out) {
                return;
            }
        }
    }

    /// Decides every position it can; returns whether it stopped at a PEM header.
    fn scan(&mut self, eof: bool, out: &mut Vec<u8>) -> bool {
        let mut i = 0;
        let mut opened = false;
        while i < self.buf.len() && (eof || self.buf.len() - i >= self.hold) {
            let at = self.offset + i;
            if self.span.as_ref().is_some_and(|span| at >= span.end) {
                self.close_span();
            }
            let left = if i >= rules::LEFT_MAX {
                Cow::Borrowed(&self.buf[i - rules::LEFT_MAX..i])
            } else {
                Cow::Owned([&self.before[..], &self.buf[..i]].concat())
            };
            let found = self.scanner.found_at(&self.buf, i, &left, self.known_only);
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
        self.hits.push(Hit {
            kind: span.kind,
            start: span.start,
            end: span.end,
        });
    }

    /// Inside a PEM block: drops bytes up to and through the footer. Returns whether the
    /// block closed; if not, keeps only the bytes a footer split across chunks could start
    /// with. A block that a match turned into one and whose footer comes before that match's
    /// end goes on as a match to that end.
    fn close_pem(&mut self, eof: bool) -> bool {
        let mut j = 0;
        while j < self.buf.len() && (eof || self.buf.len() - j >= rules::PEM_LINE_MAX) {
            if let Some(len) = rules::pem_footer_at(&self.buf, j) {
                let pem = self.pem.take().expect("inside a PEM block");
                let end = self.offset + j + len;
                if end < pem.floor {
                    self.span = Some(Span {
                        kind: pem.kind,
                        start: pem.start,
                        end: pem.floor,
                    });
                } else {
                    self.hits.push(Hit {
                        kind: pem.kind,
                        start: pem.start,
                        end,
                    });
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
