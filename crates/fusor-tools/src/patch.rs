//! V4A diffs, the patch format of OpenAI's `apply_patch` tool.
//!
//! Built from OpenAI's public documentation of the tool
//! (https://developers.openai.com/api/docs/guides/tools-apply-patch, read 2026-11-16): a
//! `create_file` diff gives the whole file as `+` lines; an `update_file` diff is a list of
//! hunks. Each hunk starts with `@@`, optionally followed by an anchor line to find first
//! (several `@@` lines in a row narrow the search, such as a class and then a method), and
//! holds lines that start with ` ` (context), `-` (removed) or `+` (added). `*** End of
//! File` after a hunk pins it to the file's end. A hunk's context and removed lines must
//! appear in the file, in order, after the previous hunk; they match exactly, else
//! ignoring trailing whitespace, else ignoring surrounding whitespace.

/// One hunk of an update diff.
#[derive(Debug, Default)]
struct Hunk {
    /// Lines to find, in order, before the hunk's context.
    anchors: Vec<String>,
    /// The context and removed lines: what the file holds now.
    old: Vec<String>,
    /// For each line of `old`, whether it is context (kept) rather than removed.
    context: Vec<bool>,
    /// Each body line in order: `None` for a context line, `Some` for an added one, so
    /// a context line keeps the file's own text. Removed lines are left out.
    new: Vec<Option<String>>,
    /// Whether the hunk must match at the end of the file.
    eof: bool,
}

const EOF_MARKER: &str = "*** End of File";

/// The contents a `create_file` diff gives: every line starts with `+`.
pub fn create_contents(diff: &str) -> Result<String, String> {
    let mut out = String::new();
    for (n, line) in diff.lines().enumerate() {
        if line == EOF_MARKER {
            continue;
        }
        let Some(rest) = line.strip_prefix('+') else {
            return Err(format!(
                "line {} of a create_file diff does not start with `+`: {line:?}",
                n + 1
            ));
        };
        out.push_str(rest);
        out.push('\n');
    }
    Ok(out)
}

fn parse_update(diff: &str) -> Result<Vec<Hunk>, String> {
    let mut hunks: Vec<Hunk> = Vec::new();
    // Whether the last hunk has body lines yet, so a following `@@` starts a new one.
    let mut open = false;
    for (n, line) in diff.lines().enumerate() {
        if let Some(rest) = line.strip_prefix("@@") {
            if hunks.is_empty() || open {
                hunks.push(Hunk::default());
                open = false;
            }
            let anchor = rest.trim().trim_end_matches("@@").trim();
            if !anchor.is_empty() {
                hunks
                    .last_mut()
                    .expect("pushed above")
                    .anchors
                    .push(anchor.to_owned());
            }
            continue;
        }
        if line == EOF_MARKER {
            match hunks.last_mut() {
                Some(h) => h.eof = true,
                None => return Err(format!("line {}: `{EOF_MARKER}` before any hunk", n + 1)),
            }
            continue;
        }
        if hunks.is_empty() {
            hunks.push(Hunk::default());
        }
        let h = hunks.last_mut().expect("pushed above");
        open = true;
        match line.chars().next() {
            // A blank line is an empty context line whose leading space was dropped.
            None => {
                h.old.push(String::new());
                h.context.push(true);
                h.new.push(None);
            }
            Some(' ') => {
                h.old.push(line[1..].to_owned());
                h.context.push(true);
                h.new.push(None);
            }
            Some('-') => {
                h.old.push(line[1..].to_owned());
                h.context.push(false);
            }
            Some('+') => h.new.push(Some(line[1..].to_owned())),
            Some(_) => {
                return Err(format!(
                    "line {} of the diff does not start with ` `, `-`, `+` or `@@`: {line:?}",
                    n + 1
                ));
            }
        }
    }
    if hunks.is_empty() {
        return Err("the diff has no hunks".into());
    }
    Ok(hunks)
}

