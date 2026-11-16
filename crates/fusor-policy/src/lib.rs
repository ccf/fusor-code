//! The permission policy that every tool call passes through.
//!
//! [`evaluate`] decides Allow, Ask or Deny from permission rules in Claude Code format,
//! the permission mode, the Denied class, secret and protected paths, and a parse of Bash
//! commands. With no OS sandbox in M0 this is the main line of defence, so whatever the
//! policy cannot fully understand resolves to Ask or Deny, never Allow.
//!
//! Automatic approval of a Bash command, by the read-only set or by any allow rule, first
//! needs the command to pass a strict lexer of Fusor's own (the `lexer` module), because
//! tree-sitter-bash splits words, lines and comments differently from Bash in places. The
//! lexer reads only plain words (`[A-Za-z0-9_./@:+,=%-]` or a whole single-quoted string),
//! blanks, the separators `&&`, `||`, `;` and `|`, and the redirects `>/dev/null`,
//! `2>/dev/null`, `&>/dev/null`, `2>&1`, `>&2` and `< PATH`. Any other byte (`\`, `$`,
//! quotes other than whole single-quoted words, `#`, `~`, globs, braces, parentheses,
//! newlines, control characters, non-ASCII) fails the gate. A command that fails it gets a
//! Non-literal Ask, so no allow rule approves it and bypass may, unless a stricter check
//! (Sticky, Deny) holds. The argv the read-only
//! set and allow rules judge comes from the lexer; tree-sitter's split must be approved
//! too, and both readings go through the secret-path, deny-rule, Denied-class and other
//! checks, which only make a verdict stricter. A script handed to `sh -c`, `eval`, `trap`,
//! `env -S` or tmux must pass the lexer too, at every level. Plan mode runs only commands that
//! pass.
//!
//! An allow rule (`Bash(git *)` included) approves git only through an allowlist (the
//! `git` module): `-C DIR`, `-c SAFE_KEY=...`, `--no-pager`, `-P` and
//! `--no-optional-locks` before one of status, log, show, diff, blame, shortlog, describe,
//! rev-parse, rev-list, ls-files, ls-tree, cat-file, branch, tag (listing), remote
//! (listing, `show`), stash, add, rm, mv, restore, checkout, switch, reset, commit, merge,
//! rebase, cherry-pick, revert, fetch, pull, grep, notes (listing, `show`), worktree
//! `list` or config (safe keys), each with its own option allowlist resolved by unique
//! prefix. Paths git writes through an option (`--output`, `-o`, `--prefix`,
//! `config --file`, `bundle create`), and the destinations of `cp`, `mv`, `install`, `ln`,
//! `rsync`, `tee`, `dd of=` and in-place `sed`/`perl`, go through the Edit-deny,
//! protected-path and outside-project checks. Where git runs is also checked on its
//! resolved path, links followed, up to the canonical project root; one that cannot be
//! resolved or resolves outside the project is Sticky, and so is any `.git` entry below
//! the root. A git command run where git may discover a repository planted
//! in the project (a directory other than `.git` with a `HEAD` entry of any kind beside
//! `objects`, `refs`, `commondir` or `gitdir`, or one holding a `.git` file, between its
//! directory and the project root), or in a directory that does not exist yet, is Sticky, and so
//! is fetching from a local path that holds a secret; fetching from any other local path
//! outside the project loses rule approval. Writing a file named `HEAD`, `commondir`,
//! `gitdir`, `config.worktree` or `packed-refs`, a `config` beside a `HEAD`, `objects` or
//! `refs` entry, anything under a directory that looks like a git directory, the `core.hooksPath`
//! directories, `.husky/`, `.githooks/` and lefthook files is a protected write.
//!
//! The read-only set allows each command an explicit list of short and long options and
//! a maximum number of operands (`-` and every word after `--` count), leaving out every
//! option that writes a file, runs a program, or reads a file other than the operands.
//!
//! Behind the gate, tree-sitter's reading also needs literal words: no parameter, command
//! or arithmetic expansion, no backtick, no process substitution, no unquoted glob and no
//! brace expansion, and redirects only to `/dev/null`, from a literal path, or between
//! descriptors. Parameter expansions other than a plain `$NAME` or `${NAME}` and `[[ -v`
//! with a non-literal operand cannot be parsed safely. A backslash-newline not preceded by
//! a blank, two word parts tree-sitter splits but Bash joins (`'.'\env`, in arguments and
//! `for` values), a `#` after an escaped blank, and any ASCII control character other than
//! newline and tab make a command unparseable. Words tree-sitter attaches to a redirect
//! after its target (`git >/dev/null push`) are the command's arguments, as in Bash.
//! ANSI-C strings (`$'\x2eenv'`) are decoded to literal words. Prefix and bare assignments
//! other than locale and display settings (`LC_*`, `LANG`, `TZ`, `NO_COLOR`, `TERM`,
//! `COLUMNS`) remove automatic approval, and so does a `cd` in a loop or function body that
//! is not to a fixed directory in the project. `git -C DIR` and `--work-tree=DIR` resolve
//! paths from DIR, and a DIR outside the project is a Sticky Ask.
//!
//! Secret paths are checked as written and with every symlink resolved, `..` targets
//! included; a link loop or unreadable link may hide a secret, so it is a Sticky Ask. A
//! recursive reader (`rg`, `grep -r`, `git diff --no-index`, `find -exec`, `fd -x` and the
//! like) given a directory that holds a secret under home, or a brace or glob operand whose
//! literal directories do, is a Sticky Ask too. Every recursive reader also scans each
//! literal directory it reads, at most 8 levels and 20,000 entries without following
//! links, and a secret-looking file (`.env`, `id_rsa*`, `*.pem`, `*.key`, `*.p12`,
//! credential files), a link out of the tree or a tree past the bound is a Sticky Ask.
//! For `rg` and `ag` without a hidden-file flag the scan skips dot-files and links, as
//! they do, unless `RIPGREP_CONFIG_PATH` or `--ignore-file` is given, or a `!` line that
//! could re-include a secret name sits in an ignore file in or above the operand, in
//! `.git/info/exclude` or in the global excludes file; with `rg -L`/`ag -f` it follows
//! links. `tar -C`, `--directory` and `--cd` (any form) are Sticky. A searcher's pattern operand is skipped only when its options are
//! walked with confidence. `@FILE` and `<FILE` inside a word are secret-checked. `trap` actions are split like `eval`, and a
//! simple `coproc` is stripped as a wrapper. Deny and ask path rules match at their anchor
//! as written and at its link-resolved form; allow rules keep the anchor as written.
//!
//! A path the session's `.fusorignore` lists (`Policy.ignored`, Ruling S13) is denied in
//! every mode, as a secret path is: as a `Read`, `Grep`, `Glob`, `Edit` or `Write` path, and
//! as any Bash word or redirect target, checked as written and with its links resolved. A
//! literal glob operand is expanded against the file system for that check, and a word
//! known only at run time has its static tails checked; a path a command builds at run time
//! is not seen, which `README.md`'s security notes state.
//!
//! An Ask has one of four strengths, which decide what the mode can do with it:
//!
//! - Plain (nothing approved the command): `bypassPermissions` allows it.
//! - Non-literal (a word known only at run time, or a command outside the strict lexer's
//!   grammar): no allow rule approves it, but
//!   `bypassPermissions`, the user's explicit choice, allows it.
//! - Protected (a write to a protected path): `bypassPermissions` allows it when someone
//!   is there to see it.
//! - Sticky: no mode allows it. This covers the Denied class, a run-time word in a
//!   Denied-class tool or a run-time command name, shells reading their script from
//!   stdin, network-socket redirects, `GLOBIGNORE`, `BASHOPTS`, `SHELLOPTS`,
//!   glob-changing `shopt` and `set` options, shells started with `-O` or with `-o` other
//!   than `pipefail`, `errexit`, `nounset` or `xtrace`, namerefs,
//!   traps on DEBUG, RETURN or ERR, recursive reads above a secret, unresolvable links, explicit ask
//!   rules and commands that cannot be parsed.
//!
//! `dontAsk` and unattended runs turn every Ask into Deny.
//!
//! The Denied class also holds `git http-push`, `git svn dcommit`, `git p4 submit`, any
//! git subcommand outside git's own list (it may be an alias), and git options that run a
//! command (`rebase --exec|-x|-i`, `bisect run`, `submodule foreach`, `difftool -x`,
//! `filter-branch`, `send-email`, `--upload-pack`, `--template`, `--trailer` and the like).
//! A `git config` write, `-c`, `--config-env` or `GIT_CONFIG_*` setting is approved only
//! for an allowlist of safe keys (`user.name`, `color.*`, `branch.*.merge` and a few more);
//! any other key, an `--edit`, a key known only at run time, or a `git config` option that
//! does not resolve by unique prefix is Denied class. So are `sudo` and `doas`, and any
//! assignment of a program-running variable (`EDITOR`, `VISUAL`, `PAGER`, `LESSOPEN`,
//! `LESSCLOSE`, `*_EDITOR`, `*_PAGER`, and `GIT_*` other than the author and committer
//! identity) as a prefix, bare, exported or `env`/`sudo` assignment.
//! `REV:PATH` and `:PATH` operands of git, `:/PATH` and `:(magic)PATH` pathspecs and every
//! word after `--` are secret- and deny-checked as paths, from each cwd, the project and
//! the enclosing repository's top; a pathspec directory that holds a secret is Sticky.
//! Every operand of a git subcommand that prints file contents counts as a pathspec, and
//! such a command run in a repository above the project that holds a secret is Sticky.
//! Variables set without `=` by `printf -v`, `read`, `mapfile`, `readarray` and
//! `export`/`declare NAME` count as assignments for the program-running check.
//!
//! git content from a source that is not already trusted needs a person: a URL or path
//! given to `fetch`, `pull` or `ls-remote`, `clone`, `remote add`/`set-url`, `submodule
//! add`, and `FETCH_HEAD` named by `checkout`, `restore`, `switch`, `merge`, `rebase`,
//! `cherry-pick` or `reset`. A remote name not configured in the project's `.git/config`
//! is Sticky, since git also resolves it as a path (`NAME.git`, `NAME/.git`). `FETCH_HEAD`
//! named by any other git subcommand loses rule approval. The paths `checkout` and
//! `restore` overwrite are writes, and so is a directory holding a protected entry; a
//! `checkout`, `restore` or `rm` pathspec with a glob or starting with `:` is a protected
//! write. Every `git mv` and `git rm` operand is a write, and so are rsync's
//! `--backup-dir`, `--log-file`, `--temp-dir`, `--partial-dir`, `--write-batch` and
//! `--only-write-batch` values and `-T`. Path names in the secret, protected, Fusor
//! directory and git-directory checks, and the `core.hooksPath` directories, are compared
//! with full Unicode case folding as APFS does (`ß` as `ss`, `ﬁ` as `fi`, the long s as
//! `s`, the Kelvin sign as `k`), and so are paths matched against deny and ask rules;
//! allow rules match as written. A recursive reader over a directory that holds paths a
//! Read deny rule covers is Sticky, so deny rules hold under bypass. `set -P` and `set -o physical` are Sticky, and
//! `cd`/`pushd` targets are also walked on their real path.
//!
//! Broad allow rules on tools such as `git`, `cp`, `mv`, `install`, `sed` and `rsync` grant
//! near-arbitrary power: they write files, run hooks and configured programs, and fetch
//! content from elsewhere. This policy narrows them where it can, but `Bash(git *)` is not
//! safe against an untrusted repository until the harness runs git with
//! `safe.bareRepository=explicit` (Task 12).
//!
//! The Denied class (`git push`, force operations, deploy tools) is found by parsing, so it
//! is a syntactic, best-effort guard. It holds against shell constructs the parser models,
//! but not against inline interpreter code such as `python3 -c '...'`, which no parse of the
//! shell can close. Under `bypassPermissions`, which the user chooses explicitly, such
//! code is approved like any other command.

mod denied;
mod evaluate;
mod git;
mod lexer;
mod overlay;
mod paths;
mod program;
mod readonly;
mod rule;
mod shell;
mod tmux;
mod worker;

pub use denied::denied_class;
pub use evaluate::{
    Access, IgnoredPaths, Operands, PathOperand, PermissionMode, Policy, ToolCall,
    UNATTENDED_PREFIX, evaluate, path_operands,
};
pub use overlay::{GrantError, GrantScope, PolicyOverlay, hash_policy_files};
pub use paths::{
    expand_braces, fold, fold_forms, home_secret_paths, is_env_name, is_secret_path, resolve_links,
    secret_file_name as is_secret_name,
};
pub use readonly::is_read_only;
pub use rule::{Rule, RuleError, RuleKind, parse_rule};
pub use shell::{Redirect, SimpleCommand, Unparseable, split_commands};
pub use worker::{
    CapabilityRuleError, LEAD_TOOLS, TOOLCHAIN_DIRS, WORKER_TOOLS, WorkerLimits,
    is_toolchain_secret, toolchain_dirs,
};
