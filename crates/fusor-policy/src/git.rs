//! Which git commands an allow rule (`Bash(git *)` included) may approve, and which paths
//! a git command writes.
//!
//! git has too many ways to run a program, read another config or write a file for a
//! blocklist to hold, so an allow rule approves only an allowlisted subcommand with
//! allowlisted options. Long options are resolved by unique prefix against the allowlist;
//! since the allowlist is a subset of git's own options, a word that resolves here resolves
//! to the same option in git, or git refuses it as ambiguous.

use crate::denied::{config_class, safe_config_key};
use crate::readonly::{GIT_DIFF_LOG, git_long_options};
use crate::shell::is_dynamic;

/// The options one subcommand may take.
struct Opts {
    /// Short flags without a value.
    flags: &'static str,
    /// Short flags whose value is the rest of the cluster or the next word.
    valued: &'static str,
    /// Short flags whose value can only be attached (`-u<mode>`).
    attached: &'static str,
    /// Long options without a value, or with an attached `=value` only.
    long: &'static [&'static str],
    /// Long options whose value is attached or the next word.
    long_valued: &'static [&'static str],
    /// A count written as a flag (`-5`).
    numeric: bool,
}

const NONE: Opts = Opts {
    flags: "",
    valued: "",
    attached: "",
    long: &[],
    long_valued: &[],
    numeric: false,
};

/// The merge strategies built into git. Any other name runs `git-merge-<name>`.
const STRATEGIES: &[&str] = &["ort", "recursive", "resolve", "octopus", "ours", "subtree"];

fn opts(sub: &str) -> Option<Opts> {
    Some(match sub {
        "status" => Opts {
            flags: "sbvz",
            attached: "u",
            long: git_long_options("status")?,
            ..NONE
        },
        // Not `--output` (a write, allowed only through `output_paths`' checks below),
        // `--ext-diff` or `-O` (an order file).
        "log" | "show" | "diff" => Opts {
            flags: "pPusRawbzNqmctrW",
            valued: "nSG",
            attached: "UMCB",
            long: GIT_DIFF_LOG,
            long_valued: &["output"],
            numeric: true,
        },
        "blame" => Opts {
            flags: "bltfnsepwc",
            valued: "L",
            attached: "MC",
            long: git_long_options("blame")?,
            ..NONE
        },
        "shortlog" => Opts {
            flags: "nsec",
            attached: "w",
            long: &[
                "numbered",
                "summary",
                "email",
                "committer",
                "group",
                "format",
                "all",
                "no-merges",
                "since",
                "until",
                "author",
            ],
            numeric: true,
            ..NONE
        },
        "describe" => Opts {
            long: git_long_options("describe")?,
            ..NONE
        },
        "rev-parse" => Opts {
            flags: "q",
            long: git_long_options("rev-parse")?,
            ..NONE
        },
        "rev-list" => Opts {
            valued: "n",
            long: &[
                "all",
                "count",
                "max-count",
                "since",
                "until",
                "reverse",
                "first-parent",
                "objects",
                "no-merges",
                "merges",
                "abbrev-commit",
                "oneline",
                "pretty",
                "format",
                "topo-order",
                "date-order",
                "left-right",
                "branches",
                "tags",
                "remotes",
                "ancestry-path",
                "boundary",
                "not",
                "quiet",
                "header",
                "parents",
                "children",
                "timestamp",
                "max-age",
                "min-age",
                "author",
                "committer",
                "grep",
                "skip",
                "cherry-pick",
                "cherry-mark",
                "simplify-by-decoration",
            ],
            numeric: true,
            ..NONE
        },
        "ls-files" => Opts {
            flags: "cdmoskutvfz",
            valued: "x",
            long: git_long_options("ls-files")?,
            ..NONE
        },
        "ls-tree" => Opts {
            flags: "dlrtz",
            long: &[
                "name-only",
                "name-status",
                "object-only",
                "full-name",
                "full-tree",
                "abbrev",
                "format",
                "long",
            ],
            ..NONE
        },
        // Not `--textconv` or `--filters`, which run drivers.
        "cat-file" => Opts {
            flags: "tsepP",
            long: &[
                "batch",
                "batch-check",
                "batch-all-objects",
                "follow-symlinks",
                "buffer",
                "unordered",
                "allow-unknown-type",
            ],
            ..NONE
        },
        // Listing, creating and deleting; not `-m`/`-c` (rename, copy), `-D` or
        // `--edit-description` (an editor).
        "branch" => Opts {
            flags: "adlrvitq",
            valued: "u",
            long: &[
                "all",
                "remotes",
                "list",
                "verbose",
                "show-current",
                "no-color",
                "no-column",
                "ignore-case",
                "no-abbrev",
                "delete",
                "track",
                "no-track",
                "quiet",
                "color",
                "column",
                "abbrev",
                "unset-upstream",
                "create-reflog",
            ],
            long_valued: &[
                "contains",
                "no-contains",
                "merged",
                "no-merged",
                "points-at",
                "sort",
                "format",
                "set-upstream-to",
            ],
            ..NONE
        },
        "tag" => Opts {
            flags: "l",
            attached: "n",
            long: &["list", "column", "no-column", "ignore-case", "color"],
            long_valued: &[
                "sort",
                "contains",
                "no-contains",
                "merged",
                "no-merged",
                "points-at",
                "format",
            ],
            ..NONE
        },
        "remote" => Opts {
            flags: "v",
            long: &["verbose"],
            ..NONE
        },
        "stash" => Opts {
            flags: "kuaqSp",
            valued: "m",
            long: &[
                "keep-index",
                "no-keep-index",
                "include-untracked",
                "all",
                "quiet",
                "staged",
                "index",
                "stat",
                "patch",
                "name-only",
            ],
            long_valued: &["message"],
            ..NONE
        },
        // Not `-e`/`--edit` or `--pathspec-from-file`.
        "add" => Opts {
            flags: "nvfuAN",
            long: &[
                "dry-run",
                "verbose",
                "force",
                "update",
                "all",
                "no-all",
                "ignore-removal",
                "intent-to-add",
                "refresh",
                "ignore-errors",
                "ignore-missing",
                "renormalize",
                "sparse",
                "chmod",
                "no-warn-embedded-repo",
            ],
            ..NONE
        },
        "rm" => Opts {
            flags: "fnrq",
            long: &[
                "force",
                "dry-run",
                "cached",
                "ignore-unmatch",
                "quiet",
                "sparse",
            ],
            ..NONE
        },
        "mv" => Opts {
            flags: "fnkv",
            long: &["force", "dry-run", "verbose", "sparse"],
            ..NONE
        },
        "restore" => Opts {
            flags: "SWq",
            valued: "s",
            long: &[
                "staged",
                "worktree",
                "ours",
                "theirs",
                "merge",
                "conflict",
                "ignore-unmerged",
                "overlay",
                "no-overlay",
                "quiet",
                "progress",
                "no-progress",
            ],
            long_valued: &["source"],
            ..NONE
        },
        // Not `-f`/`--force` (Denied class) or `--recurse-submodules`.
        "checkout" => Opts {
            flags: "qmt",
            valued: "bB",
            long: &[
                "quiet",
                "progress",
                "no-progress",
                "track",
                "no-track",
                "detach",
                "ours",
                "theirs",
                "merge",
                "conflict",
                "overwrite-ignore",
                "ignore-other-worktrees",
                "guess",
                "no-guess",
            ],
            long_valued: &["orphan"],
            ..NONE
        },
        "switch" => Opts {
            flags: "dmqt",
            valued: "cC",
            long: &[
                "detach",
                "guess",
                "no-guess",
                "discard-changes",
                "merge",
                "conflict",
                "quiet",
                "progress",
                "no-progress",
                "track",
                "no-track",
                "ignore-other-worktrees",
            ],
            long_valued: &["create", "force-create", "orphan"],
            ..NONE
        },
        // Not `--hard` (Denied class).
        "reset" => Opts {
            flags: "q",
            long: &[
                "soft",
                "mixed",
                "keep",
                "merge",
                "quiet",
                "refresh",
                "no-refresh",
            ],
            ..NONE
        },
        // Not `-e`/`--edit` or `-c` (an editor), `-S`/`--gpg-sign` (runs gpg),
        // `--trailer` (runs a trailer command) or `--pathspec-from-file`.
        "commit" => Opts {
            flags: "aqvsnzoi",
            valued: "mFCt",
            attached: "u",
            long: &[
                "all",
                "quiet",
                "verbose",
                "signoff",
                "no-signoff",
                "no-verify",
                "verify",
                "null",
                "only",
                "include",
                "amend",
                "allow-empty",
                "allow-empty-message",
                "no-edit",
                "reset-author",
                "short",
                "branch",
                "porcelain",
                "long",
                "dry-run",
                "status",
                "no-status",
                "untracked-files",
            ],
            long_valued: &[
                "message",
                "file",
                "reuse-message",
                "template",
                "author",
                "date",
                "cleanup",
                "fixup",
                "squash",
            ],
            ..NONE
        },
        // Not `-X`/`--strategy-option`, `-e`/`--edit` or `-S`/`--gpg-sign`.
        "merge" => Opts {
            flags: "nqv",
            valued: "smF",
            long: &[
                "no-commit",
                "commit",
                "no-ff",
                "ff",
                "ff-only",
                "squash",
                "no-squash",
                "stat",
                "no-stat",
                "log",
                "no-log",
                "signoff",
                "no-signoff",
                "quiet",
                "verbose",
                "progress",
                "no-progress",
                "abort",
                "continue",
                "quit",
                "allow-unrelated-histories",
                "autostash",
                "no-autostash",
                "no-edit",
                "no-verify",
                "verify",
                "rerere-autoupdate",
                "no-rerere-autoupdate",
            ],
            long_valued: &["strategy", "message", "file", "into-name", "cleanup"],
            ..NONE
        },
        // Not `-i`, `-x`/`--exec` (Denied class), `--edit-todo`, `-X` or `-S`.
        "rebase" => Opts {
            flags: "qvnfm",
            valued: "s",
            attached: "C",
            long: &[
                "keep-base",
                "continue",
                "skip",
                "abort",
                "quit",
                "apply",
                "merge",
                "empty",
                "keep-empty",
                "no-keep-empty",
                "reapply-cherry-picks",
                "no-reapply-cherry-picks",
                "allow-empty-message",
                "quiet",
                "verbose",
                "stat",
                "no-stat",
                "no-verify",
                "verify",
                "force-rebase",
                "no-ff",
                "fork-point",
                "no-fork-point",
                "ignore-whitespace",
                "whitespace",
                "committer-date-is-author-date",
                "ignore-date",
                "reset-author-date",
                "signoff",
                "rerere-autoupdate",
                "no-rerere-autoupdate",
                "autosquash",
                "no-autosquash",
                "autostash",
                "no-autostash",
                "update-refs",
                "no-update-refs",
                "root",
                "rebase-merges",
                "no-rebase-merges",
            ],
            long_valued: &["onto", "strategy"],
            ..NONE
        },
        // `-s` is `--signoff` here.
        "cherry-pick" | "revert" => Opts {
            flags: "nsx",
            valued: "m",
            long: &[
                "no-commit",
                "signoff",
                "continue",
                "skip",
                "abort",
                "quit",
                "ff",
                "allow-empty",
                "allow-empty-message",
                "keep-redundant-commits",
                "empty",
                "rerere-autoupdate",
                "no-rerere-autoupdate",
                "no-edit",
            ],
            long_valued: &["mainline", "strategy", "cleanup"],
            ..NONE
        },
        // Not `--upload-pack` or `-u` (Denied class) or `--recurse-submodules`.
        "fetch" => Opts {
            flags: "aqvfpPtnk46",
            valued: "j",
            long: &[
                "all",
                "append",
                "atomic",
                "unshallow",
                "update-shallow",
                "dry-run",
                "force",
                "keep",
                "multiple",
                "prune",
                "prune-tags",
                "no-tags",
                "tags",
                "quiet",
                "verbose",
                "progress",
                "ipv4",
                "ipv6",
                "set-upstream",
                "refetch",
                "porcelain",
                "write-fetch-head",
                "no-write-fetch-head",
                "show-forced-updates",
                "no-show-forced-updates",
            ],
            long_valued: &[
                "depth",
                "deepen",
                "shallow-since",
                "shallow-exclude",
                "jobs",
                "refmap",
                "negotiation-tip",
                "filter",
            ],
            ..NONE
        },
        "pull" => Opts {
            flags: "qvrn",
            valued: "s",
            long: &[
                "rebase",
                "no-rebase",
                "ff",
                "no-ff",
                "ff-only",
                "squash",
                "no-squash",
                "commit",
                "no-commit",
                "autostash",
                "no-autostash",
                "stat",
                "no-stat",
                "verbose",
                "quiet",
                "prune",
                "tags",
                "no-tags",
                "all",
                "unshallow",
                "signoff",
                "no-verify",
            ],
            long_valued: &["strategy", "depth"],
            ..NONE
        },
        // Not `-O`/`--open-files-in-pager` (Denied class) or `-f` (a pattern file).
        "grep" => Opts {
            flags: "iIwvhHlLnczoqEFGPa",
            valued: "eABCm",
            long: git_long_options("grep")?,
            numeric: true,
            ..NONE
        },
        "notes" => Opts {
            long_valued: &["ref"],
            ..NONE
        },
        "worktree" => Opts {
            flags: "vz",
            long: &["porcelain", "verbose"],
            long_valued: &["expire"],
            ..NONE
        },
        _ => return None,
    })
}

