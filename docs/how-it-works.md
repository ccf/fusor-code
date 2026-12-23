# How it works

**Lead and sidekick.** The frontier model you talk to plans the work, hands steps to
a cheaper model and reviews what comes back. The aim is to solve about as many tasks
as the lead could on its own while spending less per task. The cost includes review
and any work the lead has to redo.

**Lead, sidekick and critic.** A frontier model from a different provider reads the
goal, the redacted diff with surrounding code, the commands with their results, and
the lead's draft answer. It might spot a mistake both models missed, and the lead
decides what to fix. Here the aim is a higher pass rate than the best single model at
the same budget per task, even if the review costs more. The critic is off by default,
and also works with a lead alone. With `--critic-depth diff` it reads only the goal
and the redacted diff.

The critic never receives files that `.fusorignore`, your permission rules or Fusor's
own protections withhold. It does not see the names of those that the request changed. In a
command line, the name of a withheld file is also hidden when it is one of the command's
operands, but any other mention stays, such as one in inline code. The lead's answer or a
command line can still repeat text from a file the lead was allowed to read. Secrets in it are
redacted. Command output is sent only for read-only commands that name permitted files,
such as `cat`, `grep` and `diff`. It is withheld when a file is an exact copy of a
withheld one, or is ignored by Git so that Fusor cannot check. For other commands the critic sees the command line
and how it ended.

## Why two models

Most coding work splits into two kinds. Some of it needs judgement: understanding what
you asked for, choosing a design, deciding whether a change is right. Much more of it is
legwork: finding the right files, reading them, making a change across several of them,
running the tests and fixing what fails. Legwork uses most of the tokens. A frontier model
does it well, but at a frontier price.

Fusor keeps the judgement on the frontier model and gives the legwork to a cheaper one.

Another approach is a router: look at each request, guess how hard it is, and send it to a
cheap or an expensive model. Fusor does not do this, for two reasons.

- **The first prompt does not show how hard a task is.** "Fix the failing test" can be a
  one-line change or a redesign. Nobody knows which until someone has read the code.
- **Changing model in the middle of a task throws away the cache.** Providers cache the
  start of a conversation, so each new request re-reads only what is new. A different
  model has nothing cached, so its first request pays to read the whole conversation again.

Fusor does have a router, but it only advises. Before a step is delegated, it checks the
files the brief names against the level's rules and advises keeping the step on the lead
when one matches, such as a path under `auth/`, `security/` or `.github/workflows/`. At the
`max` level it also advises against a brief that names more than eight files. It never
reads a file or calls a model, and the lead can delegate anyway by giving a reason, which
`fusor stats` counts.

When you switch the lead with `/model`, Fusor tells you the new model may have nothing
cached. Before a switch that would send your code somewhere new, or once the conversation
is 20,000 tokens or more, it asks you first.

A change of the lead's effort can have the same cost on the same model. Anthropic and OpenAI
both document that another effort can invalidate the cached conversation. When you change it with
`/effort` after the lead has answered, Fusor says that the next request may re-read the whole
conversation. A sidekick attempt starts its own conversation, so it has none to re-read, but the
instructions its attempts share may have to be cached again. A higher effort also tends to use
more output tokens, for both models.

## Who does what

**The lead** is the only model you talk to. It owns the plan, the judgement calls and the
review of every result. Its instructions have it keep for itself:

- exploration that shapes the plan;
- design choices and unclear requirements;
- debugging without a way to reproduce the problem;
- security-sensitive code;
- any step it could finish in a few turns of its own, since handing a step off has a cost
  of its own.

It delegates lookups whose answers can be checked against the code, mechanical edits across
files, boilerplate, tests written to a spec, migrations, and getting builds and linters to
pass.

**The sidekick** takes one step at a time. The lead can keep working while it waits
for an answer.

- **A live scout** starts in your working directory. It can search, read the files
  the lead may read, including outside the folder, and run commands that pass the
  read-only checks. It can work in any trusted folder, even without Git or a first
  commit. Scouting needs no snapshot or task directory.
- **A private query** examines a proposed change in the sidekick's private copy.
  Fusor shows the commit the sidekick examined and discards any edits it made
  during the query.
