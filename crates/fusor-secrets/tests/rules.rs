//! The scanner's rules and known values, over whole text (Ruling S9).

mod common;

use std::collections::{BTreeMap, BTreeSet};

use fusor_secrets::{KnownSecrets, MIN_KNOWN_LEN, Scanner, rule_names};

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

#[test]
fn each_rule_matches_its_fixture_and_nothing_else() {
    let fixtures = common::fixtures();
    let names: BTreeSet<String> = rule_names().iter().map(|n| (*n).to_owned()).collect();
    let have: BTreeSet<String> = fixtures.keys().cloned().collect();
    assert_eq!(names, have, "every rule has exactly one fixture");

    let scanner = Scanner::empty();
    for (name, fixture) in &fixtures {
        assert!(
            fixture.sources.iter().any(|s| s.starts_with("https://")),
            "{name}: the header cites a public source"
        );
        let hits = scanner.scan(&fixture.text);
        assert_eq!(hits.len(), fixture.hits, "{name}: {hits:?}");
        for hit in &hits {
            assert_eq!(hit.kind, *name, "{name}: only its own rule matches");
        }
        // Every token in the fixture is caught: nothing left after redaction looks like
        // what the fixture split.
        let redacted = scanner.redact(&fixture.text);
        assert_eq!(redacted.hits, hits);
        assert_eq!(
            redacted
                .text
                .matches(&format!("[redacted: {name}]"))
                .count(),
            fixture.hits
        );
        // As stored, the fixture holds no secret, so this repository never trips its own
        // scanner.
        assert!(scanner.scan(&fixture.stored).is_empty(), "{name} as stored");
    }

    let corpus = common::not_secrets();
    assert_eq!(scanner.scan(&corpus), vec![], "the near-miss corpus");
}

#[test]
fn known_value_is_matched_exactly() {
    let known = KnownSecrets::from_env(
        &env(&[
            ("MY_TOKEN", "abcd1234efgh"),
            ("PATH", "/usr/local/bin:/usr/bin"),
        ]),
        &[],
    );
    let scanner = Scanner::new(known);

    let text = "token is abcd1234efgh, path /usr/local/bin:/usr/bin";
    let hits = scanner.scan(text);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].kind, "MY_TOKEN");
    assert_eq!(&text[hits[0].start..hits[0].end], "abcd1234efgh");
    assert_eq!(scanner.known_hits(text), hits);

    // Inside a longer word it is still the value.
    let hits = scanner.scan("xxabcd1234efghyy");
    assert_eq!(hits.len(), 1);
    assert_eq!((hits[0].start, hits[0].end), (2, 14));

    // A prefix, or a transformed copy, is not.
    assert!(scanner.scan("abcd1234efg").is_empty());
    assert!(scanner.scan("ABCD1234EFGH").is_empty());
    assert!(scanner.known_hits("abcd1234efg").is_empty());

    // A named extra, such as the provider key, is known under its name.
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[]),
        &[("ANTHROPIC_API_KEY", "provider-key-value-1")],
    ));
    let hits = scanner.known_hits("x provider-key-value-1 y");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].kind, "ANTHROPIC_API_KEY");

    // known_hits sees known values only, not format rules.
    let fixtures = common::fixtures();
    assert!(
        scanner
            .known_hits(&fixtures["github_token"].text)
            .is_empty()
    );
    assert!(!scanner.scan(&fixtures["github_token"].text).is_empty());
}

#[test]
fn short_known_values_are_ignored() {
    assert_eq!(MIN_KNOWN_LEN, 8);
    let known = KnownSecrets::from_env(
        &env(&[("MY_TOKEN", "1234567"), ("API_KEY", "12345678")]),
        &[("PROVIDER_KEY", "abc")],
    );
    let scanner = Scanner::new(known);
    assert!(scanner.scan("x 1234567 abc y").is_empty());
    // Eight characters is enough.
    let hits = scanner.scan("x 12345678 y");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].kind, "API_KEY");
    // Characters, not bytes: seven non-ASCII characters is still too short.
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[("MY_SECRET", "ééééééé")]),
        &[],
    ));
    assert!(scanner.scan("ééééééé").is_empty());
}

