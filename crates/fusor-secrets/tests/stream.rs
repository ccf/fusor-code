//! The stream redactor: a secret split across chunks is still caught, and any chunking
//! gives what whole-text redaction gives (Ruling S9).

mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use fusor_secrets::{Hit, KnownSecrets, MAX_SECRET_BYTES, Scanner};

fn scanner_with(pairs: &[(&str, &str)]) -> Scanner {
    let env: BTreeMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    Scanner::new(KnownSecrets::from_env(&env, &[]))
}

/// Streams `text` through the cuts given, in order.
fn stream(scanner: &Scanner, text: &[u8], cuts: &[usize]) -> (Vec<u8>, Vec<Hit>) {
    let mut redactor = scanner.stream();
    let mut out = Vec::new();
    let mut at = 0;
    for &cut in cuts {
        out.extend(redactor.push(&text[at..cut]));
        at = cut;
    }
    out.extend(redactor.push(&text[at..]));
    let (tail, hits) = redactor.finish();
    out.extend(tail);
    (out, hits)
}

/// The bytes at each end of a secret where three-chunk cuts fall: more than a PEM header
/// or footer, and more than the short secrets these tests use.
const WINDOW: usize = 80;

/// Filler that holds no secret, longer than the look-back, so a stream decides positions
/// before its end and a cut can fall at the edge of what it has decided.
fn filler() -> String {
    "lorem ipsum dolor sit amet ".repeat(24)
}

/// Splits `text` at every offset into two chunks, and into three at every pair of offsets
/// in and around each secret's first and last [`WINDOW`] bytes (all of a short secret),
/// and the same shifted by the look-back (where a cut decides how much of the secret the
/// stream can see), and checks each gives `expect` with `n` hits, the same as whole-text
/// redaction.
fn every_split(scanner: &Scanner, text: &str, expect: &str, n: usize) {
    let bytes = text.as_bytes();
    let whole = scanner.redact(text);
    assert_eq!(whole.text, expect);
    assert_eq!(whole.hits.len(), n);
    assert!(
        bytes.len() > 2 * MAX_SECRET_BYTES,
        "the stream must decide before the end"
    );
    for i in 0..=bytes.len() {
        let (out, hits) = stream(scanner, bytes, &[i]);
        assert_eq!(String::from_utf8(out).unwrap(), expect, "two chunks at {i}");
        assert_eq!(hits, whole.hits, "two chunks at {i}");
    }
    let mut cuts = std::collections::BTreeSet::new();
    for hit in &whole.hits {
        for edge in [0, MAX_SECRET_BYTES] {
            let (start, end) = (hit.start + edge, hit.end + edge);
            let head = start.saturating_sub(1)..=(start + WINDOW).min(end);
            let tail = end.saturating_sub(WINDOW).max(start)..=end + 1;
            cuts.extend(head.chain(tail).filter(|&c| c <= bytes.len()));
        }
    }
    let cuts: Vec<usize> = cuts.into_iter().collect();
    for (a, &i) in cuts.iter().enumerate() {
        for &j in &cuts[a..] {
            let (out, hits) = stream(scanner, bytes, &[i, j]);
            assert_eq!(
                String::from_utf8(out).unwrap(),
                expect,
                "three chunks at {i}, {j}"
            );
            assert_eq!(hits, whole.hits, "three chunks at {i}, {j}");
        }
    }
}