/// A subcommand's arguments read against its allowlist.
struct Parsed<'a> {
    operands: Vec<&'a String>,
    /// Long options as resolved, with their values.
    longs: Vec<(&'static str, Option<String>)>,
    /// Short flags, with their values.
    shorts: Vec<(char, Option<String>)>,
}

/// `word` (without `--` and `=value`) resolved against `names`: an exact match, or else
/// the one name it is a prefix of. A word that ends where the name has a `-` is refused
/// (`--force` against `force-create`): it is likely an option of its own that git reads
/// exactly, and not on the allowlist.
fn resolve<'n>(word: &str, names: &[&'n str]) -> Option<&'n str> {
    if let Some(exact) = names.iter().find(|n| **n == word) {
        return Some(exact);
    }
    let mut hits = names.iter().filter(|n| n.starts_with(word));
    match (hits.next(), hits.next()) {
        (Some(only), None) if !word.is_empty() && only.as_bytes()[word.len()] != b'-' => Some(only),
        _ => None,
    }
}

fn parse<'a>(o: &Opts, args: &'a [String]) -> Option<Parsed<'a>> {
    parse_as(o, args, false)
}

/// [`parse`], with long options resolved by unique prefix, or only when written in full
/// if `exact` (git's revision options, which it never abbreviates).
fn parse_as<'a>(o: &Opts, args: &'a [String], exact: bool) -> Option<Parsed<'a>> {
    let names: Vec<&'static str> = o.long.iter().chain(o.long_valued).copied().collect();
    let mut p = Parsed {
        operands: Vec::new(),
        longs: Vec::new(),
        shorts: Vec::new(),
    };
    let mut after_dashes = false;
    let mut i = 0;
    while let Some(a) = args.get(i) {
        i += 1;
        if after_dashes || a == "-" || !a.starts_with('-') {
            p.operands.push(a);
        } else if a == "--" {
            after_dashes = true;
        } else if let Some(long) = a.strip_prefix("--") {
            let (word, attached) = match long.split_once('=') {
                Some((w, v)) => (w, Some(v.to_owned())),
                None => (long, None),
            };
            let name = if exact {
                names.iter().find(|n| **n == word).copied()?
            } else {
                resolve(word, &names)?
            };
            let value = match attached {
                Some(v) => Some(v),
                None if o.long_valued.contains(&name) => {
                    i += 1;
                    Some(args.get(i - 1)?.clone())
                }
                None => None,
            };
            p.longs.push((name, value));
        } else {
            let body = &a[1..];
            if o.numeric && body.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            for (k, flag) in body.char_indices() {
                let rest = &body[k + flag.len_utf8()..];
                if o.flags.contains(flag) {
                    p.shorts.push((flag, None));
                } else if o.attached.contains(flag) {
                    p.shorts.push((flag, Some(rest.to_owned())));
                    break;
                } else if o.valued.contains(flag) {
                    let value = if rest.is_empty() {
                        i += 1;
                        args.get(i - 1)?.clone()
                    } else {
                        rest.to_owned()
                    };
                    p.shorts.push((flag, Some(value)));
                    break;
                } else {
                    return None;
                }
            }
        }
    }
    Some(p)
}

/// Whether an allow rule may approve `git ARGS`: only `-C DIR`, `-c SAFE_KEY=...`,
/// `--no-pager`, `-P` and `--no-optional-locks` before an allowlisted subcommand whose
/// every option is allowlisted, with the per-subcommand limits (tag lists only, stash,
/// notes, worktree and remote subcommands, built-in merge strategies, safe config keys).
/// A `-C` directory outside the project is refused elsewhere (Sticky).
pub(crate) fn approvable(args: &[String]) -> bool {
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if !a.starts_with('-') {
            break;
        }
        match a.as_str() {
            "--no-pager" | "-P" | "--no-optional-locks" => i += 1,
            "-C" | "-c" => {
                let Some(v) = args.get(i + 1) else {
                    return false;
                };
                let ok = if a == "-C" {
                    !is_dynamic(v)
                } else {
                    safe_config_key(v.split_once('=').map_or(v.as_str(), |(k, _)| k))
                };
                if !ok {
                    return false;
                }
                i += 2;
            }
            _ => return false,
        }
    }
    let Some(sub) = args.get(i) else {
        return false;
    };
    let rest = &args[i + 1..];
    if sub == "config" {
        return config_class(rest).is_none();
    }
    let Some(o) = opts(sub) else {
        return false;
    };
    let Some(p) = parse(&o, rest) else {
        return false;
    };
    let first = p.operands.first().map(|s| s.as_str());
    let strategy_ok = |name: &str| STRATEGIES.contains(&name);
    let strategies = p
        .longs
        .iter()
        .filter(|(n, _)| *n == "strategy")
        .map(|(_, v)| v.as_deref())
        .chain(
            p.shorts
                .iter()
                .filter(|(f, _)| *f == 's' && matches!(sub.as_str(), "merge" | "rebase" | "pull"))
                .map(|(_, v)| v.as_deref()),
        )
        .collect::<Vec<_>>();
    if !strategies.iter().all(|s| s.is_some_and(strategy_ok)) {
        return false;
    }
    let value_of = |name: &'static str| -> Vec<Option<&str>> {
        p.longs
            .iter()
            .filter(|(n, _)| *n == name)
            .map(|(_, v)| v.as_deref())
            .collect()
    };
    // `pull --rebase=interactive` opens an editor; so do `commit --fixup=amend:`/`reword:`.
    if sub == "pull"
        && value_of("rebase")
            .into_iter()
            .any(|v| v.is_some_and(|v| !matches!(v, "true" | "false" | "merges")))
    {
        return false;
    }
    if sub == "commit"
        && value_of("fixup")
            .into_iter()
            .any(|v| v.is_none_or(|v| v.starts_with("amend:") || v.starts_with("reword:")))
    {
        return false;
    }
    match sub.as_str() {
        // Listing only: a name creates a tag.
        "tag" => {
            p.operands.is_empty()
                || p.shorts.iter().any(|(f, _)| *f == 'l')
                || p.longs.iter().any(|(n, _)| *n == "list")
        }
        "remote" => first.is_none_or(|f| f == "show"),
        "stash" => {
            first.is_none_or(|f| matches!(f, "list" | "show" | "push" | "pop" | "apply" | "drop"))
        }
        "notes" => first.is_none_or(|f| matches!(f, "list" | "show")),
        "worktree" => first == Some("list"),
        _ => true,
    }
}