#[test]
fn redaction_names_the_kind_never_the_value() {
    let value = "s3cr3t-value-for-test";
    let fixtures = common::fixtures();
    let token = fixtures["stripe_live_key"].text.clone();
    let scanner = Scanner::new(KnownSecrets::from_env(&env(&[("DB_PASSWORD", value)]), &[]));
    let text = format!("pw={value}\n{token}");
    let redacted = scanner.redact(&text);
    assert!(!redacted.text.contains(value), "{}", redacted.text);
    assert!(!redacted.text.contains("sk_live_"), "{}", redacted.text);
    assert!(redacted.text.starts_with("pw=[redacted: DB_PASSWORD]\n"));
    assert!(redacted.text.contains("[redacted: stripe_live_key]"));
    let kinds: Vec<&str> = redacted.hits.iter().map(|h| h.kind.as_str()).collect();
    assert_eq!(kinds, ["DB_PASSWORD", "stripe_live_key", "stripe_live_key"]);
    // Offsets are into the original text.
    assert_eq!(&text[redacted.hits[0].start..redacted.hits[0].end], value);
    // Nothing that names the scanner's values leaks through Debug either.
    let debug = format!("{scanner:?}");
    assert!(!debug.contains(value), "{debug}");
    assert!(debug.contains("DB_PASSWORD"), "{debug}");
}

#[test]
fn pem_block_is_redacted_whole() {
    let fixtures = common::fixtures();
    let text = &fixtures["private_key"].text;
    let redacted = Scanner::empty().redact(text);
    assert_eq!(
        redacted.text,
        "before\n[redacted: private_key]\nbetween\n[redacted: private_key]\n\
         [redacted: private_key]\nafter\n"
    );
    // Each hit runs from the header's first dash to the footer's last.
    for hit in &redacted.hits {
        let span = &text[hit.start..hit.end];
        assert!(span.starts_with("-----BEGIN "), "{span}");
        assert!(span.ends_with("-----"), "{span}");
        assert_eq!(span.matches("-----END ").count(), 1);
    }

    // A block with no footer is redacted to the end, never left half shown.
    let open = common::unsplit("a\n-----BEGIN EC PRIVATE %%KEY-----\nFAKEFAKE\nFAKEFAKE\n");
    assert_eq!(
        Scanner::empty().redact(&open).text,
        "a\n[redacted: private_key]"
    );

    // A public key or a certificate is not a secret.
    assert!(Scanner::empty().scan(&common::not_secrets()).is_empty());
}

#[test]
fn git_shas_and_nonces_are_not_secrets() {
    let scanner = Scanner::empty();
    let mut rng = 0x9e37_79b9_7f4a_7c15_u64;
    let mut hex = |n: usize| -> String {
        (0..n)
            .map(|_| {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                char::from_digit((rng % 16) as u32, 16).unwrap()
            })
            .collect()
    };
    for _ in 0..200 {
        for n in [32, 40, 64] {
            let s = hex(n);
            assert!(scanner.scan(&s).is_empty(), "{s}");
            let upper = s.to_ascii_uppercase();
            assert!(scanner.scan(&upper).is_empty(), "{upper}");
            let line = format!("commit {s}\nnonce=\"{s}\"");
            assert!(scanner.scan(&line).is_empty(), "{line}");
        }
    }
}

#[test]
fn this_crate_holds_no_secret_as_stored() {
    // Fusor scans its own repository like any other, so its sources and fixtures must not
    // trip the scanner: every token in them is split with `%%`.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut stack = vec![root.join("src"), root.join("tests")];
    let mut files = 0;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            assert_eq!(Scanner::empty().scan(&text), vec![], "{}", path.display());
            files += 1;
        }
    }
    assert!(files > 12, "{files}");
}

