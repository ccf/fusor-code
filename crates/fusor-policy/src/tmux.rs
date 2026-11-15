//! The command strings tmux and screen run (Ruling S33).
//!
//! tmux hands the shell command of `new-session`, `new-window`, `split-window`,
//! `respawn-pane`, `respawn-window` and `run-shell` (and of its own `-c`) to the default
//! shell, as `sh -c` would, so each is split and judged as a nested script. `send-keys` and
//! `paste-buffer` type into a pane, and screen's `-X stuff` (and the screen commands that
//! can do the same) into a window: what is typed runs in whatever shell is there, so these
//! are in the Denied class. Every other tmux command that runs shell or tmux commands this
//! policy does not read (`if-shell`, `pipe-pane`, `bind-key`, hooks, options, a format's
//! `#(...)` or `#{...}` in any argument or a `#T`-style alias in a command it runs, a sourced
//! file or a config file other than `/dev/null` given by `-f`), or a word this reading does
//! not know, leaves the command unjudged. Detection is broad: a
//! command name tmux would refuse as ambiguous or unknown is unjudged too, since a
//! configured alias may name anything.

use crate::shell::is_short_cluster;

/// What one tmux invocation runs, from its arguments (after the program name).
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Tmux {
    /// Each script it hands a shell, and whether it runs in a tmux session's directory
    /// rather than the caller's (every command's but tmux's own `-c`).
    pub scripts: Vec<(String, bool)>,
    /// It types into a pane: `send-keys` or `paste-buffer`.
    pub keystrokes: bool,
    /// Some command, option or format it holds runs what this reading does not judge.
    pub unread: bool,
}

