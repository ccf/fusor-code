# Unattended runs

How `fusor -p` runs one prompt with no one at the keyboard, what its flags do, and what its
exit code and JSON result tell a script.

`fusor -p PROMPT` runs one prompt unattended. The lead can ask a read-only
scout to search live files in any trusted folder. Try
`fusor -p "What delivery dates do the minutes promise? Quote the sources."`
in a folder of notes. Questions need no landing choice. Standard error shows
the scout's question, active count, dated sources, checked quotes and omissions.
Standard output still carries the answer or JSON.

For edits and questions about a proposed change, the sidekick needs a
private copy. In a plain folder or before the first commit, Fusor uses Git
to keep private history outside your folder. Each edit's checks must pass
and the lead must accept its diff before it merges into a private integration
branch. The lead's own edits go straight into your working tree.

- Use `fusor -p PROMPT --resume ID` to continue a session in the same project.
  The session keeps its history and earlier spend counts toward its budget.
  It starts on the [last lead it used](setup.md#what-runs) and stops if that
  model cannot run.
  `stream-json` emits only new log events before the result. The session
  picker and `--continue` remain interactive.
- `--land in-place` runs the final gates on the merged work, then writes it
  into your working tree. `--land hold` runs the same gates and records the
  result as a held landing for you to apply later. Omitting `--land` has the
  same effect as `--land hold`. A held landing leaves the run at exit code 7.
- `--no-delegate` runs the lead alone, with no delegation tools or prompt.
  The lead edits your working tree directly. If you also pass `--land`, Fusor
  warns you and ignores it.
- `--model ID` and `--sidekick-model ID` pick the lead and sidekick by
  [short name or full ID](setup.md#model-names). For example, pass
  `--model astra --no-delegate` to run GPT-6.3 Astra alone.
  Managed policy takes precedence over these flags. The flags win over
  `--settings FILE`, then [repository settings](setup.md#repository-settings)
  (local before shared), personal settings and the default pair.
  Direct access to Anthropic and OpenAI gives Opus 5.5 with GPT-6 Luna.
  Otherwise an OpenRouter key gives the same pair through OpenRouter.
  An Anthropic key alone gives Opus 5.5 with Haiku 5.5.
- `--approve-exec-config` approves changes to executable config, such as build
  scripts, git hooks and CI files, before the run starts. Without it, an
  unattended run parks a task that changes them, and the run exits 7. The flag
  changes nothing else: deny rules, the protected paths of tool calls and the
  acceptance-command checks still apply, and a removed test or an overridden
  gate still holds the final landing. It is for eval and CI runs only, needs
  `-p`, and is recorded in the session and in the JSON result.

Only tasks that use a private copy need a tasks root. Fusor uses `$FUSOR_TASKS_DIR`, else
`$XDG_STATE_HOME/fusor/tasks`, else `~/.local/state/fusor/tasks`. Fusor refuses
a tasks root inside or around your repo or its own directories. The sidekick
can still scout if the private copy is unavailable.

**Check trusted repositories before running scripts.** A project can choose
either model, even at a different provider, OpenRouter vendor or price,
without another trust question. `.fusor/settings.local.json` overrides
`.fusor/settings.json`. Both can set `lead.model` (also spelled `model`) and
`sidekick.model`. If `sidekick.model` is `"none"`, the lead works alone even
with `--land hold` or `--land in-place`.

Run [`fusor config report --json`](setup.md#reading-fusor-config) before a
script to inspect the effective settings and their sources offline. Pass
the same `--settings FILE` and model flags as the script. To save the
current choices in a trusted checkout without a prompt, run
[`fusor init --yes`](setup.md#sharing-settings-with-a-repository) separately.
`--yes` does not grant trust.

At launch, `-p` writes each role, model, source and payment method to stderr,
along with the source of any project effort or level in use. This leaves
stdout for the answer or JSON. If a repository model has no price, needs a
missing key or is absent from your plan, Fusor names the model, file and
reason. It tries the next source for that role, checking the shared file
after the local file, then your personal choice, then the default if you
have no personal choice. It never switches from plan to key to run a model.
An unavailable lead chosen in your settings, by flag or by policy stops the
run. If the lead can run but the sidekick chosen by settings or by default
cannot, Fusor runs the lead alone. It explains why on stderr and records
the reason in `fusor.delegation`. This also applies to `--settings` files.

Fusor checks access before choosing models. With no key, no sign-in and no
lead named, `-p` exits 2 and writes this line to stderr.

```text
fusor: no provider key found, and -p never asks. Set ANTHROPIC_API_KEY or OPENROUTER_API_KEY, or run fusor setup.
```

With no key and a lead named by `--model` or your settings, the line names
the key of that lead's provider, since that is the key the run needs. For
`--model openai:gpt-6-luna` it is this line. A name that resolves to no
provider gets the line above.

```text
fusor: set OPENAI_API_KEY to an OpenAI API key, or run `fusor setup`
```

With just an OpenAI key and `--model openai:gpt-6-luna`, Luna works alone
because there is no default pair. In a supported Git checkout with history,
a sidekick named by `--sidekick-model` or managed policy is required, and so
is one you picked in chat in the session `--resume` names. If
that sidekick cannot run, `-p` exits 2, unless you already chose in chat to go on
without the session's sidekick until it can run. In a folder without history or where
only scouting is available, the lead can still run alone.

Outside a Git repository, or before its first commit, a pair starts with
these lines on standard error when a copy is available. Both roles share
the session budget and `fusor.delegation` stays `on`. Fusor checks the
sidekick's access and price here too. If a script needs only the lead, pass `--no-delegate`.

```text
fusor: Your sidekick scouts in this folder. Edits use a private copy.
fusor: This folder has no Git history. Fusor will keep its own outside the folder for edits.
```

Other flags that matter for an unattended run:

- `--output-format text|json|stream-json`: the final message; one result object; or one
  line per session log event as it is written, then the result object.
- `--max-turns N` stops after that many model turns. `--max-budget-usd N` stops before a
  request once the session has spent that many US dollars.
- `--effort` sets the lead's reasoning effort. `pairEffort` in settings applies to
  both roles and wins over the lead-only `effortLevel` in the same file.
  `--level standard|max` sets the delegation limits and
  [default efforts](setup.md#effort-and-level) for roles with no request.
- `--permission-mode` takes `default`, `acceptEdits`, `plan`, `dontAsk` or
  `bypassPermissions`.
- `--settings FILE` applies a file in Fusor's format over user and project settings.
- `--trust` trusts the project for this run only, without recording it. It
  accepts the allow rules and permission mode in `.fusor/settings.local.json`,
  `.claude/settings.local.json`, `.fusor/settings.json` and `.claude/settings.json`
  when the run starts. Fusor checks these files for new allow rules and
  changes to the mode. A new rule or a change to a mode that is no stricter
  has different effects depending on when Fusor finds it.
  - At launch, the run stops with exit 2 and one line on stderr,
    `fusor: this folder's settings gained a rule you have not accepted. Run
    fusor without --trust to review it.` This can happen at the launch's own
    load of the settings, at its first policy build, or when delegation
    starts. No model is called.
  - During the run, Fusor refuses to rebuild the policy. The run keeps the policy it
    had, prints one line on stderr (`fusor: This folder's settings changed, so
    Fusor kept the rules you accepted. Restart Fusor without --trust to review
    the new ones.`), and starts or restarts no task until the files match
    again.

  A run whose settings files do not change behaves as before. A project
  trusted with `fusor trust` is not checked.
- Use `--trust PATH` or `--trust=PATH` to check which project a script runs
  in. PATH must resolve to the project root or an ancestor other than
  your home directory, its parents or `/`. A mismatch or missing path
  exits 2. The grant still covers only the project's tree for this run.
- `fusor trust --list` prints one line per saved path, with its coverage
  and a `missing`, `new rules` or `unreadable` label when applicable.
  `fusor trust --forget [DIR]` removes the entries for DIR and for the
  project that holds it, defaulting to the working directory, and prints one
  line for each: `Forgot PATH.` or `PATH was not remembered.` It exits 0
  either way. A grant on a parent directory still applies, and is named.
- A `~/.fusor` that group or others can write, and that holds no `trust.json`,
  no longer stops a run. The run says one `fusor: warning:` line on stderr
  first, with the directory, its mode and `chmod 700`; exit codes are
  unchanged. Once the directory holds a `trust.json`, the run stops with
  exit 3 as before.
- `fusor -p PROMPT --no-trust` runs the lead alone, even in a trusted project.
  Fusor skips the project's settings and instructions and runs no git command
  at launch. Your own settings and instructions still apply. The lead can
  read files and run permitted commands in the project. See the
  [limits of this session](../SECURITY.md#without-the-folders-files).
  You cannot combine `--no-trust` with `--trust`. Fusor ignores `--land` with
  a warning and reports `off: this folder's files are not loaded` in
  `fusor.delegation`. The project's `.fusorignore` can only hide more paths
  in this run, and your own instruction files that point into the project are
  skipped; each is said in one line on stderr.
- In an untrusted project `-p` never asks. It exits 3 with `fusor: PATH is not
  trusted, and -p never asks. Run fusor trust once, or pass --trust for this
  run, or --no-trust to run without the folder's files.` In your home
  directory or above it, where `fusor trust` and `--trust` are both refused,
  the line names `--no-trust` and starting in a project folder instead. An
  interactive `fusor` whose stderr is not a terminal exits 3 too.
- `-p` runs in a folder you remembered from the chat's question (**Yes, trust
  this folder (remembered)**), as long as its settings hold no allow rule and
  no looser permission mode beyond the ones you accepted. It writes nothing to
  `trust.json`: rules the folder dropped stay in the record until an
  interactive launch removes them. When the settings gained rules, `-p` exits
  3 with `fusor: the settings in PATH gained rules since you trusted it, and
  -p never asks. Run fusor there to review them, or pass --trust for this
  run.` A nested repository and another worktree are separate folders.
- When `trust.json` cannot be loaded, `-p` and an interactive launch that
  cannot ask exit 3 with the error, how to mend the file, and `To run once
  without it, pass --trust, or pass --no-trust to start without this folder's
  files.`
- With `-p` and no prompt, the prompt is read from stdin when stdin is not a terminal.

Exit codes: 0 done, 1 failed, 2 usage, 3 untrusted project, 4 paused, 5 turn or
spend limit reached, 6 refused, 7 the run left something for you (a parked,
paused or still queued task, a held or unwritten landing, failed final gates or
a refused final landing), 130 interrupted.

With delegation, the `--output-format json` result says what the run left for
you under `fusor.outcome`: `needs_you` is true when it exits 7, and `left`
names why. `left.parked` and `left.queued` list the tasks parked or still in
the merge queue. `left.landings` lists the landings left held, tree-moved,
interrupted or queued, each with its `address` for `fusor land`, its `state`
and, when held, its `reason`. `left.pending` lists the merged tasks that no
landing records yet, each with why its run did not land it (`not_landed`).
`left.final_gates_failed`, `left.final_refused` (the reason, or null) and
`left.stopped` say whether the final gates failed, the final landing was
refused or the supervisor stopped. `left.paused` lists the tasks the provider
paused or left waiting on a rate limit, each with its `error_class` and `fix`.
A run whose turn completed keeps `subtype: success` and
`fusor.outcome.kind: completed` even when it exits 7.

If a resumed run has no delegation and an earlier run of the session left tasks
unfinished, stderr names them and `fusor.unfinished_tasks` lists them. The exit
code does not change.

`subtype` is `success`, `error_max_turns`, `error_max_budget_usd` or
`error_during_execution`. Under `fusor`, the result also has
`outcome.exit_code`, `outcome.error_class` (for a paused or failed run),
`landed` and `held` (the landings written or held, with their addresses),
`cost_by_model`, `sidekick_usd`, `profile` and `approve_exec_config`.

## Upgrading

If your script relies on Claude Code settings, `-p` brings the effective
defaults across once, without prompting. Before the first request, Fusor
names each value and its source, saves it in `~/.fusor/settings.json`
and reports what it saved. Both notices go to stderr. Stdout stays
available for the answer or JSON.

For example, a run with `--model opus` can still import a lead-only
`effortLevel`, compaction settings, a dollar cap and model aliases. Fusor
waits for a run that needs the old lead before saving it. A cap of zero
still counts. An invalid cap stops the launch. If saving fails, Fusor
reports the error, uses the old value for this run and retries next time.

An [old repository choice](setup.md#upgrading) stays specific to that
trusted repository. After import, changes to `permissions.allow`,
`permissions.ask`, `permissions.deny`, `permissions.defaultMode` and
`disableSkillShellExecution` in Claude Code settings still apply, including
in new checkouts. Fusor never writes to those files.

Unattended runs use the same [skills and commands](setup.md#lead-skills) as chat.
A prompt that starts with the name of one, as in `fusor -p "/release Friday"`,
runs it. This needs an allow rule for `Skill`. If it cannot run, Fusor sends
nothing, gives the reason on stderr and exits 1. A resumed session
cannot run one added since it started. Start a new session, or resume it as a
chat, press `r` in `/extensions` and send a message before you close it. The
session keeps the refresh only with a message that follows it. Other text that
starts with a slash is sent as it is.
A call that needs a person's approval is refused. Named rules such as
`Skill(release)` cannot grant access. A bare `Skill` allow applies to all
eligible skills. File reads still need to pass the ordinary read checks.

While a skill or command is in use, the tools in its
[`allowed-tools`](setup.md#tools-a-skill-can-use-without-asking) run as if a rule
allowed them, a project's too in a trusted folder.

A [shell substitution](setup.md#shell-substitutions) that this list covers runs. Any
other needs a `Bash` allow rule, unless the command is read-only. One from the
project's files then also needs your approval first. Run it once in a chat on the same
machine to give it. If either is missing, or a command fails, Fusor names the
command and the reason, sends nothing and exits 1.

## ChatGPT plan access

After you sign in at the `fusor` start screen or with `fusor login`,
unattended jobs on that machine that used `OPENAI_API_KEY` use the ChatGPT
plan by default. Pass `--openai-auth api-key` to keep using the key.

Even a job with only an Anthropic key changes if it uses the default pair.
After sign-in, GPT-6 Luna replaces Haiku as the sidekick and code goes to
OpenAI on the ChatGPT plan. Pass `--openai-auth api-key` or
`--sidekick-model anthropic:claude-haiku-5-5` to keep the old pair.

A blocked plan stops a job with exit 2 if the lead or a required sidekick
relies on it. If only an optional sidekick needs the plan, the lead can
still run alone. `-p` never asks, signs in or switches to a backup key.

Every `-p` run with a role on the ChatGPT plan writes a notice to stderr
before work starts. Without a dollar budget, the notice is one line.

```text
Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. Set a limit at https://chatgpt.com/settings/usage.
```

With a dollar budget, even zero, the notice is two lines.
Managed `maxBudgetUsd` takes precedence over `--max-budget-usd`, then
`--settings`, then your personal `maxBudgetUsd`.

```text
Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. Set a limit at https://chatgpt.com/settings/usage.
Your dollar budget does not count ChatGPT plan turns.
```

If Fusor cannot read `~/.fusor/settings.json` and this machine has a ChatGPT
sign-in record, Fusor exits 2 at launch. This also applies after you sign out
if the record remains. Fix the file or pass `--openai-auth chatgpt` or
`--openai-auth api-key`. Without a sign-in record, Fusor warns on stderr,
ignores the file and continues as before.

At a plan limit or when sign-in ends, Fusor writes one line to stderr after
the cost line. It suggests `--openai-auth` only if it found an OpenAI key.

```text
fusor: ChatGPT plan limit reached; task t3 is paused and the lead is carrying on without the sidekick. To use the sidekick again: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key, or set sidekick.model; then fusor --resume <session>.
```

The line says when the lead itself paused or a task has since been cancelled.
If both causes occur, it gives a remedy for each, even when the lead and a
task paused for different reasons. A task left paused stays parked on
`--resume`. The lead can cancel it and delegate again.

Only a run with such a stop has `fusor.plan_access` in its JSON result.
`stopped` gives the first cause (`plan_limit` or `sign_in_ended`) and `tasks`
lists every affected task ID, even those since cancelled. If both causes
occur, `also` gives `stopped` and `tasks` for the second cause. Only the object
for the cause that paused the lead has `"lead": true`.

The exit codes stay the same. A lead paused on the plan exits 4. A task left
paused takes precedence and gives 7. If the lead cancelled it and left nothing
else for you, the lead's own exit code stands.

`total_cost_usd`, `usage`, `fusor.cost_by_model` and `fusor.model_usage` count
only metered requests. If the plan paid for every turn, `total_cost_usd` is
`0.0`, meaning no metered spend. The cost line on stderr says `$0 metered`.
`num_turns` counts both kinds. For plan requests, `fusor.plan_usage` gives
`turns`, `failed_attempts`, `input`, `cache_read`, `output` and `cache_writes`
per `provider:model`. It also gives `edit_calls` and `edit_failures` for models
with no metered entry. If Fusor cannot read the log, `fusor.plan_usage` is
`null` for a run with plan requests.

The `stream-json` line for a plan turn has `"billing": "plan"` and a `cost_usd`
of `0`, a placeholder because Fusor cannot price the turn. Its `request` has
`"max_tokens": null`. The new error classes are `sign_in_ended` and `plan_limit`.
Opening the store upgrades it to schema 10 for folder identities, critic records, a
sidekick turned off in chat and tasks whose brief names skills.
Older versions refuse the upgraded store. Log and journal lines keep the
earliest schema that can read them.

With a critic at the default `context` depth, `stream-json` also has a `critic_call`
record before the `tool_result` of a command or a direct edit. It holds how the
command ended and where it ran, never its output.

In `stream-json`, a `compaction_started` record gives the model, access
(`metered` or `plan`), reason and message count. Its `seq` identifies the
attempt in this session. When an uncapped `-p` run starts preparing a summary
early, it emits `compaction_started` with `background: true` by default.
The summary's `model_turn` can appear between a `tool_call` and its
`tool_result`. Both `model_turn` and `provider_error` for a summary link back
with `compaction.id` and `compaction.messages`.

Only `history_replaced` commits the summary. Otherwise `compaction_closed`
gives the disposition (`failed`, `rejected`, `cancelled` or `discarded`).
The ending record identifies the attempt by `id`. Both endings can carry
`join_reason` and `waited_ms` if the lead waited for the summary. Serial
attempts set `background` to `false` and omit the wait fields. The final
result object is unchanged.

`--max-budget-usd` skips plan turns. A budget already used up by metered spend
still stops the run. With the lead on the plan, stderr then says
`the dollar budget is used up; plan turns are stopped too`.

[Back to the README](../README.md)