#[test]
fn redaction_holds_across_chunk_boundaries() {
    let fixtures = common::fixtures();
    let scanner = scanner_with(&[("MY_TOKEN", "abcd1234efgh5678")]);

    let f = filler();

    // A known value.
    every_split(
        &scanner,
        &format!("{f}before abcd1234efgh5678 after{f}"),
        &format!("{f}before [redacted: MY_TOKEN] after{f}"),
        1,
    );

    // A format token, longest-match: a split never ends the token early.
    let token = fixtures["github_token"]
        .text
        .lines()
        .next()
        .unwrap()
        .to_owned();
    every_split(
        &scanner,
        &format!("{f}t={token};{f}"),
        &format!("{f}t=[redacted: github_token];{f}"),
        1,
    );

    // A token after an escape, the escape split anywhere: the left boundary reads bytes the
    // stream has already decided.
    every_split(
        &scanner,
        &format!("{f}t\\u003d{token};{f}"),
        &format!("{f}t\\u003d[redacted: github_token];{f}"),
        1,
    );

    // A token after a terminal colour, a CSI sequence longer than the look-back, a run of
    // parameter bytes longer than the look-back (which may be a CSI sequence's tail, so it
    // is a boundary: the bound fails closed, whatever the chunking), and a quoted-printable
    // escape, each split anywhere.
    let long = format!("\x1b[{}m", "38;2;".repeat(12));
    let params = format!("{}m", "1".repeat(40));
    for escape in ["\x1b[0;1;32m", &long, &params, "=3D"] {
        every_split(
            &scanner,
            &format!("{f}t{escape}{token};{f}"),
            &format!("{f}t{escape}[redacted: github_token];{f}"),
            1,
        );
    }

    // A PEM block the size of a 2048-bit RSA key, longer than the look-back, so its footer
    // arrives after its header was decided; header and footer split anywhere.
    let body = vec!["FAKE".repeat(16); 26].join("\n");
    let pem = common::unsplit(&format!(
        "-----BEGIN RSA PRIVATE %%KEY-----\n{body}\n-----END RSA PRIVATE %%KEY-----"
    ));
    assert!(pem.len() > 2 * MAX_SECRET_BYTES);
    every_split(
        &scanner,
        &format!("{f}a\n{pem}\nb{f}"),
        &format!("{f}a\n[redacted: private_key]\nb{f}"),
        1,
    );
}

#[test]
fn known_value_longer_than_the_look_back_split_across_chunks_is_redacted() {
    let value: String = (0..2048).map(|i| (b'a' + (i % 26) as u8) as char).collect();
    assert!(value.len() > MAX_SECRET_BYTES);
    let scanner = scanner_with(&[("BIG_SECRET", &value)]);
    let text = format!("head {value} tail");
    let expect = "head [redacted: BIG_SECRET] tail";
    let bytes = text.as_bytes();
    for i in 0..=bytes.len() {
        let (out, hits) = stream(&scanner, bytes, &[i]);
        assert_eq!(String::from_utf8(out).unwrap(), expect, "split at {i}");
        assert_eq!(hits.len(), 1, "split at {i}");
        assert_eq!((hits[0].start, hits[0].end), (5, 5 + value.len()));
    }
    // Pushed one byte at a time, nothing is emitted that could still be part of the value.
    let mut redactor = scanner.stream();
    let mut out = Vec::new();
    for (k, b) in bytes.iter().enumerate() {
        out.extend(redactor.push(std::slice::from_ref(b)));
        assert!(expect.as_bytes().starts_with(&out), "after byte {k}");
    }
    out.extend(redactor.finish().0);
    assert_eq!(String::from_utf8(out).unwrap(), expect);
}

#[test]
fn stream_output_equals_whole_redaction() {
    let fixtures = common::fixtures();
    let mut corpus = String::new();
    for fixture in fixtures.values() {
        corpus.push_str(&fixture.text);
        corpus.push_str("between abcd1234efgh5678 and é\n");
    }
    corpus.push_str(&common::not_secrets());
    // A block whose label is as long as a header or footer allows, so a split footer of
    // the widest form must still be found.
    let label = "LONG LABEL ".repeat(4)[..40].to_owned();
    let body = vec!["FAKE".repeat(16); 26].join("\n");
    corpus.push_str(&common::unsplit(&format!(
        "-----BEGIN {label}PRIVATE %%KEY-----\n{body}\n-----END {label}PRIVATE %%KEY-----\n"
    )));
    let scanner = scanner_with(&[
        ("MY_TOKEN", "abcd1234efgh5678"),
        ("OTHER_SECRET", "é-and-more"),
    ]);
    let whole = scanner.redact(&corpus);
    let expected_hits: usize =
        fixtures.values().map(|f| f.hits).sum::<usize>() + fixtures.len() + 1;
    assert_eq!(whole.hits.len(), expected_hits);

    let bytes = corpus.as_bytes();
    for seed in 0..200 {
        let mut rng = fastrand::Rng::with_seed(seed);
        let max = [1, 7, 64, 600, 4096][(seed % 5) as usize];
        let mut cuts = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            at = (at + rng.usize(1..=max)).min(bytes.len());
            cuts.push(at);
        }
        let (out, hits) = stream(&scanner, bytes, &cuts);
        assert_eq!(out, whole.text.as_bytes(), "seed {seed}");
        assert_eq!(hits, whole.hits, "seed {seed}");
    }
}