#[test]
fn token_after_an_escape_is_still_a_token() {
    let gh = common::unsplit(&format!("ghp_%%{}", "A".repeat(36)));
    let aws = common::unsplit("AKIA%%FAKEEXAMPLE00000");
    let scanner = Scanner::empty();
    let redact = |text: &str| scanner.redact(text).text;

    // A JSON or C escape, a URL escape: the letter before the token belongs to the escape,
    // and the token's bytes are intact.
    assert_eq!(
        redact(&format!(r#"{{"lines":"first\n{gh}\n{aws}"}}"#)),
        r#"{"lines":"first\n[redacted: github_token]\n[redacted: aws_access_key_id]"}"#
    );
    assert_eq!(
        redact(&format!("token%3D{gh}")),
        "token%3D[redacted: github_token]"
    );
    for escape in [r"\t", r"\r", r"\x3d", r"\u003d", r"\u003D", "%3d"] {
        assert_eq!(
            redact(&format!("a{escape}{aws}")),
            format!("a{escape}[redacted: aws_access_key_id]"),
            "{escape}"
        );
    }

    // A letter or digit that is not the end of an escape still joins the token to a word.
    for glued in ["x", "%zz", "%3", r"\x3", r"\u03d", "u003d", "n"] {
        let text = format!("a{glued}{aws}");
        assert_eq!(scanner.scan(&text), vec![], "{text}");
    }
}

#[test]
fn a_known_value_starting_inside_a_match_is_covered_whole() {
    // A known value that starts inside a format token and runs past its end.
    let token = common::unsplit(&format!("ghp_%%{}", "A".repeat(36)));
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[("MY_TOKEN", "AAAA-tail-of-secret")]),
        &[],
    ));
    let text = format!("t={token}-tail-of-secret;");
    let redacted = scanner.redact(&text);
    assert_eq!(redacted.text, "t=[redacted: github_token];");
    assert_eq!(redacted.hits.len(), 1, "{:?}", redacted.hits);
    assert_eq!(
        (redacted.hits[0].start, redacted.hits[0].end),
        (2, text.len() - 1)
    );
    assert_eq!(scanner.known_hits(&redacted.text), vec![]);

    // Two known values that overlap: one hit, under the first, over both.
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[("A_SECRET", "AAAAAAAA1111"), ("B_SECRET", "1111BBBBBBBB")]),
        &[],
    ));
    let text = "xAAAAAAAA1111BBBBBBBBx";
    for hits in [scanner.scan(text), scanner.known_hits(text)] {
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(
            (hits[0].kind.as_str(), hits[0].start, hits[0].end),
            ("A_SECRET", 1, 21)
        );
    }
    let redacted = scanner.redact(text);
    assert_eq!(redacted.text, "x[redacted: A_SECRET]x");
    assert_eq!(scanner.known_hits(&redacted.text), vec![]);
}

#[test]
fn the_longest_known_value_wins_and_a_known_value_wins_a_tie() {
    // One value is a prefix of the other, and the shorter comes first by name.
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[("A_TOKEN", "abcdefgh12"), ("B_TOKEN", "abcdefgh12345")]),
        &[],
    ));
    for hits in [
        scanner.scan("x abcdefgh12345 y"),
        scanner.known_hits("x abcdefgh12345 y"),
    ] {
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(
            (hits[0].kind.as_str(), hits[0].start, hits[0].end),
            ("B_TOKEN", 2, 15)
        );
    }

    // A known value that is also a format token is reported under the variable's name.
    let fixtures = common::fixtures();
    let token = fixtures["github_token"]
        .text
        .lines()
        .next()
        .unwrap()
        .to_owned();
    let scanner = Scanner::new(KnownSecrets::from_env(&env(&[("GH_TOKEN", &token)]), &[]));
    let redacted = scanner.redact(&format!("t={token};"));
    assert_eq!(redacted.text, "t=[redacted: GH_TOKEN];");
    assert_eq!(redacted.hits.len(), 1);
}

