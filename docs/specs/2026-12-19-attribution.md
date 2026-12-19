# Commit and pull-request attribution

**Status** Built, 2026-12-19. Code references are to `ab21c218` plus this change.

## Summary

When Fusor helps make a commit or open a pull request, the result names Fusor, so Fusor shows
as a contributor on GitHub. A commit message ends with a trailer and a pull-request body ends
with a line: `Co-Authored-By: Fusor <noreply@fusorcode.ai>` and
`🤖 Generated with [Fusor](https://github.com/ccf/fusor-code)`. Fusor names only itself, not
the models behind a run. Either text can be replaced or turned off.

## The commits in a Fusor run

A run makes two kinds of commit.

**Private commits.** Fusor keeps its own Git history in the harness repository, outside the
person's checkout. Landing a sidekick's work copies files into the person's working tree and
never moves their branch, so none of these reach the person's history. They carry no
attribution:

| Commit | Made by |
|---|---|
| Snapshot of the person's tree | `crates/fusor-git/src/snapshot.rs` |
| Capture of a task's work | `crates/fusor-git/src/snapshot.rs` |
| Lead edits (ungated) | `crates/fusor-supervisor/src/supervisor.rs` |
| Integration of a task, with `Fusor-Task` and `Fusor-Patch-Id` | `crates/fusor-supervisor/src/queue.rs` |
| Sync after a landing | `crates/fusor-supervisor/src/landing.rs` |
| Revert of a landing | `crates/fusor-supervisor/src/landing.rs` |
| Gate commit | `crates/fusor-supervisor/src/gates.rs` |

**Commits and pull requests the model makes.** The lead, or a sidekick, may run `git commit`,
`git push` or `gh pr create` through the shell tool when the person asks and the permission
rules allow it. These are attributed through instructions, not code.

## What the model is told

Both the lead's and every sidekick's system prompt carry one attribution block after the base
prompt (and the delegation prompt or plan) and before the instruction files
(`crates/fusor-agent/src/prompt.rs`). It says:

- treat the lines as literal text, quote them safely, and follow the permission rules;
- if it commits, end the commit message with the configured trailers after a blank line, and
  never rewrite an existing commit to add them;
- if it opens a pull request, end the body with the configured line.

When a field is off, the block says nothing about it. When both are off, there is no block.
The text is fixed for the launch, so it sits in the cached prefix and does not change between
turns or between two sidekick briefs. Changing the setting changes the prefix once, at the
next launch. A sidekick's base prompt still tells it never to push. A commit it makes in its
own checkout lands as files, so its message does not reach the person's history; the
instruction matters for a sidekick with remote access that is asked to push or open a pull
request.

## What a person sees

- A commit the model makes ends with the trailer, and GitHub lists Fusor as a co-author.
- A pull request the model opens ends with the line.
- `fusor config report` shows `attribution.commit` and `attribution.pr` with their values
  (or `off`) and the file each came from, or `built-in default`. `--json` gives
  `{"attribution": {"commit": {"value", "file"}, "pr": {"value", "file"}}}`.

## The setting

```json
{ "attribution": { "commit": "Co-Authored-By: Fusor <noreply@fusorcode.ai>", "pr": "" } }
```

- A missing field means the default. `""` turns that field off. Any other string replaces it.
- Settable in `~/.fusor/settings.json`, `.fusor/settings.json`, `.fusor/settings.local.json`
  and the `--settings` file, and a repository file may set it. Each field is resolved
  separately, highest first: managed policy, `--settings`, repository local, repository shared,
  personal, built-in default.
- Managed policy is Claude Code's own managed-settings file, so only its opt-outs apply:
  `includeCoAuthoredBy: false` or `attribution.commit: ""` turns the commit trailer off, and
  `attribution.pr: ""` turns the pull-request line off. Claude's `attribution.commit` takes
  precedence over `includeCoAuthoredBy`, so a text beside `includeCoAuthoredBy: false` is no
  opt-out. A managed opt-out outranks every other source. A managed text names another tool:
  it is not applied and not reported.
- Claude Code's `attribution` and `includeCoAuthoredBy` in `.claude` files apply only through
  the one-time carry-over below.
- Validation (`crates/fusor-config/src/attribution.rs`): `pr` is one line; `commit` is one to
  eight `Token: value` trailer lines, where the token is letters, digits and hyphens. A line in
  either field has at most 200 characters and no control characters, line separators,
  direction marks or isolates (U+061C, U+200E–200F, U+2028–202E, U+2066–2069) or zero-width
  characters (U+200B–200D, U+2060, U+FEFF). A repeated trailer line is kept once. An invalid
  field, or an `attribution` that is not an object, is reported once with its file, at launch
  and in `fusor config report`, and is ignored: the next source down decides that field, and
  the built-in default applies only when no source has a valid value. An invalid value never
  turns attribution back on over a lower opt-out.

## Carry-over from Claude Code

On the one-time import from `~/.claude/settings.json` (`crates/fusor-code/src/carry.rs`):

| In Claude Code | In `~/.fusor/settings.json` |
|---|---|
| `includeCoAuthoredBy: false` with no `attribution.commit` text, or `attribution.commit: ""` | `attribution.commit: ""` |
| `attribution.pr: ""` | `attribution.pr: ""` |

Nothing else is imported. A custom Claude Code attribution text names another tool and is not
copied; because it takes precedence over `includeCoAuthoredBy`, a person with a text and a stale
`includeCoAuthoredBy: false` has not opted out, and nothing is imported for `commit`. An import
record written before this change gets the two attribution keys added once, so people upgrading
from a release that already ran the import still have their opt-out carried over. The same preview, notice and once-only rules apply as for the other imported keys. A
value the person already set in Fusor wins, and an import is deferred while a repository file
or `--settings` sets that field.

## Limits

- Attribution on a shell commit relies on the model following its instructions. Fusor does not
  check or rewrite the message.
- A commit the person makes themselves carries no trailer.
- Fusor never rewrites a person's commit, installs no Git hook and changes no Git
  configuration.
