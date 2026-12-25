# Keys and models

## First launch

Run `fusor` without arguments. Answer the folder trust question if it
appears. Whether you remember the folder, trust it once or start without
its files, the next step is the same. With no provider key or usable
ChatGPT sign-in, Fusor asks how to start.

```text
How would you like to start?

❯ 1. Continue with ChatGPT
  2. Anthropic API key
  3. OpenAI API key
  4. OpenRouter API key

↑ ↓ or 1–4 · Enter selects · Esc quits
```

Wait for a quiet second with the list visible. A fresh Enter takes the
marked row. Esc or Ctrl+C exits with code 2 and keeps your trust answer.
If your sign-in ended or lacks plan usage, the list explains why and
you can sign in again. If a setting prevents sign-in, the first row
explains what to change and no row is marked.

Any key in the environment or credentials file, or an existing usable
sign-in, skips this list. Fusor can still ask about a model that cannot
run. Launches with arguments, including `--trust`, skip the list too.

## Claude Code settings

In your first chat or in `fusor setup`, Fusor shows what it can bring
over from `~/.claude/settings.json`. Each suggestion includes the original
file, key and value, and what Fusor would save in `~/.fusor/settings.json`.
Fusor keeps your existing choices and leaves Claude Code's files alone.

| In Claude Code | In your personal Fusor file |
|---|---|
| `model` | `lead.model` with the full provider and model ID. Choose the sidekick separately. |
| `effortLevel` | `pairEffort` if you confirm a shared effort. On upgrade, and on the model screen in setup, it stays lead-only. |
| `autoCompactEnabled`, `autoCompactWindow` | The same keys, with the window in tokens. |
| `maxBudgetUsd` | The same dollar cap on metered work, including zero. |
| `env.ANTHROPIC_DEFAULT_OPUS_MODEL` | `modelAliases.opus` (also used for `best`) |
| `env.ANTHROPIC_DEFAULT_SONNET_MODEL` | `modelAliases.sonnet` |
| `env.ANTHROPIC_DEFAULT_HAIKU_MODEL` | `modelAliases.haiku` |
| `env.ANTHROPIC_DEFAULT_FABLE_MODEL` | `modelAliases.fable` |
| `includeCoAuthoredBy: false` or `attribution.commit: ""` | `attribution.commit: ""` ([attribution](#attribution) off for commits) |
| `attribution.pr: ""` | `attribution.pr: ""` |

Fusor looks up aliases before suggesting a lead. For each alias, an existing
`modelAliases` entry wins. Next comes an old `env` override in your personal
Fusor file, then one in Claude Code. No other environment entries,
credentials or commands come across.

Check where the lead will run. Fusor explains any price or access problem
with a suggestion. You can change the lead and adjust shared effort before
saving. An effort of `xhigh` or `max` stays as it is until you change it.
In chat, choose **Save these defaults** to accept the changes. Press Esc
at the preview to exit without saving. You can also leave individual roles
and the shared effort unset, or decline all suggestions. `fusor setup` shows the
lead and the effort [on its model screen](#running-setup) instead.

Fusor records which settings are still pending in
`~/.fusor/settings-import.json`. Once you save, it remembers even the
choices you declined. Editing Claude Code settings or removing a saved value
from Fusor won't bring the suggestion back. A setting that you leave in
`fusor setup` waits for the next setup, which shows the value it has by then.
A chat does not use it before that, also if you edit it in Claude Code. Fusor
0.7.0 and earlier know nothing of this and carry it over at launch. If the import
record is corrupt or from an unsupported version, Fusor stops. Deleting that record
makes Fusor recheck Claude settings. Fusor treats existing personal settings
as your own and keeps choices already saved for individual repositories.
**Deleting the record gives up repository choices not yet carried over.**
For example, if Fusor already saved Opus as your personal lead, it will keep
Opus in a repository whose Sonnet choice had yet to be imported. A removed
personal import may also come back.

### Upgrading

If you've already used Fusor, it keeps the choices you relied on. Before
the first request that needs one, Fusor tells you what was in effect and
where it came from. It then reports what it saved to
`~/.fusor/settings.json`. This also happens [in scripts](headless.md#upgrading).

For example, if your Claude Code `model` was `sonnet` and `effortLevel` was
`high`, Fusor saves the resolved model as `lead.model` and keeps
`"effortLevel": "high"` for the lead alone. It preserves a route through
OpenRouter or a `[1m]` request. A flag such as `--model opus` defers the
model import until a run that needs it. Effort, aliases, compaction and
the dollar cap can still come across while the flag is set. Fusor never
saves a flag, policy or resumed model as a default. The Claude choices
`default` and `opusplan` keep using the default pairing for the available
providers. Fusor leaves the lead unset for those choices.

If a previous session loaded the repository's files, Fusor checks its old
choices when you next run there with trust. They go under `importedFolders`
in your personal file, keyed by the full path to the repository root. A
new worktree or a moved repository has a different path. For example, your
personal lead can stay Opus while Sonnet leads in just one repository.
Only `lead.model`, `effortLevel`,
`autoCompactEnabled` and `autoCompactWindow` can go there. Both repository
Fusor files still take precedence. Fusor writes nothing to the checkout.
In a new checkout, permission rules, the permission mode and
`disableSkillShellExecution` still come from Claude Code settings.

From then on, change these settings in Fusor. Deleting an imported value
leaves it unset. If another process holds the settings lock, Fusor waits up
to five seconds. On timeout, the launch continues with the settings it read,
including your dollar cap. If a save fails, Fusor reports the error, uses the
old value for that run and retries the next time it needs the setting.
An invalid dollar cap still stops the launch.

## Lead skills

Put a skill in `~/.claude/skills/release/SKILL.md` or
`~/.fusor/skills/release/SKILL.md`. For a shared skill use the same layout
under `.claude/` or `.fusor/` in a trusted project. For example, save this
file and ask the lead to use the release skill for Friday.

```markdown
---
name: release
description: Draft release notes for a given day.
---
Draft notes for $0. Group changes by who will notice them.
```

In chat, type `/release Friday` to run it yourself. The directory supplies
a missing name and the first nonblank line supplies a missing description.

A command is a single Markdown file in a `commands` folder beside `skills`.
Folders become part of its name, so `.claude/commands/review/links.md` is
`/review:links`. It takes the same header fields except `name` and `paths`,
and the lead can use it like a skill. Add `disable-model-invocation: true` to
keep one for yourself, or `user-invocable: false` to leave it to the lead.

Managed skills take priority, followed by personal ones, then the project's.
Within a project the nearest applicable directory wins. At the same level,
Fusor's directory wins, then a skill over a command. Fusor reads project
commands only at the project root. A built-in command such as `/model`
always wins, and Fusor reports a skill that has its name.

Type `/` to see the commands you can run and press <kbd>Tab</kbd> to complete
one. `/extensions` lists skills and commands by source and shows what is on,
overridden or skipped, and why. There, <kbd>Space</kbd> turns one off or on
for you, and `r` looks for new and changed files. The switch is saved as
`"skills": {"release": {"enabled": false}}` in `~/.fusor/settings.json`.
`fusor config` shows the same sources outside a chat.

The lead sees a short listing at launch. It can search for omitted names,
load a skill and read supporting files inside the skill directory. Fusor
discovers nested skills when the lead reads or edits files there.

Extension instructions guide the model like `CLAUDE.md`. Your request and
permission rules still apply. When you type `/name` in a chat, that is your
approval, so Fusor asks first only if an `ask` rule says so. A `deny` rule still
refuses it. In these two lists `Skill(name:deploy)` covers one skill or command and
`Skill(name:review:*)` a folder of commands, but a plain name such as `Skill(deploy)`
covers all of them. If Fusor cannot tell what a rule with a colon covers, it asks
about every name you type. Before the lead uses one, Fusor asks unless a rule allows
`Skill`, and a `fusor -p` prompt that names one needs that rule. In plan mode one
that you type still runs, within the limits of that mode. In `dontAsk` mode it runs
too, but one that an `ask` rule covers is refused. File reads also follow `Read`
rules. One you type while the lead works waits its turn, and if it cannot run it
comes back to the input line with the reason. A skill that needs hooks does not run
in this release.

### Tools a skill can use without asking

List tools in `allowed-tools` and they run without a question while the skill or
command is in use:

```markdown
---
description: Commit the current changes.
allowed-tools: Bash(git add *), Bash(git commit *), Edit
---
```

The list takes the names and patterns of `permissions.allow`, separated by commas or
spaces or as a YAML list. In a `Bash` pattern, `${CLAUDE_SKILL_DIR}` and
`${CLAUDE_PROJECT_DIR}` stand for the skill's folder and the project. It adds to your
rules until the request ends, and two skills in use add up. Tools it does not list
follow your rules as before. To block tools, name them in `disallowed-tools`. A skill
that you turn off meanwhile adds nothing from then on.

**A skill in a project can let its own commands run without asking once you trust the
folder.** That includes the commands in its text and any the lead then runs. Look at
the project's skills before you trust it. In `/extensions`, each entry shows its file
and what runs without asking. The chat says so under the message or call that starts
the skill, for example `release, without asking: git add, git commit, edit files`.
The question before the lead uses one lists everything. If the lead later brings back
the text of an earlier use, only what the file lists then runs without asking, and
nothing from a file that says `disable-model-invocation: true`.

A listed tool is treated as if you had an allow rule for it. Your own and managed `deny`
and `ask` rules come first, and plan mode, scouts and queries keep their limits. Fusor
also still asks, or refuses with `-p` and in `dontAsk` mode, before:

- `git push`, `sudo`, force operations and deploy tools;
- reading secret files, or writing protected ones such as `.git` and settings;
- a command it cannot read word for word, for example with a variable, double quotes, a
  here-document or a redirect to a file.

An entry for a tool that Fusor does not have, such as `WebFetch`, or that it cannot
read adds nothing. The rest of the list still counts. `/extensions` says how many
entries were ignored and `fusor config` names them.

If managed settings set `allowManagedPermissionRulesOnly`, Fusor ignores
`allowed-tools` in every skill and command that is not a managed one, and says so in
both places. The setting has no other effect in Fusor. Your own `permissions.allow`
still counts.

### Shell substitutions

A skill or command can include the output of shell commands. Write
`` !`command` `` at the start of a line or after a space:

```markdown
Review the last commits to $0.
!`git log --oneline -5 $0`
```

For several lines, open a code block with ```` ```! ````. The commands run in
order in the current folder before anything is sent, and their output takes
their place. Each is an ordinary `Bash` call with the same permission rules,
limits and question. If one is refused, stopped or exits with an error, nothing
is sent. Add `|| true` where an error is fine. What earlier commands changed
stays, and a critic sees it with your next request in the same session. In plan
mode none of them run, so a skill or command that needs one is refused.

A command that the file's own
[`allowed-tools`](#tools-a-skill-can-use-without-asking) covers runs without a
question. Any other command from the project's files also needs your approval the
first time and whenever its file changes. The card shows the command, its folder
and the file it comes from. When the command includes placeholders, you also see
it as written. For example, project approval for `git log --oneline -5 $0`
covers other values of `$0` until that file changes. Fusor still checks
each expanded command against your permission rules, so a different value
can lead to another question. Changing a script the command runs leaves
the project approval in place.

If your permission rules also require a question, the card gives both reasons.
Pressing `y` approves the project's command and lets it run this time. Your
rules can still ask the next time it runs. Press `n` or <kbd>Esc</kbd> to
refuse at once, or <kbd>Tab</kbd> to say why before you refuse.

Values such as `$0` and `${CLAUDE_SKILL_DIR}` go into a command as quoted
words, so do not put quotes around them. Inside quotes, `$(...)`, a comment or a
here-document, Fusor refuses the file. `$ARGUMENTS` becomes one word for each
word you type, so it can only be a separate argument of a command. For a file
name after `>`, a variable or part of a word, use `$0`. A block of several lines, a quoted value
that holds a quote and other complex commands always ask, whatever rule you have.

A loop such as `for f in $ARGUMENTS; do` is refused. Set the words first, then loop
over them. With no words the loop does not run:

````markdown
```!
set -- $ARGUMENTS
for f in "$@"; do wc -l "$f"; done
```
````

To turn this off for yourself, set `"extensions": {"skillShell": false}` in
`~/.fusor/settings.json`. `disableSkillShellExecution` in Claude Code settings
does the same. Fusor then refuses files that need it and says which setting did.

### Skills in a task

The lead can name the skills and commands a sidekick or scout needs in the task's
brief. "Have the sidekick use the release skill" is enough. A name that does not
exist, is off or is kept for you is refused before the task starts. The sidekick
sees a short list of those, and of the skills whose `paths` match the brief's
files, and nothing else. It loads one only when it needs it. If a named one is gone
when the task starts or tries again, the sidekick is told and says so in its report.

The permission rules above hold there too. Without an allow rule for `Skill` you
get a question from the task, and with `-p` the skill is refused. The tools it allows
or blocks stay so until that attempt ends, for that task alone.

A task that edits works in a private copy, so it uses the project's skills as they
were in that copy when it started. A skill that Git ignores, or that is a link, is not
in it. A live scout reads them from your folder. Your own skills work in both. A skill
added after the session started waits until you press `r` in `/extensions`, as for the
lead, or until a resume restarts the task.

[Shell substitutions](#shell-substitutions) run in the private copy, and the files
they change are part of the task's diff. An approval you gave in the chat covers a
task as long as the text of the file is the same. Scouts and queries run none,
so a skill or command that needs one is not offered to them, and naming it is refused.

## Signing in with ChatGPT

Choose **Continue with ChatGPT** or run `fusor login` separately.
On a local desktop, Fusor prints the URL and tries to open your browser.

```text
Opening your browser. If it does not open, use this page:
<url>
```

On some Linux desktops the page may fail to open, so keep the command
running and use the printed URL if that happens.

On a shared machine, use `fusor login --no-browser` to print the URL only.
Otherwise, other local users may see the sign-in state and challenge in
the arguments to the browser opener.

Back in the terminal, check the account if asked. No row is marked.
To keep the sign-in, press 1 and then Enter. When the plan is ready,
Fusor shows the following notice and continues in the same terminal.
Only the separate `fusor login` command adds the last line.

```text
Signed in with ChatGPT.
Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. Set a limit at https://chatgpt.com/settings/usage.
Run fusor to start.
```

If you copy the settings URL, stop at `usage`. A plan alone gives no
default pair. With no named lead, Fusor suggests GPT-6.3 Astra with GPT-6.1
Terra, or [what your plan lists](#choosing-default-models), and waits for
your answer. To use Claude models too, add an Anthropic key with `fusor setup`.
The prices shown are list rates per million input and output tokens.
Plan turns use your allowance and any credits you authorised in ChatGPT.
They do not count towards a dollar budget. For an unattended run, pass
`--model openai:gpt-6-luna --no-delegate`. `fusor setup` still asks for keys.

`fusor login --help` explains where Fusor keeps your sign-in.

```text
Fusor saves your sign-in to ~/.fusor/chatgpt-auth.json.
Run fusor logout to remove it.
```

If you set `FUSOR_HOME`, the file is `$FUSOR_HOME/chatgpt-auth.json`.
`fusor logout` tries to revoke the tokens and removes them from the file,
keeping the registered clients. `fusor logout --forget` deletes the file,
including the registered clients, without revoking tokens.

Direct OpenAI requests send your code to OpenAI whether you use your
ChatGPT plan or a metered API key. Your sign-in takes precedence over
`OPENAI_API_KEY`, including in scripts. Only your home
`~/.fusor/settings.json` can set `providers.openai.auth` to `"apiKey"` or
`"chatgpt"`. The run flag `--openai-auth api-key` or `--openai-auth chatgpt`
overrides that choice through `/clear` and `/resume`. Fusor never saves the flag.

### Signing in over SSH

Fusor skips the browser over SSH, even with a forwarded display, and on
Linux without a display. End the current attempt before trying either route.

- **Forward the callback port.** Connect with
  `ssh -L 1455:127.0.0.1:1455 <remote>`. Run
  `fusor login --no-browser --port 1455` on the remote machine. Open the
  printed URL in your local browser and confirm the account in the remote
  terminal if asked.
- **Move your sign-in.** Sign in on a machine with a browser. Move only
  `chatgpt-auth.json` to the remote Fusor home over SSH. Leave no copy
  behind. Each machine keeps its own `host-id`.

## Starting with keys

Choose a provider on the start screen to enter just that key. Input is
hidden. Fusor tests the key and saves it in `~/.fusor/credentials.json`
or `$FUSOR_HOME/credentials.json` with mode 0600. It prints the one line
that matches your choice and leaves your shell unchanged.

```text
Saved. You can also set ANTHROPIC_API_KEY in your shell.
Saved. You can also set OPENAI_API_KEY in your shell.
Saved. You can also set OPENROUTER_API_KEY in your shell.
```

If the provider refuses the key, you can try again. Skipping the chosen
key with Enter or failing to reach its provider ends this launch with
code 2. A failed save exits with code 1.

When a launch with flags such as `--trust` or `--no-trust` needs keys,
Fusor still asks for Anthropic, OpenAI and OpenRouter keys in order.
With trust settled, this also applies if `TERM` is missing, empty or
`dumb`. Press Enter to skip a provider. An Anthropic key alone is enough
to start. A session without the folder's files takes no key or model
from the folder.

At a key prompt, and while a key is tested, nothing you type is shown, and
what you type before a prompt appears answers nothing. This starts at the
trust question, so a key typed straight after answering it is not shown either.
Ctrl+C restores the terminal and exits with code 130. Ctrl+Z, Ctrl+Y and
Ctrl+\ do nothing there. If the terminal hangs up before the chat starts,
Fusor restores it and exits with code 129.

Fusor asks only when its input, output and error output are all a terminal.
With input or output redirected there is no interactive session at all: Fusor
says it needs a terminal, points to `fusor -p`, and exits with code 2. With
only the error output redirected (for example `fusor 2>log.txt`) and no key,
Fusor does not ask: it writes one line to the error output saying no key was
found and that this launch cannot ask, and exits with code 2. A lead that can
run alone still starts. If `~/.fusor/credentials.json` cannot be used (group or others can
read it, or it is not a JSON object of keys), Fusor says how to fix it when it
starts and exits with code 1 before asking for a key or sending one anywhere.
When a key in the environment lets Fusor start, the question about a model
that cannot run offers no row to enter a key until the file is fixed. If the
terminal cannot be opened to ask, Fusor says so and exits with code 2.

If the lead can run but your keys give no default sidekick, the lead
works alone. The same applies if a sidekick selected by your settings
or a `--settings` file lacks access or a price, or isn't on your plan.
Fusor says why at launch and in `/status`. In a supported Git checkout
with history, an unavailable sidekick named by `--sidekick-model` or
managed policy prompts you to choose a replacement.

In a trusted folder without Git history, Fusor can send files to the
sidekick's provider for scouting and edits. Use `--no-delegate` or set
`sidekick.model` to `"none"` to keep the lead alone. When only scouting is
available and the sidekick cannot run, chat opens with the lead and tells
you why.

Scouts need Git 2.40 or newer to run Git commands. Each command uses a
private copy of the worktree's index, with lazy fetching, the file-system
monitor and textconv caching turned off. Fusor drops relative and
project-local entries from `PATH` and filters environment variables that
could run programs or load configuration or libraries from the project.
With a split index, Git can still update the modification time of
`.git/sharedindex.<sha>` without changing its contents.

If your personal lead needs a missing key, has no price, or uses a provider
this build doesn't support, Fusor normally asks what to run. Each option
shows where your code goes and the rates per million input and output tokens.
No row starts marked. Use ↑ or ↓ or a number to mark a row, then press Enter. Esc
and Ctrl+C here quit with code 2.

Choosing models here leaves your saved defaults unchanged. For a new chat, the
choice holds [until you save others or Fusor exits](#how-long-your-picks-last). When Fusor
asks because a session you resume cannot run its own lead or sidekick, the answer is for
that session only. A resumed session is offered only models at
the provider it last used and, on OpenRouter, at the same upstream vendor. The key
option asks only for the missing key and saves it if it passes the check.

## Model names

Use a short name or a full `provider:model` reference with `--model` for the
lead and `--sidekick-model` for the sidekick. You can use any of these models
in either role if you have access. If you're using a ChatGPT plan, it must
list the OpenAI model you choose.

| Model | Short name | Direct reference |
|---|---|---|
| Fable 5.2 | `fable` | `anthropic:claude-fable-5-2` |
| GPT-6.3 Astra | `astra` | `openai:gpt-6.3-astra` |
| Opus 5.5 | `opus`, `best` | `anthropic:claude-opus-5-5` |
| GPT-6.2 Sol | `sol` | `openai:gpt-6.2-sol` |
| Sonnet 5.5 | `sonnet` | `anthropic:claude-sonnet-5-5` |
| GPT-6.1 Terra | `terra` | `openai:gpt-6.1-terra` |
| Haiku 5.5 | `haiku` | `anthropic:claude-haiku-5-5` |
| GPT-6 Luna | `luna` | `openai:gpt-6-luna` |

The table shows what the short names mean by default. To change a Claude
short name, set its full Anthropic ID in your personal `~/.fusor/settings.json`,
for example `{"modelAliases": {"opus": "claude-opus-5-5"}}`. This choice wins
over `ANTHROPIC_DEFAULT_OPUS_MODEL` in your shell, which in turn wins over
the built-in name. `best` follows `opus`. The same order applies to `sonnet`,
`haiku` and `fable`. A full model ID skips alias lookup.
An explicit provider prefix always wins. For example, `openai:astra`
selects GPT-6.3 Astra, while `anthropic:astra` looks for the literal ID
`astra` at Anthropic. On the command line only direct Anthropic models accept
the `[1m]` suffix. When Fusor imports a Claude name that used OpenRouter, it
keeps both the route and any `[1m]` request in your settings.

For OpenRouter, use `openrouter:anthropic/claude-opus-5.5`,
`openrouter:anthropic/claude-haiku-5.5` or `openrouter:openai/gpt-6-luna`.
These are the three OpenRouter routes with built-in prices.

If you replace a price for a model or route listed here in
`~/.fusor/prices.json`, you can omit `context_window` to keep its built-in
window for automatic compaction.

Run `fusor --model openai:gpt-6.3-astra --no-delegate` to start Astra alone.
In chat, choose it from `/model` or type `/model astra`. This changes only
the lead for this session.

`/model` opens one screen with Lead, Sidekick and Critic side by side, and one effort
scale for the lead and sidekick below them. Each row
shows the list price in USD per million input and output tokens. A dim row
cannot be picked. The line under the columns gives the reason, or says where
the model runs and who pays.

| Key | What it does |
|---|---|
| Up, Down | move within the column |
| Left, Right | move between columns, or change the effort on the scale |
| Tab, Shift+Tab | move between the columns and the scale |
| Space | pick the row, marked `✓`, or the effort in brackets |
| Enter | use your picks in this chat |
| Esc | close the screen and change nothing |

Moving picks nothing. Enter works from any row once you have picked something. It
changes only the roles you picked anew, and one question covers them all if Fusor has
to ask. While a new lead waits, the one still working is marked `in use`. In a window under 90 columns wide only
the column you are in shows prices. Under 66, only that column is shown, with your
other two picks below it. A model priced only in your own
`~/.fusor/prices.json` is not listed, but you can type its name. If the window is too
short for everything, the scale goes last. `/effort` always shows it.

`/effort` opens the screen on the scale, and `/effort low`, `/effort medium` or
`/effort high` sets the effort of both the lead and the sidekick at once. The lead's next
request and the sidekick's next attempt use it. A request already sent and a running
attempt keep theirs, and no task restarts. The critic keeps its own effort.

- **Cost.** Changing the lead's effort can make its next request re-read the whole
  conversation instead of using the provider's cache. Fusor says so when it applies.
- **Other values.** The scale never rounds. If the lead or sidekick runs at `xhigh` or
  `max`, or the two differ, it marks no stop and shows both. For `xhigh` or `max`, start
  with `--effort` for the lead or set `pairEffort` for both.
- **Later sidekicks.** An effort you set in chat also applies to a sidekick you choose
  later. If you leave the scale alone, a new sidekick gets its own default, and Fusor
  says so when that is another effort. To hold the effort already in brackets, press
  Space on it.
- **What can change.** Chat can change an effort that a flag or a file set. One set by
  managed policy stays. If policy sets only the lead's or only the sidekick's, `/effort`
  changes the other.
- **How long it lasts.** The change lasts for this chat. A resumed session resolves effort
  from your flags and settings again, so use `/model save` to keep it.

`/model sidekick` opens the screen on the sidekick. You can also type a name, as in
`/model sidekick haiku`. The change starts with the next attempt at a task. Fusor asks
first if the new sidekick would get your code somewhere the one in use does not, or if
there are unfinished tasks. The question names the model, where new task briefs and the
files they name go, who pays, and what happens to each group of tasks:

- A task in progress finishes on the model it started with.
- A task waiting for a rate limit to lift, or paused, restarts on the new sidekick if
  the change removes what stopped it. For example, a task paused because your Anthropic
  credits ran out restarts on an OpenAI model. Otherwise it stays as it is.
- If the new sidekick is on a ChatGPT plan that has stopped, no task restarts and new
  tasks are refused until the plan works again.

Press Esc to keep the sidekick and leave its tasks alone. An OpenAI sidekick uses the
access your chat already uses. Choosing one never moves you from your ChatGPT plan to an
API key, and a model your plan does not list is refused. An effort you set with
`pairEffort` or `/effort` applies to the new sidekick too.

Type both models to set the lead and sidekick with one question, as in
`/model astra+terra`. If either cannot run, neither changes.

Pick None, or type `/model sidekick none`, to have the lead do the work itself.
`/model opus+none` sets the lead too. The lead is told, and new tasks are refused until you
pick a sidekick. Its permissions stay as they were, and finished work can still land. None
has to wait until every task is finished or cancelled. Until then its row is dim, and Fusor
names the tasks. Ask the lead to finish or cancel them. When you pick a sidekick again,
Fusor compares its destination with the lead's and asks first if they differ, even for the
sidekick you had before.

A chat that started without a sidekick cannot add one, and the screen says why delegation
is off. That includes a chat started with `--no-delegate` or with None saved, and a
session resumed after you picked None. Start or resume with `--sidekick-model NAME`
instead.

The choice lasts for this chat, and a resume restores it. Use `/model save` to keep it for new sessions.

Type `/model critic` to choose who reviews finished work, with or without a
sidekick. It opens the screen on the critic, with None, Auto and the lead-tier
models. Your lead is dim there, and so is one you have just picked. You can also type a name, `auto` or `none`, as in `/model critic astra`.
Auto shows the critic it chose. A later change of lead does not choose again.
Pick Auto again for that. Pick None to remove a critic that has stopped.
If the critic would send code somewhere new, Fusor first asks. It compares the
destination with the critic in use, or with the lead when there is none. Your
sidekick's destination does not count, because a sidekick gets only task briefs
and the files they name. The question names the model, where code goes, who pays
and what the critic will see. Press Enter to change, or Esc to keep the critic
you have. Nothing changes and nothing is sent until you answer. If the window is
too small to show all of that, make it larger. A critic from a trusted
repository's settings starts without a question. The opening chat names it.

Fusor uses your choice for the next review. A review already sent finishes on
its own critic. If you turn a critic on while the lead is working, it reviews
the lead's own work from your next request, so it sees every change. If the
lead is finishing a task in the sidekick's place, that review can use the
critic at once, and tells the lead that commands run while the critic was off
are missing. A task never gets an extra review because you changed critics.

By default a review has `context` depth: the goal, the changes with
surrounding code, the commands with their results, and the lead's draft answer.
Results can include text from files the commands read, even ones that did not
change. [How Fusor works](how-it-works.md) says which output is sent. Start Fusor with
`--critic-depth diff`, or set `critic.depth` to `"diff"`, to send only the goal
and the changes. A critic you choose in chat uses the same depth and limits as
one chosen at launch.

The critic must differ from the lead. If you make the critic's model the
lead, or Fusor goes back to it after a failed change, the critic turns off
and Fusor says why. You can change a lead, sidekick or critic set by a flag or the
`--settings` file from chat. One set by managed policy stays. If you move OpenAI from your
ChatGPT plan to your API key during a chat, an OpenAI critic moves too. If
it had stopped at the plan's limit, it starts again and Fusor says so.
`/status` shows the critic, who pays and the review depth, or `Critic: Off`. It also
shows the sidekick in use and its effort, and any other destination that unfinished
tasks still send code to.

Type `/model save` to start new sessions with the models in use. In this run
[they come before flags and files](#how-long-your-picks-last). Fusor lists
the changes, then offers **Save for me** in `~/.fusor/settings.json` and, in
a repository you have trusted, **Save for this repository** in
[`.fusor/settings.json`](#sharing-settings-with-a-repository). An effort you set in
this chat, or on the screen before it, is saved as `pairEffort`. If you set none, effort is
left as it is. The list also names any other setting that will still win in this folder
after this run, such as one you imported from Claude Code. Managed policy wins during this
run too. The list leaves out a lead change that has not happened yet. `/model save` saves None for the sidekick only if you
picked None in this chat, or resumed a session where you last picked None with `/model`.
If the lead works alone for any other reason, such as `--no-delegate`, None marked on the
screen before the first chat, or an answer at launch because the sidekick could not run,
your saved sidekick stays. The list says so. To save None there, type
`/model sidekick none` first, then `/model save` again.

## Repository settings

### Sharing settings with a repository

Run `fusor init` anywhere inside a trusted repository. If you haven't trusted
it yet, review the project and run `fusor trust` to trust it and everything
below it. Check the target path and proposed changes before you answer.
Press Enter to cancel or type `y` and press Enter to save. For a script, use
`fusor init --yes`. Without a terminal, Fusor requires `--yes` and writes
nothing if it's missing.

Fusor writes full `provider:model` references for the current lead and
sidekick, any explicit `pairEffort` and the current `profile.level` to
`.fusor/settings.json` at the root. It leaves out your lead-only
`effortLevel`, credentials, access choices, prices, dollar cap, aliases and
personal preferences.

Fusor checks each role, the shared effort and the level separately. A
choice in `.fusor/settings.local.json` stays local if the shared file
already sets that field. For example, if the repository names Astra as
lead and you use Haiku locally, the shared lead stays Astra. If the
shared file leaves a field unset, `fusor init` proposes sharing your
local choice for it. The preview and result explain both cases.

If you or the repository chose a critic, `fusor init` shares its full
name, or `auto` or `"none"` as written. Otherwise it leaves the critic
unset. It never shares your critic's depth, limits or number of rounds.
It leaves out a critic that matches the shared lead and explains why.
If the shared file already names one, it stays and `fusor init` says so.

Fusor resolves both roles even before the first commit, when a sidekick
can scout and edit. Only an explicit solo choice saves `"none"` for the
sidekick. If you cannot run a shared model, `fusor init` leaves that role
alone and explains why. Your personal fallback stays private. If both
shared models are skipped and there is no explicit shared effort or level
to save, the command writes nothing and exits with a nonzero status.
If the settings and ignore rule are already in place, repeating a
successful save also succeeds.

Here is an example with comments. Fusor writes ordinary JSON without comments.
The critic is off unless a file or flag names a model or `auto`.

```jsonc
{
  "lead":     { "model": "openai:gpt-6.3-astra" }, // Plans and reviews
  "sidekick": { "model": "openai:gpt-6-luna" },    // Takes delegated tasks
  "critic":   { "model": "none" },                 // No extra review
  "pairEffort": "high",                            // Ask both models for high effort
  "profile": { "level": "standard" }               // Keep the usual delegation limits
}
```

Commit the shared file and any change to the root `.gitignore`. Fusor adds
`/.fusor/settings.local.json` when needed and leaves the local file alone.
An existing rule in the checkout's `.gitignore` files counts. A rule in
`.git/info/exclude` or a private excludes file applies only to this clone,
so Fusor still adds the shared entry. It warns if the shared file is
ignored or a negation leaves the local file visible. If Git already
tracks the local file, the ignore entry cannot untrack it. To keep the
file on disk and remove it from the index, run
`git rm --cached -- .fusor/settings.local.json` and commit the removal.

Fusor checks trust again when you confirm. It keeps unrelated settings,
key order and file permissions. A changed settings file is rewritten with
two-space indentation and a trailing newline. An unchanged file keeps its
original bytes. Fusor refuses malformed JSON, duplicate keys and numbers it
cannot write back exactly. It also refuses symlinks at
`.fusor`, `.fusor/settings.json` and the root `.gitignore`. If another
editor changes a choice while you're reviewing it, run the command again
to review the new choice. If the settings save succeeds but updating
`.gitignore` fails, fix the reported problem and run the command again.

### Which settings win

To override just the sidekick for yourself in this repository, put
`{"sidekick": {"model": "haiku"}}` in `.fusor/settings.local.json`. Use
`"none"` in place of `"haiku"` to run the lead alone. Leave the local file
out of commits. Both files require folder trust, even if the local file is
untracked. A change to models, effort or level alone never asks for trust again.

Fusor resolves each role, its effort and the level separately. For Fusor
settings, the first source that makes a choice wins.

1. Managed policy.
2. A specific flag (`--model`, `--sidekick-model`, `--critic-model`, `--effort`
   or `--level`), then the file passed with `--settings`.
3. A lead, sidekick or critic chosen in chat with `/model`. In a running chat this replaces
   a choice from any source except managed policy. When you resume, a flag wins unless you have
   [picked or saved that role in this run](#how-long-your-picks-last).
4. `.fusor/settings.local.json` in the repository.
5. `.fusor/settings.json` in the repository.
6. Your personal `~/.fusor/settings.json`.
7. The built-in defaults.

All three Fusor files take [short names or full IDs](#model-names).
Within one file, `lead.model` wins over the old spelling `model`.
If you have an OpenRouter key and no Anthropic key, a bare Claude name
such as `haiku` in any settings file goes through OpenRouter. This also
applies to managed settings and the file named by `--settings`. The flag
`--model haiku` selects Anthropic. To choose the route explicitly, use
`openrouter:anthropic/claude-haiku-5.5` or `anthropic:claude-haiku-5-5`.

For `permissions.allow`, `permissions.ask`, `permissions.deny` and
`permissions.defaultMode`, each Claude Code file comes immediately after
its Fusor counterpart. That puts `.claude/settings.local.json` ahead of
`.fusor/settings.json`, `.claude/settings.json` ahead of your personal
Fusor file and `~/.claude/settings.json` last. Rules from all these files
apply. Fusor checks deny, then ask, then allow. A folder cannot loosen a
mode you set. Changes to permissions still take effect after the import.
`FUSOR_HOME` and `CLAUDE_CONFIG_DIR` replace `~/.fusor` and `~/.claude`
respectively.

### What runs

A trusted project can choose a more expensive model, a different provider
or another upstream vendor on OpenRouter without asking again. It cannot
set provider addresses, credentials, your choice of plan or API key, or
your dollar limit. The opening chat names both models, the source of
each choice and who pays. If you omit the sidekick from the shared file
above and choose Luna in your personal settings, you might see these lines.

```text
Lead      GPT-6.3 Astra  .fusor/settings.json    OpenAI API key
Sidekick  GPT-6 Luna     ~/.fusor/settings.json  OpenAI API key
```

Each active model needs a price and access. Suppose your personal lead
is Opus, you have an Anthropic key and your ChatGPT plan lists Luna but
omits Astra. Fusor explains why it skipped Astra and names the file. Opus
leads and Luna stays on your plan, even if you also have an OpenAI key.
For either role, Fusor explains each repository model it skips and
tries the next source. If the local choice cannot run, it checks the
shared file, then your personal choice. It uses the default if you have
no personal choice. It leaves the other role and the files alone.

On resume, including `--continue` and `/resume`, the session starts with
the last lead it used. If you changed the lead with `/model`, that is the
one you changed to, unless Fusor had to go back. `--model` overrides the
last lead unless you have
[picked or saved that role in this run](#how-long-your-picks-last).
Managed policy overrides both. The conversation goes only
where it was last sent, so a lead at another provider, or at another
upstream vendor on OpenRouter, is refused. To move it, resume without
`--model` and use `/model` in chat, which asks first. If managed policy sets
a lead at another destination, you cannot resume the session while that
policy applies, even if you moved it there with `/model`.

If the last lead has no key or price, or your plan no longer lists it, chat
asks what to run and `-p` stops and says what is missing. After you change
the lead, Fusor can go back to the old one only until that chat ends. If you
quit before sending another prompt, the session resumes on the old lead. If
you send one and quit before the new lead has answered, it resumes on the new
lead. If that model then refuses the conversation, resume in chat and use
`/model` to go back.

A resume also starts on the last sidekick, or None, that you picked with `/model` in that
session. Managed policy, `--sidekick-model`, `--no-delegate` and a `--settings` file come
first, for that launch only. If you have [picked or saved that role in this run](#how-long-your-picks-last),
the flag and the `--settings` file no longer come before the session's own choice. To keep a
flag's sidekick, or None, for later resumes too, pick it with `/model` in that chat, although it
is already in use.

If the sidekick has lost its key, price or place on your plan, chat asks what to run and `-p`
stops. Another sidekick you choose there is the session's from then on. If you choose the
lead alone, later resumes start alone without asking, `-p` included, until the sidekick can
run again. Each one names the sidekick and says why it cannot run. To make None last, use
`/model sidekick none` in the chat. In a folder where the sidekick can only scout, the lead
starts alone instead. A sidekick or None from the [screen before the first chat](#choosing-default-models)
is the session's own too when your settings do not hold it, as after `s`. So is one you chose
when Fusor asked what to run in a new chat, unless it is what your settings files already give.
Otherwise the sidekick comes from
[what you picked or saved in this run](#how-long-your-picks-last), then from your settings.

If the lead starts alone while the session still has unfinished tasks, Fusor names them. It
also says when resuming with `--sidekick-model NAME` would let you finish or cancel them.
While there are such tasks, `/model sidekick none` in that chat is not kept for later
resumes, and the reply names them.

Fusor resolves both efforts and the level again at launch, so an effort you set in chat is
not restored.

### Effort and level

`pairEffort` requests effort for both models. `effortLevel` and `--effort`
apply only to the lead. For the lead, the first file with either setting
wins, with `pairEffort` first if both appear there. For the sidekick, Fusor
looks only for `pairEffort`. Settings accept `low`, `medium`, `high`, `xhigh`
and `max`. Each model gets the closest effort it supports.

`profile.level` (`standard` by default, or `max`) sets
[delegation limits and default efforts](how-it-works.md#choosing-a-pair).
For example, if the shared file sets `"profile": {"level": "max"}` and
`"pairEffort": "high"`, the local file sets `"pairEffort": "low"` and you
pass `--effort medium`, the lead gets medium and the sidekick low. The
level stays at max. Fusor names the file behind a project's effort or
level at launch.

## Reading `fusor config`

Run `fusor config` or `fusor config report` to see the models and settings
for a new chat. You can pass the same settings file and model flags you
plan to use at launch. The sidekick row shows the chosen model or `none`
and explains any problem resolving that role. Use `--no-delegate` to
inspect a solo run.

The `critic.model` row shows the critic for a new chat, or `none`. With
`auto` it also says why Fusor picked that model. Each limit, such as
`critic.rounds`, has its own source.

In a trusted folder, `delegation.scouting` tells you whether the sidekick
can answer questions about live files. Check `delegation.privateQuery`
for questions about proposed changes, `delegation.edits` for sidekick
edits and `delegation.landing` for how those changes reach you. The report
explains unavailable choices and marks checks that still need to run.
It makes no private copy. The same rows appear in the JSON report.

```sh
fusor config
fusor config --settings team.json --effort medium
fusor config report --json
```

Look up a setting such as `lead.model` or `profile.level` to see its value
and source. Each permission rule has its own source, so you can find the
file to edit even when several files contribute rules. If Fusor skips a
repository model, the report explains why and shows the model in use.
The check runs offline. Only a live check at launch can confirm whether
your ChatGPT plan lists a model. The effort rows show the requests before
each provider applies its model limits. A provider's `cacheTtl` is an
optional override. Each role's `cacheTtl` shows the chat tier. The lead
row notes when a solo `-p` run would use the short tier instead.

Before an upgrade has carried your settings across, both `fusor config` and
`fusor init` preview the same one-time import as the next unattended launch.
For example, `pending import from ~/.claude/settings.json (model)` means
the lead still comes from that file. Neither command saves personal
settings or marks the import complete. After launch saves the choice,
the report names the Fusor file that now supplies it. If the preview
fails, the report explains why (`import_error` in JSON) and leaves the
unused Claude key list empty until it can tell which keys are needed.

Both previews explain skipped imports, including invalid model overrides
for aliases you aren't using. They name the key, file and reason without
printing the rejected value. The JSON report includes `import_warnings`
and `import_notices` even if a later setting stops the preview.

The report includes refused and unsupported keys, unreadable files and
invalid rules. It lists unused Claude Code keys by file, showing names
only, even for `env`. It hides credentials and omits pending imports from
the unused list. Before you trust a folder, the report skips its settings,
including a file inside the folder named by `--settings`.

In JSON, `effective` uses dotted names as keys. For example,
`effective["lead.model"]` has a `value`, a `source` and a `file` when a file
supplied the value. Permission rule lists contain one such entry per rule.
`skipped_models` explains the fallbacks and `unused_claude_keys` groups the
unused names by file.

## Choosing default models

When your personal `~/.fusor/settings.json` leaves the lead or the sidekick
unset, a new chat opens with one screen for its models. Either `model` or
`lead.model` counts as a saved lead. A `sidekick.model` of `"none"` starts a solo
chat without the screen. When you have
[Claude Code suggestions](#claude-code-settings), you review those defaults
and choose the two roles there instead.

With only an OpenAI key it looks like this:

```text
Choose models · List rates in USD per million tokens, input/output
Enter saves your picks to ~/.fusor/settings.json. s uses them for this run only.

Lead                          Sidekick                 Critic
   Fable 5.2     no key          Sonnet 5.5             ✓ None
❯✓ GPT-6.3 Astra $8/$40        ✓ GPT-6.1 Terra            Auto
   Opus 5.5      no key          Haiku 5.5                Fable 5.2
   GPT-6.2 Sol   $2/$10          GPT-6 Luna               GPT-6.3 Astra
                                 None                     Opus 5.5
                                                          GPT-6.2 Sol

Effort     low ───── [medium] ───── high
Sends code to OpenAI, your API key: lead GPT-6.3 Astra, sidekick GPT-6.1 Terra
openai:gpt-6.3-astra · OpenAI, your API key
↑↓ move · Tab next · Space pick · Enter save · s just once · Esc quit
```

A ✓ marks the model each role will use, and the screen opens with a suggestion
marked. Move with the arrow keys and Tab, and press Space to mark another model.
You can start with one, two or three models. A dim row cannot run. Move to it to
see why: it has no key or no price, your plan does not list it, or Fusor could not
read your plan's list.

The lines under the effort scale name every place the marked models send code to,
including the upstream vendor on OpenRouter, and who pays there. Enter and `s`
accept those places. They work only once the whole of those lines has been on
screen for a moment.

| Key | What it does |
|---|---|
| Enter | Saves the marked lead and sidekick to `~/.fusor/settings.json` and starts the chat with them |
| `s` | Starts the chat with the marked models and saves nothing. They hold [until you save others or Fusor exits](#how-long-your-picks-last), and Fusor asks again the next time you launch it |
| Esc | Starts the chat with the models it would use anyway, or quits with code 2 when it has no lead to start with or a critic that is set would stop it. The last row says which |
| Ctrl+C | Quits with code 130 and saves nothing |

A critic is saved only if you press Space in its column, and an effort only if you
choose a stop on the scale. A role, critic or effort that a file or a flag has
already set is there to read, with its source. Enter never replaces it. It also
saves nothing if the file has gained another value for one of your picks since the
launch read it. A saved `default` or `opusplan` names no model, so Enter can replace it.
It can also replace a value that Fusor skips, such as a misspelt effort.

If the sidekick in your personal file cannot run, the file keeps it. You can pick
another one on the screen [for this run](#how-long-your-picks-last). If you save a
lead, new chats start with it alone until the saved sidekick can run or you change
`sidekick.model`.

Where Fusor has no sidekick to suggest, it marks None, and Enter saves that too. The screen
says so. New chats then start without a sidekick until you change `sidekick.model`.

A model cannot review its own work, so a critic that is already set can clash with the
lead you mark:

- A critic from the repository's Fusor files is not used beside that lead. The screen says so.
- For a critic from your personal file, Fusor suggests another lead if it can. If you keep
  the clash, it asks for another critic after the screen, and at each launch until you
  change `critic.model` or the lead.
- A critic from `--critic-model`, `--settings` or managed policy stays, and its model cannot
  be marked as the lead. If the chat would have started on that model, Esc prints the reason
  and quits with code 2. If no lead can start with it, Fusor does the same without opening
  the screen.

Where the lead works alone, for example without Git history or with this folder's
files left out, the screen says so. You can still save a sidekick for other chats, and
the screen shows where that one would send code on a line of its own.

Fusor skips the screen if managed policy, a model flag, `--settings` or
either repository Fusor file chooses a role. It also skips it on resume, after
`/clear` and in print mode (`-p`). It opens only on a terminal that can draw it:
not when the error output is redirected, and not when `TERM` is unset, empty or
`dumb`. There the chat starts with the pair your keys give. With no such pair, or
with a lead or required sidekick that cannot run, Fusor prints the reason in one
line and exits with code 2. A window under 40 columns wide, or too short to show
the places and payers, asks you to enlarge it. Until then only Esc and Ctrl+C work.

With OpenAI as your only access, Fusor has no default pair. The screen then opens
each time you launch a new chat, until you save or name a lead. For a script, name the models, as in
`fusor -p "..." --model astra --sidekick-model terra`.

A ChatGPT plan may not list every model. Fusor checks its list before it
suggests anything.

| Your plan | What Fusor suggests |
|---|---|
| No Astra | GPT-6.2 Sol as the lead |
| No Terra | GPT-6 Luna as the sidekick, or none if Luna is missing too |
| Only Terra or Luna | That model as the lead, with no sidekick. Terra comes first |
| No Luna, and you have an Anthropic key | Opus 5.5 with Terra, or alone if Terra is missing too. A lead you saved stays |
| The list cannot be read | No model on the plan. Fusor shows the reason. With an Anthropic key the lead starts alone |

An API key never pays for a suggestion that replaces a model your plan lacks.
You can still mark another row that uses a key. If you have an Anthropic key and
your plan has no Luna, the lead works alone until you choose. Fusor says why, also
when a flag or a settings file names the lead.

The chat and `fusor setup` both keep other settings and the file's existing
permissions. They replace the file in one rename and never write through
a link into Claude Code's settings. A link that names no file is replaced by a
new file. A new file gets mode 0600 in a directory created with mode 0700.
The file is rewritten as plain JSON: its keys keep their values and their
order, but not their spacing, a key written twice is kept once,
and a number too large to hold exactly is rewritten. If `lead`, `sidekick` or
`critic` is there and is not an object, nothing is written and Fusor says which one,
for example `Not saved: lead in ~/.fusor/settings.json is not an object.`
If saving fails, the chat still uses your choice and tells you why it
couldn't save it. Set `FUSOR_HOME` to use a directory other than `~/.fusor`.

### How long your picks last

The last models that you picked for new chats, or saved, are the ones every new chat of this run
starts with: the first one and each one that `/clear` starts. A pick is an answer on the screen,
with Enter or `s`, or to Fusor's question about what to run or which critic to use. For a role
you have not picked or saved, new chats read your flags and settings as usual.

- Your picks come before `--model`, `--sidekick-model`, `--critic-model`, `--effort`, a
  `--settings` file and every settings file. Only managed policy comes first. Fusor
  asks once, and then uses your answer, if the sidekick that policy sets cannot run, or if policy
  sets the lead to `default` or `opusplan` and your keys give no pair. Any other lead or critic
  from policy that cannot run stops the launch.
- `/model save`, in either place, does the same for every model it saves. It also counts for a
  sidekick of None that the file has already. If the save fails or you close the list, nothing
  changes.
- A change you make in a chat with `/model` and do not save is for that chat only.
- Fusor does not ask the same question again unless your answer can no longer run.
- When Fusor exits, unsaved picks are gone. The next launch reads your flags, then your files.

A session you resume starts on its own lead, sidekick and critic. For a role you have picked or
saved in this run, they come before the flag and the `--settings` file too. If the session has no
sidekick or None of its own, it uses the one you picked or saved, because you may have left out a
provider on purpose. That is not recorded in its log. It never uses a lead, critic or effort
picked for new chats. If your saved critic cannot run and you have answered that already, a
resumed session without a critic of its own has none, and Fusor says so.

The log of a new chat records the sidekick or None you picked or saved, so a later resume keeps
it. It does not if the first settings file that sets the sidekick has the same one: that session
follows the file.

## Running setup

`fusor setup` checks your keys, shows the models they can run and saves your
picks. It starts no chat.

1. **Keys.** Setup finds your provider keys in the environment and in
   `~/.fusor/credentials.json`, asks for each missing one with hidden input (Enter
   skips it) and tests each. When a stored key is refused, it asks for a
   replacement (Enter keeps the stored one). Nothing you type is shown until
   setup asks a `[y/N]` question or opens the model screen, and what you type before
   a prompt appears answers nothing. Until then Ctrl+C stops setup, but Ctrl+Z and
   Ctrl+\ do nothing. A key you typed is saved before the next step.
2. **Other settings from Claude Code.** On the first import, setup lists your
   [compaction, dollar cap, aliases and attribution](#claude-code-settings) and
   asks `Save these settings? [y/N]`. If you answer No, the next `fusor setup`
   shows them again, and no chat uses them before that. Either answer holds whatever
   you do on the screen, Ctrl+C included.
3. **Models.** The [model screen](#choosing-default-models) opens with the lead,
   sidekick and critic side by side.
4. **Result.** Setup prints what it saved and where code will go.

| Key on the screen | What it does |
|---|---|
| Space | Picks the model under the cursor for that role |
| Enter | Saves your picks to `~/.fusor/settings.json`. It starts no chat, so there is no `s` here |
| Esc | Leaves your models as they are. The key you typed and the settings from step 2 stay |
| Ctrl+C | Quits with code 130. No model is saved, and what the earlier steps saved stays |

**What is marked.** A saved model stays marked until you pick another. It keeps
its spelling in the file, an alias such as `opus` included. If it cannot run, its
row and the lines under the scale say why, and Enter alone never replaces it. Pick
another model to do that. For a role with nothing saved, setup marks a suggestion,
and Enter saves it. Setup's own suggestion for the lead is not your saved critic if
another lead can run. If there is no suggestion that your keys can run, nothing is
marked and you pick one. A critic is saved only if you pick it, and an effort only
if you choose a stop.

**What can be picked.** Setup checks each model against the list that your key's
provider gives, or against your ChatGPT plan's list if OpenAI runs on the plan. If
the plan's list cannot be read, no model on the plan can be picked and the screen
says so. An API key never takes the plan's place. If a provider could not be
reached, a saved model there stays marked, and setup says that it was not checked.

**Suggestions from Claude Code.** If your lead or effort is unset, the screen marks
the ones from `~/.claude/settings.json` and names that file. Left alone, the effort
is saved for the lead alone, as `effortLevel`. A stop you choose is for the lead and
the sidekick, as `pairEffort`. With Enter the suggestion is answered, whatever you
picked. With Esc only `fusor setup` shows it again: a chat neither asks about it nor
saves it. The same goes for Ctrl+C if step 2 had a question for you. A Claude Code
model of `default` or `opusplan` leaves both roles unset unless you pick a model. If
your keys give no default pairing, as with OpenAI alone, Enter saves the marked
suggestion instead.

**What setup cannot show.** A setting that managed policy hides, or an alias that
Fusor refuses, was not yours to answer. The next chat carries it over once policy
no longer sets it or the alias is repaired in the file that setup names. Until then,
a saved lead or sidekick that uses the refused alias cannot run. Setup says why, and
each launch that needs the alias stops. If you left that alias for later in an earlier
setup, this starts once you end setup on the model screen, with Enter or Esc.

A role that managed policy sets is there to read. Setup does not read a
repository's files, which can still [choose other models](#repository-settings) there.

**Exit codes.** Setup exits with code 0 when it is done, also after Esc if your saved
models can run. It exits with code 1 if no lead can start a chat, if a saved
model that cannot run stays, or if a save fails. After a failed save, setup names
the reason and repeats your picks. If only `settings-import.json` could not be
written, setup says that your settings were saved.

### Without the screen

The screen needs a terminal that can draw it, with input, output and error output
all on it. In a small window, setup asks you to enlarge it, and Esc still works.
Otherwise setup has no names to type and goes by the pair it recommends:

- **On a terminal that cannot draw,** for example with `TERM=dumb`, setup prints the
  pair and where code would go, then asks `[y/N]`. Enter means No.
- **With piped input,** the keys and answers are read as lines. Setup saves the
  recommended pair for roles with nothing saved. It asks first if there are
  suggestions from Claude Code, or if it offers other models as described below.
- **With `--non-interactive`,** setup asks nothing. It prints the preview of the
  Claude Code settings and accepts the available suggestions, with `effortLevel`
  for the lead alone. If the suggested lead cannot run, setup leaves it pending,
  saves the independent settings and exits with code 1. Otherwise, if Fusor refuses
  the alias that your saved lead or sidekick uses, setup exits with code 1 and saves
  nothing, the independent settings included. With OpenAI as your only access it has
  no pair to save and exits with code 1.

In the first two, if you have saved neither role, setup offers other models that your
keys or your ChatGPT plan list in two cases:

- OpenAI is your only access. The offer is GPT-6.3 Astra with GPT-6.1 Terra if both
  are listed.
- You have access to Anthropic and OpenAI, but OpenAI does not list GPT-6 Luna. The
  offer is Opus 5.5 with GPT-6.1 Terra.

If only one model is left, setup offers it as a lead that works alone. It saves none of
these without a yes. An API key never takes the plan's place here either. If your
Anthropic key does not offer Opus 5.5, setup has no other pair: it says so, saves no
model and exits with code 1.

A No saves no model. The keys you typed stay, unless there were suggestions from Claude
Code to review: then setup says `No settings or keys saved.`

In all three, setup keeps a saved model that can run and says
`Keeping your saved models`. If a saved model is retired or not offered to your key,
setup says so, saves no model and exits with code 1.

A saved model that cannot run is replaced only with your agreement when the
recommended model would send your code somewhere else: to another provider
or, on OpenRouter, another upstream vendor. Setup names the saved model, why
it cannot run, the replacement and where code would then go, and asks
`[y/N]`. Enter means No. After No, and always with `--non-interactive`,
setup keeps the saved model, says how to fix it (the key to set, or the
setting to change), saves no model and exits with code 1. When the
recommended model goes to the same place, as when a saved model has lost its
price, setup replaces it and says which model it replaced and why.

### Where keys are kept

Keys you type are saved to
`credentials.json` with mode 0600; keys from the environment are never saved,
and Fusor refuses to read the file if group or others can. If setup cannot
save a key you typed, it says why and exits with code 1.

## Automatic compaction

The lead normally compacts at 85% of its context window, or of
`autoCompactWindow` if you set a smaller window. Fusor clamps this setting
to 100,000–1,000,000 tokens. You can set it and `autoCompactEnabled` in
your personal file or either repository Fusor file. In sessions without a dollar
limit, it can start preparing a summary in the background at 90% of that
threshold. For a million-token window, preparation can start at 765,000
tokens. At 850,000 the lead waits if the summary is still running.

As soon as it can safely use the summary for the next request, the lead
replaces the earlier messages and keeps everything added since. Chat shows
`Conversation compacted`. Even a summary you never use can
[cost money or use plan allowance](costs.md#background-compaction).

To keep automatic compaction but start only at the threshold, set
`"autoCompactBackgroundEnabled": false` in `~/.fusor/settings.json` or in a
file you pass with `--settings FILE`. The explicit file takes precedence.
Folder settings cannot change this switch, even in a trusted project.
`"autoCompactEnabled": false` turns off both forms of automatic compaction.
You can still compact when changing models, and the lead can still recover
if a provider refuses an oversized request.

## Attribution

When the lead or a sidekick commits or opens a pull request for you, Fusor asks it to
end the commit message with `Co-Authored-By: Fusor <noreply@fusorcode.ai>` and the pull-request
body with `🤖 Generated with [Fusor](https://github.com/ccf/fusor-code)`. Fusor's own internal
commits never reach your branch and carry neither. A commit you make yourself is left alone.

Set `attribution` in any of the three Fusor files. A missing field keeps the default, an empty
string turns that field off, and any other string replaces it:

```json
{ "attribution": { "commit": "", "pr": "Made with Fusor" } }
```

`commit` must be one to eight `Token: value` trailer lines and `pr` a single line, each line
at most 200 characters, with no control, direction-mark or zero-width characters. Fusor
reports an invalid value at launch and ignores it, so the next file down decides; the default
applies only when no file has a valid value. `fusor config report` shows both fields and the
file each came from. Managed policy is Claude Code's file, so only its opt-outs count
(`includeCoAuthoredBy: false`, or an empty `attribution.commit` or `attribution.pr`), and they
override every other file. If `~/.claude/settings.json` turns attribution off the same way,
Fusor carries that opt-out across once. Custom Claude Code text is not copied, and it outranks
an `includeCoAuthoredBy: false` beside it. The model adds these lines by following its instructions, so a
commit it writes some other way may lack them.

## Update check

Interactive chat checks the crates.io index for a newer `fusor-code` at most once a day.
To turn it off, export `FUSOR_NO_UPDATE_CHECK=1` or set `"updateCheck": false` in `~/.fusor/settings.json`.

## Launch banner

The first chat shows the Fusor logo, including when you use `--continue` or `--resume`.
The `launchBanner` setting in `~/.fusor/settings.json` controls motion throughout
chat, including after `/clear` and `/resume`.

- With `"animated"` (the default), the logo lights up, a spark pulses beside
  running work and the bar beside a new question draws down once in about
  a tenth of a second. The question and its keys appear together. You can
  answer as soon as the keys are active, even while the bar is drawing.
- Set `"launchBanner": "static"` for a still logo, a steady ✦ beside running
  work and a complete question bar from the first frame.
- Set `"launchBanner": "off"` to hide the logo and keep the spark and bar still.

Typing, pasting or resizing ends the logo or bar animation immediately.
Over SSH or when the terminal is slow to respond, Fusor shows the whole bar
at once. Elapsed times keep updating with any setting.

The moving logo requires `COLORTERM=truecolor` or `COLORTERM=24bit`. Otherwise,
or when `NO_COLOR` is nonempty, the logo is plain and still. The spark and
bar can still move without colour. Fusor skips the logo in terminals smaller
than 45 columns or 21 rows. With `TERM=dumb` or in print mode there is no
logo or motion.

[Back to the README](../README.md)