/// What a tmux command does, for this policy.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Runs its first operand as a shell command (several operands as an argv); the
    /// getopt template of its options.
    Shell(&'static str),
    /// Types into a pane.
    Keys,
    /// Runs shell or tmux commands this policy does not read, now or later (a binding, a
    /// hook, an option such as `default-command`), or reads or writes a file it names.
    Unread,
    /// Unread only with one of these option letters (`detach-client -E CMD`).
    UnreadWith(&'static str),
    /// Runs nothing.
    Plain,
}

/// tmux 3's commands with their aliases. A name is looked up as tmux does: an alias or a
/// full name, else a unique prefix of a full name.
const COMMANDS: &[(&str, &str, Kind)] = &[
    ("attach-session", "attach", Kind::Plain),
    ("bind-key", "bind", Kind::Unread),
    ("break-pane", "breakp", Kind::Plain),
    ("capture-pane", "capturep", Kind::Plain),
    ("choose-buffer", "", Kind::Unread),
    ("choose-client", "", Kind::Unread),
    ("choose-tree", "", Kind::Unread),
    ("clear-history", "clearhist", Kind::Plain),
    ("clear-prompt-history", "clearphist", Kind::Plain),
    ("clock-mode", "", Kind::Plain),
    ("command-prompt", "", Kind::Unread),
    ("confirm-before", "confirm", Kind::Unread),
    ("copy-mode", "", Kind::Plain),
    ("customize-mode", "", Kind::Unread),
    ("delete-buffer", "deleteb", Kind::Plain),
    ("detach-client", "detach", Kind::UnreadWith("E")),
    ("display-menu", "menu", Kind::Unread),
    ("display-message", "display", Kind::Plain),
    ("display-panes", "displayp", Kind::Unread),
    ("display-popup", "popup", Kind::Unread),
    ("find-window", "findw", Kind::Plain),
    ("has-session", "has", Kind::Plain),
    ("if-shell", "if", Kind::Unread),
    ("join-pane", "joinp", Kind::Plain),
    ("kill-pane", "killp", Kind::Plain),
    ("kill-server", "", Kind::Plain),
    ("kill-session", "", Kind::Plain),
    ("kill-window", "killw", Kind::Plain),
    ("last-pane", "lastp", Kind::Plain),
    ("last-window", "last", Kind::Plain),
    ("link-window", "linkw", Kind::Plain),
    ("list-buffers", "lsb", Kind::Plain),
    ("list-clients", "lsc", Kind::Plain),
    ("list-commands", "lscm", Kind::Plain),
    ("list-keys", "lsk", Kind::Plain),
    ("list-panes", "lsp", Kind::Plain),
    ("list-sessions", "ls", Kind::Plain),
    ("list-windows", "lsw", Kind::Plain),
    ("load-buffer", "loadb", Kind::Unread),
    ("lock-client", "lockc", Kind::Plain),
    ("lock-server", "lock", Kind::Plain),
    ("lock-session", "locks", Kind::Plain),
    ("move-pane", "movep", Kind::Plain),
    ("move-window", "movew", Kind::Plain),
    (
        "new-session",
        "new",
        Kind::Shell("Ac:dDe:EF:f:n:Ps:t:x:Xy:"),
    ),
    ("new-window", "neww", Kind::Shell("abc:de:F:kn:PSt:")),
    ("next-layout", "nextl", Kind::Plain),
    ("next-window", "next", Kind::Plain),
    ("paste-buffer", "pasteb", Kind::Keys),
    ("pipe-pane", "pipep", Kind::Unread),
    ("previous-layout", "prevl", Kind::Plain),
    ("previous-window", "prev", Kind::Plain),
    ("refresh-client", "refresh", Kind::Plain),
    ("rename-session", "rename", Kind::Plain),
    ("rename-window", "renamew", Kind::Plain),
    ("resize-pane", "resizep", Kind::Plain),
    ("resize-window", "resizew", Kind::Plain),
    ("respawn-pane", "respawnp", Kind::Shell("c:e:kt:")),
    ("respawn-window", "respawnw", Kind::Shell("c:e:kt:")),
    ("rotate-window", "rotatew", Kind::Plain),
    ("run-shell", "run", Kind::Shell("bc:Cd:Es:t:")),
    ("save-buffer", "saveb", Kind::Unread),
    ("select-layout", "selectl", Kind::Plain),
    ("select-pane", "selectp", Kind::Plain),
    ("select-window", "selectw", Kind::Plain),
    ("send-keys", "send", Kind::Keys),
    ("send-prefix", "", Kind::Plain),
    ("server-access", "", Kind::Plain),
    ("set-buffer", "setb", Kind::Plain),
    ("set-environment", "setenv", Kind::Unread),
    ("set-hook", "", Kind::Unread),
    ("set-option", "set", Kind::Unread),
    ("set-window-option", "setw", Kind::Unread),
    ("show-buffer", "showb", Kind::Plain),
    ("show-environment", "showenv", Kind::Plain),
    ("show-hooks", "", Kind::Plain),
    ("show-messages", "showmsgs", Kind::Plain),
    ("show-options", "show", Kind::Plain),
    ("show-prompt-history", "showphist", Kind::Plain),
    ("show-window-options", "showw", Kind::Plain),
    ("source-file", "source", Kind::Unread),
    (
        "split-window",
        "splitw",
        Kind::Shell("bc:de:fF:hIl:p:Pt:vZ"),
    ),
    ("start-server", "start", Kind::Plain),
    ("suspend-client", "suspendc", Kind::Plain),
    ("swap-pane", "swapp", Kind::Plain),
    ("swap-window", "swapw", Kind::Plain),
    ("switch-client", "switchc", Kind::Plain),
    ("unbind-key", "unbind", Kind::Plain),
    ("unlink-window", "unlinkw", Kind::Plain),
    ("wait-for", "wait", Kind::Plain),
];

/// tmux's own options. `-C` (control mode) reads tmux commands from standard input and
/// `-f FILE` from a config file when a server starts, so both are unread (but `-f
/// /dev/null`, which holds none); `-c` is a shell command.
const GLOBAL: &str = "2c:CDdf:hL:lNqS:T:uUvV";

/// A tmux command name as tmux finds it: an alias or full name, else a unique prefix of a
/// full name. `None` for an unknown or ambiguous name, which tmux refuses unless a
/// configured alias names it.
fn lookup(word: &str) -> Option<(&'static str, Kind)> {
    if word.is_empty() {
        return None;
    }
    if let Some(&(name, _, kind)) = COMMANDS
        .iter()
        .find(|(name, alias, _)| *name == word || *alias == word)
    {
        return Some((name, kind));
    }
    let mut hits = COMMANDS
        .iter()
        .filter(|(name, _, _)| name.starts_with(word));
    match (hits.next(), hits.next()) {
        (Some(&(name, _, kind)), None) => Some((name, kind)),
        _ => None,
    }
}

/// Options read by a getopt template: where the operands start, each option letter with
/// its value if it takes one, and whether a letter is not in the template (the reading
/// then stops, since where its value ends cannot be told).
struct Getopt {
    operands: usize,
    letters: Vec<(char, Option<String>)>,
    unknown: bool,
}

fn getopt(args: &[String], template: &str) -> Getopt {
    let takes_value = |ch: char| -> Option<bool> {
        let at = template.find(ch).filter(|_| ch != ':')?;
        Some(template[at + ch.len_utf8()..].starts_with(':'))
    };
    let mut letters = Vec::new();
    let mut i = 0;
    let unknown = |operands, letters| Getopt {
        operands,
        letters,
        unknown: true,
    };
    while let Some(a) = args.get(i) {
        if a == "--" {
            i += 1;
            break;
        }
        if a.starts_with("--") {
            return unknown(i, letters);
        }
        if !is_short_cluster(a) {
            break;
        }
        i += 1;
        let cluster = &a[1..];
        for (k, ch) in cluster.char_indices() {
            match takes_value(ch) {
                None => return unknown(i, letters),
                Some(false) => letters.push((ch, None)),
                Some(true) => {
                    let rest = &cluster[k + ch.len_utf8()..];
                    let value = if rest.is_empty() {
                        i += 1;
                        args.get(i - 1).cloned()
                    } else {
                        Some(rest.to_owned())
                    };
                    letters.push((ch, value));
                    break;
                }
            }
        }
    }
    Getopt {
        operands: i,
        letters,
        unknown: false,
    }
}

/// A word quoted for a shell, so a script of quoted words runs them as an argv.
fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// tmux's command sequence split into commands, as tmux 3 reads its arguments: a word
/// ending in `;` ends a command (the `;` dropped), and one ending in `\;` is a literal `;`.
fn sequence(args: &[String]) -> Vec<Vec<String>> {
    let mut out = vec![Vec::new()];
    for a in args {
        let mut word = a.clone();
        let mut end = false;
        if word.ends_with(';') {
            word.pop();
            if word.ends_with('\\') {
                word.pop();
                word.push(';');
            } else {
                end = true;
            }
        }
        let cur = out.last_mut().expect("never empty");
        if !end || !word.is_empty() {
            cur.push(word);
        }
        if end {
            out.push(Vec::new());
        }
    }
    out.retain(|c| !c.is_empty());
    out
}

/// What `tmux args` runs.
pub(crate) fn tmux(args: &[String]) -> Tmux {
    let mut out = Tmux::default();
    // A format's `#(...)` runs a shell command, in any argument of any command, and a
    // `#{...}` may hold one (a buffer, a pane title, an option) that `run-shell` runs or an
    // `E:` expands again. Which commands expand formats is not modelled.
    if args.iter().any(|a| a.contains("#(") || a.contains("#{")) {
        out.unread = true;
    }
    let global = getopt(args, GLOBAL);
    out.unread |= global.unknown;
    for (ch, value) in &global.letters {
        match (ch, value) {
            ('C', _) => out.unread = true,
            ('f', value) if value.as_deref() != Some("/dev/null") => out.unread = true,
            // tmux's own `-c` runs its shell command where tmux was started.
            ('c', Some(script)) => out.scripts.push((script.clone(), false)),
            ('c', None) => out.unread = true,
            _ => {}
        }
    }
    if global.unknown {
        return out;
    }
    for cmd in sequence(&args[global.operands.min(args.len())..]) {
        let (word, rest) = cmd.split_first().expect("no empty commands");
        let Some((name, kind)) = lookup(word) else {
            out.unread = true;
            continue;
        };
        match kind {
            Kind::Plain => {}
            Kind::Keys => out.keystrokes = true,
            Kind::Unread => out.unread = true,
            // Read broadly: any option cluster holding one of the letters.
            Kind::UnreadWith(letters) => {
                out.unread |= rest
                    .iter()
                    .filter(|a| is_short_cluster(a))
                    .any(|a| a.contains(|c: char| letters.contains(c)));
            }
            Kind::Shell(template) => {
                let opts = getopt(rest, template);
                // `-e VAR=value` sets the command's environment (which may make it run
                // something else), and `run-shell -C` runs a tmux command.
                let unread = opts.unknown
                    || opts
                        .letters
                        .iter()
                        .any(|(ch, _)| *ch == 'e' || (*ch == 'C' && name == "run-shell"));
                if unread {
                    out.unread = true;
                    continue;
                }
                let operands = &rest[opts.operands.min(rest.len())..];
                match operands {
                    [] => {}
                    [script] => out.scripts.push((script.clone(), true)),
                    // tmux 3 runs several words as an argv; older tmux joins them for the
                    // shell. Both readings are judged.
                    words => {
                        for script in [
                            words.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" "),
                            words.join(" "),
                        ] {
                            if !out.scripts.iter().any(|(s, _)| *s == script) {
                                out.scripts.push((script, true));
                            }
                        }
                    }
                }
            }
        }
    }
    // A short alias such as `#T` (a pane title) expands too, in a command tmux runs.
    out.unread |= out.scripts.iter().any(|(s, _)| has_alias(s));
    out
}

