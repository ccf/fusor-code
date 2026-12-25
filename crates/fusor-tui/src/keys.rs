//! Private keys with no footer, for display. The scanner hides everything after
//! such a header, which can be a line of code that only names it.

use fusor_secrets::{Hit, Scanner};

const KEY: &str = "private_key";

/// The scanner's hits in a complete text. A key with no footer ends at the first
/// line that cannot be key text. What follows is scanned as its own text, and
/// anything in it that looks like more of a key is hidden too.
pub fn scan(scanner: &Scanner, source: &str) -> Vec<Hit> {
    let mut hits = scanner.scan(source);
    let last = |hits: &[Hit], len| {
        let key = hits.last().filter(|h| h.kind == KEY && h.end == len)?;
        Some(key.start)
    };
    // Only a key with no footer would run on over more text.
    let Some(start) = last(&hits, source.len())
        .filter(|_| last(&scanner.scan(&format!("{source}\n")), source.len() + 1).is_some())
    else {
        return hits;
    };
    let mut from = 0;
    while let Some(key) = hits
        .last_mut()
        .filter(|h| h.kind == KEY && h.end == source.len() && h.start >= from)
    {
        from = key.start + key_len(&source[key.start..]);
        key.end = from;
        hits.extend(scanner.scan(&source[from..]).into_iter().map(|h| Hit {
            start: from + h.start,
            end: from + h.end,
            ..h
        }));
    }
    // A known value can begin inside the key and run past its last line.
    hits.extend(scanner.known_hits(source));
    let runs = source[start..].split(|c| !base64(c));
    hits.extend(runs.filter(|run| key_material(run)).map(|run| {
        let range = source.substr_range(run).expect("run from this source");
        Hit {
            kind: KEY.to_owned(),
            start: range.start,
            end: range.end,
        }
    }));
    hits.sort_by_key(|h| h.start);
    hits.dedup_by(|next, hit| {
        let inside = next.start < hit.end;
        if inside {
            hit.end = hit.end.max(next.end);
        }
        inside
    });
    hits
}

pub fn redact(scanner: &Scanner, source: &str) -> String {
    let mut out = String::new();
    let mut pos = 0;
    for hit in scan(scanner, source) {
        out.push_str(&source[pos..hit.start]);
        out.push_str(&format!("[redacted: {}]", hit.kind));
        pos = hit.end;
    }
    out + &source[pos..]
}

fn base64(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=')
}

fn key_material(run: &str) -> bool {
    run.len() >= 32
        && run.contains(|c: char| c.is_ascii_uppercase())
        && run.contains(|c: char| c.is_ascii_lowercase())
        && run.contains(|c: char| c.is_ascii_digit())
}

/// The length of the header that `text` holds and the key text directly below it.
fn key_len(text: &str) -> usize {
    let mut len = 0;
    let mut open = false;
    for line in text.split_inclusive('\n') {
        if open && !key_text(line) {
            break;
        }
        open |= line.contains("-----BEGIN ");
        len += line.len();
    }
    text[..len].trim_end().len()
}

/// Whether a line after a key's header could belong to the key, also when
/// quoted, commented, numbered or part of a patch. It errs towards yes.
fn key_text(line: &str) -> bool {
    if line.contains("```") || line.contains("~~~") {
        return false;
    }
    // Escaped line breaks can put the start of a footer on the same line.
    let line = line.split("-----END").next().unwrap_or_default();
    // Nearly all of a key is in long runs, whatever is written around them.
    if line.split(|c| !base64(c)).any(|run| run.len() >= 24) {
        return true;
    }
    let body = line
        .trim_start_matches(|c: char| c.is_ascii_digit() || !c.is_alphanumeric())
        .trim_end_matches(|c: char| !c.is_alphanumeric());
    if body.is_empty() {
        // A blank line or only its prefix. A closing bracket ends the code
        // that held the header.
        return !line.contains([')', ']', '}']);
    }
    let armour = body.split_once(": ").is_some_and(|(name, _)| {
        let name = name.rsplit(['"', '\'']).next().unwrap_or_default();
        name.starts_with(|c: char| c.is_ascii_uppercase())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    });
    armour
        || body
            .chars()
            .all(|c| base64(c) || matches!(c, '\\' | '%' | '-' | '"' | '\'' | '`'))
}

#[cfg(test)]
pub(crate) mod tests {
    /// A made-up key without its footer. The header is split, so this file holds none.
    pub fn key() -> Vec<String> {
        let body = "Qk3x".repeat(16);
        [
            &format!("-----BEGIN {}-----", "PRIVATE KEY"),
            "Proc-Type: 4,ENCRYPTED",
            "DEK-Info: AES-256-CBC,00FF",
            "",
            &body,
            &body,
            "c2hvcnQ=",
        ]
        .map(str::to_owned)
        .into()
    }

    type Wrap = fn(&str) -> String;

    /// The ways source code, comments and patches write a key's lines.
    pub const STYLES: [(&str, Wrap); 12] = [
        ("plain", |l| l.to_owned()),
        ("CRLF", |l| format!("{l}\r")),
        ("indented", |l| format!("    {l}")),
        ("tabs", |l| format!("\t\t{l}")),
        ("joined", |l| format!("  \"{l}\\n\" +")),
        ("listed", |l| format!("  '{l}',")),
        ("bytes", |l| format!("  b\"{l}\\n\"")),
        ("comment", |l| format!("// {l}")),
        ("script comment", |l| format!("# {l}")),
        ("block comment", |l| format!(" * {l}")),
        ("patch", |l| format!("+{l}")),
        ("numbered", |l| format!("  12\t{l}")),
    ];

    /// Keys with a line that is not key text, or a last line in an unusual form.
    /// Only a footer hides that short last line.
    pub fn broken() -> Vec<String> {
        let key = key();
        let (header, body) = (&key[0], &key[4]);
        let mut all = vec![
            format!("{header}\n{body}\n... (24 more lines) ...\n{body}\nc2hvcnQ=\n"),
            format!("{header}\n# The rest of this is in the vault.\n{body}\n{body}\n"),
            format!(
                "sb.append(\"{header}\");\nsb.append(\"\\n\");\nsb.append(\"{body}\\n\");\nsb.append(\"{body}\\n\");\n"
            ),
        ];
        for last in [
            r#""c2hvcnQ=" + "\n" +"#,
            r#"key += "c2hvcnQ=\n""#,
            r#"sb.append("c2hvcnQ=\n");"#,
            r#"echo "c2hvcnQ=" >> key.pem"#,
        ] {
            all.push(format!("{header}\n{body}\n{last}\n"));
        }
        all
    }
}