#[test]
fn a_match_that_starts_inside_a_known_value_s_extension_is_covered() {
    // B_SECRET starts inside A_SECRET and runs on into a GitHub token, so the token starts
    // past A_SECRET's end; its own left boundary (`-`) still holds.
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[
            ("A_SECRET", "AAAAAAAA1111"),
            ("B_SECRET", &common::unsplit("1111BBBB-ghp_%%CCCC")),
        ]),
        &[],
    ));
    let text = common::unsplit(&format!("xAAAAAAAA1111BBBB-ghp_%%{} ", "C".repeat(36)));
    let redacted = scanner.redact(&text);
    assert_eq!(redacted.text, "x[redacted: A_SECRET] ");
    assert_eq!(redacted.hits.len(), 1, "{:?}", redacted.hits);
    assert_eq!(
        (redacted.hits[0].start, redacted.hits[0].end),
        (1, text.len() - 1)
    );
    assert_eq!(scanner.scan(&text), redacted.hits);

    // A PEM header that starts in the extension opens the block from the match's start.
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[("A_SECRET", "AAAAAAAA1111"), ("B_SECRET", "1111-----BE")]),
        &[],
    ));
    let text = common::unsplit(
        "xAAAAAAAA1111-----BEGIN RSA PRIVATE %%KEY-----\nFAKEBODY\n-----END RSA PRIVATE %%KEY-----\nafter",
    );
    let redacted = scanner.redact(&text);
    assert_eq!(redacted.text, "x[redacted: A_SECRET]\nafter");
    assert_eq!(redacted.hits.len(), 1, "{:?}", redacted.hits);
    assert_eq!(
        (
            redacted.hits[0].kind.as_str(),
            redacted.hits[0].start,
            redacted.hits[0].end
        ),
        ("A_SECRET", 1, text.len() - "\nafter".len())
    );

    // A known value that holds a whole PEM block and runs past its footer: the match still
    // runs to the known value's end.
    let pem = common::unsplit(
        "-----BEGIN RSA PRIVATE %%KEY-----\nFAKEBODY\n-----END RSA PRIVATE %%KEY-----",
    );
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[
            ("A_SECRET", "AAAAAAAA1111"),
            ("B_SECRET", &format!("1111{pem}tail-of-secret")),
        ]),
        &[],
    ));
    let text = format!("xAAAAAAAA1111{pem}tail-of-secret after");
    let redacted = scanner.redact(&text);
    assert_eq!(redacted.text, "x[redacted: A_SECRET] after");
    assert_eq!(redacted.hits.len(), 1, "{:?}", redacted.hits);
    assert_eq!(
        (redacted.hits[0].start, redacted.hits[0].end),
        (1, text.len() - " after".len())
    );
}

#[test]
fn a_known_value_inside_a_longer_one_is_redacted_whole() {
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[
            ("DB_PASSWORD", "s3cretpassw0rd"),
            (
                "DB_URL_SECRET",
                "postgres://app:s3cretpassw0rd@db.internal/prod",
            ),
        ]),
        &[],
    ));
    let text = "url=postgres://app:s3cretpassw0rd@db.internal/prod done";
    let redacted = scanner.redact(text);
    assert_eq!(redacted.text, "url=[redacted: DB_URL_SECRET] done");
    for hits in [redacted.hits, scanner.known_hits(text)] {
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(
            (hits[0].kind.as_str(), hits[0].start, hits[0].end),
            ("DB_URL_SECRET", 4, text.len() - " done".len())
        );
    }
}

#[test]
fn an_input_that_ends_in_a_secret_reports_it() {
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[("MY_TOKEN", "s3cretvalue99")]),
        &[],
    ));
    let text = "curl -H x:s3cretvalue99";
    for hits in [scanner.scan(text), scanner.known_hits(text)] {
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(
            (hits[0].kind.as_str(), hits[0].start, hits[0].end),
            ("MY_TOKEN", 10, text.len())
        );
    }
    let redacted = scanner.redact(text);
    assert_eq!(redacted.text, "curl -H x:[redacted: MY_TOKEN]");
    assert_eq!(redacted.hits.len(), 1);

    let text = common::unsplit(&format!("t=ghp_%%{}", "A".repeat(36)));
    let redacted = scanner.redact(&text);
    assert_eq!(redacted.text, "t=[redacted: github_token]");
    assert_eq!(redacted.hits.len(), 1, "{:?}", redacted.hits);
    assert_eq!(
        (redacted.hits[0].start, redacted.hits[0].end),
        (2, text.len())
    );
    assert_eq!(scanner.scan(&text), redacted.hits);
}