/// The paths a git command writes through an option or operand: the paths `checkout`
/// and `restore` overwrite, `--output` (and `-o` for
/// `archive` and `format-patch`), `--output-directory`, `checkout-index --prefix`,
/// `bundle create FILE`, and `config --file`/`-f`. Long options match any abbreviation of
/// three or more characters.
///
/// `is_revision` tells a `checkout` operand (with no `--`) that names a revision, and so
/// writes nothing by that name, from one that names a path. `restore` operands are always
/// paths.
pub(crate) fn output_paths(args: &[String], is_revision: &dyn Fn(&str) -> bool) -> Vec<String> {
    let g = crate::denied::git_args(args);
    let Some(i) = g.sub else {
        return Vec::new();
    };
    let sub = args[i].as_str();
    let rest = &args[i + 1..];
    let abbrev = |w: &str, full: &str| w.len() > 2 && full.starts_with(w);
    let mut out = Vec::new();
    // `checkout [COMMIT] [--] PATHS` and `restore PATHS` overwrite the named paths in the
    // work tree.
    if matches!(sub, "checkout" | "restore") {
        let operands: Vec<String> = match opts(sub).and_then(|o| parse(&o, rest)) {
            Some(p) => p.operands.into_iter().cloned().collect(),
            None => rest
                .iter()
                .filter(|a| !a.starts_with('-'))
                .cloned()
                .collect(),
        };
        // `restore` has no tree-ish operand (its source is only `-s`/`--source`), so every
        // operand, before or after `--`, is a path. For `checkout`, every word after `--`
        // is a path; without `--`, every operand that is not a revision is one, a single
        // operand included (`git checkout PATH` restores PATH from the index). The tree-ish
        // before `--` and `--source`/`-s` values never are.
        if sub == "restore" {
            out.extend(operands);
        } else {
            match rest.iter().position(|a| a == "--") {
                Some(d) => out.extend(rest[d + 1..].iter().cloned()),
                None => out.extend(operands.into_iter().filter(|o| !is_revision(o))),
            }
        }
    }
    // `git mv` and `git rm` change every operand, sources included, and `git mv` writes
    // `DEST/basename(SOURCE)`.
    if matches!(sub, "mv" | "rm") {
        let mut after_dashes = false;
        let ops: Vec<String> = rest
            .iter()
            .filter(|a| {
                if after_dashes {
                    return true;
                }
                if *a == "--" {
                    after_dashes = true;
                    return false;
                }
                !a.starts_with('-')
            })
            .cloned()
            .collect();
        if sub == "mv" {
            for dest in &ops {
                for src in &ops {
                    if let Some(base) = std::path::Path::new(src).file_name() {
                        out.push(format!("{dest}/{}", base.to_string_lossy()));
                    }
                }
            }
        }
        out.extend(ops);
    }
    if sub == "bundle"
        && rest.first().is_some_and(|a| a == "create")
        && let Some(file) = rest.iter().skip(1).find(|a| !a.starts_with('-'))
    {
        out.push(file.clone());
    }
    let mut j = 0;
    while let Some(a) = rest.get(j) {
        j += 1;
        if a == "--" {
            break;
        }
        let (word, attached) = match a.split_once('=') {
            Some((w, v)) => (w, Some(v.to_owned())),
            None => (a.as_str(), None),
        };
        let long_hit = a.starts_with("--")
            && (abbrev(word, "--output")
                || abbrev(word, "--output-directory")
                || (sub == "checkout-index" && abbrev(word, "--prefix"))
                || (sub == "config" && abbrev(word, "--file")));
        let short_hit = !a.starts_with("--")
            && a.len() >= 2
            && ((matches!(sub, "archive" | "format-patch") && a.starts_with("-o"))
                || (sub == "config" && a.starts_with("-f")));
        if long_hit {
            match attached {
                Some(v) => out.push(v),
                None => {
                    if let Some(v) = rest.get(j) {
                        out.push(v.clone());
                    }
                    j += 1;
                }
            }
        } else if short_hit {
            if a.len() > 2 {
                out.push(a[2..].to_owned());
            } else if let Some(v) = rest.get(j) {
                out.push(v.clone());
                j += 1;
            }
        }
    }
    out
}

/// The repository a `git fetch` or `git pull` reads from: its first operand.
pub(crate) fn fetch_source(args: &[String]) -> Option<String> {
    let i = crate::denied::git_args(args).sub?;
    let sub = args[i].as_str();
    if !matches!(sub, "fetch" | "pull") {
        return None;
    }
    let rest = &args[i + 1..];
    match opts(sub).and_then(|o| parse(&o, rest).map(|p| p.operands.first().cloned().cloned())) {
        Some(first) => first,
        // Options the allowlist does not know: take the first word that is not one.
        None => rest.iter().find(|a| !a.starts_with('-')).cloned(),
    }
}

/// Whether `word` names a repository by URL or path rather than by a configured remote:
/// `scheme://…`, `user@host:path`, `host:path`, or a path starting with `/`, `.` or `~`.
fn url_or_path(word: &str) -> bool {
    let scp = word
        .split_once(':')
        .is_some_and(|(host, _)| !host.is_empty() && !host.contains('/'));
    word.contains("://") || scp || word.starts_with(['/', '.', '~'])
}

/// Why `git ARGS` takes its content from a source that is not already trusted, and
/// whether that needs a person (Sticky) or only loses rule approval:
/// - a URL or path given to `fetch`, `pull` or `ls-remote`, any `clone`, `remote add` or
///   `set-url`, and `submodule add` (Sticky);
/// - `FETCH_HEAD`, named in any form by `checkout`, `restore`, `switch`, `merge`,
///   `rebase`, `cherry-pick` or `reset`, which is whatever was fetched last (Sticky);
/// - a `fetch`/`pull`/`ls-remote` remote name that is not in `remotes`, the remotes
///   configured in the repository (Sticky: git also resolves it as a path).
pub(crate) fn untrusted_source(
    args: &[String],
    remotes: &[String],
    exists: &dyn Fn(&str) -> bool,
) -> Option<(bool, String)> {
    let i = crate::denied::git_args(args).sub?;
    let sub = args[i].as_str();
    let rest = &args[i + 1..];
    let fetch_head = rest
        .iter()
        .any(|a| a.to_ascii_uppercase().contains("FETCH_HEAD"));
    let found = match sub {
        "clone" => Some((true, "clones a repository from a URL or path".into())),
        "remote" if rest.iter().any(|a| matches!(a.as_str(), "add" | "set-url")) => {
            Some((true, "adds or changes a remote's URL".into()))
        }
        "submodule" if rest.iter().any(|a| a == "add") => {
            Some((true, "adds a submodule from a URL or path".into()))
        }
        "fetch" | "pull" | "ls-remote" => {
            let source = match opts(sub).and_then(|o| parse(&o, rest)) {
                Some(p) => p.operands.first().map(|s| s.to_string()),
                None => rest.iter().find(|a| !a.starts_with('-')).cloned(),
            }?;
            // A remote name with a `/`, or one that names a path from the cwd, may be a
            // repository on disk.
            if url_or_path(&source)
                || (!remotes.contains(&source) && (source.contains('/') || exists(&source)))
            {
                Some((true, format!("fetches from {source}, a URL or path")))
            } else if !remotes.contains(&source) {
                // git also tries NAME.git, NAME/.git and NAME.git/.git on disk.
                Some((
                    true,
                    format!("fetches from {source}, which is not a configured remote"),
                ))
            } else {
                None
            }
        }
        "checkout" | "restore" | "switch" | "merge" | "rebase" | "cherry-pick" | "reset"
            if rest
                .iter()
                .any(|a| a.to_ascii_uppercase().contains("FETCH_HEAD")) =>
        {
            Some((true, "uses FETCH_HEAD, whatever was fetched last".into()))
        }
        _ => None,
    };
    // `FETCH_HEAD` named anywhere else (`branch x FETCH_HEAD`, `stash apply`) loses rule
    // approval.
    found.or_else(|| {
        fetch_head.then(|| (false, "names FETCH_HEAD, whatever was fetched last".into()))
    })
}

/// Whether a `checkout`, `restore` or `rm` pathspec may reach more than it names: a glob
/// (`*`, `?`, `[`) or any operand starting with `:` (pathspec magic such as `:(top)`,
/// `:!`, `:/`, `:.x`). Such a write is treated as reaching protected paths.
pub(crate) fn pathspec_magic(args: &[String]) -> bool {
    let Some(i) = crate::denied::git_args(args).sub else {
        return false;
    };
    if !matches!(args[i].as_str(), "checkout" | "restore" | "rm") {
        return false;
    }
    // Any operand starting with `:` is magic (`:.husky`, `::x`, `:(top)x`, `:!x`).
    args[i + 1..]
        .iter()
        .any(|a| !a.starts_with('-') && (a.contains(['*', '?', '[']) || a.starts_with(':')))
}

// ---- Which git commands print file contents (Task 13b) ----
//
// A git command is read as printing the repository's contents (and so as reading every
// path under it) unless its form is on the list below: a subcommand with the options it
// may carry, each checked against real git with a listed file present and its content
// absent from the output. Everything else is a reader: a subcommand off the list, an
// alias or `git-<name>` program, an option off its subcommand's list, an abbreviation the
// list cannot resolve to one of its options, a config key or variable off the quiet
// list, and a global option the policy does not know.

