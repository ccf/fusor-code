# Fusor

Fusor is a terminal coding agent. A frontier lead model plans the work and
delegates token-heavy tasks, such as searching, reading and summarising, to
cheaper sidekick models, so a session costs less without giving up the lead
model's judgement.

Fusor supports parsing and importing configs already in Claude Code format,
such as settings, `CLAUDE.md` instructions and plugin marketplaces.

## Status

Pre-alpha. Milestone M0 is in progress: a headless, lead-only agent that runs
one session against the Anthropic Messages API with every cost logged. Nothing
here is stable yet, and there are no releases.

Fusor runs on macOS and Linux only.

## Install

Until the first release, [build from source](#building). Once the packages
are available, choose one of these commands. Each installs `fusor`.

```sh
cargo install fusor-code --locked
npm install -g fusor-code
brew install ccf/fusor/fusor-code
```

The prebuilt binaries support macOS and Linux on arm64 and x64. On Linux
they require glibc 2.35 or later. For npm, use Node.js 22.15 LTS or Node.js
24 or later and keep optional dependencies enabled. Check the install with
`fusor --version`.

## Building

Fusor is written in Rust. Install [rustup](https://rustup.rs); the toolchain
pinned in `rust-toolchain.toml` is installed on first build.

```sh
git clone https://github.com/ccf/fusor-code.git
cd fusor-code
cargo build --release
./target/release/fusor --version
```

To run the checks CI runs:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check
```

See [CONTRIBUTING.md](CONTRIBUTING.md) for the development workflow.

## Usage

Interactive chat checks the crates.io index for a newer `fusor-code` at most once a day.
To turn it off, export `FUSOR_NO_UPDATE_CHECK=1` or set `"updateCheck": false` in `~/.fusor/settings.json`.

`fusor -p PROMPT --land in-place` runs one prompt unattended. The lead model
plans the work and hands tasks to a sidekick model. Each task runs in its own
checkout outside your repo. Its acceptance commands must pass and the lead must
accept its diff before it merges into a private integration branch. The lead's
own edits go straight into your working tree, as in a lead-only run; the
sidekicks' merged work reaches it only at the end of the run.

- `--land in-place` runs the final gates on the merged work, then writes it
  into your working tree. `--land hold` runs the same gates and records the
  result as a held landing for you to apply later. With `-p`, choose one of
  these modes unless you pass `--no-delegate`.
- `--no-delegate` runs the lead alone, with no delegation tools or prompt.
  The lead edits your working tree directly. If you also pass `--land`, Fusor
  warns you and ignores it. The lead also runs alone outside a git repo, in a
  repo Fusor does not support yet (a partial clone, a sparse checkout or
  `core.autocrlf=true`), or when the first snapshot of your tree fails. Fusor
  prints one line saying why, and the JSON result records it in
  `fusor.delegation`.
- `--model ID` and `--sidekick-model ID` pick the lead and sidekick models,
  as an alias or `provider:model`. Without them, the lead is the `lead.model`
  setting in `~/.fusor/settings.json`, else Claude Code's `model` setting; the
  sidekick is the `sidekick.model` setting. Anything left unnamed comes from
  the default pairing, chosen by the keys present: Anthropic and OpenAI keys
  give Opus 5.5 with GPT-6 Luna; otherwise an OpenRouter key gives the same
  pair through OpenRouter; otherwise an Anthropic key gives Opus 5.5 with Haiku
  5.5. Every model needs a price.
- `--approve-exec-config` approves changes to executable config, such as build
  scripts, git hooks and CI files, before the run starts. Without it, an
  unattended run parks a task that changes them, and the run exits 7. The flag
  changes nothing else: deny rules, the protected paths of tool calls and the
  acceptance-command checks still apply, and a removed test or an overridden
  gate still holds the final landing. It is for eval and CI runs only, needs
  `-p`, and is recorded in the session and in the JSON result.

`fusor setup` finds your provider keys in the environment and in
`~/.fusor/credentials.json`, asks for each missing one with hidden input (Enter
skips it; `--non-interactive` never asks), and tests each key. When a stored key
is refused, it asks for a replacement (Enter keeps the stored one). It writes
the pairing to `lead.model` and `sidekick.model` in `~/.fusor/settings.json`
and prints where code will be sent. Keys you type are saved to
`credentials.json` with mode 0600; keys from the environment are never saved,
and Fusor refuses to read the file if group or others can.

`fusor land` settles what a run left in its landings, from outside the run.
A landing is addressed as `<session-tag>/L<n>`, where the tag is the last 12
hex characters of the session ID. A bare `L<n>` works when only one session of
the repo has it; otherwise Fusor refuses and lists the candidates.

- `fusor land list [--json]` lists the repo's landings across its sessions and
  their state. A held landing shows why it is held and the flags that held it;
  a tree-moved or write-failed one shows its paths and the paths already
  landed. It only reads the session journals: it takes no lock, runs no
  reconcile, kills nothing, and changes no journal, landing or file in your
  tree. A session that stopped mid-landing, or is still running one, shows as
  needing reconcile. A merge that no landing records yet, because its run's
  final gates failed, its final landing was refused or the run was interrupted,
  is listed as pending, with no address and with why its run did not land it.
  A refused final landing is listed with the reason it was refused.
- `fusor land reconcile` cleans up after the repo's ended sessions, as `apply`
  and `revert` do first, and prints the listing. It records each pending merge
  as a held landing with an address, and lands, applies and reverts nothing.
  It leaves alone a session another Fusor process is using, names it on
  stderr and still exits 0. It exits 1 only when reconcile failed.
- `fusor land apply <landing>` lands a held or tree-moved landing. On a
  landing held for its flags or by `--land hold`, it first prints what applying
  it approves.
- `fusor land revert [<landing>]` reverts a landing: a superseding commit on
  the integration branch, and the landed files restored in your tree where
  they still hold what was landed. On a held or tree-moved landing it rejects
  it. With no landing named, it takes the newest unreverted landing, and
  refuses with a list when more than one session has one.

`apply` and `revert` first clean up after sessions that ended mid-flight, as
`fusor -p` does at its start, and refuse a landing of a session that is still
running: resolve it in the running session. They act only on a landing that
existed before that cleanup: one it has just recorded is printed as the listing
shows it, nothing is done to it, and the command exits 7. Run the command again
to act on it.

Task checkouts live under the tasks root: `$FUSOR_TASKS_DIR`, else
`$XDG_STATE_HOME/fusor/tasks`, else `~/.local/state/fusor/tasks`. Fusor refuses
a tasks root inside or around your repo or its own directories, and exits 2
naming the setting to change.

Exit codes: 0 done, 1 failed, 2 usage, 3 untrusted project, 4 paused, 5 turn or
spend limit reached, 6 refused, 7 the run left something for you (a parked
task, a held or unwritten landing, or failed final gates), 130 interrupted.

With delegation, the `--output-format json` result says what the run left for
you under `fusor.outcome`: `needs_you` is true when it exits 7, and `left`
names why. `left.parked` and `left.queued` list the tasks parked or still in
the merge queue. `left.landings` lists the landings left held, tree-moved,
interrupted or queued, each with its `address` for `fusor land`, its `state`
and, when held, its `reason`. `left.pending` lists the merged tasks that no
landing records yet, each with why its run did not land it (`not_landed`).
`left.final_gates_failed`, `left.final_refused` (the reason, or null) and
`left.stopped` say whether the final gates failed, the final landing was
refused or the supervisor stopped. A run whose turn completed keeps `subtype:
success` and `fusor.outcome.kind: completed` even when it exits 7.

## Costs

Each completed model turn is logged with its cost at the prices in effect when
it ran, and `fusor stats` and `fusor -p --output-format json` add those costs
up. A request that failed after the API started billing it logs its usage but
no cost, so those attempts are priced from the current price table when the
stats are read. If a price changed in between, their cost reflects the new
price. A delegated run's cost, turn count (`num_turns`) and token usage include
its sidekick sessions as well as the lead's.

### Cache tiers

A `fusor -p` run without delegation uses the short cache tier (five minutes
for Claude). Interactive chat and runs with delegation default to one hour
for Claude and the short tier for other models. To override either default,
set `providers.<id>.cacheTtl` in `~/.fusor/settings.json` to `short`, `long` or
a tier name. Anthropic accepts `5m` and `1h`, OpenAI accepts `30m` and `12h`,
and OpenRouter accepts all four. Fusor uses the model's corresponding short
or long tier. When the provider decides the lifetime, the only tier is `auto`.

`fusor stats` shows one column for each tier with writes in the session, in
the order `write 5m`, `write 1h`, `write 30m`, `write 12h`, `write auto`.
Every non-zero count is shown. A zero count is blank only if the model
doesn't support that tier or, for a provider subtotal, if none of its models
in the session support it. Provider subtotals and the total sum each column.
The total row always shows numbers.

Fusor reads older logs using the model's tier names, so a timed OpenAI
model's `5m` and `1h` writes appear under `30m` and `12h`. If a tier still
falls outside the model's family, the text output names the affected
session. `--json` omits this warning.

A miss after a prefix change is a cold resume on any tier. With the same
prefix, Fusor checks the logged tier for expiry. For `auto`, the provider
states no lifetime, so same-prefix misses count as unexpected. In both
cases the JSON `ttl` for `auto` is `null`.

In `fusor stats --json`, each model, provider subtotal and total has a
`cache_writes` object with token counts for non-zero tiers only, such as
`{"30m":1200}`. The same object appears for each model in `fusor.model_usage`
with `-p --output-format json`. The old keys stay for one release and will
then be removed. `cache_write_5m` sums `5m`, `30m` and `auto` writes, and
`cache_write_1h` sums `1h` and `12h` writes.

The `-p` JSON result keeps the same split in `usage.cache_creation`.
`ephemeral_5m_input_tokens` and `ephemeral_1h_input_tokens` add up to
`usage.cache_creation_input_tokens`. With `--output-format stream-json`,
`model_turn` and `provider_error` events carry the log's `usage` when present,
with only `cache_writes` for writes. The final result line keeps its previous
format, with the two short and long sums in `fusor.model_usage`.

Even with `long` pinned, writes to a single-tier model count as `auto` and
go into the short sum, including writes logged as `1h`. For these models,
new turns and billed failures in older logs use the `auto` rate. In an old
custom price row, that rate comes from `cache_write_5m`. Completed turns
keep their logged cost.

## Security notes

This build has no OS sandbox. See [SECURITY.md](SECURITY.md) to report a flaw.

Fusor reads your Anthropic key from `ANTHROPIC_API_KEY`. Commands the agent runs
never get it: they start with provider keys and secret-named variables removed
from their environment.

A command can still try to read the key from Fusor's own process. On Linux,
Fusor marks itself non-dumpable at startup, so other processes running as you,
the agent's commands included, cannot read `/proc/<pid>/environ` or its memory.
macOS has no equivalent: `ps eww <pid>` shows another process's starting
environment to any process of the same user, and nothing Fusor does after it
starts can hide it. On macOS, treat any command the agent may run as able to
read the key, and use a key with a spend limit you can live with.

`.fusorignore` (in your repository's root, gitignore syntax, plus
`~/.fusor/fusorignore`) lists paths Fusor keeps out of task checkouts, snapshots,
captures and every tool read: `Read`, `Grep`, `Glob`, `Edit`, `Write` and the
paths a Bash command names are denied in every permission mode, for the lead
with delegation on or off and for every sidekick, and searches skip them. A
listed directory covers everything below it, a path is checked as written and
through its links, and a pattern added during a session stays in force until it
ends, whatever later edits say. Writing `.fusorignore` itself always asks. It is
not a boundary against a process determined to read the files: a sidekick can
still read a dropped file's contents from the harness repository's objects
(`git cat-file --batch-all-objects`), a shell command can reach a listed file in
ways the policy cannot see (a path built at run time, a script that opens it),
and with the sandbox on a file a command creates during its own run is not
covered on Linux.

## Licence

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
