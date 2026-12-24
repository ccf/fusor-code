//! Expand plain text once, reading placeholders only from the original skill body.

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;

use fusor_config::MAX_INSTRUCTION_CHARS;

/// Split only for positional or named references. Quotes group words, including an
/// empty word. Nothing is evaluated and the raw argument string stays available.
fn words(arguments: &str) -> Result<Vec<String>, &'static str> {
    let mut result = Vec::new();
    let mut chars = arguments.chars();
    let mut quote = None;
    let mut word = None::<String>;
    while let Some(ch) = chars.next() {
        if quote.is_none() && ch.is_whitespace() {
            if let Some(w) = word.take() {
                result.push(w);
            }
            continue;
        }
        let w = word.get_or_insert_default();
        match ch {
            '\'' | '"' if quote.is_none() => quote = Some(ch),
            c if quote == Some(c) => quote = None,
            '\\' if quote != Some('\'') => {
                let next = chars
                    .next()
                    .ok_or("trailing backslash in skill arguments")?;
                if quote == Some('"') && !matches!(next, '\\' | '"' | '$' | '`') {
                    w.push('\\');
                }
                w.push(next);
            }
            _ => w.push(ch),
        }
    }
    if quote.is_some() {
        return Err("unclosed quote in skill arguments");
    }
    result.extend(word);
    Ok(result)
}

/// A shell command of a body.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Command {
    /// As the file has it, which is what an approval covers.
    pub written: String,
    /// With every value in place, quoted.
    pub run: String,
    /// References as written, in first-use order, for the project approval.
    pub placeholders: Vec<String>,
    /// For a policy check only. Never executed, trusted or sent to the model.
    pub alternate: Option<String>,
}

/// An expanded body in order. Nothing in it is read for placeholders again.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    Text(String),
    Command(Command),
}

enum Part<'a> {
    Text(&'a str),
    Command(&'a str),
}

/// The commands of one line, as ranges between their backticks.
fn inline(line: &str) -> Result<Vec<Range<usize>>, &'static str> {
    let mut found = Vec::new();
    // A matching run closes inline code even when the last word is "!".
    let mut opening = None;
    let mut pos = 0;
    while let Some(offset) = line[pos..].find('`') {
        let start = pos + offset;
        let before = &line[..start];
        let width = line[start..].bytes().take_while(|&b| b == b'`').count();
        pos = start + width;
        if opening == Some(width) {
            opening = None;
        } else if before
            .strip_suffix('!')
            .is_some_and(|s| s.is_empty() || s.ends_with(char::is_whitespace))
        {
            if width != 1 {
                return Err("a shell substitution needs one backtick on each side");
            }
            let end = line[pos..]
                .find('`')
                .ok_or("a shell substitution has no closing backtick on its line")?;
            found.push(pos..pos + end);
            pos += end + 1;
        } else if opening.is_none() {
            let slashes = before.bytes().rev().take_while(|&b| b == b'\\').count();
            if slashes.is_multiple_of(2) {
                opening = Some(width);
            }
        }
    }
    Ok(found)
}

/// Split a body at its shell substitutions, !`command` and blocks that open with ```!.
fn parts(template: &str) -> Result<Vec<Part<'_>>, &'static str> {
    let mut parts = Vec::new();
    let (mut text, mut at) = (0, 0);
    let mut lines = template.split_inclusive('\n');
    while let Some(line) = lines.next() {
        let start = at;
        at += line.len();
        if line.trim() == "```!" {
            parts.push(Part::Text(&template[text..start]));
            let body = at;
            let end = loop {
                let line = lines.next().ok_or("a shell block has no closing fence")?;
                let start = at;
                at += line.len();
                if line.trim() == "```" {
                    break start;
                }
            };
            parts.push(Part::Command(&template[body..end]));
            // The line break after the block stays.
            text = at - usize::from(template[..at].ends_with('\n'));
            continue;
        }
        for command in inline(line)? {
            parts.push(Part::Text(&template[text..start + command.start - 2]));
            text = start + command.end + 1;
            parts.push(Part::Command(&template[start + command.start..text - 1]));
        }
    }
    parts.push(Part::Text(&template[text..]));
    let blank = |p: &Part| matches!(p, Part::Command(c) if c.trim().is_empty());
    if parts.iter().any(blank) {
        return Err("a shell substitution has no command");
    }
    Ok(parts)
}