/// A quiet subcommand's options, and whether git abbreviates its long options.
fn quiet_opts(sub: &str) -> Option<(Opts, bool)> {
    let prefix = |o: Opts| Some((o, false));
    match sub {
        // Not `-v`/`--verbose`: the staged diff.
        "status" => prefix(Opts {
            flags: "sbz",
            attached: "u",
            long: &[
                "short",
                "branch",
                "porcelain",
                "long",
                "untracked-files",
                "ignored",
                "ignore-submodules",
                "column",
                "no-column",
                "ahead-behind",
                "no-ahead-behind",
                "renames",
                "no-renames",
                "find-renames",
                "show-stash",
                "null",
            ],
            ..NONE
        }),
        // Not `-p`, `-i`, `-e` (hunks), nor `--pathspec-from-file` (its lines come back
        // in errors).
        "add" => prefix(Opts {
            flags: "nvfuAN",
            long: &[
                "dry-run",
                "verbose",
                "force",
                "update",
                "all",
                "no-all",
                "ignore-removal",
                "no-ignore-removal",
                "intent-to-add",
                "refresh",
                "ignore-errors",
                "ignore-missing",
                "sparse",
                "renormalize",
            ],
            long_valued: &["chmod"],
            ..NONE
        }),
        // Not `-p`, `-v`, `--interactive` (the diff), `-F`/`-t` (a file's text as the
        // message), `-e` or `-c` (an editor); a message is required (see `quiet_form`).
        "commit" => prefix(Opts {
            flags: "aqsn",
            valued: "m",
            long: &[
                "all",
                "quiet",
                "signoff",
                "no-verify",
                "amend",
                "no-edit",
                "allow-empty",
                "allow-empty-message",
                "reset-author",
            ],
            long_valued: &["message", "author", "date"],
            ..NONE
        }),
        // Not `--format` (`%(raw)` prints the object a ref names) or `--edit-description`.
        "branch" => prefix(Opts {
            flags: "arvdDmMcCfql",
            valued: "u",
            long: &[
                "all",
                "remotes",
                "verbose",
                "delete",
                "move",
                "copy",
                "force",
                "quiet",
                "list",
                "show-current",
                "unset-upstream",
                "track",
                "no-track",
                "merged",
                "no-merged",
                "contains",
                "no-contains",
                "column",
                "no-column",
                "color",
                "no-color",
                "abbrev",
                "no-abbrev",
                "ignore-case",
                "create-reflog",
            ],
            long_valued: &["set-upstream-to", "points-at", "sort"],
            ..NONE
        }),
        "switch" => prefix(Opts {
            flags: "dfmqt",
            valued: "cC",
            long: &[
                "detach",
                "guess",
                "no-guess",
                "discard-changes",
                "force",
                "merge",
                "quiet",
                "track",
                "no-track",
                "ignore-other-worktrees",
                "progress",
                "no-progress",
            ],
            long_valued: &["create", "force-create", "orphan", "conflict"],
            ..NONE
        }),
        // Not `-p`/`--patch` or `--pathspec-from-file`.
        "checkout" => prefix(Opts {
            flags: "fqmt",
            valued: "bB",
            long: &[
                "detach",
                "force",
                "quiet",
                "merge",
                "track",
                "no-track",
                "guess",
                "no-guess",
                "ignore-other-worktrees",
                "ours",
                "theirs",
                "progress",
                "no-progress",
                "overlay",
                "no-overlay",
            ],
            long_valued: &["orphan", "conflict"],
            ..NONE
        }),
        "restore" => prefix(Opts {
            flags: "SWqm",
            valued: "s",
            long: &[
                "staged",
                "worktree",
                "quiet",
                "ours",
                "theirs",
                "merge",
                "overlay",
                "no-overlay",
                "ignore-unmerged",
                "progress",
                "no-progress",
            ],
            long_valued: &["source", "conflict"],
            ..NONE
        }),
        "reset" => prefix(Opts {
            flags: "qN",
            long: &[
                "soft",
                "mixed",
                "hard",
                "merge",
                "keep",
                "quiet",
                "refresh",
                "no-refresh",
                "intent-to-add",
            ],
            ..NONE
        }),
        // Not `-s`/`-X` (a strategy may be a program), `-e`/`--edit`, or `--continue`
        // (listed, and refused: see `refused`), which runs the editor on the commit template even with no terminal, and the
        // template holds the staged diff under `commit.verbose`, as plain `commit` does.
        "merge" => prefix(Opts {
            flags: "qvn",
            valued: "m",
            long: &[
                "continue",
                "no-edit",
                "ff",
                "no-ff",
                "ff-only",
                "squash",
                "no-squash",
                "commit",
                "no-commit",
                "stat",
                "no-stat",
                "abort",
                "quit",
                "quiet",
                "verbose",
                "allow-unrelated-histories",
                "autostash",
                "no-autostash",
                "no-verify",
                "signoff",
                "progress",
                "no-progress",
            ],
            ..NONE
        }),
        // Not `-i`, `-x`/`--exec`, `--edit-todo`, `--show-current-patch` (the patch),
        // `--apply` (whose failures quote the lines they looked for), `--continue` (the
        // editor, as for `merge --continue`) or `--skip`, which goes on with the todo
        // list and opens the editor for a `reword` or `squash` left in it (both listed,
        // and refused: see `refused`).
        "rebase" => prefix(Opts {
            flags: "qvfn",
            long: &[
                "continue",
                "skip",
                "abort",
                "quit",
                "root",
                "autostash",
                "no-autostash",
                "quiet",
                "verbose",
                "keep-base",
                "no-verify",
                "verify",
                "force-rebase",
                "no-ff",
                "fork-point",
                "no-fork-point",
                "stat",
                "no-stat",
                "update-refs",
                "no-update-refs",
                "committer-date-is-author-date",
                "reset-author-date",
                "signoff",
            ],
            long_valued: &["onto"],
            ..NONE
        }),
        // Not `-e`, `--continue` or `--skip` (the last two listed, and refused: see
        // `refused`): the sequencer remembers an `-e` given when a
        // range began, and goes on to open the editor without a terminal, on a template
        // that holds the diff under `commit.verbose`.
        "cherry-pick" => prefix(Opts {
            flags: "xns",
            valued: "m",
            long: &[
                "continue",
                "skip",
                "abort",
                "quit",
                "no-commit",
                "signoff",
                "ff",
                "allow-empty",
                "allow-empty-message",
                "keep-redundant-commits",
            ],
            long_valued: &["mainline"],
            ..NONE
        }),
        // Not `-e`, `--continue` or `--skip`, as for `cherry-pick`.
        "revert" => prefix(Opts {
            flags: "ns",
            valued: "m",
            long: &[
                "continue",
                "skip",
                "abort",
                "quit",
                "no-edit",
                "no-commit",
                "signoff",
                "reference",
            ],
            long_valued: &["mainline"],
            ..NONE
        }),
        // Not `--format` (`%(contents)`, `%(raw)`), `-v` (the tag object), `-F` (a
        // file's text), `-e`, `-s` or `-u`; `-n` is left off, as a session lists tags
        // without it.
        "tag" => prefix(Opts {
            flags: "ldafi",
            valued: "m",
            long: &[
                "list",
                "delete",
                "annotate",
                "force",
                "contains",
                "no-contains",
                "merged",
                "no-merged",
                "ignore-case",
                "column",
                "no-column",
                "create-reflog",
            ],
            long_valued: &["message", "sort", "points-at"],
            ..NONE
        }),
        "fetch" => prefix(Opts {
            flags: "qvpPtfm",
            long: &[
                "all",
                "prune",
                "no-prune",
                "prune-tags",
                "tags",
                "no-tags",
                "quiet",
                "verbose",
                "dry-run",
                "force",
                "multiple",
                "atomic",
                "unshallow",
                "progress",
                "no-progress",
                "set-upstream",
                "write-fetch-head",
                "no-write-fetch-head",
            ],
            long_valued: &["depth", "deepen", "jobs"],
            ..NONE
        }),
        "pull" => prefix(Opts {
            flags: "qvn",
            long: &[
                "rebase",
                "no-rebase",
                "ff",
                "no-ff",
                "ff-only",
                "quiet",
                "verbose",
                "autostash",
                "no-autostash",
                "no-edit",
                "stat",
                "no-stat",
                "squash",
                "no-squash",
                "commit",
                "no-commit",
                "tags",
                "no-tags",
                "prune",
                "no-prune",
                "all",
                "unshallow",
                "verify",
                "no-verify",
                "progress",
                "no-progress",
                "set-upstream",
                "signoff",
                "allow-unrelated-histories",
            ],
            long_valued: &["depth"],
            ..NONE
        }),
        "push" => prefix(Opts {
            flags: "ufnqvd",
            long: &[
                "set-upstream",
                "force",
                "force-with-lease",
                "force-if-includes",
                "dry-run",
                "quiet",
                "verbose",
                "delete",
                "tags",
                "follow-tags",
                "no-verify",
                "verify",
                "atomic",
                "porcelain",
                "progress",
                "no-progress",
            ],
            ..NONE
        }),
        // Not `--header`, `--pretty`, `--format` or `--objects`.
        "rev-list" => Some((
            Opts {
                valued: "n",
                long: &[
                    "all",
                    "count",
                    "reverse",
                    "first-parent",
                    "no-merges",
                    "merges",
                    "abbrev-commit",
                    "topo-order",
                    "date-order",
                    "left-right",
                    "left-only",
                    "right-only",
                    "branches",
                    "tags",
                    "remotes",
                    "ancestry-path",
                    "boundary",
                    "not",
                    "parents",
                    "children",
                    "timestamp",
                ],
                long_valued: &[
                    "max-count",
                    "skip",
                    "since",
                    "until",
                    "after",
                    "before",
                    "author",
                    "committer",
                    "grep",
                ],
                numeric: true,
                ..NONE
            },
            true,
        )),
        // Not `--format`, `--eol` or `-X`/`--exclude-from` (a file).
        "ls-files" => prefix(Opts {
            flags: "cdmoisukzt",
            valued: "x",
            long: &[
                "cached",
                "deleted",
                "modified",
                "others",
                "ignored",
                "stage",
                "unmerged",
                "killed",
                "directory",
                "no-empty-directory",
                "exclude-standard",
                "full-name",
                "error-unmatch",
                "abbrev",
                "deduplicate",
                "sparse",
            ],
            long_valued: &["exclude"],
            ..NONE
        }),
        // Not `--format`.
        "ls-tree" => prefix(Opts {
            flags: "rtdlz",
            long: &[
                "name-only",
                "name-status",
                "object-only",
                "full-name",
                "full-tree",
                "abbrev",
                "long",
            ],
            ..NONE
        }),
        // Not `-i` (interactive).
        "clean" => prefix(Opts {
            flags: "nfdxXq",
            valued: "e",
            long: &["dry-run", "force", "quiet"],
            long_valued: &["exclude"],
            ..NONE
        }),
        "mv" => prefix(Opts {
            flags: "fknv",
            long: &["force", "dry-run", "verbose"],
            ..NONE
        }),
        // Not `--pathspec-from-file`.
        "rm" => prefix(Opts {
            flags: "rfnq",
            long: &[
                "cached",
                "force",
                "dry-run",
                "quiet",
                "ignore-unmatch",
                "sparse",
            ],
            ..NONE
        }),
        "describe" => prefix(Opts {
            long: &[
                "all",
                "tags",
                "contains",
                "abbrev",
                "long",
                "always",
                "dirty",
                "broken",
                "exact-match",
                "first-parent",
                "candidates",
            ],
            long_valued: &["match", "exclude"],
            ..NONE
        }),
        "merge-base" => prefix(Opts {
            flags: "a",
            long: &["all", "octopus", "independent", "is-ancestor", "fork-point"],
            ..NONE
        }),
        "symbolic-ref" => prefix(Opts {
            flags: "qd",
            valued: "m",
            long: &["quiet", "delete", "short", "no-recurse"],
            ..NONE
        }),
        // Not `--stdin` (its lines come back in errors).
        "update-ref" => prefix(Opts {
            flags: "d",
            valued: "m",
            long: &["no-deref", "create-reflog"],
            ..NONE
        }),
        "gc" => prefix(Opts {
            flags: "q",
            long: &[
                "aggressive",
                "auto",
                "prune",
                "no-prune",
                "quiet",
                "force",
                "keep-largest-pack",
            ],
            ..NONE
        }),
        // Not `-w`/`--web` or `-i`/`--info`.
        "help" => prefix(Opts {
            flags: "agcm",
            long: &["all", "guides", "config", "man"],
            ..NONE
        }),
        // Every subcommand's options at once; a subcommand word is an operand.
        "worktree" => prefix(Opts {
            flags: "fdqvnz",
            valued: "bB",
            long: &[
                "detach",
                "force",
                "lock",
                "porcelain",
                "verbose",
                "quiet",
                "track",
                "no-track",
                "checkout",
                "no-checkout",
                "orphan",
                "guess-remote",
                "no-guess-remote",
                "dry-run",
            ],
            long_valued: &["expire", "reason"],
            ..NONE
        }),
        _ => None,
    }
}