/// Whether a script holds `#` before an ASCII letter, which tmux may expand as a short
/// format alias. Read broadly: every letter, and a `##` escape too.
fn has_alias(script: &str) -> bool {
    script
        .as_bytes()
        .windows(2)
        .any(|w| w[0] == b'#' && w[1].is_ascii_alphabetic())
}

/// screen commands known to run nothing: no keystrokes, program or screen command, now or
/// later. Every other one (`stuff`, `paste`, `eval`, `idle`, `backtick`, an unknown name)
/// may, so the reading fails closed.
const SCREEN_INERT: &[&str] = &[
    "quit",
    "detach",
    "select",
    "title",
    "sessionname",
    "kill",
    "windows",
    "info",
    "echo",
    "number",
    "lastmsg",
    "time",
];

/// Whether `screen args` may send a running session a command that types into a window.
/// A line with `-X` (read broadly: any single-dash word holding an `X`) is keystrokes
/// unless it has the one exact shape [`screen_inert`] reads. screen's option grammar
/// (clusters, attached values, `-r` and `-x` with an optional session name) is not
/// modelled, so an option's value can never pass for the command.
pub(crate) fn screen_keystrokes(args: &[String]) -> bool {
    let has_x = |a: &String| a.starts_with('-') && !a.starts_with("--") && a.contains('X');
    match args.iter().position(has_x) {
        Some(at) => !screen_inert(args, at),
        None => false,
    }
}

