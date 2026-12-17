# Fusor

<p align="center">
  <img src="docs/assets/fusor-startup.svg" width="720" alt="A terminal: the command fusor is typed, Fusor asks whether to trust the files in the folder, draws its launch banner and opens a chat ready for a prompt.">
</p>

**Fusor** is an open-source coding agent for your terminal that pairs two models. A
frontier lead model plans the work, reviews the results and talks to you. A cheaper
sidekick model does the legwork: searching, editing and running the tests.

> [!NOTE]
> Fusor is at version 0.2, an early release for macOS and Linux. Lines marked
> <sup>soon</sup> describe what is being built now. See [Status](#status).

## Install

**Homebrew**

```sh
brew install ccf/fusor/fusor-code
```

**npm** (Node.js 22.15 LTS or 24 and later, with optional dependencies on)

```sh
npm install -g fusor-code
```

**Install script** (checks the download against the release's `SHA256SUMS`; read [install.sh](install.sh) first if you prefer)

```sh
curl -fsSL https://raw.githubusercontent.com/ccf/fusor-code/main/install.sh | sh
```

**Cargo** (builds from source, which takes several minutes)

```sh
cargo install fusor-code --locked
```

**Prebuilt archive** (download the one for your machine from the [latest release](https://github.com/ccf/fusor-code/releases/latest), then unpack it)

```sh
tar -xzf fusor-*.tar.gz fusor && mv fusor ~/.local/bin/
```

Prebuilt binaries cover macOS on Apple silicon and Linux on x86_64 and arm64, with glibc
2.35 or later. On other platforms, build with Cargo; see the
[platform notes](docs/platform-support.md).

## Why Fusor

- **Two models working as one.** A frontier lead plans, reviews and talks to you, and a
  cheaper sidekick explores, edits and runs the tests.
- **Done means the checks passed.** Each edit comes with commands that must pass, and
  Fusor runs them itself in a fresh checkout instead of taking the sidekick's word.
- **The lead reviews before anything merges.** It gets the sidekick's report, the check
  results and the diff, and it can send the work back or take the task over.
- **Changes you can hold and undo.** The sidekick works in its own checkout outside your
  repo, and its merged work reaches your tree as a landing you can hold, apply or revert.
- **Cost per model, waste included.** `fusor stats last` shows what each model cost and
  what was spent on attempts that were thrown away.
- **One command to start.** `fusor` asks whether to trust the folder, asks for a key if it
  finds none, and offers a lead and a sidekick with their prices and where each sends code.
- **Sign in with ChatGPT.** <sup>soon</sup> Use your ChatGPT plan through a native browser
  login, with no API key.
- **Your Claude Code setup works as it is.** Fusor reads your `CLAUDE.md` files, settings
  and rules, so there is nothing to migrate.
- **Pairs by name, and a new sidekick mid-session.** <sup>soon</sup> Pick a named pair such
  as `opus+luna`, save your own, and change either model without leaving the chat.

## Quick start

```sh
brew install ccf/fusor/fusor-code
cd your-project
fusor
```

That is all: Fusor asks what it needs to know. On the 0.2.0 release, run `fusor trust` and
`fusor setup` first (see [Status](#status)). What the trust question covers, and how to
trust a project for future runs, is in [SECURITY.md](SECURITY.md#folder-trust).

## How it works

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/how-it-works-dark.svg">
    <img src="docs/assets/how-it-works.svg" width="820" alt="You talk to the lead. The lead sends the sidekick a brief. Fusor runs the brief's checks again in a fresh checkout and gives the lead the report, the check results and the diff. When the lead accepts, the work becomes a landing, which lands in your working tree or is held for you.">
  </picture>
</p>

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

## Providers

<table>
  <tr>
    <th></th>
    <th align="left">Provider</th>
    <th align="left">Connect with</th>
    <th align="left">Runs as</th>
  </tr>
  <tr>
    <td align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/providers/claude-dark.svg"><img src="docs/assets/providers/claude.svg" width="24" height="24" alt="Claude"></picture></td>
    <td><b>Claude</b><br>Anthropic</td>
    <td><code>ANTHROPIC_API_KEY</code></td>
    <td>lead, sidekick</td>
  </tr>
  <tr>
    <td align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/providers/chatgpt-dark.svg"><img src="docs/assets/providers/chatgpt.svg" width="24" height="24" alt="ChatGPT"></picture></td>
    <td><b>ChatGPT</b><br>OpenAI</td>
    <td><b>Sign in with ChatGPT</b> <sup>soon</sup><br>native login: <code>fusor login</code> uses your ChatGPT plan<br>or <code>OPENAI_API_KEY</code></td>
    <td>lead, sidekick</td>
  </tr>
  <tr>
    <td align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/providers/gemini-dark.svg"><img src="docs/assets/providers/gemini.svg" width="24" height="24" alt="Gemini"></picture></td>
    <td><b>Gemini</b><br>Google</td>
    <td>API key <sup>soon</sup></td>
    <td>lead, sidekick <sup>soon</sup></td>
  </tr>
  <tr>
    <td align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/providers/openrouter-dark.svg"><img src="docs/assets/providers/openrouter.svg" width="24" height="24" alt="OpenRouter"></picture></td>
    <td><b>OpenRouter</b></td>
    <td><code>OPENROUTER_API_KEY</code></td>
    <td>lead, sidekick, both on one key</td>
  </tr>
</table>

Fusor reads keys from the environment or from its own saved keys. With no key, the chat
asks for one. Your keys decide the pair it recommends:

| Keys present | Lead | Sidekick |
|---|---|---|
| Anthropic and OpenAI | Claude Opus 5.5 | GPT-6 Luna |
| OpenRouter, without both direct keys | Claude Opus 5.5, through OpenRouter | GPT-6 Luna, through OpenRouter |
| Anthropic only | Claude Opus 5.5 | Claude Haiku 5.5 |

With only an OpenAI key, GPT-6 Luna can work alone. Name your own models with `--model` and
`--sidekick-model`, as an alias or `provider:model`, or switch the lead during a chat with
`/model`. `--level max` raises both models' effort and the delegation limits. More in
[Keys and models](docs/setup.md).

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
collapsed and full. `fusor --continue` continues the last session started in the folder, and
`fusor --resume` lets you pick one.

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

`--max-budget-usd` stops a run before its next request once it has spent that much. Fusor
has published no benchmark and makes no claim about what a pair saves: it gives you the
numbers for your own sessions. More in [Costs and cache tiers](docs/costs.md).

## Coming from Claude Code

Fusor reads settings and instructions that are already in Claude Code's format:
`settings.json`, the `CLAUDE.md` hierarchy, `.claude/rules` and imports. Hooks, MCP servers
and plugins are not supported yet. `fusor config report` lists what loading a project's
configuration skipped, refused or does not support yet.

## Security

This build has no operating-system sandbox. Commands the agent runs start without your
provider keys in their environment, and `.fusorignore` keeps listed paths out of every
tool and every task checkout. A project's settings cannot change where your code is sent,
and its allow rules apply only once you trust the project. Read
[Security notes](docs/security-notes.md) for what these do and do not protect against, and
[SECURITY.md](SECURITY.md) to report a flaw.

## Status

The current release is 0.2.0: interactive chat, unattended runs, delegation and landings,
on macOS on Apple silicon and on Linux. The first-run questions (trust, key and default
models) are on `main` and ship in the next release; on 0.2.0, run `fusor trust` and
`fusor setup` in your project first. Lines marked <sup>soon</sup> are not in a release yet
and land after that.

Only the Anthropic path has been run against a live key so far; the OpenAI and OpenRouter
paths are covered only by tests against a mock server. Expect breaking changes between 0.x
releases; [CHANGELOG.md](CHANGELOG.md) lists what each release changes and its known limits.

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

Claude, ChatGPT, Gemini, OpenRouter and their logos are trademarks of their owners. They
are shown here only to say which services Fusor works with.