/// An option a quiet entry lists only so that an abbreviation resolves as git resolves it
/// (`cherry-pick --s` is ambiguous, `merge --co` too), and that makes the form a reader.
fn refused(sub: &str, name: &str) -> bool {
    matches!(
        (sub, name),
        ("merge", "continue") | ("rebase" | "cherry-pick" | "revert", "continue" | "skip")
    )
}

/// `log` and the `reflog` that shows: only options that print no patch, notes or other
/// file contents, written in full (the revision options are never abbreviated). Not
/// `-p`, `-u`, `-m`, `-c`, `--cc`, `--dd`, `-L`, `--remerge-diff`, `--notes` or any other
/// diff or notes option.
const LOG_OPTS: Opts = Opts {
    valued: "n",
    long: &[
        "oneline",
        "graph",
        "decorate",
        "no-decorate",
        "all",
        "branches",
        "tags",
        "remotes",
        "stat",
        "shortstat",
        "name-only",
        "name-status",
        "format",
        "pretty",
        "first-parent",
        "no-merges",
        "merges",
        "reverse",
        "follow",
        "abbrev-commit",
        "no-abbrev-commit",
        "left-right",
        "topo-order",
        "date-order",
        "source",
        "no-notes",
        "all-match",
        "invert-grep",
        "regexp-ignore-case",
        "no-color",
        "ancestry-path",
        "boundary",
    ],
    long_valued: &[
        "max-count",
        "skip",
        "author",
        "committer",
        "since",
        "until",
        "after",
        "before",
        "grep",
        "date",
    ],
    numeric: true,
    ..NONE
};

/// The pretty formats built into git. Any other name may be a `pretty.<name>` alias.
const PRETTY_NAMES: &[&str] = &[
    "oneline",
    "short",
    "medium",
    "full",
    "fuller",
    "reference",
    "raw",
];

/// Whether a `--format`/`--pretty` value prints no notes: a built-in format, or a format
/// string with no `%N` (with or without a `+`, `-` or space modifier).
fn quiet_format(value: Option<&str>) -> bool {
    let Some(v) = value else {
        return true;
    };
    if PRETTY_NAMES.contains(&v) {
        return true;
    }
    let text = v
        .strip_prefix("format:")
        .or_else(|| v.strip_prefix("tformat:"))
        .unwrap_or(v);
    if !text.contains('%') && text.len() == v.len() {
        // Neither a built-in nor a format string: a `pretty.<name>` alias.
        return false;
    }
    let b = text.as_bytes();
    !b.iter().enumerate().any(|(i, &c)| {
        c == b'%' && {
            let mut j = i + 1;
            if matches!(b.get(j), Some(b'+' | b'-' | b' ')) {
                j += 1;
            }
            b.get(j) == Some(&b'N')
        }
    })
}

/// `log` (`notes`: its default format prints the notes, which may hold a blob's text,
/// so a format must be named or `--no-notes` given) and the reflog's show.
fn quiet_log(args: &[String], notes: bool) -> bool {
    let Some(p) = parse_as(&LOG_OPTS, args, true) else {
        return false;
    };
    let formats_quiet = p
        .longs
        .iter()
        .filter(|(n, _)| matches!(*n, "format" | "pretty"))
        .all(|(n, v)| (*n == "pretty" || v.is_some()) && quiet_format(v.as_deref()));
    let named = p
        .longs
        .iter()
        .any(|(n, _)| matches!(*n, "oneline" | "format" | "pretty" | "no-notes"));
    formats_quiet && (!notes || named)
}

/// Whether `git SUB REST` (after its global options) prints no file contents.
pub(crate) fn quiet_form(sub: &str, rest: &[String]) -> bool {
    let first = rest.first().map(String::as_str);
    match sub {
        // Every option is quiet.
        "rev-parse" | "init" | "version" => true,
        "log" => quiet_log(rest, true),
        "reflog" => match first {
            Some("show") => quiet_log(&rest[1..], false),
            Some("expire") => parse(
                &Opts {
                    flags: "n",
                    long: &[
                        "all",
                        "rewrite",
                        "updateref",
                        "stale-fix",
                        "dry-run",
                        "verbose",
                        "single-worktree",
                    ],
                    long_valued: &["expire", "expire-unreachable"],
                    ..NONE
                },
                &rest[1..],
            )
            .is_some(),
            Some("delete") => parse(
                &Opts {
                    flags: "n",
                    long: &["rewrite", "updateref", "dry-run", "verbose"],
                    ..NONE
                },
                &rest[1..],
            )
            .is_some(),
            Some("exists" | "list") => parse(&NONE, &rest[1..]).is_some(),
            _ => quiet_log(rest, false),
        },
        // `push` (also bare, or options first), `pop`, `apply`, `drop` and `list`; not
        // `show`, a patch option, or `--pathspec-from-file`.
        "stash" => {
            let (o, args) = match first {
                Some("pop" | "apply") => (
                    Opts {
                        flags: "q",
                        long: &["index", "quiet"],
                        ..NONE
                    },
                    &rest[1..],
                ),
                Some("drop") => (
                    Opts {
                        flags: "q",
                        long: &["quiet"],
                        ..NONE
                    },
                    &rest[1..],
                ),
                Some("list") => (NONE, &rest[1..]),
                Some(f) if f != "push" && !f.starts_with('-') => return false,
                _ => (
                    Opts {
                        flags: "ukaqS",
                        valued: "m",
                        long: &[
                            "include-untracked",
                            "keep-index",
                            "no-keep-index",
                            "all",
                            "quiet",
                            "staged",
                        ],
                        long_valued: &["message"],
                        ..NONE
                    },
                    if first == Some("push") {
                        &rest[1..]
                    } else {
                        rest
                    },
                ),
            };
            parse(&o, args).is_some()
        }
        "config" => quiet_config(rest),
        // Bare, or a subcommand that changes the remotes and prints no URL. Not `-v`,
        // `get-url`, `show` or `prune`, which print a remote's URL as written, credentials
        // included, from whatever file the config includes; nor `update` (a fetch), or
        // any option after the subcommand (`add -f` fetches).
        "remote" => parse(&NONE, rest).is_some_and(|p| {
            matches!(
                p.operands.first().map(|o| o.as_str()),
                None | Some(
                    "add" | "rename" | "remove" | "rm" | "set-url" | "set-head" | "set-branches"
                )
            )
        }),
        "commit" => {
            let Some((o, _)) = quiet_opts(sub) else {
                return false;
            };
            // With no message given, an editor opens on a template (with the diff under
            // `commit.verbose`).
            parse(&o, rest).is_some_and(|p| {
                p.shorts.iter().any(|(f, _)| *f == 'm')
                    || p.longs
                        .iter()
                        .any(|(n, _)| matches!(*n, "message" | "no-edit"))
            })
        }
        _ => quiet_opts(sub).is_some_and(|(o, exact)| {
            parse_as(&o, rest, exact).is_some_and(|p| !p.longs.iter().any(|(n, _)| refused(sub, n)))
        }),
    }
}

