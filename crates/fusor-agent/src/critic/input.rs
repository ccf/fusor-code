//! Budget the serialized message, including JSON escapes and the exact envelope
//! overhead. Fit a deterministic prefix of the ordered evidence, charging the
//! resulting coverage report to the same budget.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

use fusor_protocol::critic::SentLines;
use fusor_protocol::{ContentBlock, Message, Role};
use fusor_secrets::Scanner;
use fusor_store::SessionStore;

use super::access::{Access, CommandEvidence};
use super::files::{File, Files, Line};
use super::{Context, Depth, Hidden, Prepared, Review, wrap};
use crate::{scanning, size};

fn message(text: String) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text,
            extra: Default::default(),
        }],
    }
}

// JSON cost of a string inside an already counted text block.
fn cost(text: &str) -> usize {
    text.as_bytes()
        .iter()
        .map(|b| match b {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 8 | 12 => 2,
            0..=31 => 6,
            _ => 1,
        })
        .sum()
}

fn prefix(text: &str, budget: usize) -> &str {
    let mut remaining = budget;
    for (at, c) in text.char_indices() {
        let Some(left) = remaining.checked_sub(cost(&text[at..at + c.len_utf8()])) else {
            return &text[..at];
        };
        remaining = left;
    }
    text
}

fn mention(goal: &str, name: &str) -> Option<usize> {
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '/' | '.');
    goal.match_indices(name).find_map(|(i, _)| {
        let after = &goal[i + name.len()..];
        let before = goal[..i].strip_suffix("./").unwrap_or(&goal[..i]);
        let end = after.strip_prefix('.').unwrap_or(after);
        (!before.chars().next_back().is_some_and(word) && !end.chars().next().is_some_and(word))
            .then_some(i)
    })
}

fn order(files: &mut [File], goal: &str) {
    let mut counts = BTreeMap::new();
    let basename = |f: &File| {
        Path::new(&f.path)
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned()
    };
    for f in files.iter() {
        *counts.entry(basename(f)).or_insert(0usize) += 1;
    }
    files.sort_by_cached_key(|f| {
        let name = basename(f);
        let pos = mention(goal, &f.path)
            .into_iter()
            .chain((counts[&name] == 1).then(|| mention(goal, &name)).flatten())
            .min()
            .unwrap_or(usize::MAX);
        (pos, f.bytes, f.path.clone())
    });
}

// Keep non-LF separators visible without letting a single cited line
// look like a new row or file header. Run only after whole-item scanning.
fn display_line(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\r' => output.push_str(r"\r"),
            '\x0b' => output.push_str(r"\x0b"),
            '\x0c' => output.push_str(r"\x0c"),
            '\u{85}' => output.push_str(r"\u0085"),
            '\u{2028}' => output.push_str(r"\u2028"),
            '\u{2029}' => output.push_str(r"\u2029"),
            _ => output.push(c),
        }
    }
    output
}

/// Scan the complete item first. A PEM block can span many lines and must
/// never leave its interior behind or move a subsequent citation.
fn numbered(scanner: &Scanner, hidden: &Hidden, path: String, original: &str) -> Option<File> {
    if original.trim().is_empty() || hidden.scrub(original) != original {
        return None;
    }
    let redacted = scanner.redact(original);
    if redacted
        .hits
        .iter()
        .any(|hit| original[hit.start..hit.end].contains('\n'))
        || redacted.text.lines().count() != original.lines().count()
    {
        return None;
    }
    let mut lines = Vec::new();
    for (i, line) in original.split_terminator('\n').enumerate() {
        let text = scanner.redact(line).text;
        if text.contains('\n') {
            return None;
        }
        lines.push(Line {
            old: None,
            new: Some(u32::try_from(i + 1).ok()?),
            text: display_line(&text),
        });
    }
    Some(File {
        path,
        bytes: redacted.text.len(),
        fact: String::new(),
        hunks: vec![lines],
    })
}