#[test]
fn overlapping_known_values_longer_than_the_look_back_are_one_hit_in_a_stream() {
    // Each copy of the value starts inside the one before, so the hit grows past the
    // look-back one value at a time.
    let scanner = scanner_with(&[("MY_SECRET", "zzzzzzzz")]);
    let run = "z".repeat(3 * MAX_SECRET_BYTES);
    let f = filler();
    let text = format!("{f}a {run} b{f}");
    let expect = format!("{f}a [redacted: MY_SECRET] b{f}");
    let whole = scanner.redact(&text);
    assert_eq!(whole.text, expect);
    assert_eq!(whole.hits.len(), 1);
    assert_eq!(&text[whole.hits[0].start..whole.hits[0].end], run);
    assert_eq!(scanner.known_hits(&text), whole.hits);
    let bytes = text.as_bytes();
    for i in (0..=bytes.len()).step_by(7) {
        let (out, hits) = stream(&scanner, bytes, &[i]);
        assert_eq!(String::from_utf8(out).unwrap(), expect, "two chunks at {i}");
        assert_eq!(hits, whole.hits, "two chunks at {i}");
    }
    let cuts: Vec<usize> = (1..bytes.len()).collect();
    let (out, hits) = stream(&scanner, bytes, &cuts);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        expect,
        "one byte at a time"
    );
    assert_eq!(hits, whole.hits, "one byte at a time");
}

#[test]
fn the_look_back_covers_the_longest_known_value_whatever_its_name() {
    // The long value comes after the short one by name.
    let value: String = (0..2048).map(|i| (b'a' + (i % 26) as u8) as char).collect();
    let scanner = scanner_with(&[("A_SECRET", "short-secret"), ("Z_SECRET", &value)]);
    let text = format!("head {value} short-secret tail");
    let expect = "head [redacted: Z_SECRET] [redacted: A_SECRET] tail";
    let bytes = text.as_bytes();
    for i in 0..=bytes.len() {
        let (out, hits) = stream(&scanner, bytes, &[i]);
        assert_eq!(String::from_utf8(out).unwrap(), expect, "split at {i}");
        assert_eq!(hits.len(), 2, "split at {i}");
    }
}

#[test]
fn a_learned_token_is_redacted_by_every_clone_and_an_open_stream() {
    let scanner = Scanner::empty();
    let clone = scanner.clone();
    let shared = Arc::new(scanner.clone());
    let value = "!fake-value-2048".repeat(128);
    assert_eq!(value.len(), 2048);
    assert!(value.len() > MAX_SECRET_BYTES);
    let prefix = filler();
    let mut streams = Vec::new();
    for cut in [1, MAX_SECRET_BYTES - 1, MAX_SECRET_BYTES, 1024, 2047] {
        for (mut stream, records) in [
            (clone.stream(), true),
            (scanner.stream_without_hits(), false),
        ] {
            let out = stream.push(prefix.as_bytes());
            streams.push((cut, stream, records, out));
        }
    }

    scanner.learn("chatgpt token", &value);
    let marker = "[redacted: chatgpt token]";
    let text = format!("{prefix}{value}");
    let expected = format!("{prefix}{marker}");
    for reader in [&clone, shared.as_ref()] {
        let redacted = reader.redact(&text);
        assert_eq!(redacted.text, expected);
        assert_eq!(redacted.hits.len(), 1);
        assert_eq!(reader.known_hits(&text), redacted.hits);
    }
    for (cut, mut stream, records, mut out) in streams {
        let (left, right) = value.as_bytes().split_at(cut);
        out.extend(stream.push(left));
        out.extend(stream.push(right));
        let (tail, hits) = stream.finish();
        out.extend(tail);
        assert_eq!(hits.len(), usize::from(records));
        let out = String::from_utf8(out).unwrap();
        assert_eq!(out.matches(marker).count(), 1, "split at {cut}");
        assert!(!out.contains(&value[..16]));
        assert_eq!(out, expected, "split at {cut}");
    }
    let debug = format!("{scanner:?}");
    assert!(debug.contains("chatgpt token") && !debug.contains(&value));
    scanner.learn("duplicate", &value);
    scanner.learn("too short", "1234567");
    assert_eq!(format!("{scanner:?}"), debug);
    assert_eq!(clone.redact(&text).text, expected);
    assert!(clone.known_hits("1234567").is_empty());
}