/// `git config` reading: `get`, `list`, `--get*`, `--list`, or one key, with
/// `--no-includes` written in full; not `--file`, `--blob` (any file or blob read as
/// config), `--edit` or a write. Without `--no-includes` git follows `include.path` and
/// `includeIf`, and prints an included file's values without naming the file.
fn quiet_config(rest: &[String]) -> bool {
    const READS: Opts = Opts {
        flags: "lz",
        long: &[
            "no-includes",
            "list",
            "get",
            "get-all",
            "get-regexp",
            "global",
            "local",
            "system",
            "worktree",
            "show-origin",
            "show-scope",
            "name-only",
            "null",
            "bool",
            "int",
            "bool-or-int",
            "path",
            "all",
            "regexp",
        ],
        long_valued: &["type", "default"],
        ..NONE
    };
    let Some(p) = parse(&READS, rest) else {
        return false;
    };
    // `--includes` is not on the list, so a later one cannot turn includes back on.
    if !rest
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--no-includes")
    {
        return false;
    }
    let action = p.shorts.iter().any(|(f, _)| *f == 'l')
        || p.longs
            .iter()
            .any(|(n, _)| matches!(*n, "list" | "get" | "get-all" | "get-regexp"));
    match p.operands.first().map(|o| o.as_str()) {
        Some("get" | "list") => true,
        _ if action => true,
        // `git config KEY` reads; `git config KEY VALUE` writes.
        Some(_) => p.operands.len() == 1,
        None => false,
    }
}

/// Whether a config key, set for one run, cannot change what a quiet form prints:
/// `user.*`, `color.*`, `advice.*` and `core.quotePath`. Sections and variable names
/// ignore case.
pub(crate) fn quiet_config_key(key: &str) -> bool {
    if is_dynamic(key) {
        return false;
    }
    let Some((section, rest)) = key.split_once('.') else {
        return false;
    };
    let section = section.to_lowercase();
    let var = rest.rsplit('.').next().unwrap_or(rest).to_lowercase();
    if section.is_empty() || var.is_empty() {
        return false;
    }
    match section.as_str() {
        "user" | "color" | "advice" => true,
        "core" => rest.to_lowercase() == "quotepath",
        _ => false,
    }
}

/// Whether the variables set for a git command leave its output as it would be: none
/// that git or its pager and editor read, except the author and committer identity and
/// `GIT_CONFIG_COUNT` with every `GIT_CONFIG_KEY_<n>` below it set here to a quiet key.
pub(crate) fn quiet_env(vars: &[(String, Option<String>)]) -> bool {
    let value = |name: &str| {
        vars.iter()
            .find(|(n, _)| n == name)
            .and_then(|(_, v)| v.as_deref())
    };
    vars.iter().all(|(name, v)| {
        let name = name.as_str();
        if let Some(n) = name.strip_prefix("GIT_CONFIG_KEY_") {
            return !n.is_empty()
                && n.bytes().all(|b| b.is_ascii_digit())
                && v.as_deref().is_some_and(quiet_config_key);
        }
        if name.starts_with("GIT_CONFIG_VALUE_") {
            return true;
        }
        if name == "GIT_CONFIG_COUNT" {
            let Some(count) = v
                .as_deref()
                .filter(|c| !c.is_empty() && c.len() < 4 && c.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|c| c.parse::<usize>().ok())
            else {
                return false;
            };
            return (0..count)
                .all(|i| value(&format!("GIT_CONFIG_KEY_{i}")).is_some_and(quiet_config_key));
        }
        if matches!(
            name,
            "GIT_AUTHOR_NAME"
                | "GIT_AUTHOR_EMAIL"
                | "GIT_AUTHOR_DATE"
                | "GIT_COMMITTER_NAME"
                | "GIT_COMMITTER_EMAIL"
                | "GIT_COMMITTER_DATE"
        ) {
            return true;
        }
        !(name.starts_with("GIT_")
            || matches!(
                name,
                "HOME"
                    | "XDG_CONFIG_HOME"
                    | "PAGER"
                    | "LESS"
                    | "LESSOPEN"
                    | "LESSCLOSE"
                    | "EDITOR"
                    | "VISUAL"
            )
            || name.ends_with("_PAGER")
            || name.ends_with("_EDITOR"))
    })
}

/// Whether `git ARGS`, run with `vars` set, may print file contents from the
/// repository: anything but a quiet form under quiet global options and variables.
pub(crate) fn reads_content(args: &[String], vars: &[(String, Option<String>)]) -> bool {
    if !quiet_env(vars) {
        return true;
    }
    let g = crate::denied::git_args(args);
    if g.unknown {
        return true;
    }
    let quiet_global = |(flag, value): &(String, Option<String>)| match flag.as_str() {
        "-C"
        | "--git-dir"
        | "--work-tree"
        | "--no-pager"
        | "-P"
        | "--no-optional-locks"
        | "--no-advice"
        | "--version"
        | "--help" => true,
        "-c" | "--config-env" => value
            .as_deref()
            .is_some_and(|v| quiet_config_key(v.split_once('=').map_or(v, |(k, _)| k))),
        _ => false,
    };
    if !g.globals.iter().all(quiet_global) {
        return true;
    }
    match g.sub {
        Some(i) => !quiet_form(&args[i], &args[i + 1..]),
        // No subcommand: git prints its usage or version.
        None => false,
    }
}

/// Whether `sub` reads its operands only as pathspecs, so that a `:`-led operand
/// before `--` is magic. Any other subcommand first reads `:NAME` as a revision, the
/// index entry `NAME`, where git reads no magic (`git show :_config.yml`).
pub(crate) fn pathspec_operands(sub: &str) -> bool {
    matches!(
        sub,
        "add" | "status" | "ls-files" | "rm" | "clean" | "commit" | "restore"
    )
}

/// Whether `word`, an option of `sub`, certainly leaves the next word alone: an option on
/// `sub`'s quiet list that takes no value, written in full; a cluster of such short
/// flags, or one that ends in a flag whose value is attached; or `--name=value`. An
/// option off the list, or an abbreviation, may take the next word as its value.
pub(crate) fn takes_no_value(sub: &str, word: &str) -> bool {
    let Some((o, _)) = quiet_opts(sub) else {
        return false;
    };
    if let Some(long) = word.strip_prefix("--") {
        return match long.split_once('=') {
            Some((name, _)) => !name.is_empty(),
            None => o.long.contains(&long),
        };
    }
    let Some(body) = word.strip_prefix('-').filter(|b| !b.is_empty()) else {
        return false;
    };
    for (k, flag) in body.char_indices() {
        if o.attached.contains(flag) {
            return true;
        }
        if o.valued.contains(flag) {
            return k + flag.len_utf8() < body.len();
        }
        if !o.flags.contains(flag) {
            return false;
        }
    }
    true
}

/// A pathspec's magic, as git reads it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Magic {
    /// It had any magic.
    pub any: bool,
    pub icase: bool,
    pub glob: bool,
    pub literal: bool,
    /// Magic git does not know, a missing `)`, or a short form git refuses: git stops,
    /// and the policy cannot tell what the rest names.
    pub unknown: bool,
}

/// A `:`-led pathspec split into its magic and the path that follows: long magic
/// `:(top,icase,...)`, or short magic `:/`, `:!` and `:^`, optionally closed by `:`.
pub(crate) fn pathspec_magic_of(word: &str) -> (Magic, &str) {
    let Some(after) = word.strip_prefix(':') else {
        return (Magic::default(), word);
    };
    let mut m = Magic {
        any: true,
        ..Magic::default()
    };
    if let Some(long) = after.strip_prefix('(') {
        let Some((words, rest)) = long.split_once(')') else {
            m.unknown = true;
            return (m, "");
        };
        for w in words.split(',') {
            match w {
                "" | "top" | "exclude" => {}
                "icase" => m.icase = true,
                "glob" => m.glob = true,
                "literal" => m.literal = true,
                w if w.starts_with("attr:") || w.starts_with("prefix:") => {}
                _ => m.unknown = true,
            }
        }
        return (m, rest);
    }
    for (i, ch) in after.char_indices() {
        match ch {
            ':' => return (m, &after[i + 1..]),
            '/' | '!' | '^' => {}
            // Characters git reserves for magic it has not implemented: it stops.
            '-' | '@' | '~' | '_' | '#' | '%' | '=' | ',' | '\'' | ';' | '<' | '&' | '"' | '`' => {
                m.unknown = true;
                return (m, &after[i + 1..]);
            }
            _ => return (m, &after[i..]),
        }
    }
    (m, "")
}

#[cfg(test)]
mod tests {
    use super::{Magic, pathspec_magic_of, quiet_config_key, quiet_env, reads_content};

    fn words(cmd: &str) -> Vec<String> {
        cmd.split_whitespace().map(str::to_owned).collect()
    }

    fn reads(cmd: &str) -> bool {
        reads_content(&words(cmd), &[])
    }

    fn vars(list: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
        list.iter()
            .map(|(n, v)| (n.to_string(), Some(v.to_string())))
            .collect()
    }

