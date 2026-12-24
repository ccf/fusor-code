# Fusor

<p align="center">
  <img src="docs/assets/fusor-startup.svg" width="720" alt="A terminal: the command fusor is typed, one Enter trusts the folder, and Fusor draws its launch banner and opens a chat ready for a prompt.">
</p>

**Fusor** is an open-source coding agent for your terminal.

**Lead and sidekick.** A frontier lead model plans the work, reviews the results
and talks to you. A cheaper sidekick searches the code, makes edits and runs
tests. The aim is to lower the total cost per task while staying close to the
pass rate of the lead working alone.

**Lead, sidekick and critic.** A frontier model from another provider reviews
the work for mistakes the pair missed. The aim is to pass more tasks than the
best single model on the same budget per task. It is off by default. Turn it on
with `/model critic` in chat, `--critic-model auto` or `critic.model` in settings.

> [!NOTE]
> Fusor is at version 0.8.0, an early release for macOS and Linux. Lines marked
> <sup>soon</sup> describe planned features. See [Status](#status).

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

**Prebuilt archive** (download the one for your machine from the [latest release](https://github.com/ccf/fusor-code/releases/latest), then unpack it into a folder on your `PATH`, such as `~/.local/bin`)

```sh
tar -xzf fusor-*.tar.gz fusor && mkdir -p ~/.local/bin && mv fusor ~/.local/bin/
```

Prebuilt binaries cover macOS on Apple silicon and Linux on x86_64 and arm64, with glibc
2.35 or later. On other macOS or Linux systems, build with Cargo.

## Why Fusor

- **Two models working as one.** A frontier lead plans and reviews; a cheaper sidekick does
  the legwork.
- **Checks, not claims.** Fusor re-runs each edit's commands itself, in a fresh checkout,
  then the lead reviews the diff.
- **A read-only scout.** In any trusted folder, the sidekick can search live files and
  quote what it finds, even without Git.
- **Changes you can hold and undo.** The sidekick makes edits in a private copy. You can
  hold or revert what lands.
- **One command to start.** `fusor` shows the models you can run, their list prices and who
  pays, and suggests a set.
- **Your Claude Code setup carries over.** Fusor keeps reading your instructions
  and permissions in place. You can [bring your defaults across once](#coming-from-claude-code).
- **Cost per model, waste included.** `fusor stats last` shows metered costs and what
  discarded attempts cost.
- **Continue with ChatGPT.** Sign in at first launch or with `fusor login`
  to use your plan without an OpenAI API key.
- **A new pair mid-session.** Type `/model opus+luna`, or change one model at a time.
  Fusor asks before sending code somewhere new.

## Quick start

```sh
brew install ccf/fusor/fusor-code
cd your-project
fusor
```

Answer the folder trust question if it appears. With no key or usable sign-in,
Fusor marks **Continue with ChatGPT** first unless a setting blocks it. Wait
for a quiet second, then press Enter to sign in, or use ↑ ↓ or a number and
Enter to choose one provider's key. With either default unset, one screen then
[shows the models you can use](docs/setup.md#choosing-default-models) and marks a
suggestion. Enter saves it. The chat opens in the same terminal.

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
- **The sidekick** takes one task at a time. For a question it usually scouts in your
  working directory. Fusor checks its quotes against the files or command output it saw
  and flags stale or incomplete evidence. The lead can also ask about a proposed change
  in a private copy. Sidekick edits need Git and room for the copy. Before the first
  commit or in a plain folder, Fusor keeps its own history outside the folder.
  If it cannot make a safe copy, the lead can still edit.
- **Briefs, results and feedback cross between them.** The sidekick sees its brief and
  the plan. In a private copy it also gets your project's instruction files. Each model
  keeps its own conversation. The lead sees the report, checked findings or edit
  results. On a takeover it can also read the sidekick's transcripts, with secrets
  redacted, through the `ReadStored` tool.
- **Fusor runs the checks itself.** It runs the brief's commands again in a fresh checkout
  rather than trusting the sidekick's account, and the lead must accept the result before it
  merges. The lead can override a failed check, but the work then waits for you before it
  lands. The lead can also take a task back and finish it itself.
- **A landing** is merged work on its way into your tree. In a chat, Fusor queues a landing
  for each merge. In an unattended run, final checks run on everything first.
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
    <td align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/providers/anthropic-dark.svg"><img src="docs/assets/providers/anthropic.svg" width="24" height="24" alt="Anthropic"></picture></td>
    <td><b>Claude</b><br>Anthropic</td>
    <td><code>ANTHROPIC_API_KEY</code></td>
    <td>lead, sidekick</td>
  </tr>
  <tr>
    <td align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/providers/openai-dark.svg"><img src="docs/assets/providers/openai.svg" width="24" height="24" alt="OpenAI"></picture></td>
    <td><b>ChatGPT</b><br>OpenAI</td>
    <td><b>Continue with ChatGPT</b> or <code>fusor login</code> for your plan<br>or <code>OPENAI_API_KEY</code></td>
    <td>lead, sidekick</td>
  </tr>
  <tr>
    <td align="center"><img src="docs/assets/providers/gemini.svg" width="24" height="24" alt="Gemini"></td>
    <td><b>Gemini</b><br>Google</td>
    <td>API key <sup>soon</sup></td>
    <td>lead, sidekick <sup>soon</sup></td>
  </tr>
  <tr>
    <td align="center"><picture><source media="(prefers-color-scheme: dark)" srcset="docs/assets/providers/openrouter-dark.svg"><img src="docs/assets/providers/openrouter.svg" width="24" height="17" alt="OpenRouter"></picture></td>
    <td><b>OpenRouter</b></td>
    <td><code>OPENROUTER_API_KEY</code></td>
    <td>lead, sidekick, both on one key</td>
  </tr>
</table>

Choose **Continue with ChatGPT** at the start screen or run `fusor login`
separately. On a local desktop, Fusor tries to open your browser. If it doesn't
open, use the printed URL. The account question starts unmarked. Check the
account, then press 1 and Enter to keep it. After sign-in, only the separate
command ends with `Run fusor to start.`

On a shared machine, use `fusor login --no-browser`. Over SSH, you can
[forward the callback port or move your sign-in](docs/setup.md#signing-in-over-ssh).

Your ChatGPT sign-in takes precedence over an OpenAI API key, including in scripts.
`fusor login --status` shows which access a launch would use. Pass `--openai-auth api-key`
for metered access on one run or set `providers.openai.auth` to `"apiKey"` in
`~/.fusor/settings.json` to keep using the key. `fusor logout` signs out.
With only a plan, Fusor suggests GPT-6.3 Astra with GPT-6.1 Terra if your plan
lists them. You can also add an Anthropic key for other pairs.

Fusor checks the key you enter with input hidden and saves it in
`~/.fusor/credentials.json`. A key in your shell takes priority over a saved
key. Any key or usable sign-in skips the start screen, as do launches with
arguments such as `--trust`. A plan counts as direct OpenAI access when
Fusor recommends a pair.

| Access | Lead | Sidekick |
|---|---|---|
| Anthropic and OpenAI | Claude Opus 5.5 | GPT-6 Luna |
| OpenRouter, without both direct providers | Claude Opus 5.5, through OpenRouter | GPT-6 Luna, through OpenRouter |
| Anthropic only | Claude Opus 5.5 | Claude Haiku 5.5 |

With only OpenAI access and no lead named, chat suggests GPT-6.3 Astra with GPT-6.1
Terra and waits for your answer.
For either role you can name GPT-6.3 Astra (`astra`), GPT-6.2 Sol (`sol`),
GPT-6.1 Terra (`terra`) or GPT-6 Luna (`luna`). Run `fusor --model astra --no-delegate`
to start Astra alone, or `fusor --model astra --sidekick-model terra` to give it a sidekick.

Both flags take a [short name or full `provider:model` reference](docs/setup.md#model-names).
In chat, `/model` shows all three roles on one screen, with one effort scale for the lead
and sidekick. Change any of them there, or type a name, as in `/model astra`.

## Repository settings

```sh
fusor config                 # see each setting and where it came from
fusor config report --json   # read the same report in a script
fusor init                   # review and save the models, shared effort and level
```

In a trusted repository, `fusor init` writes [shared settings](docs/setup.md#repository-settings)
to `.fusor/settings.json` at the root. Commit this file and the change to
`.gitignore`. Keep your overrides in `.fusor/settings.local.json`, which takes
precedence over the shared file. Both files take precedence over `~/.fusor/settings.json`.
Set `pairEffort` for both models or `effortLevel` for the lead alone.
`--level max` raises the default efforts and the delegation limits.

## In a chat

| Command | What it does |
|---|---|
| `/model` | choose the lead, sidekick and critic on one screen, or type `/model NAME` to switch the lead. Fusor asks first for a new destination or a long conversation |
| `/model A+B` | set the lead and sidekick together, as in `/model astra+terra` |
| `/model critic` | open that screen on the critic, or type `/model critic NAME`, `auto` or `none`. It starts with the next review |
| `/model sidekick` | open it on the sidekick, or type `/model sidekick NAME` or `none`. It starts with the next attempt at a task |
| `/model save` | keep the models in use, and an effort you set in chat, for new sessions, for you or for this repository |
| `/effort` | choose one effort for the lead and sidekick on the same screen, or type `/effort low`, `medium` or `high` |
| `/sidekick` | bring back a dismissed ChatGPT plan prompt in a chat with plan access |
| `/permissions` | show or switch the permission mode: `default`, `acceptEdits` or `plan` |
| `/status` | models, context, spend, mode and where your code is sent |
| `/cost` | what the session has spent so far, per model |
| `/stats` | this session's usage and cost per model |
| `/land` | list this session's landings, and why any is held |
| `/extensions` | see your skills and commands, turn them on or off, or look for new ones |
| `/NAME` | run [a skill or command](docs/setup.md#lead-skills) of your own, with anything after the name as its arguments |
| `/clear` | end this session and start a new one |
| `/resume` | end this session and pick one to continue |
| `/help` | list the commands |
| `/quit` | end the session; also `/exit` or <kbd>Ctrl+D</kbd> |

<kbd>Enter</kbd> sends, <kbd>Ctrl+J</kbd> starts a new line, <kbd>Esc</kbd> interrupts,
<kbd>Shift+Tab</kbd> switches the permission mode and <kbd>Ctrl+O</kbd> switches tool output between
collapsed and full. `fusor --continue` continues the latest session in this project that
received a prompt, and `fusor --resume` lets you pick one.

When a tool needs permission, read the card before answering. Press `y` to
approve what it describes. **`n` or <kbd>Esc</kbd> refuses immediately.** To
give a reason, press <kbd>Tab</kbd> instead, then <kbd>Enter</kbd> to send
it or <kbd>Esc</kbd> to go back.

Fusor offers `a` when a lasting approval can stop at least one question.
The card warns if some commands may still ask. A rule can leave out a
wrapper, redirect or prefix assignment. For example, approving
`timeout 10 make lint` can also allow `make lint`. Fusor checks the
shorter command on its own before promising it will stop asking.

For a sidekick, `a` normally selects that task alone. Press <kbd>Tab</kbd>
to switch between the task and the whole session. If only the session
would benefit, Fusor shows just that choice. The card tells you when
the lead can repeat the command from the project root without asking
but the task will still ask.

Press <kbd>Enter</kbd> once the whole selection is visible. If it is cut
off, enlarge the terminal or press <kbd>Esc</kbd> to go back. If a task
withdraws its question, queued keys from that card won't edit or send
your draft.

## Unattended runs

`-p` runs one prompt, prints the result and exits, for scripts and CI.

```sh
fusor -p "when did the tests last pass in these logs?"
fusor -p "fix the failing test" --land in-place   # write the merged work into your tree
fusor -p "fix the failing test" --land hold       # run the same checks, then hold it for you
fusor -p "explain this module" --no-delegate      # the lead alone
fusor -p "..." --land hold --output-format json --max-budget-usd 2
```

Questions need no landing choice. Without `--land`, Fusor holds merged sidekick edits
for you. The lead's own edits go straight into your folder. Exit code 0 means done
and 7 means the run left something for you, such as a held landing.
Every exit code, the flags and the JSON result are in
[Unattended runs](docs/headless.md).

## Landings

```sh
fusor land list                  # this repo's landings and their state
fusor land apply 3f9c2a71b0de/L1 # land one that was held
fusor land revert                # undo the newest unreverted landing if only one session has any
```

More in [Landings](docs/landings.md).

## Costs

Fusor logs each metered turn at the prices in effect when it ran. ChatGPT plan turns
use your allowance and can spend credits if you allow it. Dollar budgets exclude them.

```sh
fusor stats last                 # tokens, cache behaviour and cost of the last session
fusor stats last --json
```

`--max-budget-usd` stops the run before its next request once metered spend reaches that limit. Fusor
has published no benchmark and makes no claim about what a pair saves: it gives you the
numbers for your own sessions. More in [Costs and cache tiers](docs/costs.md).

## Coming from Claude Code

Fusor keeps reading the `CLAUDE.md` hierarchy, `.claude/rules` and imports.
You and the lead can also [use local skills and commands](docs/setup.md#lead-skills).
The lead sees a short index and loads instructions on demand. Changes to `permissions.allow`,
`permissions.ask`, `permissions.deny`, `permissions.defaultMode` and
`disableSkillShellExecution` in Claude Code settings still apply after import.

On first launch or in `fusor setup`, review [what to bring across](docs/setup.md#claude-code-settings)
from `~/.claude/settings.json`. Your model becomes a suggested lead. You can also
bring over effort, compaction, your dollar cap and four Claude model aliases.
`fusor setup` also [changes your saved models](docs/setup.md#running-setup) later,
on the same screen that a new chat opens with.

**Upgrading?** Before the first request that depends on an old choice, Fusor
shows what it used and saves it to `~/.fusor/settings.json`. In `-p` the notice
goes to stderr. A trusted folder's old choices stay specific to that folder.
Make future changes in Fusor's files. Fusor leaves Claude Code's files untouched.

**Attribution.** A commit Fusor's models make for you ends with
`Co-Authored-By: Fusor <noreply@fusorcode.ai>`, and a pull request it opens ends
with a "Generated with Fusor" line. Change or turn off either with `attribution` in
your settings; see [Attribution](docs/setup.md#attribution). If you turned
attribution off in Claude Code, that choice comes across once.

Hooks, MCP servers and plugins are not supported yet. [`fusor config`](docs/setup.md#reading-fusor-config)
lists skipped and refused settings and the names of unused Claude Code keys by file.

## Security

This build has no operating-system sandbox. Commands the agent runs start without your
provider keys in their environment. `.fusorignore` keeps listed paths out of file tools
and task checkouts, but a shell script can still read them.
A trusted project's settings can send your code to a different provider or OpenRouter
vendor without asking again. Check the models, their sources and who pays in the
opening chat or on standard error in `-p`. Use `--no-trust` to skip project settings
and instructions and run the lead alone. Read
[Security notes](docs/security-notes.md) for what these do and do not protect against, and
[SECURITY.md](SECURITY.md) to report a flaw.

## Status

The current release is 0.8.0. It supports interactive chat, unattended runs, delegation
and landings on macOS on Apple silicon and on Linux. A critic can review finished work
before you see it. A sidekick can edit in any trusted folder, with or without git
history, and the lead can load skills when it needs them. One screen sets the lead,
sidekick, critic and effort, and you can change them in a running chat. See the
[0.8.0 notes](CHANGELOG.md#080---2026-12-23).
Lines marked <sup>soon</sup> are not in a release yet.
See the [roadmap](docs/roadmap.md) for what's planned and in what order.

Only the Anthropic path has been run against a live key so far, including a lead with a
critic. A ChatGPT sign-in and one plan request have been run against the live service,
but no whole session on a plan has.
The OpenAI key and OpenRouter paths are covered only by tests against a mock server. Expect breaking changes between 0.x
releases; [CHANGELOG.md](CHANGELOG.md) lists what each release changes and its known limits.

## Docs

- [How it works](docs/how-it-works.md)
- [Keys and models](docs/setup.md)
- [Unattended runs](docs/headless.md)
- [Landings](docs/landings.md)
- [Costs and cache tiers](docs/costs.md)
- [Security notes](docs/security-notes.md)
- [Planned sandbox: platform notes](docs/platform-support.md)
- [Roadmap](docs/roadmap.md)
- [Contributing](CONTRIBUTING.md), which covers the checks CI runs
- [Releasing](docs/releasing.md)

## Licence

Apache-2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

Anthropic, Claude, OpenAI, ChatGPT, Google, Gemini, OpenRouter and their logos are
trademarks of their owners. They are shown here only to say which services Fusor works
with.
