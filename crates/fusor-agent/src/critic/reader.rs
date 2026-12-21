//! The critic sees output only for a single reader with explicit file inputs.
//! Being safe to run is a separate decision. In particular a script can read
//! files that do not appear anywhere on its command line.

use fusor_policy::{SimpleCommand, is_read_only};

// Consume only wrapper forms whose arguments we understand. Never search
// ahead for a reader. xargs can supply extra operands, and environment or
// directory overrides can change what the inner program reads.
fn unwrapped(mut argv: &[String]) -> Option<&[String]> {
    while let Some((program, args)) = argv.split_first() {
        argv = match program.as_str() {
            "command" | "time" | "nohup" | "exec" | "env" | "sudo" => args,
            "nice" => match args {
                [flag, value, rest @ ..] if matches!(flag.as_str(), "-n" | "--adjustment") => {
                    value.parse::<i32>().ok()?;
                    rest
                }
                _ => args,
            },
            "timeout" => {
                let (duration, rest) = args.split_first()?;
                let seconds = duration
                    .strip_suffix(['s', 'm', 'h', 'd'])
                    .unwrap_or(duration);
                if !seconds
                    .parse::<f64>()
                    .is_ok_and(|n| n.is_finite() && n >= 0.0)
                {
                    return None;
                }
                rest
            }
            _ => return Some(argv),
        };
        if argv.first().is_some_and(|s| s == "--") {
            argv = &argv[1..];
        }
    }
    None
}

/// Extract the operands that actually supply bytes. The policy's path list
/// deliberately also includes wrapper names, option suffixes and counts.
pub(super) fn inputs(command: &SimpleCommand) -> Option<Vec<&str>> {
    if command.non_literal
        || command.elsewhere
        || command.repeats
        || !command.assignments.is_empty()
        || !command.redirects.is_empty()
    {
        return None;
    }
    let argv = unwrapped(&command.argv)?;
    let (program, args) = argv.split_first()?;
    let name = program.as_str();
    let search = matches!(name, "grep" | "rg");
    if !search && !matches!(name, "cat" | "head" | "tail" | "wc" | "nl" | "cmp" | "diff") {
        return None;
    }
    // The policy rejects options that can run another program or use
    // indirect inputs. nl has no policy spec, so handle it narrowly below.
    if name != "nl"
        && !is_read_only(&SimpleCommand {
            argv: argv.to_vec(),
            ..Default::default()
        })
    {
        return None;
    }

    let mut operands = Vec::new();
    let mut options = true;
    let mut explicit_pattern = false;
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        if word == "-" {
            return None;
        }
        if !options || !word.starts_with('-') {
            operands.push(word);
            continue;
        }
        if word == "--" {
            options = false;
            continue;
        }
        if name == "nl" {
            if !matches!(word, "-ba" | "-bt" | "-bn" | "-p") {
                return None;
            }
            continue;
        }
        if let Some(long) = word.strip_prefix("--") {
            let (flag, value) = long
                .split_once('=')
                .map_or((long, None), |(k, v)| (k, Some(v)));
            // Only known options can consume a value. In particular the
            // value of --type or --regexp can never count as a searched file.
            let takes_value = match (name, flag) {
                ("grep" | "rg", "regexp") => {
                    explicit_pattern = true;
                    true
                }
                ("grep" | "rg", "before-context" | "after-context" | "max-count")
                | (
                    "rg",
                    "context" | "type" | "type-not" | "sort" | "sortr" | "max-columns" | "threads"
                    | "encoding" | "engine" | "max-depth" | "colors" | "path-separator" | "replace",
                )
                | ("grep", "label" | "binary-files" | "devices")
                | ("head" | "tail", "lines" | "bytes")
                | ("tail", "sleep-interval" | "pid" | "max-unchanged-stats")
                | ("cmp", "ignore-initial" | "bytes")
                | (
                    "diff",
                    "width"
                    | "label"
                    | "show-function-line"
                    | "ifdef"
                    | "ignore-matching-lines"
                    | "exclude"
                    | "tabsize"
                    | "horizon-lines",
                ) => true,
                ("grep" | "rg", "recursive" | "directories" | "file") => return None,
                _ => false,
            };
            if takes_value && value.is_none() {
                words.next()?;
            }
            continue;
        }
        let cluster = &word[1..];
        for (i, flag) in cluster.char_indices() {
            let takes_value = match (name, flag) {
                ("grep" | "rg", 'r' | 'R' | 'f' | 'd') => return None,
                ("grep" | "rg", 'e') => {
                    explicit_pattern = true;
                    true
                }
                ("grep" | "rg", 'A' | 'B' | 'C' | 'm')
                | ("rg", 'M' | 't' | 'T' | 'j' | 'E')
                | ("grep", 'D')
                | ("head" | "tail", 'n' | 'c')
                | ("tail", 's' | 'b')
                | ("cmp", 'i' | 'n')
                | ("diff", 'C' | 'U' | 'W' | 'D' | 'F' | 'I' | 'x') => true,
                _ => false,
            };
            if takes_value {
                if i + 1 == cluster.len() {
                    words.next()?;
                }
                break;
            }
        }
    }
    if search && !explicit_pattern {
        // With no -e, the first positional argument is a pattern, never a file.
        if operands.is_empty() {
            return None;
        }
        operands.remove(0);
    }
    let minimum = if matches!(name, "cmp" | "diff") { 2 } else { 1 };
    (operands.len() >= minimum).then_some(operands)
}