    /// One or more quiet forms per entry of the table, and for each a form one option
    /// off its list: removing an entry makes its quiet forms readers.
    #[test]
    fn each_quiet_form_is_quiet_and_an_option_off_its_list_reads() {
        let pairs: &[(&[&str], &[&str])] = &[
            (
                &[
                    "status",
                    "status -sb",
                    "status --porcelain=v2 -uno",
                    "status --shor",
                ],
                &[
                    "status -v",
                    "status --verbose",
                    "status --verb",
                    "status --sh",
                ],
            ),
            (
                &["add f", "add -A", "add --chmod +x f", "add --dry-run ."],
                &[
                    "add -p",
                    "add -i",
                    "add -e",
                    "add --pa",
                    "add --pathspec-from-file=x",
                ],
            ),
            (
                &[
                    "commit -m x",
                    "commit -am x",
                    "commit --amend --no-edit",
                    "commit --message=x",
                ],
                &[
                    "commit",
                    "commit -v -m x",
                    "commit -p -m x",
                    "commit --interactive",
                    "commit -F f",
                    "commit -t f -m x",
                    "commit -e -m x",
                    "commit -c HEAD",
                ],
            ),
            (
                &[
                    "branch",
                    "branch -a -vv",
                    "branch --sort=-committerdate",
                    "branch -u origin/x",
                ],
                &["branch --format=%(raw)", "branch --edit-description"],
            ),
            (
                &["switch x", "switch -c x", "switch --detach x"],
                &["switch --frob"],
            ),
            (
                &["checkout x", "checkout -b x", "checkout -- f"],
                &[
                    "checkout -p",
                    "checkout --patch",
                    "checkout --pathspec-from-file=x",
                ],
            ),
            (
                &["restore f", "restore --staged f", "restore -s HEAD f"],
                &["restore -p", "restore --patch"],
            ),
            (
                &["reset", "reset --hard", "reset -q HEAD~1"],
                &["reset -p", "reset --patch"],
            ),
            (
                &["merge x", "merge --no-ff -m x y", "merge --abort"],
                &[
                    "merge -s ours x",
                    "merge -X ours x",
                    "merge -e x",
                    "merge --continue",
                    "merge --con",
                    // Ambiguous in git (`--commit`, `--continue`): it refuses.
                    "merge --co",
                ],
            ),
            (
                &[
                    "rebase main",
                    "rebase --abort",
                    "rebase --quit",
                    "rebase --onto a b",
                ],
                &[
                    "rebase --skip",
                    "rebase --sk",
                    "rebase --co",
                    "rebase --continue",
                    "rebase --cont",
                    "rebase -i main",
                    "rebase --interactive",
                    "rebase -x make",
                    "rebase --exec make",
                    "rebase --show-current-patch",
                    "rebase --apply main",
                    "rebase --edit-todo",
                ],
            ),
            (
                &[
                    "cherry-pick abc",
                    "cherry-pick -x abc",
                    "cherry-pick --abort",
                    "cherry-pick --quit",
                ],
                &[
                    "cherry-pick -e abc",
                    "cherry-pick --continue",
                    "cherry-pick --cont",
                    "cherry-pick --skip",
                    "cherry-pick --sk",
                    // Ambiguous in git (`--skip`, `--signoff`, `--strategy`): it refuses.
                    "cherry-pick --s",
                ],
            ),
            (
                &[
                    "revert abc",
                    "revert --no-edit abc",
                    "revert --abort",
                    "revert --quit",
                ],
                &[
                    "revert -e abc",
                    "revert --continue",
                    "revert --cont",
                    "revert --skip",
                    "revert --s",
                ],
            ),
            (
                &["tag", "tag -l", "tag -a v1 -m x", "tag -d v1"],
                &[
                    "tag -n",
                    "tag -n5",
                    "tag --format=%(contents)",
                    "tag -v v1",
                    "tag -F f v1",
                    "tag -s v1",
                ],
            ),
            (
                &["fetch", "fetch --all --prune", "fetch -p origin"],
                &["fetch --upload-pack=x"],
            ),
            (
                &["pull", "pull --rebase", "pull --ff-only"],
                &["pull --upload-pack=x", "pull -s ours"],
            ),
            (
                &["push", "push -u origin x", "push --force-with-lease"],
                &["push --receive-pack=x"],
            ),
            (
                &[
                    "remote",
                    "remote add origin u",
                    "remote rename a b",
                    "remote remove a",
                    "remote rm a",
                    "remote set-url origin u",
                    "remote set-head origin main",
                    "remote set-branches origin main",
                ],
                // A remote's URL as written, credentials included, from whatever file the
                // config includes (fetch, pull and push print it without credentials).
                &[
                    "remote add -f origin u",
                    "remote -v",
                    "remote --verbose",
                    "remote get-url origin",
                    "remote show origin",
                    "remote show -n origin",
                    "remote prune origin",
                    "remote update",
                    "remote frob",
                ],
            ),
            (&["rev-parse HEAD", "rev-parse --anything --at-all"], &[]),
            (
                &[
                    "rev-list --count HEAD",
                    "rev-list -n 3 HEAD",
                    "rev-list -5 HEAD",
                ],
                &[
                    "rev-list --header HEAD",
                    "rev-list --pretty HEAD",
                    "rev-list --format=%B HEAD",
                    "rev-list --objects HEAD",
                    "rev-list --cou HEAD",
                ],
            ),
            (
                &[
                    "ls-files",
                    "ls-files -s",
                    "ls-files --others --exclude-standard",
                ],
                &[
                    "ls-files --format=%(objectname)",
                    "ls-files -X f",
                    "ls-files --exclude-from=f",
                    "ls-files --eol",
                ],
            ),
            (
                &["ls-tree -r HEAD", "ls-tree --name-only HEAD"],
                &["ls-tree --format=%(objectname) HEAD"],
            ),
            (
                &["clean -n", "clean -fdx"],
                &["clean -i", "clean --interactive"],
            ),
            (&["mv a b", "mv -f a b"], &["mv --frob a b"]),
            (
                &["rm f", "rm --cached -r d"],
                &["rm --pathspec-from-file=x"],
            ),
            (
                &["describe", "describe --tags --always"],
                &["describe --frob"],
            ),
            (
                &["merge-base a b", "merge-base --is-ancestor a b"],
                &["merge-base --frob a b"],
            ),
            (
                &["symbolic-ref HEAD", "symbolic-ref --short HEAD"],
                &["symbolic-ref --frob HEAD"],
            ),
            (
                &["update-ref refs/heads/x HEAD", "update-ref -d refs/heads/x"],
                &["update-ref --stdin"],
            ),
            (&["gc", "gc --auto", "gc --prune=now"], &["gc --frob"]),
            (
                &["help", "help -a", "help log"],
                &["help -w log", "help --web log", "help -i log"],
            ),
            (
                &[
                    "worktree list",
                    "worktree add -b x ../w",
                    "worktree remove --force w",
                ],
                &["worktree add --frob ../w"],
            ),
            (&["init", "init -q x", "init --anything"], &[]),
            (&["version", "version --build-options"], &[]),
        ];
        for (quiet, off) in pairs {
            for cmd in *quiet {
                assert!(!reads(cmd), "quiet: git {cmd}");
            }
            for cmd in *off {
                assert!(reads(cmd), "reader: git {cmd}");
            }
        }
    }

    /// `log` must name a format (its default prints notes, which may be a blob's text),
    /// takes only options that print no patch, written in full, and a format with no
    /// `%N`; the reflog's show prints no notes by default.
    #[test]
    fn log_and_reflog_need_a_quiet_format() {
        for cmd in [
            "log --oneline",
            "log --oneline -5",
            "log --oneline -n 3 --graph --decorate --all",
            "log --format=%H%x09%s",
            "log --format=tformat:%h",
            "log --pretty",
            "log --pretty=medium --stat",
            "log --pretty=fuller",
            "log --no-notes",
            "log --oneline --author x --since=1.week",
            "log --oneline -- docs",
            "reflog",
            "reflog -5",
            "reflog show --oneline",
            "reflog main",
            "reflog expire --all",
            "reflog expire --expire=now --all",
            "reflog delete HEAD@{1}",
            "reflog exists HEAD",
            "reflog list",
        ] {
            assert!(!reads(cmd), "quiet: git {cmd}");
        }
        for cmd in [
            "log",
            "log -5",
            "log --stat",
            "log --oneline -p",
            "log --oneline -u",
            "log --oneline --patch",
            "log --oneline --pat",
            "log --oneline --dd",
            "log --oneline --cc",
            "log --oneline -m",
            "log --oneline -c",
            "log --oneline --remerge-diff",
            "log --oneline -L1,2:f",
            "log --oneline --notes",
            "log --oneline --show-notes",
            "log --onel",
            "log --oneline --stat-count=3",
            "log --format=%N",
            "log --format=%+N",
            "log --format=%-N",
            "log --format=tformat:%N",
            "log --format",
            "log --pretty=myalias",
            "log --format=oneline-ish",
            "reflog -p",
            "reflog --format=%N",
            "reflog show -p",
            "reflog expire --frob",
            "reflog delete --frob x",
            "reflog exists -p",
        ] {
            assert!(reads(cmd), "reader: git {cmd}");
        }
        // The space modifier, in one word.
        assert!(reads_content(&["log".into(), "--format=% N".into()], &[]));
        assert!(!reads_content(&["log".into(), "--format=% H".into()], &[]));
    }