#[test]
fn a_match_that_starts_inside_a_known_value_s_extension_holds_across_chunks() {
    let f = filler();
    let token_tail = "C".repeat(36);
    let scanner = scanner_with(&[
        ("A_SECRET", "AAAAAAAA1111"),
        ("B_SECRET", &common::unsplit("1111BBBB-ghp_%%CCCC")),
    ]);
    every_split(
        &scanner,
        &common::unsplit(&format!("{f}xAAAAAAAA1111BBBB-ghp_%%{token_tail} {f}")),
        &format!("{f}x[redacted: A_SECRET] {f}"),
        1,
    );
    let scanner = scanner_with(&[("A_SECRET", "AAAAAAAA1111"), ("B_SECRET", "1111-----BE")]);
    every_split(
        &scanner,
        &common::unsplit(&format!(
            "{f}xAAAAAAAA1111-----BEGIN RSA PRIVATE %%KEY-----\nFAKEBODY\n-----END RSA PRIVATE %%KEY-----\nafter{f}"
        )),
        &format!("{f}x[redacted: A_SECRET]\nafter{f}"),
        1,
    );
    // The known value holds the whole block and runs past its footer.
    let pem = common::unsplit(
        "-----BEGIN RSA PRIVATE %%KEY-----\nFAKEBODY\n-----END RSA PRIVATE %%KEY-----",
    );
    let scanner = scanner_with(&[
        ("A_SECRET", "AAAAAAAA1111"),
        ("B_SECRET", &format!("1111{pem}tail-of-secret")),
    ]);
    every_split(
        &scanner,
        &format!("{f}xAAAAAAAA1111{pem}tail-of-secret after{f}"),
        &format!("{f}x[redacted: A_SECRET] after{f}"),
        1,
    );
}

#[test]
fn the_look_back_covers_a_known_value_s_untrimmed_form() {
    // The form as written, one byte longer than the trimmed form, is the longest value.
    let value: String = (0..2048).map(|i| (b'a' + (i % 26) as u8) as char).collect();
    let scanner = scanner_with(&[("BIG_SECRET", &format!("{value}\n"))]);
    for (text, expect) in [
        (
            format!("head {value}\ntail"),
            "head [redacted: BIG_SECRET]tail",
        ),
        (
            format!("head {value} tail"),
            "head [redacted: BIG_SECRET] tail",
        ),
    ] {
        let bytes = text.as_bytes();
        for i in 0..=bytes.len() {
            let (out, hits) = stream(&scanner, bytes, &[i]);
            assert_eq!(String::from_utf8(out).unwrap(), expect, "split at {i}");
            assert_eq!(hits, scanner.redact(&text).hits, "split at {i}");
            assert_eq!(hits.len(), 1, "split at {i}");
        }
    }
}

/// A stream that keeps no hits gives the same bytes as one that does, whatever the
/// chunking, and holds no hit however many it redacts, so a command that prints secrets
/// without end costs no more memory for it.
#[test]
fn a_stream_without_hits_redacts_the_same_and_holds_none() {
    let scanner = scanner_with(&[("MY_SECRET", "known-value-0123")]);
    let token = common::unsplit(&format!("ghp_%%{}", "a".repeat(36)));
    let one = format!("x known-value-0123 {token} y\n");
    let text = one.repeat(2_000);
    let whole = scanner.redact(&text);
    assert_eq!(whole.hits.len(), 4_000);
    let bytes = text.as_bytes();
    for size in [1, 7, 512, 4096, bytes.len()] {
        let mut kept = scanner.stream();
        let mut lean = scanner.stream_without_hits();
        let mut out = Vec::new();
        for chunk in bytes.chunks(size) {
            kept.push(chunk);
            out.extend(lean.push(chunk));
        }
        assert!(kept.hits_held() > 3_000, "{}", kept.hits_held());
        assert_eq!(lean.hits_held(), 0, "chunks of {size}");
        let (tail, hits) = lean.finish();
        out.extend(tail);
        assert!(hits.is_empty());
        assert_eq!(
            String::from_utf8(out).unwrap(),
            whole.text,
            "chunks of {size}"
        );
    }
}