// When a command itself mentions a withheld path, preserve its program
// and outcome without exposing the arguments. This summary is not an
// original line and cannot be cited.
fn command_summary(scanner: &Scanner, hidden: &Hidden, command: &str) -> String {
    let program = command.split_whitespace().next().filter(|s| {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            && !fusor_git::secret::is_secret_name(Path::new(s))
            && scanner.scan(s).is_empty()
            && hidden.scrub(s) == *s
    });
    match program {
        Some(name) => format!("{name} [arguments withheld]\n"),
        None => "[command withheld]\n".into(),
    }
}

fn extra(
    review: &Review<'_>,
    context: Context<'_>,
    files: &Files,
    notes: &mut String,
    access: &Access<'_>,
) -> (Vec<File>, Vec<File>) {
    let hidden = &files.hidden;
    let (mut draft, mut commands) = (Vec::new(), Vec::new());
    if review.depth == Depth::Context {
        if !context.draft.trim().is_empty() {
            if let Some(item) = numbered(review.scanner, hidden, "/draft".into(), context.draft) {
                draft.push(item);
            } else {
                notes.push_str("Draft withheld.\n");
            }
        }
        let mut withheld = 0;
        for (i, c) in context.commands.iter().enumerate() {
            let path = format!("/commands/{}", i + 1);
            let evidence = if hidden.scrub(c.command) != c.command {
                CommandEvidence::SensitivePath
            } else {
                access.command(c, &files.excluded)
            };
            let show_output = matches!(evidence, CommandEvidence::WithOutput);
            let item = match evidence {
                CommandEvidence::WithOutput => numbered(
                    review.scanner,
                    hidden,
                    path,
                    &format!("{}\n{}", c.command, c.output),
                ),
                CommandEvidence::CommandOnly => numbered(review.scanner, hidden, path, c.command),
                CommandEvidence::SensitivePath => Some(File {
                    path,
                    bytes: 0,
                    fact: command_summary(review.scanner, hidden, c.command),
                    hunks: Vec::new(),
                }),
            };
            let Some(mut item) = item else {
                withheld += 1;
                continue;
            };
            // Status and omission notices are metadata. They cannot create
            // citable output lines or renumber a later command.
            let _ = writeln!(item.fact, "{}", c.status);
            if !show_output {
                withheld += 1;
                item.fact
                    .push_str("Output withheld: not a read-only command.\n");
            }
            commands.push(item);
        }
        if withheld > 0 {
            let _ = writeln!(notes, "{withheld} command results withheld.");
        }
    }
    (draft, commands)
}

fn header(file: &File) -> String {
    if file.path.starts_with('/') {
        format!("{}\n{}", file.path, file.fact)
    } else {
        format!("File {}\n{}", file.path, file.fact)
    }
}

fn row(line: &Line) -> String {
    format!("{} {}\n", line.new.or(line.old).unwrap(), line.text)
}

fn full_cost(files: &[File]) -> usize {
    files
        .iter()
        .map(|f| {
            cost(&header(f))
                + f.hunks
                    .iter()
                    .map(|h| cost("@@\n") + h.iter().map(|l| cost(&row(l))).sum::<usize>())
                    .sum::<usize>()
        })
        .sum()
}

#[derive(Default)]
struct Packed {
    body: String,
    sent: SentLines,
    missing: Vec<String>,
    partial: Vec<String>,
}

fn ranges<'a>(lines: impl Iterator<Item = &'a Line> + Clone) -> String {
    let mut ranges = String::new();
    for (side, old) in [("old", true), ("new", false)] {
        let mut numbers = lines
            .clone()
            .filter_map(|l| if old { l.old } else { l.new });
        if let Some(first) = numbers.next() {
            let last = numbers.last().unwrap_or(first);
            let _ = write!(ranges, " {side} {first}-{last}");
        }
    }
    ranges.trim_start().to_owned()
}

impl Packed {
    fn register(&mut self, path: &str, line: &Line) {
        let n = line.new.or(line.old).unwrap();
        if path == "/draft" {
            self.sent.draft_line(n);
        } else if let Some(command) = path.strip_prefix("/commands/").and_then(|s| s.parse().ok()) {
            self.sent.command_line(command, n);
        } else {
            self.sent.file_line(path, line.old, line.new);
        }
    }

