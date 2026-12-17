```text
███████╗██╗   ██╗███████╗ ██████╗ ██████╗
██╔════╝██║   ██║██╔════╝██╔═══██╗██╔══██╗
█████╗  ██║ ✦ ██║███████╗██║   ██║██████╔╝
██╔══╝  ██║   ██║╚════██║██║   ██║██╔══██╗
██║     ╚██████╔╝███████║╚██████╔╝██║  ██║
╚═╝      ╚═════╝ ╚══════╝ ╚═════╝ ╚═╝  ╚═╝

a lead plans  ·  sidekicks do the legwork
```

**Fusor** is a coding agent for your terminal that pairs two models. A frontier lead model
plans the work, makes the decisions and reviews the results. It hands well-defined steps,
such as searching, editing and running checks, to a cheaper sidekick model. The aim is to
spend the expensive model's tokens on judgement and the cheap model's tokens on legwork.
Fusor has not yet measured what this saves.

> [!NOTE]
> Fusor is at version 0.3, an early release. It runs on macOS and Linux only, and
> commands, settings and output formats can still change between releases. See
> [Status](#status).

## Install

Any one of these installs `fusor`:

```sh
npm install -g fusor-code
brew install ccf/fusor/fusor-code
curl -fsSL https://raw.githubusercontent.com/ccf/fusor-code/main/install.sh | sh
cargo install fusor-code --locked
```

- **npm** needs Node.js 22.15 LTS or 24 and later, with optional dependencies on.
- **curl** downloads the binary for your machine from the
  [latest release](https://github.com/ccf/fusor-code/releases/latest), checks it against the
  release's `SHA256SUMS` and puts it in `~/.local/bin`. Set `FUSOR_INSTALL_DIR` to put it
  elsewhere, or `FUSOR_VERSION` to pick a release. Read
  [install.sh](install.sh) first if you prefer.
- **cargo** builds from source, which takes several minutes.

Prebuilt binaries exist for macOS on Apple silicon, Linux on x86_64 and Linux on arm64. On
Linux they need glibc 2.35 or later. Check the install with `fusor --version`.

Intel Macs have no prebuilt binary after 0.1.0. On an Intel Mac, install 0.1.0 with
`npm install -g fusor-code@0.1.0` or with `FUSOR_VERSION=0.1.0` and the install script. Or
build the latest version from source with `cargo install fusor-code --locked`.

To build from a checkout instead, you need [rustup](https://rustup.rs); the toolchain
pinned in `rust-toolchain.toml` installs itself on the first build.

```sh
git clone https://github.com/ccf/fusor-code.git
cd fusor-code
cargo build --release
./target/release/fusor --version
```

## Get started

```sh
fusor                            # start a chat and choose your defaults on first use
fusor setup                      # test your keys; saves the recommended pair where none is saved
fusor --continue                 # continue the last session started here
fusor --resume                   # pick a session to resume
fusor -p "fix the failing test" --land in-place   # run one prompt and exit
```

In an untrusted project, Fusor asks whether to load the project's files.
In an ordinary folder, wait one quiet second and press Enter to choose
**Yes, trust this folder (remembered)**. Fusor remembers this project
alone. A nested repository or another worktree gets its own question.
Choose **Yes, for this session only** to leave nothing saved.

If its settings allow commands or set a non-default permission mode, Fusor
shows the mode on its own row, then every broad allow rule: each bare tool
name such as `Bash` or `Write`, each rule whose pattern has a wildcard, and
each path rule such as `Edit(src)`, however many there are. Up to five exact
commands such as `Bash(git status)` follow, and a line counts the other
exact ones and names the files they are in. Read those files
before you answer: **Yes** accepts every rule, shown or not. If the list is
taller than the window, Fusor asks for a taller window and takes no answer. **No row
is marked** in such a project, or in one with a settings file Fusor could
not read, so use ↑ ↓ or 1 to 4 and press Enter. If Fusor cannot remember
the folder, it shows why and offers session trust instead.

To skip project settings and instructions, choose **No, start without this
folder's files** or run `fusor --no-trust`. The lead works alone and can
still read files and run approved commands. The last choice is **Quit**.

Fusor checks a remembered folder's allow rules and permission mode at each
launch; its instruction files are not checked. If its settings gain rules,
Fusor shows just the new ones and asks again, with no row marked.
You can remember this version, use it once, skip the folder's files or quit.
Both Yes answers and `--trust` hold the project to the rules they accepted.
A [new allow rule or a looser mode](SECURITY.md#folder-trust) in any of
`.claude/settings.local.json`, `.fusor/settings.json` and
`.claude/settings.json` is not applied until you start Fusor again and
accept it. That includes a rule you add to your own
`.claude/settings.local.json` during a session. `fusor trust` trusts the
project and its subfolders on future runs without checking for new rules.
Use `fusor trust --list` to see saved paths and what each covers.
`fusor trust --forget [DIR]` removes trust for DIR and for the project
containing it (the current project by default), and prints one line for
each. It tells you if a parent directory still grants trust. A project
that no longer exists can be named by its old path.

For one run, `fusor --trust PATH` checks that PATH names this project or
a parent. Fusor refuses your home directory, its parents and `/`. Even
when you name a parent, the grant covers only this project and its tree.

In your home directory, its parents or `/`, a bare `fusor` automatically
starts [without the folder's files](SECURITY.md#without-the-folders-files).
The `-p` command never asks. Neither does a launch whose error output is not
a terminal (`fusor 2>file`) or whose `TERM` is unset, empty or `dumb`: it
exits 3 when trust needs a decision. To review new rules, run `fusor`
in a terminal in that project.

## How it works

```text
              you
               │
          ┌────▼─────┐
          │   lead   │   plans, delegates, reviews each result
          └──┬────▲──┘
       brief │    │ report, check results, diff
          ┌──▼────┴──┐
          │ sidekick │   one task at a time, in its own checkout outside your repo
          └────┬─────┘
               │        Fusor checks the result and the lead accepts it before it merges
          ┌────▼─────┐
          │ landing  │──▶ your working tree
          └──────────┘
```

- **The lead** is the model you talk to. It owns the plan, the judgement calls and the
  review. Its instructions have it keep design choices, unclear requirements,
  security-sensitive code and short steps for itself.
- **The sidekick** gets one task at a time as a written brief: the goal, the files to start
  from, the constraints, and for an edit the commands that must pass. It works in a private
  checkout, reads, edits, runs the commands and reports back.
- **Briefs, results and feedback cross between them.** The sidekick sees its brief, the
  plan and your project's instruction files, never your conversation. During normal review
  the lead sees the sidekick's report, check results and diff, not its working transcript.
  The exception is a takeover: then the lead can read the sidekick's transcripts, with
  secrets redacted, through the `ReadStored` tool. Each keeps its own context.
- **Fusor runs the checks itself.** It runs the brief's commands again in a fresh checkout
  rather than trusting the sidekick's account, and the lead must accept the result before it
  merges. The lead can override a failed check, but the work then waits for you before it
  lands. The lead can also take a task back and finish it itself.
- **A landing** is merged work on its way into your tree. In a chat, each accepted merge
  lands as soon as it merges. In an unattended run, final checks run on everything first.
  A landing can be held for you to look at, and reverted afterwards.

Why two models rather than one, what stays with you, how cost is counted and how to choose
a pair: [How it works](docs/how-it-works.md). The lead-and-sidekick approach was
[described by Cognition for Devin](https://cognition.com/blog/local-fusion); Fusor is an
independent open-source implementation and is not affiliated with it.

## Models and keys

Fusor reads `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and `OPENROUTER_API_KEY` from the
environment or uses saved keys. If you have no key, the chat asks for one.
When either model is missing from your defaults, Fusor shows the pairs your keys
can run, where your code goes and what each model costs. Press Enter to save the
marked pair in `~/.fusor/settings.json` or Esc to decide next time. `fusor setup`
keeps a saved pair that your keys can run.

Your keys determine which pair Fusor recommends.

| Keys present | Lead | Sidekick |
|---|---|---|
| Anthropic and OpenAI | Claude Opus 5.5 | GPT-6 Luna |
| OpenRouter, without both direct keys | Claude Opus 5.5, through OpenRouter | GPT-6 Luna, through OpenRouter |
| Anthropic only | Claude Opus 5.5 | Claude Haiku 5.5 |

With only an OpenAI key, you can choose GPT-6 Luna to work alone in the chat. Fusor
asks at each launch; to stop it asking, set `lead.model` to `openai:gpt-6-luna` in
`~/.fusor/settings.json`.
Name your own models with `--model` and `--sidekick-model`, as an alias or `provider:model`, or
switch the lead during a chat with `/model`. `--level max`
raises both models' effort and the delegation limits. More in [Keys and models](docs/setup.md).

## In a chat

| Command | What it does |
|---|---|
| `/model` | choose any lead model with a key and a price, or type `/model NAME`. Fusor asks first for a new destination or a long conversation |
| `/permissions` | show or switch the permission mode: `default`, `acceptEdits` or `plan` |
| `/status` | model, context, spend, mode and where your code is sent |
| `/cost` | what the session has spent so far, per model |
| `/stats` | this session's usage and cost per model |
| `/land` | list this session's landings, and why any is held |
| `/clear` | end this session and start a new one |
| `/resume` | end this session and pick one to continue |
| `/help` | list the commands |
| `/quit` | end the session; also `/exit` or <kbd>Ctrl+D</kbd> |

<kbd>Enter</kbd> sends, <kbd>Ctrl+J</kbd> starts a new line, <kbd>Esc</kbd> interrupts,
<kbd>Shift+Tab</kbd> switches the permission mode and <kbd>Ctrl+O</kbd> switches tool output between
collapsed and full.

Delegated tasks appear below the two status rows, with a blank line in between
when space allows. Each row shows the task ID, title, sidekick model, state and
elapsed time. A key hint appears above the list only when a task asks for
approval. Press <kbd>y</kbd> to allow the action or <kbd>Esc</kbd> to deny it.
Finished tasks dim and disappear when you send your next message.

`↓ 120.0k tokens` means the sidekick produced about 120,000 output tokens
across all attempts at that task, including retries and requests covered by
a plan. Each task has its own count, even when several tasks share a step.
Fusor hides the count if usage is missing or all counts are zero.
When space allows, the row also shows the step's cost, `Plan`, or both.
In a narrow window, the word `tokens` goes first, then the cost. Fusor
shortens the title and can hide the model to keep the state and elapsed
time readable.

## Unattended runs

`-p` runs one prompt, prints the result and exits, for scripts and CI.

```sh
fusor -p "fix the failing test" --land in-place   # write the merged work into your tree
fusor -p "fix the failing test" --land hold       # run the same checks, then hold it for you
fusor -p "explain this module" --no-delegate      # the lead alone
fusor -p "..." --land hold --output-format json --max-budget-usd 2
```

The exit code says how it ended: 0 done, 7 when the run left something for you, such as a
held landing. Every exit code, the flags and the JSON result are in
[Unattended runs](docs/headless.md).

## Landings

```sh
fusor land list                  # this repo's landings and their state
fusor land apply 3f9c2a71b0de/L1 # land one that was held
fusor land revert                # undo the newest landing not yet reverted
```

More in [Landings](docs/landings.md).

## Costs

Every completed model turn is logged with what it cost at the prices in effect when it ran.

```sh
fusor stats last                 # tokens, cache behaviour and cost of the last session
fusor stats last --json
```

Cache-write columns carry each provider's own tier names, and `--max-budget-usd` stops a
run before its next request once it has spent that much. More in [Costs and cache tiers](docs/costs.md).

## Coming from Claude Code

Fusor reads settings and instructions that are already in Claude Code's format:
`settings.json`, the `CLAUDE.md` hierarchy, `.claude/rules` and imports. Hooks, MCP servers
and plugins are not supported yet. `fusor config report` lists what loading a project's
configuration skipped, refused or does not support yet.

## Security

This build has no operating-system sandbox. Commands the agent runs start without your
provider keys in their environment, and `.fusorignore` keeps listed paths out of every
tool and every task checkout. Read [Security notes](docs/security-notes.md) for what these
do and do not protect against, and [SECURITY.md](SECURITY.md) to report a flaw.

## Status

Version 0.3. Interactive chat, unattended runs, delegation and landings work on macOS on Apple
silicon and on Linux. A session log written by 0.3 after a model change or a requested
compaction cannot be read by 0.1. A bare `fusor` now asks its first-run questions: trust for the folder and the default models.
Only the Anthropic path has been run against a live key so far; the
OpenAI and OpenRouter paths are covered only by tests against hand-written responses from a
mock server. Expect breaking changes between 0.x releases; [CHANGELOG.md](CHANGELOG.md)
lists what each release changes and its known limits.

## Docs

- [How it works](docs/how-it-works.md)
- [Keys and models](docs/setup.md)
- [Unattended runs](docs/headless.md)
- [Landings](docs/landings.md)
- [Costs and cache tiers](docs/costs.md)
- [Security notes](docs/security-notes.md)
- [Planned sandbox: platform notes](docs/platform-support.md)
- [Contributing](CONTRIBUTING.md), which covers the checks CI runs
- [Releasing](docs/releasing.md)

## Licence

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