/// What a placeholder stands for.
enum Value<'a> {
    Literal(&'a str),
    One(&'a str),
    /// The whole argument text.
    Arguments,
    /// A name without an argument.
    Missing,
}

struct Values<'a> {
    arguments: &'a str,
    positions: BTreeMap<&'a str, usize>,
    split: OnceCell<Result<Vec<String>, &'static str>>,
    dir: &'a Path,
    session: &'a str,
    root: &'a Path,
}

impl Values<'_> {
    fn words(&self) -> Result<&[String], &'static str> {
        let split = self.split.get_or_init(|| words(self.arguments));
        split.as_deref().map_err(|e| *e)
    }

    /// Pass on the text of `template` and its values in order. Returns whether an
    /// argument was used.
    fn fill(
        &self,
        template: &str,
        mut placeholder: impl FnMut(&str),
        mut put: impl FnMut(Value<'_>) -> Result<(), String>,
    ) -> Result<bool, String> {
        let mut used = false;
        let mut rest = template;
        while let Some((literal, key)) = rest.split_once('$') {
            let digits = key.bytes().take_while(u8::is_ascii_digit).count();
            let len = if digits > 0 {
                digits
            } else {
                key.bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                    .count()
            };
            let (name, tail) = key.split_at(len);
            let slashes = literal.bytes().rev().take_while(|&b| b == b'\\').count();
            let argument = digits > 0 || name == "ARGUMENTS" || self.positions.contains_key(name);
            if slashes % 2 == 1 && argument {
                put(Value::Literal(&literal[..literal.len() - 1]))?;
                put(Value::Literal("$"))?;
                rest = key;
                continue;
            }
            put(Value::Literal(literal))?;
            if let Some(tail) = key.strip_prefix("{CLAUDE_SKILL_DIR}") {
                let dir = self.dir.to_str().ok_or("skill directory is not UTF-8")?;
                put(Value::One(dir))?;
                rest = tail;
            } else if let Some(tail) = key.strip_prefix("{CLAUDE_SESSION_ID}") {
                put(Value::One(self.session))?;
                rest = tail;
            } else if let Some(tail) = key.strip_prefix("{CLAUDE_PROJECT_DIR}") {
                let root = self.root.to_str().ok_or("project directory is not UTF-8")?;
                put(Value::One(root))?;
                rest = tail;
            } else {
                let invalid = "invalid skill argument index";
                rest = tail;
                let (index, named) = if let Some(bracketed) = key.strip_prefix("ARGUMENTS[") {
                    let (number, tail) = bracketed.split_once(']').ok_or(invalid)?;
                    rest = tail;
                    (number.parse().map_err(|_| invalid)?, false)
                } else if digits > 0 {
                    (name.parse().map_err(|_| invalid)?, false)
                } else {
                    if name == "ARGUMENTS" {
                        placeholder(name);
                        put(Value::Arguments)?;
                        used = true;
                        continue;
                    }
                    let Some(&index) = self.positions.get(name) else {
                        put(Value::Literal("$"))?;
                        put(Value::Literal(name))?;
                        continue;
                    };
                    (index, true)
                };
                let values: &[String] = self.words()?;
                if let Some(value) = values.get(index) {
                    put(Value::One(value))?;
                } else if named {
                    put(Value::Missing)?;
                } else {
                    // A missing position stays literal. Missing names receive empty text.
                    // A later invocation can supply it under the same approval.
                    placeholder(&key[..key.len() - rest.len()]);
                    put(Value::Literal("$"))?;
                    rest = key;
                    continue;
                }
                used = true;
            }
            placeholder(&key[..key.len() - rest.len()]);
        }
        put(Value::Literal(rest))?;
        Ok(used)
    }

    /// Put quoted values into a command. Each is one literal word, and the argument text
    /// is a literal word for each of its words. Nothing is evaluated here.
    fn command(&self, written: &str) -> Result<(Command, bool), String> {
        let (mut run, mut probe) = (String::new(), String::new());
        let mut alternate = String::new();
        let mut count = 0;
        let mut lists = Vec::new();
        let mut placeholders = Vec::new();
        let mut occurrences = 0;
        let mut seen = std::collections::BTreeSet::new();
        let mut remember = |key: &str| {
            occurrences += 1;
            if seen.insert(key.to_owned()) {
                placeholders.push(format!("${key}"));
            }
        };
        let used = self.fill(written, &mut remember, |value| {
            match value {
                Value::Literal(text) => {
                    run.push_str(text);
                    probe.push_str(text);
                    alternate.push_str(text);
                    return Ok(());
                }
                Value::One(word) => {
                    run.push_str(&quoted(word));
                    alternate.push_str(other(word));
                }
                Value::Arguments => {
                    let arguments = self.words()?;
                    let words: Vec<_> = arguments.iter().map(|w| quoted(w)).collect();
                    run.push_str(&words.join(" "));
                    alternate.push_str(other(arguments.first().map_or("", String::as_str)));
                    // Stands for any number of words, so two show where they would go.
                    lists.push(count);
                    probe.push_str(&quoted(&stand_in(count)));
                    probe.push(' ');
                    count += 1;
                }
                Value::Missing => alternate.push_str(other("")),
            }
            probe.push_str(&quoted(&stand_in(count)));
            count += 1;
            Ok(())
        })?;
        if !(0..count).all(|i| stands_alone(&probe, &stand_in(i))) {
            return Err(format!(
                "cannot tell how to quote a value in `{}`. Put it in a plain word, not inside \
                 quotes, a nested command, a comment or a here-document",
                written.trim()
            ));
        }
        if !lists.iter().all(|&i| are_arguments(&probe, i)) {
            return Err(format!(
                "cannot tell how to quote `$ARGUMENTS` in `{}`. It can be several words, so \
                 make it a separate argument of a command, or use `$0` for one word",
                written.trim()
            ));
        }
        let written = written.trim().to_owned();
        let run = run.trim().to_owned();
        Ok((
            Command {
                written,
                run,
                placeholders,
                // Each substituted value produced one stand-in, two for
                // a list. A missing positional reference stayed literal.
                alternate: (count == occurrences + lists.len())
                    .then(|| alternate.trim().to_owned()),
            },
            used,
        ))
    }
}