/// Whether a screen line whose first `X` word is at `at` runs nothing: that word is `-X`
/// itself, the word after it is one of [`SCREEN_INERT`], every other dash word on the line
/// is `-S` or `-p` with its value as the next word (not a dash word), only such pairs come
/// before the `-X`, and no word is known only at run time.
fn screen_inert(args: &[String], at: usize) -> bool {
    let pair = |i: usize| {
        matches!(args[i].as_str(), "-S" | "-p")
            && args.get(i + 1).is_some_and(|v| !v.starts_with('-'))
    };
    if args[at] != "-X" || args.iter().any(|a| crate::shell::is_dynamic(a)) {
        return false;
    }
    let mut i = 0;
    while i < at {
        if i + 1 >= at || !pair(i) {
            return false;
        }
        i += 2;
    }
    if !args
        .get(at + 1)
        .is_some_and(|c| SCREEN_INERT.contains(&c.as_str()))
    {
        return false;
    }
    let mut i = at + 2;
    while let Some(a) = args.get(i) {
        if !a.starts_with('-') {
            i += 1;
        } else if pair(i) {
            i += 2;
        } else {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| (*w).to_owned()).collect()
    }

    #[test]
    fn names_resolve_as_tmux_resolves_them() {
        assert_eq!(lookup("new").map(|c| c.0), Some("new-session"));
        assert_eq!(lookup("new-w").map(|c| c.0), Some("new-window"));
        assert_eq!(lookup("send").map(|c| c.0), Some("send-keys"));
        assert_eq!(lookup("ls").map(|c| c.0), Some("list-sessions"));
        // Ambiguous and unknown names.
        assert_eq!(lookup("s").map(|c| c.0), None);
        assert_eq!(lookup("new-").map(|c| c.0), None);
        assert_eq!(lookup("nonesuch").map(|c| c.0), None);
        assert_eq!(lookup("").map(|c| c.0), None);
    }

    #[test]
    fn sequences_split_on_semicolons() {
        assert_eq!(
            sequence(&args(&["new", "a", ";", "neww", "b;", "run", "c"])),
            vec![
                args(&["new", "a"]),
                args(&["neww", "b"]),
                args(&["run", "c"])
            ]
        );
        assert_eq!(
            sequence(&args(&["new", r"a\;", "b"])),
            vec![args(&["new", "a;", "b"])]
        );
    }

    #[test]
    fn option_values_are_never_the_command() {
        let t = tmux(&args(&["new", "-dc", "dir", "-s", "x", "make"]));
        assert_eq!(t.scripts, vec![("make".to_owned(), true)]);
        let t = tmux(&args(&[
            "-Lsock",
            "-f",
            "/dev/null",
            "new",
            "-n",
            "git push",
            "ls",
        ]));
        assert_eq!(t.scripts, vec![("ls".to_owned(), true)]);
        assert!(!t.unread);
        // A config file other than /dev/null holds tmux commands this reading does not read.
        assert!(tmux(&args(&["-f", "conf", "new", "ls"])).unread);
        assert!(!tmux(&args(&["-uf/dev/null", "ls"])).unread);
    }

    #[test]
    fn unknown_options_are_unread() {
        assert!(tmux(&args(&["-Q", "new", "x"])).unread);
        assert!(tmux(&args(&["new", "-Q", "x"])).unread);
        assert!(tmux(&args(&["new", "--long", "x"])).unread);
        assert!(tmux(&args(&["detach", "-E", "x"])).unread);
        assert!(!tmux(&args(&["detach", "-s", "x"])).unread);
    }

    #[test]
    fn screen_keystrokes_need_x() {
        assert!(screen_keystrokes(&args(&["-X", "stuff", "x"])));
        assert!(screen_keystrokes(&args(&["-S", "-X", "-X", "stuff"])));
        assert!(!screen_keystrokes(&args(&["-S", "stuff", "-X", "quit"])));
        assert!(!screen_keystrokes(&args(&["stuff"])));
        assert!(screen_keystrokes(&args(&["-x", "s", "-X", "stuff"])));
        assert!(!screen_keystrokes(&args(&["-dm", "stuff"])));
        // Fails closed: only a screen command known to run nothing passes.
        assert!(screen_keystrokes(&args(&[
            "-X", "idle", "1", "stuff", "ls"
        ])));
        assert!(screen_keystrokes(&args(&[
            "-X", "backtick", "1", "0", "0", "ls"
        ])));
        assert!(screen_keystrokes(&args(&["-X", "nonesuch"])));
        assert!(screen_keystrokes(&args(&["-X"])));
        assert!(!screen_keystrokes(&args(&["-S", "s", "-X", "detach"])));
    }

    #[test]
    fn screen_inert_is_one_exact_shape() {
        for line in [
            &["-X", "quit"][..],
            &["-S", "s", "-p", "0", "-X", "title", "foo"],
            &["-X", "title", "a", "-p", "0"],
        ] {
            assert!(!screen_keystrokes(&args(line)), "{line:?}");
        }
        for line in [
            // An option's value read as the command, or a cluster holding `X`.
            &["-X", "-r", "quit", "stuff", "ls"][..],
            &["-X", "-s", "title", "stuff", "ls"],
            &["-XS", "quit", "-p", "0", "stuff", "ls"],
            &["-p", "0", "-Xr", "quit", "stuff", "ls"],
            &["-Xquit"],
            // Any other option, an attached value or a value that is a dash word.
            &["-dmS", "x", "-X", "quit"],
            &["-p0", "-X", "quit"],
            &["-S", "-X", "quit"],
            &["-X", "quit", "-r", "title", "stuff", "ls"],
            &["-X", "quit", "--"],
            // Nothing between `-X` and its command, nothing stray before it.
            &["-X", "-S", "x", "quit"],
            &["x", "-X", "quit"],
            // A word known only at run time anywhere on the line.
            &["-S", "$S", "-X", "quit"],
        ] {
            assert!(screen_keystrokes(&args(line)), "{line:?}");
        }
    }
}
