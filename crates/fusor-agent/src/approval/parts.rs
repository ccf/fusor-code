//! Source locations for display. Never used to decide or grant a call.

use fusor_policy::{SimpleCommand, split_commands};

/// An exact slice of the command, excluding a following top-level `&&`.
#[derive(Debug)]
pub struct CommandPart<'a> {
    pub text: &'a str,
    /// Index in `split_commands` when the slice unambiguously names one command.
    pub index: Option<usize>,
    pub and: bool,
}

/// An operator in a quote, comment or nested script is text as far as
/// the card is concerned. The parser exposes list membership but no byte
/// offsets. Only accept a cut if the two new parses reproduce the old one.
pub fn command_parts(text: &str) -> Vec<CommandPart<'_>> {
    let intact = || {
        vec![CommandPart {
            text,
            index: None,
            and: false,
        }]
    };
    // Bound the work spent looking for cuts on very large shell scripts.
    if text.len() > 16_384 || text.matches("&&").count() > 64 {
        return intact();
    }
    let Ok(mut commands) = split_commands(text) else {
        return intact();
    };
    let boundaries: Vec<_> = commands
        .windows(2)
        .map(|pair| {
            let (Some(a), Some(b)) = (pair[0].lists.first(), pair[1].lists.first()) else {
                return false;
            };
            a.list == b.list && a.elem + 1 == b.elem && b.last_or != Some(b.elem)
        })
        .collect();
    // Re-parsing either half necessarily renumbers its and-or lists.
    let without_positions = |parts: &mut [SimpleCommand]| {
        for c in parts {
            c.lists.clear();
        }
    };
    without_positions(&mut commands);
    let mut cuts = Vec::new();
    for (at, _) in text.match_indices("&&") {
        let (Ok(mut left), Ok(mut right)) =
            (split_commands(&text[..at]), split_commands(&text[at + 2..]))
        else {
            continue;
        };
        let n = left.len();
        if n == 0 || n >= commands.len() || !boundaries[n - 1] {
            continue;
        }
        without_positions(&mut left);
        without_positions(&mut right);
        if left == commands[..n] && right == commands[n..] {
            if cuts.last().is_some_and(|&(_, last)| last >= n) {
                return intact();
            }
            cuts.push((at, n));
        }
    }
    let (mut start, mut first) = (0, 0);
    let mut parts = Vec::new();
    for (end, next) in cuts.into_iter().chain([(text.len(), commands.len())]) {
        let source = &text[start..end];
        let and = end != text.len();
        // A compound, a comment or an unlocated nested command may have
        // the same argument vector as the call. Never guess a source range.
        let index = (next == first + 1
            && !commands[first].detached
            && !commands[first].repeats
            && !source
                .trim()
                .contains(['#', '\n', ';', '|', '&', '(', ')', '{', '}', '`']))
        .then_some(first);
        parts.push(CommandPart {
            text: source,
            index,
            and,
        });
        start = end + 2;
        first = next;
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_proven_and_boundaries_split_the_source() {
        for (text, expected) in [
            (
                "git push origin a && ./deploy.sh x",
                vec!["git push origin a ", " ./deploy.sh x"],
            ),
            (
                "echo 'word && word' && make lint && make test",
                vec!["echo 'word && word' ", " make lint ", " make test"],
            ),
            ("echo \"a && b\" && make", vec!["echo \"a && b\" ", " make"]),
            ("echo a # &&\nmake", vec!["echo a # &&\nmake"]),
            ("echo \\&\\&", vec!["echo \\&\\&"]),
            ("(echo a && make)", vec!["(echo a && make)"]),
            ("sh -c 'echo a && make'", vec!["sh -c 'echo a && make'"]),
            ("echo a &&", vec!["echo a &&"]),
        ] {
            let parts = command_parts(text);
            assert_eq!(
                parts.iter().map(|p| p.text).collect::<Vec<_>>(),
                expected,
                "{text}"
            );
            for (i, part) in parts.iter().enumerate() {
                assert_eq!(part.and, i + 1 < parts.len());
            }
        }
    }

    #[test]
    fn attribution_needs_one_unambiguous_command_per_slice() {
        let indices = |s: &str| command_parts(s).iter().map(|p| p.index).collect::<Vec<_>>();
        assert_eq!(indices("make lint"), [Some(0)]);
        assert_eq!(indices("make lint && make test"), [Some(0), Some(1)]);
        for s in [
            "echo ok; make lint",
            "echo $(make)",
            "make # notes",
            "(make)",
            "make &&",
            "make | cat",
        ] {
            assert_eq!(indices(s), [None], "{s}");
        }
    }
}