/// Streams `text[..cut]` in two chunks split at `at`, then ends it as cut short.
fn stream_cut(scanner: &Scanner, text: &[u8], at: usize) -> Vec<u8> {
    let mut redactor = scanner.stream_without_hits();
    let mut out = redactor.push(&text[..at]);
    out.extend(redactor.push(&text[at..]));
    out.extend(redactor.finish_cut());
    out
}

/// A stream ended at a cut, where more input would have followed, emits only what no
/// continuation could change: at every cut, what it gives is a prefix of the redaction of
/// the whole, so no first part of a secret the cut falls inside is left. Bytes nothing
/// could make part of a secret all come out.
#[test]
fn a_cut_stream_leaves_no_first_part_of_a_secret() {
    let scanner = scanner_with(&[("MY_SECRET", "known-value-0123")]);
    let token = common::unsplit(&format!("ghp_%%{}", "a".repeat(36)));
    let pem = common::unsplit(
        "-----BEGIN RSA PRIVATE %%KEY-----\nFAKEBODY\n-----END RSA PRIVATE %%KEY-----",
    );
    let f = filler();
    let text = format!(
        "{f}a known-value-0123 b {token} c {pem} d AKIA{} e{f}",
        "Q".repeat(16)
    );
    let whole = scanner.redact(&text).text;
    assert_eq!(scanner.redact(&text).hits.len(), 4);
    let bytes = text.as_bytes();
    for cut in 0..=bytes.len() {
        for at in [0, cut / 2, cut] {
            let out = String::from_utf8(stream_cut(&scanner, &bytes[..cut], at)).unwrap();
            assert!(
                whole.starts_with(&out),
                "cut at {cut}, split at {at}: {out:?}"
            );
            for part in ["known-", "ghp_", "-----BEGIN", "AKIA"] {
                assert!(!out.contains(part), "cut at {cut}: {part} in {out:?}");
            }
        }
    }
    // Bytes that cannot begin a secret are all emitted at the cut.
    let plain = "y\n".repeat(1_000);
    for cut in [0, 1, 2, 511, 1_999, 2_000] {
        let out = stream_cut(&scanner, &plain.as_bytes()[..cut], cut / 2);
        assert_eq!(out, &plain.as_bytes()[..cut]);
    }
    // A cut right after a whole value still redacts it; one inside a value withholds it.
    let out = stream_cut(&scanner, format!("{f}a known-value-0123").as_bytes(), 0);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("{f}a [redacted: MY_SECRET]")
    );
    let out = stream_cut(&scanner, format!("{f}a known-val").as_bytes(), 0);
    assert_eq!(String::from_utf8(out).unwrap(), format!("{f}a "));
}

#[test]
fn a_token_buffered_before_it_is_learned_is_still_redacted() {
    let value = "!fake-value-0040-abcdefghijklmnopqrstuvwx";
    let marker = "[redacted: chatgpt token]";

    // A short prefix of the token is waiting in the open stream when it is learned.
    let scanner = Scanner::empty();
    let mut stream = scanner.stream();
    let (left, right) = value.as_bytes().split_at(5);
    let mut out = stream.push(b"head ");
    out.extend(stream.push(left));
    assert!(
        !String::from_utf8_lossy(&out).contains("!fake"),
        "the prefix is held back, not returned"
    );
    scanner.learn("chatgpt token", value);
    out.extend(stream.push(right));
    out.extend(stream.push(b" tail"));
    let (tail, hits) = stream.finish();
    out.extend(tail);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("head {marker} tail")
    );
    assert_eq!(hits.len(), 1);

    // The whole token is waiting when it is learned, and only `finish` follows.
    let scanner = Scanner::empty();
    let mut stream = scanner.stream();
    let mut out = stream.push(format!("head {value}").as_bytes());
    assert!(!String::from_utf8_lossy(&out).contains("!fake"));
    scanner.learn("chatgpt token", value);
    let (tail, hits) = stream.finish();
    out.extend(tail);
    assert_eq!(String::from_utf8(out).unwrap(), format!("head {marker}"));
    assert_eq!(hits.len(), 1);
}