    fn group(&mut self, items: &[File], mut left: usize) {
        for (index, item) in items.iter().enumerate() {
            let title = header(item);
            let Some(mut room) = left.checked_sub(cost(&title)) else {
                self.missing.push(item.path.clone());
                continue;
            };
            let mut part = String::new();
            let mut cut = false;
            let mut skipped = Vec::new();
            for (i, hunk) in item.hunks.iter().enumerate() {
                // Keep complete hunks where possible. Otherwise start with
                // a changed line so context alone never fills the window.
                let start =
                    if cost("@@\n") + hunk.iter().map(|l| cost(&row(l))).sum::<usize>() <= room {
                        0
                    } else {
                        hunk.iter()
                            .take_while(|l| l.old.is_some() && l.new.is_some())
                            .count()
                    };
                if start > 0 {
                    skipped.push(ranges(hunk[..start].iter()));
                }
                for (j, line) in hunk.iter().enumerate().skip(start) {
                    let mark = if j == start { "@@\n" } else { "" };
                    let rendered = row(line);
                    let needed = cost(mark) + cost(&rendered);
                    if needed <= room {
                        part.push_str(mark);
                        part.push_str(&rendered);
                        room -= needed;
                        self.register(&item.path, line);
                        continue;
                    }
                    cut = true;
                    let label = format!("{mark}{} ", line.new.or(line.old).unwrap());
                    let suffix = " [excerpt]\n";
                    let excerpt = if part.is_empty() {
                        prefix(&line.text, room.saturating_sub(cost(&label) + cost(suffix)))
                    } else {
                        ""
                    };
                    let clipped =
                        excerpt.chars().count() > usize::from(!item.path.starts_with('/'));
                    if clipped {
                        part.push_str(&label);
                        part.push_str(excerpt);
                        part.push_str(suffix);
                        self.register(&item.path, line);
                    }
                    if !part.is_empty() {
                        skipped.push(ranges(hunk[j..].iter()));
                        skipped.extend(item.hunks[i + 1..].iter().map(|h| ranges(h.iter())));
                        let kind = if clipped { "excerpt" } else { "cut" };
                        self.partial.push(format!(
                            "{} ({kind}, {})",
                            item.path,
                            skipped.join(", ")
                        ));
                    }
                    break;
                }
                if cut {
                    break;
                }
            }
            if part.is_empty() && !item.hunks.is_empty() {
                self.missing.push(item.path.clone());
                continue;
            }
            self.body.push_str(&title);
            self.body.push_str(&part);
            left -= cost(&title) + cost(&part);
            if cut {
                self.missing
                    .extend(items[index + 1..].iter().map(|f| f.path.clone()));
                return;
            }
            if !skipped.is_empty() {
                self.partial
                    .push(format!("{} ({})", item.path, skipped.join(", ")));
            }
        }
    }

    fn report(&self, room: usize) -> String {
        let mut notes = String::new();
        if self.partial.iter().map(|s| cost(s)).sum::<usize>() > room / 3 {
            let _ = writeln!(notes, "{} items fit only in part.", self.partial.len());
        } else {
            for range in &self.partial {
                let _ = writeln!(notes, "{range} did not fit in full.");
            }
        }
        if !self.missing.is_empty() {
            let names = self.missing.join(", ");
            if self.missing.len() > 8 || cost(&names) > room / 4 {
                let _ = writeln!(notes, "{} files or items did not fit.", self.missing.len());
            } else {
                let _ = writeln!(notes, "{names} did not fit.");
            }
        }
        notes
    }
}