/// The first index at or after `from` where `want` appears as consecutive lines, trying
/// exact matches, then ignoring trailing whitespace, then surrounding whitespace.
fn find(lines: &[String], want: &[String], from: usize, eof: bool) -> Option<usize> {
    let levels: [fn(&str) -> &str; 3] = [|s| s, str::trim_end, str::trim];
    let last = lines.len().checked_sub(want.len())?;
    let starts: Vec<usize> = if eof {
        (last >= from).then_some(last).into_iter().collect()
    } else {
        (from..=last).collect()
    };
    levels.iter().find_map(|norm| {
        starts.iter().copied().find(|&i| {
            lines[i..i + want.len()]
                .iter()
                .zip(want)
                .all(|(a, b)| norm(a) == norm(b))
        })
    })
}

/// `text` with the `update_file` diff applied, or a message naming the first hunk that
/// does not match. Nothing is applied unless every hunk matches. Line endings stay as the
/// file has them.
pub fn apply_update(text: &str, diff: &str) -> Result<String, String> {
    let hunks = parse_update(diff)?;
    let crlf = text.contains("\r\n");
    let trailing = text.is_empty() || text.ends_with('\n');
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned())
        .collect();
    if trailing {
        lines.pop();
    }
    let mut cursor = 0;
    for (i, h) in hunks.iter().enumerate() {
        let n = i + 1;
        for anchor in &h.anchors {
            let at =
                find(&lines, std::slice::from_ref(anchor), cursor, false).ok_or_else(|| {
                    format!("hunk {n} did not match: its anchor `@@ {anchor}` is not in the file")
                })?;
            cursor = at + 1;
        }
        let at = if h.old.is_empty() {
            // A pure addition goes after its anchor, or at the end of the file.
            if h.anchors.is_empty() || h.eof {
                lines.len()
            } else {
                cursor
            }
        } else {
            find(&lines, &h.old, cursor, h.eof).ok_or_else(|| {
                format!(
                    "hunk {n} did not match: the lines starting {:?} are not in the file{}; \
                     read the file again and resend the patch",
                    h.old[0],
                    if cursor > 0 {
                        " after the previous hunk"
                    } else {
                        ""
                    }
                )
            })?
        };
        // Context lines come from the file, in order, skipping the removed ones.
        let mut kept = lines[at..at + h.old.len()]
            .iter()
            .zip(&h.context)
            .filter(|(_, keep)| **keep)
            .map(|(line, _)| line.clone());
        let new: Vec<String> = h
            .new
            .iter()
            .map(|l| match l {
                Some(added) => added.clone(),
                None => kept.next().unwrap_or_default(),
            })
            .collect();
        drop(kept);
        cursor = at + new.len();
        lines.splice(at..at + h.old.len(), new);
    }
    let sep = if crlf { "\r\n" } else { "\n" };
    let mut out = lines.join(sep);
    if trailing && !lines.is_empty() {
        out.push_str(sep);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_narrow_the_search_and_eof_pins_the_end() {
        let text = "a\nx\nb\nx\nc\nx\n";
        let out = apply_update(text, "@@ b\n-x\n+y\n").unwrap();
        assert_eq!(out, "a\nx\nb\ny\nc\nx\n");
        let out = apply_update(text, "@@\n-x\n+z\n*** End of File\n").unwrap();
        assert_eq!(out, "a\nx\nb\nx\nc\nz\n");
    }

    #[test]
    fn crlf_and_trailing_whitespace_are_kept_and_tolerated() {
        let out = apply_update("a  \r\nb\r\n", "@@\n a\n-b\n+c\n").unwrap();
        assert_eq!(out, "a  \r\nc\r\n");
    }

    #[test]
    fn a_pure_addition_appends() {
        assert_eq!(apply_update("a\n", "@@\n+b\n").unwrap(), "a\nb\n");
    }
}