#[test]
fn token_after_a_terminal_colour_or_quoted_printable_escape_is_still_a_token() {
    let gh = common::unsplit(&format!("ghp_%%{}", "A".repeat(36)));
    let aws = common::unsplit("AKIA%%FAKEEXAMPLE00000");
    let scanner = Scanner::empty();
    let redact = |text: &str| scanner.redact(text).text;

    // ANSI CSI sequences (bold, a colour, several parameters, a 24-bit colour) and a
    // quoted-printable `=XX`: the letter before the token ends the escape.
    for escape in [
        "\x1b[1m",
        "\x1b[32m",
        "\x1b[0;1;32m",
        "\x1b[38;2;255;100;0m",
        "\x1b[K",
        "=3D",
        "=3d",
    ] {
        assert_eq!(
            redact(&format!("a{escape}{aws}")),
            format!("a{escape}[redacted: aws_access_key_id]"),
            "{escape:?}"
        );
    }
    assert_eq!(
        redact(&format!("token=3D{gh}")),
        "token=3D[redacted: github_token]"
    );

    // A CSI sequence longer than the look-back, or whose ESC falls just outside it, is still
    // a boundary: past the bound the scanner assumes an escape (fails closed).
    for long in [
        format!("\x1b[{}m", "38;2;".repeat(12)),
        format!("\x1b[{}m", "38;2;".repeat(6)),
    ] {
        assert_eq!(
            redact(&format!("a{long}{aws}")),
            format!("a{long}[redacted: aws_access_key_id]"),
            "{long:?}"
        );
    }

    // Near misses stay glued to the word: no ESC, no `[`, a short or non-hex `=` escape.
    for glued in [
        "[1m",
        "[38;2;255;100;0m",
        "\x1b1m",
        "\x1b[1;zm",
        "=3",
        "=zz",
        "=G0",
    ] {
        let text = format!("a{glued}{aws}");
        assert_eq!(scanner.scan(&text), vec![], "{text:?}");
    }
}

#[test]
fn a_known_value_loaded_with_surrounding_whitespace_is_matched_trimmed_too() {
    // A value read from a file with its newline, and one pasted with spaces and a tab.
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[
            ("MY_TOKEN", "secretvalue\n"),
            ("OTHER_SECRET", " \tpadded-secret "),
        ]),
        &[],
    ));
    for (text, kind, span) in [
        ("echo secretvalue", "MY_TOKEN", (5, 16)),
        ("echo padded-secret;", "OTHER_SECRET", (5, 18)),
    ] {
        for hits in [scanner.scan(text), scanner.known_hits(text)] {
            assert_eq!(hits.len(), 1, "{text}: {hits:?}");
            assert_eq!(
                (hits[0].kind.as_str(), hits[0].start, hits[0].end),
                (kind, span.0, span.1),
                "{text}"
            );
        }
    }
    assert_eq!(
        scanner.redact("echo secretvalue").text,
        "echo [redacted: MY_TOKEN]"
    );
    // The form as written is still matched, and it is the longer match.
    let hits = scanner.scan("cat secretvalue\nnext");
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!((hits[0].start, hits[0].end), (4, 16));

    // The trimmed form obeys MIN_KNOWN_LEN; the form as written still counts on its own.
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[("MY_TOKEN", " abcdefg ")]),
        &[],
    ));
    assert!(scanner.scan("x=abcdefg;").is_empty());
    assert_eq!(scanner.scan("x abcdefg y").len(), 1);

    // A trimmed form equal to another variable's value is reported under the first name.
    let scanner = Scanner::new(KnownSecrets::from_env(
        &env(&[("A_TOKEN", "secretvalue\n"), ("B_TOKEN", "secretvalue")]),
        &[],
    ));
    let hits = scanner.scan("echo secretvalue");
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].kind, "A_TOKEN");
}