pub(super) fn pack(
    review: &Review<'_>,
    window: Option<u64>,
    goal: &str,
    label: &str,
    mut files: Files,
    context: Context<'_>,
    access: &Access<'_>,
) -> Result<Prepared, &'static str> {
    let mut notes = String::new();
    let window = window.unwrap_or_else(|| {
        notes.push_str("Using an estimated 128,000-token window.\n");
        128_000
    });
    if files.copy_check_incomplete {
        notes.push_str("Copy check incomplete. Exact copies of ignored or excluded files cannot be ruled out.\n");
    }
    if files.withheld > 0 {
        let _ = writeln!(notes, "{} files or paths withheld.", files.withheld);
    }
    if files.oversize + files.capture > 0 {
        let _ = writeln!(
            notes,
            "{} capture omissions ({} over the file size limit).",
            files.capture + files.oversize,
            files.oversize
        );
    }
    if let Some(limit) = files.limit {
        let _ = writeln!(notes, "{}", limit.description());
    }
    let (draft, commands) = extra(review, context, &files, &mut notes, access);
    let mut out = Prepared {
        message: None,
        partial: files.withheld + files.capture + files.oversize > 0 || files.limit.is_some(),
        files: files.items.len(),
        missed: 0,
        notes,
        tokens: 0,
        window,
        model: review.model.clone(),
        depth: review.depth,
        context_percent: review.context_percent,
        instructions: super::encode_instructions(review.instructions)?,
        content_sha256: String::new(),
        evidence_sha256: String::new(),
        sent: SentLines::default(),
        hidden: files.hidden,
        scanner: review.scanner.clone(),
    };
    if files.items.is_empty() && draft.is_empty() && commands.is_empty() {
        out.notes.push_str("No safe evidence to review.");
        return Ok(out);
    }
    let goal = out.hidden.scrub(&review.scanner.redact(goal).text);
    order(&mut files.items, &goal);
    for file in &mut files.items {
        for line in file.hunks.iter_mut().flatten() {
            // Keep the diff sign out of the path-boundary check. In particular
            // a deletion can begin with the exact name of a withheld file.
            let (sign, text) = line.text.split_at(1);
            line.text = format!("{sign}{}", display_line(&out.hidden.scrub(text)));
        }
    }
    let limit = window.saturating_mul(u64::from(review.context_percent)) / 100;
    let instructions = size::prefix_len(review.instructions, &[]);
    let framed = message(wrap(review.nonces, "critic", "")?);
    let overhead = instructions
        + size::message_bytes(&[framed])
        + cost(&format!("Goal\n\n{label}\n"))
        + cost(&out.notes);
    let room = usize::try_from(limit.saturating_mul(3))
        .unwrap_or(usize::MAX)
        .saturating_sub(overhead);
    let need = [&files.items, &draft, &commands].map(|group| full_cost(group));
    let mut reserve = 0;
    while room > reserve {
        let available = room - reserve;
        let goal_limit = (available / 2).max(available.saturating_sub(need.iter().sum()));
        let shown = prefix(&goal, goal_limit);
        let space = available - cost(shown);
        // Reserve one quarter for context, split equally. Unused space
        // flows back to files and then to any unfinished context.
        let mut d = need[1].min(space / 8);
        let mut c = need[2].min(space / 8);
        let f = need[0].min(space - d - c);
        d = need[1].min(space - f - c);
        c = need[2].min(space - f - d);
        let mut packed = Packed::default();
        packed.group(&files.items, f);
        packed.group(&draft, d);
        packed.group(&commands, c);
        if packed.body.is_empty() {
            break;
        }
        let mut report = packed.report(room);
        if shown.len() != goal.len() {
            report.push_str("Goal excerpt.\n");
        }
        // A new cut can lengthen the report. Grow the reservation monotonically
        // until the actual ranges and every framing byte fit.
        if cost(&report) > reserve {
            reserve = cost(&report);
            continue;
        }
        out.partial |= !report.is_empty();
        out.missed = packed.missing.len();
        out.notes.push_str(&report);
        let body = format!("Goal\n{shown}\n{label}\n{}{}", packed.body, out.notes);
        let msg = message(wrap(review.nonces, "critic", &body)?);
        let messages = std::slice::from_ref(&msg);
        scanning::scan_input(
            review.scanner,
            &review.model.model,
            review.instructions,
            messages,
            &[],
        )
        .map_err(|_| "sensitive critic input")?;
        out.tokens = size::tokens(instructions + size::message_bytes(messages));
        if out.tokens > limit {
            return Err("critic input exceeds its window share");
        }
        // A fresh nonce must not change either comparison. Include goal
        // and coverage in the delivery check but not in proof of a fix.
        out.content_sha256 = SessionStore::content_digest(body.as_bytes());
        out.evidence_sha256 = SessionStore::content_digest(packed.body.as_bytes());
        out.message = Some(msg);
        out.sent = packed.sent;
        return Ok(out);
    }
    out.notes
        .push_str("No safe evidence fits the input budget.");
    Ok(out)
}
