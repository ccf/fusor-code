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
            let name = resolve(word, &names)?;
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