    /// `stash` with no subcommand or options first is `push`; `pop`, `apply`, `drop` and
    /// `list` are quiet; `show`, any other subcommand and any patch option read.
    #[test]
    fn stash_forms() {
        for cmd in [
            "stash",
            "stash -u",
            "stash -- f",
            "stash push -m x",
            "stash push --keep-index",
            "stash pop",
            "stash pop --index",
            "stash apply -q",
            "stash drop",
            "stash list",
        ] {
            assert!(!reads(cmd), "quiet: git {cmd}");
        }
        for cmd in [
            "stash show",
            "stash show -p",
            "stash -p",
            "stash push -p",
            "stash push --patch",
            "stash push --pathspec-from-file=x",
            "stash list -p",
            "stash list --oneline",
            "stash pop -p",
            "stash drop --index",
            "stash save x",
            "stash branch x",
            "stash create",
        ] {
            assert!(reads(cmd), "reader: git {cmd}");
        }
    }

    /// `config` reads only, and only with `--no-includes` written in full: never a file,
    /// a blob, an included file, an editor or a write.
    #[test]
    fn config_reads_only() {
        for cmd in [
            "config --no-includes user.name",
            "config --no-includes --get user.email",
            "config --get-all --no-includes remote.origin.fetch",
            "config --no-includes --get-regexp ^user",
            "config --no-includes --list",
            "config -l --no-includes",
            "config --global --list --show-origin --no-includes",
            "config get --no-includes user.name",
            "config list --no-includes",
        ] {
            assert!(!reads(cmd), "quiet: git {cmd}");
        }
        for cmd in [
            // git follows `include.path` and `includeIf` by default: an included file's
            // values are printed without its name.
            "config user.name",
            "config --get user.email",
            "config --get-all remote.origin.fetch",
            "config --get-regexp ^user",
            "config --list",
            "config -l",
            "config --global --list --show-origin",
            "config get user.name",
            "config list",
            // Abbreviated, or turned back on.
            "config --no-inc --list",
            "config --no-includes --includes --list",
            "config --includes --no-includes --list",
            "config -- --no-includes",
            "config",
            "config user.name x",
            "config set user.name x",
            "config --unset user.name",
            "config -f f --list",
            "config --file f --list",
            "config --blob HEAD:f --list",
            "config --edit",
            "config -e",
            "config --includes --list",
        ] {
            assert!(reads(cmd), "reader: git {cmd}");
        }
    }

    /// Subcommands off the list read, whatever git ships, an alias or a program.
    #[test]
    fn a_subcommand_off_the_list_reads() {
        for cmd in [
            "show",
            "diff",
            "grep x",
            "blame f",
            "cat-file -p HEAD",
            "diff-tree -p HEAD",
            "diff-index -p HEAD",
            "diff-files -p",
            "merge-tree a b",
            "request-pull -p a .",
            "difftool",
            "difftool --tool=x",
            "mergetool",
            "mergetool -t x",
            "whatchanged",
            "shortlog",
            "cherry -v",
            "notes list",
            "for-each-ref",
            "hash-object f",
            "archive HEAD",
            "frobnicate",
            "lg",
        ] {
            assert!(reads(cmd), "reader: git {cmd}");
        }
    }

    /// Global options: only the ones that change nothing printed, and `-c` and
    /// `--config-env` with a quiet key.
    #[test]
    fn global_options_and_config_keys() {
        for cmd in [
            "status",
            "-C d status",
            "--git-dir=g status",
            "--git-dir g status",
            "--work-tree=w status",
            "--no-pager log --oneline",
            "-P status",
            "--no-optional-locks status",
            "--no-advice status",
            "--version",
            "--help",
            "-c color.ui=never status",
            "-c color.diff.meta=red status",
            "-c user.name=x commit -m x",
            "-c USER.Email=x commit -m x",
            "-c advice.detachedHead=false checkout x",
            "-c core.quotePath=false status",
            "-c core.QUOTEPATH status",
            "--config-env=color.ui=X status",
            "--config-env color.ui=X status",
        ] {
            assert!(!reads(cmd), "quiet: git {cmd}");
        }
        for cmd in [
            "--frob status",
            "-p status",
            "--paginate status",
            "--exec-path=/x status",
            "--namespace=x status",
            "--literal-pathspecs status",
            "--icase-pathspecs status",
            "--attr-source=x status",
            "-c diff.external=x status",
            "-c log.decorate=full status",
            "-c stash.showPatch=true stash list",
            "-c core.pager=cat status",
            "-c core.autocrlf=true status",
            "-c include.path=x status",
            "-c user status",
            "-c .name=x status",
            "-c $K=x status",
            "-c",
            "--config-env=diff.external=X status",
            "--config-env=log.decorate=X status",
        ] {
            assert!(reads(cmd), "reader: git {cmd}");
        }
        assert!(quiet_config_key("user.anything"));
        assert!(!quiet_config_key("core.pager"));
        assert!(!quiet_config_key("user."));
    }

    /// Variables set for the command: only the identity, and config keys that are quiet;
    /// anything else git, its pager or its editor reads makes it a reader.
    #[test]
    fn variables_set_for_the_command() {
        for set in [
            vec![],
            vars(&[("LANG", "C"), ("TZ", "UTC"), ("FOO", "1")]),
            vars(&[
                ("GIT_AUTHOR_NAME", "x"),
                ("GIT_AUTHOR_EMAIL", "x"),
                ("GIT_AUTHOR_DATE", "x"),
            ]),
            vars(&[
                ("GIT_COMMITTER_NAME", "x"),
                ("GIT_COMMITTER_EMAIL", "x"),
                ("GIT_COMMITTER_DATE", "x"),
            ]),
            vars(&[
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_CONFIG_KEY_0", "color.ui"),
                ("GIT_CONFIG_VALUE_0", "never"),
            ]),
            vars(&[
                ("GIT_CONFIG_COUNT", "2"),
                ("GIT_CONFIG_KEY_0", "user.name"),
                ("GIT_CONFIG_KEY_1", "advice.x"),
            ]),
        ] {
            assert!(quiet_env(&set), "{set:?}");
            assert!(!reads_content(&words("status"), &set), "{set:?}");
        }
        for set in [
            vars(&[
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_CONFIG_KEY_0", "diff.external"),
            ]),
            vars(&[
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_CONFIG_KEY_0", "log.decorate"),
            ]),
            vars(&[("GIT_CONFIG_COUNT", "2"), ("GIT_CONFIG_KEY_0", "color.ui")]),
            vars(&[("GIT_CONFIG_COUNT", "x")]),
            vars(&[("GIT_CONFIG_COUNT", "")]),
            vars(&[("GIT_CONFIG_KEY_0", "diff.external")]),
            vars(&[("GIT_CONFIG_KEY_", "color.ui")]),
            vars(&[("GIT_CONFIG_PARAMETERS", "'user.name'='x'")]),
            vars(&[("GIT_EXTERNAL_DIFF", "x")]),
            vars(&[("GIT_PAGER", "cat")]),
            vars(&[("GIT_ICASE_PATHSPECS", "1")]),
            vars(&[("HOME", "/tmp/h")]),
            vars(&[("XDG_CONFIG_HOME", "/tmp/h")]),
            vars(&[("PAGER", "cat")]),
            vars(&[("LESS", "x")]),
            vars(&[("LESSOPEN", "x")]),
            vars(&[("LESSCLOSE", "x")]),
            vars(&[("EDITOR", "x")]),
            vars(&[("VISUAL", "x")]),
            vars(&[("MY_PAGER", "x")]),
            vars(&[("MY_EDITOR", "x")]),
        ] {
            assert!(!quiet_env(&set), "{set:?}");
            assert!(reads_content(&words("status"), &set), "{set:?}");
        }
        // A key named without a value (`export GIT_CONFIG_KEY_0`) is not known quiet.
        assert!(!quiet_env(&[("GIT_CONFIG_KEY_0".into(), None)]));
    }

    /// Long magic words and the short forms, as git reads them.
    #[test]
    fn pathspec_magic_is_read_as_git_reads_it() {
        let m = pathspec_magic_of;
        assert_eq!(m("plain"), (Magic::default(), "plain"));
        let any = Magic {
            any: true,
            ..Magic::default()
        };
        assert_eq!(m(":(top)x"), (any, "x"));
        assert_eq!(m(":(exclude)x"), (any, "x"));
        assert_eq!(m(":(top,)x"), (any, "x"));
        assert_eq!(m(":(attr:a b)x"), (any, "x"));
        assert_eq!(m(":(prefix:0)x"), (any, "x"));
        assert_eq!(m(":(icase).ENV"), (Magic { icase: true, ..any }, ".ENV"));
        assert_eq!(m(":(glob)**/x"), (Magic { glob: true, ..any }, "**/x"));
        assert_eq!(
            m(":(literal)*"),
            (
                Magic {
                    literal: true,
                    ..any
                },
                "*"
            )
        );
        assert_eq!(
            m(":(top,icase,glob)x"),
            (
                Magic {
                    icase: true,
                    glob: true,
                    ..any
                },
                "x"
            )
        );
        let unknown = Magic {
            unknown: true,
            ..any
        };
        assert_eq!(m(":(foo)x"), (unknown, "x"));
        assert_eq!(m(":(TOP)x"), (unknown, "x"));
        assert_eq!(m(":( top)x"), (unknown, "x"));
        assert_eq!(m(":(top"), (unknown, ""));
        assert_eq!(m(":/x"), (any, "x"));
        assert_eq!(m(":!x"), (any, "x"));
        assert_eq!(m(":^x"), (any, "x"));
        assert_eq!(m(":/!:x"), (any, "x"));
        assert_eq!(m("::x"), (any, "x"));
        assert_eq!(m(":.env"), (any, ".env"));
        assert_eq!(m(":*x"), (any, "*x"));
        assert_eq!(m(":"), (any, ""));
        for c in [
            '-', '@', '~', '_', '#', '%', '=', ',', '\'', ';', '<', '&', '"', '`',
        ] {
            assert_eq!(m(&format!(":{c}x")), (unknown, "x"), "{c}");
        }
    }
}