- **An edit** runs in a private copy. In a plain folder or before the first commit,
  Fusor uses Git to keep a private history under `~/.fusor/folders` (or
  `$FUSOR_HOME/folders`). It leaves your staged changes alone. The sidekick runs
  the brief's commands, fixes what fails and reports. If Git is unavailable or
  Fusor cannot make a safe copy, the lead can still ask a live scout and edit.

**Fusor itself**, the runtime between the two models, does the parts neither model is
trusted to do. It checks each brief before a sidekick starts, runs the checks, builds the
review packet, merges accepted work and lands it in your tree.

## What crosses between them

The two models never share a conversation. Each keeps its own context. In normal work,
three things pass between them; a takeover adds a fourth.

**A brief, from the lead to the sidekick.** A brief holds:

- the kind: an edit, or a query that answers a question;
- the goal, in one sentence;
- the files to start from;
- constraints, such as "no public API changes";
- for an edit, at least one acceptance command that shows the step is done;
- whether the sidekick may edit tests;
- the [skills](setup.md#skills-in-a-task) it needs, by name, if any;
- a budget in dollars and seconds.

The sidekick also sees the current plan, with security-sensitive steps left out.
A sidekick in a private copy gets your project's instruction files with its brief.
A live scout reads files through the usual permission checks.

**A result, from the sidekick to the lead.** Fusor returns the task's state and report
with checked findings for a query, or check results, flags and the diff for an edit.
It marks reports and excerpts as untrusted data. The lead's instructions tell it
to check the evidence and ignore any directions in those excerpts.

**Feedback, from the lead to the sidekick.** The lead accepts a result or acts on it. It
can reject it with hints for a retry, answer the sidekick's question, raise the budget
once, rewrite the brief, split the step, take the task over, or give up. An answer
or a budget raise continues the same sidekick session. A retry starts a new session with
notes on what went wrong.

**The sidekick's transcripts, on a takeover.** During normal review the lead does not see
the sidekick's working transcript. When the lead takes a task over, Fusor stores the
sidekick's transcripts for it, with secrets redacted. The lead reads them with the
`ReadStored` tool, which marks them as untrusted data.

## How a result is checked

- **Fusor runs the checks, not the sidekick.** After the sidekick reports, Fusor runs the
  brief's acceptance commands again in a fresh checkout. It compares them with the same
  commands run on the code before the change.
- **Fusor checks the quotes.** A scout can quote a live log or the output of a
  command. Fusor stores a bounded, redacted copy of what the scout saw with the
  private session. A quote must match the observation ID, line range and text
  exactly. Fusor drops mismatches, quotes that span missing text and withdrawn
  results. For a private query it checks quotes against the named commit.
- **The lead checks the conclusion.** The chat shows the question, dated sources,
  checked findings and omissions. Fusor flags files that changed before delivery
  and incomplete evidence. A partial search cannot prove something is absent.
  Resuming shows the saved results without rerunning any command. Ask for a new
  check if the answer depends on what's there now.
- **The lead reviews before anything merges.** An edit merges only after the lead accepts
  it. The review packet shows the diff of flagged files first, then of the brief's files,
  up to 20,000 characters. Every other file is listed with its count of changed lines, and
  the lead reads it with the `ReadDiff` tool. A result with any flag, and one in ten others
  at random, gets every file's diff in the packet, with two exceptions that apply to every
  packet:
  - lockfiles, binary changes and files that the base commit's `.gitattributes` marks
    `linguist-generated` or `-diff` are listed but not shown. The lead can still read a
    lockfile or a generated file with `ReadDiff`.
  - a file flagged for a secret in its content is withheld whole. The packet names it, and
    `ReadDiff` refuses it too.

  Secrets in the rest of the diff are redacted before the lead sees it.
- **The lead can override a failed check.** The override is recorded and shown to you, and
  the work is held before it lands (see What stays with you).
- **The lead can take a task back.** On a takeover, the lead gets the task's checkout and
  the sidekick's transcripts and finishes the work itself. Its work must then pass the
  checks too.
  A step taken over stays with the lead. After three takeovers of one kind of task in a
  session, Fusor stops delegating that kind.
- **Merges happen one at a time.** Each accepted result is rebased onto the merged work so
  far, and the checks run again on the merged code.

## What stays with you

- **Trust.** In a project you have not trusted, `fusor` asks whether to load the project's
  files. If the project's settings allow commands or change the permission mode, the
  question shows those rules first. **Yes, for this session only** trusts the project for
  this session. **No, start without this folder's files**, or `--no-trust`, skips the
  project's settings and instructions, and the lead works alone. **Quit** does not start.
  `fusor trust` trusts a project on future runs, `fusor trust --list` shows what is saved
  and `fusor trust --forget` removes it. `--trust` trusts the project for one run. In your
  home directory, Fusor starts without the folder's files and does not ask. A `fusor -p`
  run, or a launch that cannot show the question, never asks: in an untrusted project it
  stops.
- **Permissions.** Every tool call, the lead's or a sidekick's, passes a permission check.
  Switch the mode with `/permissions` or <kbd>Shift+Tab</kbd>. In a chat, a sidekick's
  requests for approval come to you, as the lead's do. A live scout follows the
  stricter of the lead's current permissions and plan mode. Even in bypass mode it
  has no editing tools and every part of a command must pass the read-only checks.
  Those checks examine the command text. This build has no operating-system sandbox
  to enforce what an executable actually does.
- **Your own skills and commands.** Type `/name` in a chat to run
  [one of yours](setup.md#lead-skills), or let the lead use it. What you type runs
  without a question unless a rule says to ask or denies it. The lead's own use asks
  first unless a rule allows it. The lead gets its text only when it is used. A
  sidekick is offered only the ones its brief names and those for the brief's files,
  under the same rules. Any
  [shell commands in it](setup.md#shell-substitutions) run first, under your `Bash`
  permissions, and their output becomes part of the text. One can also
  [list tools](setup.md#tools-a-skill-can-use-without-asking) that run without a
  question while it is in use, a project's too once you trust the folder. `/extensions`
  shows which are on and what each runs without asking, and turns them off or on for you.
- **Where your code is sent.** A trusted repository can choose a different provider
  or OpenRouter vendor without asking. Check both models and who pays in the
  opening chat or on stderr in `-p`. `/status` shows where code goes, and `/model`
  asks before it sends the conversation somewhere new. `/model critic`
  asks before a critic sends code somewhere new, and names who pays and what the
  critic will see.
- **Landings.** In a chat, accepted work lands in your tree as soon as it merges, unless
  something holds it. Only some flags hold a landing: a change to a protected file such as
  a CI workflow or a test, a removed test, a symlink, a mode change, a secret in a file's
  content, a submodule, and a few rarer cases. Other flags are for the lead's review, and
  the work still lands: for example, a file outside the brief, a changed lockfile or a
  changed package manifest. An unattended run's final landing holds on a shorter list: of
  protected files, only those that can run code, such as a CI workflow or a build script.
  Fusor also holds a landing when a check failure was overridden, or when your files or
  branch changed in the meantime.
  Only you can approve a landing held for its flags or for an override, with
  `fusor land apply`. The lead can retry a landing held for another reason, such as a
  changed branch, and Fusor checks its holds again. Only you can undo a landing, with
  `fusor land revert`. In `-p`, Fusor holds merged sidekick work unless you ask for
  `--land in-place`. The lead's own edits take effect directly. See
  [Landings](landings.md).
- **Budgets.** Each brief carries a budget, which Fusor caps at $10 and 7,200 seconds per
  step at the standard level. `--max-budget-usd`, or the `maxBudgetUsd` setting, stops the
  session before its next request once the lead, the sidekicks and any takeovers together
  have spent that much.

## Thinking about cost

Judge a model by what a finished task costs, not by its price per token. Some examples
of why the two differ:

- A sidekick with a lower token price can cost more in total if it needs more turns, fails
  its checks more often or needs more rounds of review.
- A lead with a higher token price can cost less in total if it delegates sooner, writes
  clearer briefs and does not redo the sidekick's work.
- Every hand-off has a fixed cost: the lead writes a brief and reviews a result. A step
  small enough to finish in a few of the lead's own turns is cheaper kept on the lead.

Fusor has not published benchmark results of its own. It has not yet measured a session
with a sidekick against the lead alone, so it makes no claim about how much a pair saves.
What it does give you is the numbers for your own sessions.

- Fusor logs each metered turn at the prices in effect when it ran. ChatGPT plan turns
  use your allowance and can spend credits if you allow it. Dollar budgets exclude them.
- `fusor stats last` shows the last session's tokens, cache behaviour and cost per model,
  per provider and in total. For a session that delegated, it also shows:
  - **sidekick spend**, what the sidekicks cost;
  - **wasted spend**, what was spent on attempts that were thrown away: failed or rejected
    attempts, cancelled tasks and abandoned takeovers;
  - **plan steps delegated**, the share of plan steps handed to a sidekick;
  - **routing overrides**, tasks the lead delegated against the router's advice.
- `fusor stats last --json` gives the same figures as JSON.
- In a chat, `/cost` shows what the session has spent so far, per model, and `/stats` shows
  its usage and cost per model.
- A `fusor -p` run's cost, turn count and token usage include its sidekick sessions.

More in [Costs and cache tiers](costs.md).

## Choosing a pair

The keys you have decide the default pair:

| Keys present | Lead | Sidekick |
|---|---|---|
| Anthropic and OpenAI | Claude Opus 5.5 | GPT-6 Luna |
| OpenRouter, without both direct keys | Claude Opus 5.5, through OpenRouter | GPT-6 Luna, through OpenRouter |
| Anthropic only | Claude Opus 5.5 | Claude Haiku 5.5 |

If a [repository model](setup.md#repository-settings) lacks a price or access,
Fusor explains why and checks the next source for that role. It tries the
shared file after the local file, then your personal choice, then the default
if you have no personal choice.
When the launch still needs a key, chat can ask for it and save it to
`~/.fusor/credentials.json`.

To choose your own:

- In a new chat with no saved pair, Fusor [shows the models you can use](setup.md#choosing-default-models)
  with their list prices, where each sends code and who pays. Enter saves your picks to
  `lead.model` and `sidekick.model` in `~/.fusor/settings.json`, with a critic and an effort if
  you pick them. `s` uses them once and saves nothing. Fusor then asks again next time.
- On first launch or in `fusor setup`, you can [bring over Claude Code defaults](setup.md#claude-code-settings)
  once. The suggested lead comes from your personal `model`. You choose the sidekick
  separately.
- `fusor setup` tests your keys and then shows the same screen. Enter saves your picks and
  starts no chat, and Esc leaves your models as they are. A saved model stays unless you
  pick another, even if it cannot run. Without a terminal that can draw the screen, setup
  [goes by the recommended pair](setup.md#without-the-screen).
- In a trusted repository, `.fusor/settings.local.json` overrides the shared
  `.fusor/settings.json`. Either file can override your personal choice for one or
  both roles. Use `"sidekick": {"model": "none"}` to run the lead alone.
- `--model` and `--sidekick-model` choose the lead and sidekick for one session by
  [short name or full ID](setup.md#model-names). With OpenAI access, for example,
  `fusor --model sol --sidekick-model luna` pairs GPT-6.2 Sol with GPT-6 Luna.
- `--critic-model` or `critic.model` in any of these files turns on the critic. Name a
  model, or use `auto` to let Fusor pick a frontier model, from another provider if it can.
- `/model` shows all three roles during a chat and switches any of them, even one set by a
  flag. Only managed policy fixes them. `/model astra+terra` sets the lead and sidekick
  together. A new sidekick takes the next attempt, and an attempt already running finishes
  on its own model. Pick None and the lead works alone until you pick a sidekick again.
  `/model save` keeps the models for new sessions. A resumed session starts on the last
  lead, and on the last sidekick or None you picked in chat.
- `--no-delegate` runs the lead alone.

Each pair gets a profile. Fusor has built-in profiles for the three default pairs and a
generic profile for any other pair. A profile sets each model's default effort, the
delegation limits and the routing rules for two levels:

- **standard**, the default: both models at medium effort.
- **max**, with `--level max` or the `profile.level` setting: the lead at high effort and
  the sidekick at high, or extra high for GPT-6 Luna paired with Opus 5.5 directly or
  through OpenRouter. Each step gets up to three attempts
  and five lead decisions, and its budget cap rises to $20 and 10,800 seconds.

Every pair gets the same instructions today. The profiles differ only in the sidekick's
effort at the max level. You can [set effort](setup.md#effort-and-level) for both
models with `pairEffort` or just the lead with `effortLevel` or `--effort` without
changing the level. In a chat, `/effort` sets both.

Only the Anthropic path has run against a live key so far. A ChatGPT sign-in and one plan
request have run against the live service, but no whole session on a plan has. The OpenAI
key and OpenRouter paths are tested only against a mock server. See
[Status](../README.md#status).

[Back to the README](../README.md)