/// A different literal for each placeholder, solely to test whether a
/// project's approval would also avoid a policy question on another run.
fn other(word: &str) -> &'static str {
    if word == "fusor_other" {
        "'fusor_another'"
    } else {
        "'fusor_other'"
    }
}

/// The permission rules allow nothing where a quoted part joins a word, as in
/// `${CLAUDE_SKILL_DIR}/run.sh`. An ordinary path means the same without quotes.
fn quoted(value: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"_./@:+,%-".contains(&b);
    if value.contains('/') && value.bytes().all(plain) {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// Holds a space, so that quotes around it that do not pair up split it.
fn stand_in(n: usize) -> String {
    format!("\u{e000}{n} \u{e000}")
}

/// Whether the shell reads the quoted `value` in `command` as literal text of a word, as
/// the parser behind the permission rules sees it.
fn stands_alone(command: &str, value: &str) -> bool {
    let Ok(commands) = fusor_policy::split_commands(command) else {
        return false;
    };
    let mut found = false;
    for c in &commands {
        let words = c.argv.iter();
        let words = words.chain(c.assignments.iter().map(|(_, v)| v));
        for word in words.chain(c.redirects.iter().map(|r| &r.target)) {
            for (at, _) in word.match_indices(value) {
                // Its own quotes are still there, so they were text and not quotes.
                if word[..at].ends_with('\'') {
                    return false;
                }
                found = true;
            }
        }
    }
    found
}

/// Whether the stand-ins `n` and `n + 1` are whole arguments of one command. After an
/// assignment or a redirect the shell takes one word, and the next would name a program.
fn are_arguments(command: &str, n: usize) -> bool {
    let pair = [stand_in(n), stand_in(n + 1)];
    fusor_policy::split_commands(command).is_ok_and(|commands| {
        commands.iter().any(|c| {
            c.argv
                .get(1..)
                .is_some_and(|a| a.windows(2).any(|w| w == pair))
        })
    })
}

/// Whether the body needs a shell command.
pub(crate) fn has_command(template: &str) -> bool {
    parts(template).is_ok_and(|parts| parts.iter().any(|p| matches!(p, Part::Command(_))))
}

pub(crate) fn expand(
    template: &str,
    arguments: &str,
    names: &[String],
    dir: &Path,
    session: &str,
    root: &Path,
) -> Result<Vec<Piece>, String> {
    let parts = parts(template)?;
    if arguments.chars().nth(MAX_INSTRUCTION_CHARS).is_some() {
        return Err("skill arguments exceed the instruction size limit".into());
    }
    let values = Values {
        arguments,
        positions: names
            .iter()
            .enumerate()
            .map(|(i, name)| (name.as_str(), i))
            .collect(),
        split: OnceCell::new(),
        dir,
        session,
        root,
    };
    let mut remaining = MAX_INSTRUCTION_CHARS;
    let mut fits = |text: &str| {
        remaining = remaining
            .checked_sub(text.chars().count())
            .ok_or("expanded skill exceeds the instruction size limit")?;
        Ok::<_, String>(())
    };
    let mut pieces = Vec::new();
    let mut used = false;
    let mut text = String::new();
    for part in parts {
        match part {
            Part::Text(part) => {
                used |= values.fill(
                    part,
                    |_| {},
                    |value| {
                        let value = match value {
                            Value::Literal(s) | Value::One(s) => s,
                            Value::Arguments => arguments,
                            Value::Missing => "",
                        };
                        fits(value)?;
                        text.push_str(value);
                        Ok(())
                    },
                )?;
            }
            Part::Command(part) => {
                let (command, argument) = values.command(part)?;
                fits(&command.run)?;
                used |= argument;
                pieces.push(Piece::Text(std::mem::take(&mut text)));
                pieces.push(Piece::Command(command));
            }
        }
    }
    if !used && !arguments.is_empty() {
        let label = "\n\nARGUMENTS: ";
        fits(label)?;
        fits(arguments)?;
        text.push_str(label);
        text.push_str(arguments);
    }
    pieces.push(Piece::Text(text));
    Ok(pieces)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(template: &str, arguments: &str) -> Result<Vec<Piece>, String> {
        expand(
            template,
            arguments,
            &["source".into(), "target-name".into()],
            Path::new("/repo/.claude/skills/release"),
            "session-id",
            Path::new("/repo"),
        )
    }

    /// The text, with each command that would run between angle brackets.
    fn render(template: &str, arguments: &str) -> Result<String, String> {
        let shown = |piece| match piece {
            Piece::Text(text) => text,
            Piece::Command(command) => format!("<{}>", command.run),
        };
        Ok(pieces(template, arguments)?
            .into_iter()
            .map(shown)
            .collect())
    }

    #[test]
    fn raw_text_is_preserved_and_words_are_zero_based_and_literal() {
        let args = r#"  "one two" 'three $0' '' a\ b c"d"  "#;
        let template = "$ARGUMENTS | $0 | $target-name | $ARGUMENTS[2] | $3 | $4 | $source | $9";
        assert_eq!(
            render(template, args).unwrap(),
            format!("{args} | one two | three $0 |  | a b | cd | one two | $9")
        );
    }

    #[test]
    fn only_argument_placeholders_consume_the_original_text() {
        assert_eq!(
            render(
                "${CLAUDE_SKILL_DIR} ${CLAUDE_SESSION_ID} ${CLAUDE_PROJECT_DIR} $sourcepath",
                "Friday's work"
            )
            .unwrap(),
            "/repo/.claude/skills/release session-id /repo $sourcepath\n\nARGUMENTS: Friday's work"
        );
        assert_eq!(render("Plain text.", "").unwrap(), "Plain text.");
        assert_eq!(render("$ARGUMENTS", "Here's why").unwrap(), "Here's why");
    }

    #[test]
    fn missing_positions_stay_literal_but_missing_names_receive_empty_text() {
        assert_eq!(
            render("$1 or $ARGUMENTS[02]", "'only one'").unwrap(),
            "$1 or $ARGUMENTS[02]\n\nARGUMENTS: 'only one'"
        );
        assert_eq!(render("$target-name:$1", "one").unwrap(), ":$1");
        assert_eq!(render("$1 or $ARGUMENTS[1]", "one ''").unwrap(), " or ");
    }

    #[test]
    fn only_argument_references_treat_odd_backslashes_as_an_escape() {
        assert_eq!(
            render(r"\$1 \\$1 \\\$1 \\\\$1", "one two").unwrap(),
            r"$1 \\two \\$1 \\\\two"
        );
        assert_eq!(
            render(r"\$source \$ARGUMENTS \$ARGUMENTS[0]", "Friday's work").unwrap(),
            "$source $ARGUMENTS $ARGUMENTS[0]\n\nARGUMENTS: Friday's work"
        );
        assert_eq!(
            render(r"\$other \$sourcepath \${CLAUDE_SESSION_ID}", "").unwrap(),
            r"\$other \$sourcepath \session-id"
        );
    }

    #[test]
    fn ordinary_markdown_and_embedded_exclamations_are_literal() {
        for text in [
            "Prefer `tracing::info!` over `println!`.",
            "use `if !` followed by the command",
            "use ``if !`` followed by the command",
            "KEY=!`cmd`",
            "```rust\nprintln!(\"hello!\");\n```",
        ] {
            assert_eq!(render(text, "").unwrap(), text);
        }
    }

    #[test]
    fn commands_are_found_in_the_body_alone() {
        let cases = [
            ("!`date`", "<date>"),
            ("Now: !`date -u`, then !`id`.", "Now: <date -u>, then <id>."),
            ("use `if !` before !`cmd`", "use `if !` before <cmd>"),
            (r"escaped \` before !`cmd`", r"escaped \` before <cmd>"),
            ("a\n  ```!  \none\ntwo\n  ```\nb", "a\n<one\ntwo>\nb"),
            ("```!\ncmd\n```", "<cmd>"),
            ("```\n!`cmd`\n```", "```\n<cmd>\n```"),
        ];
        for (template, expected) in cases {
            assert_eq!(render(template, "").unwrap(), expected, "{template}");
        }
        let literal = "!`touch marker` $0 ${CLAUDE_SESSION_ID}";
        assert_eq!(render("$ARGUMENTS", literal).unwrap(), literal);
        assert_eq!(render("$0", &format!("'{literal}'")).unwrap(), literal);
        for bad in [
            "x !`unfinished",
            "!``cmd``",
            "!` `",
            "```!\ncmd",
            "```!\n\n```",
        ] {
            let why = render(bad, "secret").unwrap_err();
            assert!(why.contains("shell") && !why.contains("secret"), "{why}");
        }
    }

    #[test]
    fn values_enter_a_command_as_quoted_words() {
        let nasty = r#"'a; rm -rf ~' "it's" '$(id)'"#;
        let cases = [
            ("!`echo $0`", nasty, "<echo 'a; rm -rf ~'>"),
            ("!`echo x=$1.txt`", nasty, r"<echo x='it'\''s'.txt>"),
            (
                "!`echo $ARGUMENTS`",
                "-5 'a b' $HOME",
                "<echo '-5' 'a b' '$HOME'>",
            ),
            ("!`echo $ARGUMENTS`", "", "<echo>"),
            ("!`echo $target-name.`", "one", "<echo .>"),
            ("!`A=$0 cat < $1`", "x y", "<A='x' cat < 'y'>"),
            (
                "!`${CLAUDE_SKILL_DIR}/run.sh | wc -l`",
                "",
                "</repo/.claude/skills/release/run.sh | wc -l>",
            ),
            (
                "!`cat $0/x $1`",
                "'my docs/a' a/b=c",
                "<cat 'my docs/a'/x 'a/b=c'>",
            ),
            (r"!`awk \$1 f`", "", "<awk $1 f>"),
        ];
        for (template, arguments, expected) in cases {
            assert_eq!(render(template, arguments).unwrap(), expected, "{template}");
        }
        let all = pieces("!`echo $0`", "x").unwrap();
        let Piece::Command(command) = &all[1] else {
            panic!("{all:?}")
        };
        assert_eq!(command.written, "echo $0");
    }

    #[test]
    fn a_value_where_quoting_is_unclear_is_refused() {
        for command in [
            "echo \"for $0\"",
            "echo 'for $0'",
            "echo $'for $0'",
            "echo x # $0",
            "echo $(cat $0)",
            "echo \"${CLAUDE_SKILL_DIR}/a\"",
            "echo \\\\'$0",
            "echo \"$ARGUMENTS\"",
        ] {
            let why = render(&format!("!`{command}`"), "one").unwrap_err();
            assert!(why.contains("how to quote"), "{command}: {why}");
        }
        for block in ["cat <<EOF\n$0\nEOF", "cat <<'EOF'\n$0\nEOF"] {
            let why = render(&format!("```!\n{block}\n```"), "one").unwrap_err();
            assert!(why.contains("how to quote"), "{block}: {why}");
        }
        // Without a value the shell gets the command as written.
        let plain = "!`echo \"a $HOME\" # b`";
        assert_eq!(render(plain, "").unwrap(), "<echo \"a $HOME\" # b>");
        assert!(render("!`echo $ARGUMENTS`", "Friday's work").is_err());
    }

    #[test]
    fn the_argument_text_is_refused_where_only_one_word_fits() {
        for command in [
            "A=$ARGUMENTS cmd",
            "A=$ARGUMENTS; cmd",
            "A=1 $ARGUMENTS",
            "export A=$ARGUMENTS",
            "cmd > $ARGUMENTS",
            "cmd < $ARGUMENTS",
            "> f $ARGUMENTS",
            "$ARGUMENTS",
            "$ARGUMENTS --all",
            "ls && $ARGUMENTS",
            "! $ARGUMENTS",
            "if $ARGUMENTS; then ls; fi",
            "cmd --grep=$ARGUMENTS",
            "cmd $ARGUMENTS.txt",
            "cmd $0$ARGUMENTS",
        ] {
            // The file is at fault, however many words were typed.
            for arguments in ["release touch pwned", "docs/a scripts/other.sh", "one", ""] {
                let why = render(&format!("!`{command}`"), arguments).unwrap_err();
                assert!(why.contains("how to quote"), "{command}: {why}");
                assert!(why.contains("use `$0` for one word"), "{command}: {why}");
            }
        }
        for (command, expected) in [
            ("cmd -- $ARGUMENTS > f", "<cmd -- 'a' 'b' > f>"),
            ("A=$0; cmd $ARGUMENTS | wc", "<A='a'; cmd 'a' 'b' | wc>"),
            ("cmd --grep=$0 > $1", "<cmd --grep='a' > 'b'>"),
        ] {
            assert_eq!(render(&format!("!`{command}`"), "a b").unwrap(), expected);
        }
    }

    #[test]
    fn refuse_ambiguous_words_invalid_indices_and_oversized_expansions() {
        for args in ["'unfinished", "\"unfinished", "unfinished\\"] {
            assert!(render("$source", args).is_err());
        }
        for bad in ["$ARGUMENTS[-1]", "$ARGUMENTS[0", "$ARGUMENTS[no]"] {
            assert!(render(bad, "one").is_err());
        }
        let limit = "λ".repeat(fusor_config::MAX_INSTRUCTION_CHARS);
        assert_eq!(render("$0", &limit).unwrap(), limit);
        assert!(render("$0$0", &limit).is_err());
        assert!(render("body", &limit).is_err());
    }
}
