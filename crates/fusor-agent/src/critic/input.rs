//! Budget the serialized message, including JSON escapes and the exact envelope
//! overhead. Fit a deterministic prefix of the ordered evidence, charging the
//! resulting coverage report to the same budget.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write;
use std::path::Path;

use fusor_protocol::critic::SentLines;
use fusor_protocol::{ContentBlock, Message, Role};
use fusor_secrets::Scanner;
use fusor_store::SessionStore;

use super::access::Access;
use super::files::{File, Files, Line};
use super::{CommandStatus, Context, Depth, Gaps, Hidden, Prepared, Review, wrap};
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
fn numbered(scanner: &Scanner, path: String, original: &str) -> Option<File> {
    if original.trim().is_empty() {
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
    // Text blocks in an answer are separated by LF for the lead's
    // numbering. A boundary must not split a secret into visible pieces.
    if path == "/draft" && redacted.text.contains('\n') {
        let joined = redacted.text.replace('\n', "");
        if !scanner.scan(&joined).is_empty() {
            return None;
        }
    }
    let mut lines = Vec::new();
    for (i, text) in redacted.text.split_terminator('\n').enumerate() {
        lines.push(Line {
            old: None,
            new: Some(u32::try_from(i + 1).ok()?),
            text: display_line(text),
        });
    }
    Some(File {
        bytes: redacted.text.len(),
        hunks: vec![lines],
        ..File::new(path)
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
) -> (Vec<File>, Vec<File>, bool) {
    let hidden = &files.hidden;
    let (mut draft, mut commands) = (Vec::new(), Vec::new());
    let mut partial = false;
    if review.depth == Depth::Diff {
        return (draft, commands, partial);
    }
    if !context.draft.trim().is_empty() {
        if let Some(mut item) = numbered(review.scanner, "/draft".into(), context.draft) {
            if scrub(hidden, &mut item.hunks[0]) {
                item.note_withheld(notes);
            }
            draft.push(item);
        } else {
            partial = true;
            notes.push_str("Draft withheld.\n");
        }
    }
    let mut withheld = 0;
    for (i, c) in context.commands.iter().enumerate() {
        let path = format!("/commands/{}", i + 1);
        let count = c.command.split('\n').count();
        let mut changed = false;
        let mut read = |text: &str| {
            let mut item = numbered(review.scanner, path.clone(), text)?;
            let rows = &mut item.hunks[0];
            let end = count.min(rows.len());
            changed = access.hide_names(c, files, &mut rows[..end])?;
            Some(item)
        };
        // Scan the command and result together before any cuts. If the
        // output cannot be numbered safely, keep the command and status.
        let complete = access
            .shows_output(c, files)
            .then(|| read(&format!("{}\n{}", c.command, c.output)))
            .flatten();
        let mut item = if let Some(mut item) = complete {
            let mut output = item.hunks[0].split_off(count);
            if let Some(run) = c.invocation.filter(|run| run.output_cut()) {
                partial = true;
                let _ = writeln!(notes, "{path} output was cut by the tool.");
                if let Some(n) = run.cut_after() {
                    // The tool pointer occupies one row in the lead's
                    // excerpt. It is neither output nor a citation.
                    let gap = count + n as usize + 1;
                    output.retain(|l| l.new.map(|i| i as usize) != Some(gap));
                }
            }
            changed |= scrub(hidden, &mut output);
            if !output.is_empty() {
                item.hunks.push(output);
            }
            item
        } else {
            withheld += 1;
            let mut item = read(c.command).unwrap_or_else(|| File {
                fact: command_summary(review.scanner, hidden, c.command),
                ..File::new(path.clone())
            });
            item.fact.push_str("Output withheld.\n");
            item
        };
        if changed {
            item.note_withheld(notes);
        }
        let _ = writeln!(item.fact, "{}", c.status);
        if c.invocation.is_some_and(|run| run.predates_edits()) {
            item.fact.push_str("This result predates later edits.\n");
        }
        commands.push(item);
    }
    if withheld > 0 {
        let noun = if withheld == 1 { "result" } else { "results" };
        let _ = writeln!(notes, "{withheld} command {noun} withheld.");
    }
    (draft, commands, partial)
}

impl File {
    fn new(path: String) -> Self {
        Self {
            path,
            bytes: 0,
            version: None,
            fact: String::new(),
            hunks: Vec::new(),
            gaps: Vec::new(),
        }
    }

    fn note_withheld(&self, notes: &mut String) {
        let _ = writeln!(notes, "Some text in {} was withheld.", self.path);
    }
}

/// Replace names on their own lines, so that every line keeps its number.
fn scrub(hidden: &Hidden, lines: &mut [Line]) -> bool {
    let mut changed = false;
    for line in lines {
        let clean = hidden.scrub(&line.text);
        changed |= clean != line.text;
        line.text = clean;
    }
    changed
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

fn hunk_cost(lines: &[Line]) -> usize {
    cost("@@\n") + lines.iter().map(|line| cost(&row(line))).sum::<usize>()
}

fn full_cost(files: &[File]) -> usize {
    files
        .iter()
        .map(|f| cost(&header(f)) + f.hunks.iter().map(|h| hunk_cost(h)).sum::<usize>())
        .sum()
}

#[derive(Default)]
struct Packed {
    body: String,
    sent: SentLines,
    // The two sides of a diff number their lines separately.
    removed: BTreeSet<(String, u32)>,
    current: BTreeSet<(String, u32)>,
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
            let side = match line.new {
                Some(_) => &mut self.current,
                None => &mut self.removed,
            };
            side.insert((path.to_owned(), n));
        }
    }

    fn omitted_context(&mut self, path: &str, first: u32, last: u32) {
        if first <= last {
            self.partial
                .push(format!("{path} (surrounding new {first}-{last})"));
        }
    }

    // Once the diff, draft and commands fit, take one more row from each
    // hunk edge in turn. Neighbouring hunks share a double-ended iterator
    // over their gap, so the expansions meet without duplicating a line.
    fn expand(&mut self, files: &[File], mut spare: usize) {
        struct Expansion<'a> {
            path: &'a str,
            numbers: std::ops::RangeInclusive<u32>,
            rows: std::str::SplitInclusive<'a, char>,
            prefix: String,
            suffix: Vec<String>,
        }
        let mut gaps = Vec::new();
        let mut edges = VecDeque::new();
        for file in files {
            for (index, gap) in file.gaps.iter().enumerate() {
                if index > 0 {
                    edges.push_back((gaps.len(), false));
                }
                if index < file.hunks.len() {
                    edges.push_back((gaps.len(), true));
                }
                gaps.push(Expansion {
                    path: &file.path,
                    numbers: gap.first..=gap.last,
                    rows: gap.text.split_inclusive('\n'),
                    prefix: String::new(),
                    suffix: Vec::new(),
                });
            }
        }
        while let Some((i, reverse)) = edges.pop_front() {
            let gap = &mut gaps[i];
            if gap.numbers.is_empty() {
                continue;
            }
            let (number, raw) = if reverse {
                (*gap.numbers.end(), gap.rows.clone().next_back())
            } else {
                (*gap.numbers.start(), gap.rows.clone().next())
            };
            let Some(raw) = raw else { continue };
            let text = raw.strip_suffix('\n').unwrap_or(raw);
            let line = format!("{number}  {}\n", display_line(text));
            let Some(left) = spare.checked_sub(cost(&line)) else {
                continue;
            };
            spare = left;
            self.sent.file_line(gap.path, None, Some(number));
            self.current.insert((gap.path.to_owned(), number));
            if reverse {
                gap.rows.next_back();
                gap.numbers.next_back();
                gap.suffix.push(line);
            } else {
                gap.rows.next();
                gap.numbers.next();
                gap.prefix.push_str(&line);
            }
            edges.push_back((i, reverse));
        }

        let mut selected = gaps.into_iter();
        for file in files {
            if file.gaps.is_empty() {
                self.group(std::slice::from_ref(file), usize::MAX);
                continue;
            }
            self.body.push_str(&header(file));
            self.body.push_str("@@\n");
            for (index, gap) in selected.by_ref().take(file.gaps.len()).enumerate() {
                self.body.push_str(&gap.prefix);
                if !gap.numbers.is_empty() {
                    self.omitted_context(&file.path, *gap.numbers.start(), *gap.numbers.end());
                    if index > 0 && index < file.hunks.len() {
                        self.body.push_str("@@\n");
                    }
                }
                for row in gap.suffix.into_iter().rev() {
                    self.body.push_str(&row);
                }
                if let Some(hunk) = file.hunks.get(index) {
                    for line in hunk {
                        self.body.push_str(&row(line));
                        self.register(&file.path, line);
                    }
                }
            }
        }
    }

    // Keep each command beside its result, but charge all the command
    // lines and outcomes first. No large stdout can displace a later check.
    fn commands(&mut self, commands: &[File], mut left: usize) {
        let minimum = |c: &File| cost(&header(c)) + c.hunks.first().map_or(0, |h| hunk_cost(h));
        let mut reserved: usize = commands.iter().map(minimum).sum();
        for (i, command) in commands.iter().enumerate() {
            let required = minimum(command);
            // If the command lines alone overflow, give each remaining
            // command a share. Reuse space that shorter commands won't need.
            let room = if reserved > left {
                required.min(
                    (left / (commands.len() - i)).max(left.saturating_sub(reserved - required)),
                )
            } else {
                left - (reserved - required)
            };
            reserved -= required;
            let before = self.body.len();
            self.group(std::slice::from_ref(command), room);
            left -= cost(&self.body[before..]);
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
                let start = if hunk_cost(hunk) <= room {
                    0
                } else {
                    hunk.iter()
                        .take_while(|l| l.old.is_some() && l.text.starts_with(' '))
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
                    let excerpt = if part.is_empty() || (item.path.starts_with('/') && j == start) {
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
            for gap in &item.gaps {
                self.omitted_context(&item.path, gap.first, gap.last);
            }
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

// Compare complete evidence before ordering or cuts. A fresh invocation or a
// changed ability to show output is not a fix.
fn context_digests(
    files: &[File],
    context: Context<'_>,
    scanner: &Scanner,
) -> (String, BTreeSet<String>) {
    let mut checks = BTreeMap::<String, BTreeSet<String>>::new();
    for cmd in context.commands {
        if matches!(cmd.status, CommandStatus::Gate(_)) {
            continue;
        }
        let statuses = checks.entry(scanner.redact(cmd.command).text).or_default();
        statuses.insert(cmd.status.to_string());
    }
    // A successful inspection alone is not new work. Retain a pass when
    // this same check also failed, independent of the order of the calls.
    checks.retain(|command, statuses| {
        !(statuses.len() == 1
            && statuses.contains("exit 0")
            && fusor_policy::split_commands(command).is_ok_and(|commands| {
                commands.iter().all(|simple| {
                    fusor_policy::is_read_only(simple) || super::reader::inputs(simple).is_some()
                })
            }))
    });
    let capture: BTreeMap<_, _> = files
        .iter()
        .map(|file| (&file.path, &file.version))
        .collect();
    let checks = checks
        .iter()
        .flat_map(|(command, statuses)| statuses.iter().map(move |s| digest(&(command, s))))
        .collect();
    (
        digest(&(capture, scanner.redact(context.draft).text)),
        checks,
    )
}

fn digest(value: &impl serde::Serialize) -> String {
    SessionStore::content_digest(&serde_json::to_vec(value).expect("strings serialize"))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pack(
    review: &Review<'_>,
    window: Option<u64>,
    goal: &str,
    label: &str,
    mut files: Files,
    context: Context<'_>,
    gaps: Gaps,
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
    let (draft, commands, mut partial) = extra(review, context, &files, &mut notes, access);
    if review.depth == Depth::Context {
        if gaps.before_resume {
            notes.push_str("Commands run before this resume are not included.\n");
        }
        if gaps.unmatched {
            notes.push_str(
                "Some commands could not be matched to this task and are not included.\n",
            );
        }
        if gaps.critic_off {
            notes.push_str("Commands run while the critic was off are not included.\n");
        }
        partial |= gaps.before_resume || gaps.unmatched || gaps.critic_off;
    }
    let mut out = Prepared {
        message: None,
        partial: partial
            || files.withheld + files.capture + files.oversize > 0
            || files.limit.is_some(),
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
        checks: BTreeSet::new(),
        checks_missing: gaps.before_resume,
        sent: SentLines::default(),
        ambiguous: BTreeSet::new(),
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
        for gap in &mut file.gaps {
            gap.text = gap
                .text
                .split_inclusive('\n')
                .map(|row| out.hidden.scrub(row))
                .collect();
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
        if let Some(spare) = space.checked_sub(need.iter().sum()) {
            packed.expand(&files.items, spare);
        } else {
            packed.group(&files.items, f);
        }
        out.missed = packed.missing.len();
        packed.group(&draft, d);
        packed.commands(&commands, c);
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
        // A fresh nonce must not change either comparison. Include the goal
        // in the delivery check but not in proof of a fix. A context review
        // compares what each round recorded, because a resume has no output.
        match review.depth {
            Depth::Context => {
                let gates: Vec<_> = (context.commands.iter())
                    .filter(|c| matches!(c.status, CommandStatus::Gate(_)))
                    .map(|c| (c.command, c.status))
                    .collect();
                out.content_sha256 = digest(&(&goal, label, gates));
                (out.evidence_sha256, out.checks) =
                    context_digests(&files.items, context, review.scanner);
            }
            Depth::Diff => {
                out.content_sha256 = SessionStore::content_digest(body.as_bytes());
                out.evidence_sha256 = SessionStore::content_digest(packed.body.as_bytes());
            }
        }
        out.message = Some(msg);
        out.sent = packed.sent;
        out.ambiguous = &packed.removed & &packed.current;
        return Ok(out);
    }
    out.notes
        .push_str("No safe evidence fits the input budget.");
    Ok(out)
}
