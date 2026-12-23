//! Expand plain text once, reading placeholders only from the original skill body.

use std::collections::BTreeMap;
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

fn has_shell_substitution(line: &str) -> bool {
    if line.trim() == "```!" {
        return true;
    }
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
            return true;
        } else if opening.is_none() {
            let slashes = before.bytes().rev().take_while(|&b| b == b'\\').count();
            if slashes.is_multiple_of(2) {
                opening = Some(width);
            }
        }
    }
    false
}

pub(crate) fn expand(
    template: &str,
    arguments: &str,
    names: &[String],
    dir: &Path,
    session: &str,
    root: &Path,
) -> Result<String, String> {
    if template.lines().any(has_shell_substitution) {
        return Err(
            "shell substitution is unavailable in skills and commands, it is not supported yet"
                .into(),
        );
    }
    if arguments.chars().nth(MAX_INSTRUCTION_CHARS).is_some() {
        return Err("skill arguments exceed the instruction size limit".into());
    }
    let mut expanded = String::new();
    let mut remaining = MAX_INSTRUCTION_CHARS;
    let mut append = |text: &str| {
        remaining = remaining
            .checked_sub(text.chars().count())
            .ok_or("expanded skill exceeds the instruction size limit")?;
        expanded.push_str(text);
        Ok::<_, &'static str>(())
    };
    let positions: BTreeMap<_, _> = names
        .iter()
        .enumerate()
        .map(|(i, name)| (name.as_str(), i))
        .collect();
    let split = std::cell::OnceCell::new();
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
        if slashes % 2 == 1 && (digits > 0 || name == "ARGUMENTS" || positions.contains_key(name)) {
            append(&literal[..literal.len() - 1])?;
            append("$")?;
            rest = key;
            continue;
        }
        append(literal)?;
        if let Some(tail) = key.strip_prefix("{CLAUDE_SKILL_DIR}") {
            append(dir.to_str().ok_or("skill directory is not UTF-8")?)?;
            rest = tail;
        } else if let Some(tail) = key.strip_prefix("{CLAUDE_SESSION_ID}") {
            append(session)?;
            rest = tail;
        } else if let Some(tail) = key.strip_prefix("{CLAUDE_PROJECT_DIR}") {
            append(root.to_str().ok_or("project directory is not UTF-8")?)?;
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
                    append(arguments)?;
                    used = true;
                    continue;
                }
                let Some(&index) = positions.get(name) else {
                    append("$")?;
                    append(name)?;
                    continue;
                };
                (index, true)
            };
            let values = split
                .get_or_init(|| words(arguments))
                .as_ref()
                .map_err(|e| *e)?;
            if let Some(value) = values.get(index) {
                append(value)?;
            } else if !named {
                // A missing position stays literal. Missing names receive empty text.
                append("$")?;
                rest = key;
                continue;
            }
            used = true;
        }
    }
    append(rest)?;
    if !used && !arguments.is_empty() {
        append("\n\nARGUMENTS: ")?;
        append(arguments)?;
    }
    Ok(expanded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(template: &str, arguments: &str) -> Result<String, String> {
        expand(
            template,
            arguments,
            &["source".into(), "target-name".into()],
            Path::new("/repo/.claude/skills/release"),
            "session-id",
            Path::new("/repo"),
        )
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
    fn refuse_shell_fences_at_the_start_of_a_line() {
        for text in ["```!\ncmd\n```", "before\n  ```!  \ncmd\n  ```\nafter"] {
            assert!(render(text, "").unwrap_err().contains("substitution"));
        }
    }

    #[test]
    fn refuse_original_commands_without_interpreting_values_again() {
        let command = "!`touch marker`";
        for template in [
            command,
            "before !`unfinished",
            "x !`$ARGUMENTS`",
            "use `if !` before !`cmd`",
            r"escaped \` before !`cmd`",
        ] {
            let message = render(template, "secret").unwrap_err();
            assert!(message.contains("substitution") && !message.contains("secret"));
        }
        let literal = format!("{command} $0 ${{CLAUDE_SESSION_ID}}");
        assert_eq!(render("$ARGUMENTS", &literal).unwrap(), literal);
        assert_eq!(render("$0", &format!("'{literal}'")).unwrap(), literal);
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
