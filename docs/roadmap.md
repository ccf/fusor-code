# Fusor roadmap

With a sidekick, Fusor aims to stay close to the lead's pass rate at lower cost
per task, and with a critic it aims to beat the best single model at the same
task budget. Every configuration, from a lead alone to a lead, sidekick and
critic, is meant to work in any folder and on any kind of task.
The order below is approximate.

## Now

<a id="three-model-fusion-and-its-measurement"></a>
<a id="the-critic-and-how-we-measure-fusion"></a>

### The critic

The [critic (B6)][b6] is off by default. When you opt in, Fusor would suggest
a frontier model from another provider if one is available. The critic reviews
the goal and redacted diff once, with or without a sidekick. The lead decides
what to fix. Choosing a critic disables [the result check (B5)][b5].

### The sidekick works everywhere

#### Delegation without Git history

A fresh project may need help before its first commit, and a data task may never need Git.

#### The sidekick as a scout

The sidekick could answer read-only questions wherever the lead works, even outside a repository.

#### Keeping a process running across commands

Some tasks need a [background service][workflow] to stay up while the next command tests it.

### Choosing models

- **[Model picker][picker].** Choose the lead and sidekick side by side in
  `/model` and set effort for both with one scale. The [Critic column][critic]
  depends on [B6][b6] and works with or without a sidekick. New attempts use
  your pick. Running attempts keep their model. Fusor asks before sending code
  somewhere new.
- **[Named pairs][pairs].** Pick both models with `/model opus+luna` or
  [`/model astra+terra`][models]. Today the model flags already accept Astra,
  Sol and Terra for either role, and `/model` can switch the lead. For each
  pair used this session, the [picker][picker] would show its blended list
  rate and the sidekick's share of tokens.

### Measuring both patterns on public benchmarks

- **[Measure delegation (G1)][g1].** Fusor's evaluation tool runs the lead alone
  today. Compare the pair's pass rate and cost per task with the lead alone,
  including on multi-step work. Count handoffs and failures. Compare both
  critic configurations with the best single model at the same task budget.
- **[Public benchmarks][benchmarks].** Wait for a release with [the critic](#the-critic)
  and [all three sidekick capabilities](#the-sidekick-works-everywhere).
  Run all four configurations on Terminal-Bench 4.1 and SWE-rebench.
  Compare pass rates and cost per task within each benchmark.

### Signing in with ChatGPT

1. **[Continue with ChatGPT in setup][login].** Offer sign-in before the
   OpenAI key prompt in `fusor setup`, as `fusor` already does on first launch.
2. **[Sign in from chat][chat].** Add `/login` and `/logout` so you can renew access
   and resume the same conversation on your plan.

### Delegation

- **[A live scout](specs/2026-12-19-sidekick-everywhere.md#the-sidekick-as-a-scout).**
  The sidekick can now answer questions in any trusted folder. Fusor checks its
  quotes and flags stale or incomplete evidence. Next, give editing sidekicks
  private history outside the folder when there's no Git history.
- **[Clearer handoffs][g4].** The lead would spell out each task's limits, take
  over repeated failures and wait for review and merge before calling an edit
  done. You'd hear which changes still need your approval.

## Next

### Using your ChatGPT plan

- **[Plan usage][login].** Show your plan's model names and coverage in the picker
  and link to Manage usage from `/status`.
- **[Sign-in notices][login].** Remember when you acknowledge the plan notice, reuse a
  recent model list and warn at sign-in if the default sidekick is missing.
- **[Unpriced models][login].** Get help adding a price and context window
  before using a plan model that has no listed rate.
- **[Sign-in recovery][login].** Revoke unsaved access if confirmation is interrupted,
  explain plan-sharing refusals and add `--device` help. [Device-code sign-in][device]
  depends on OpenAI support and permission.
- **[Privacy and guides][login].** Catch more secrets in echoed output and indirect
  imports. Expand the guides to plan and API-key use.

### Setup and model choice

- **[Startup questions][startup].** Choose whether to continue when a budget,
  sandbox setting or price file can't be used.
- **[Personal instructions][first].** Set preferences for both models across projects
  in `~/.fusor/FUSOR.md`. List loaded files with `/instructions` and edit yours
  with `fusor config instructions`.
- **[First-run picker][defaults].** Put the choice of models and effort on
  one screen in a new chat and in `fusor setup`. Keep the existing review of
  [Claude Code defaults](setup.md#claude-code-settings), including
  [attribution opt-outs](setup.md#attribution), during the one-time import.
- **[Project instructions][first].** In a trusted folder, fall back to `AGENTS.md`
  if the search up the directory tree finds no `CLAUDE.md` variant.
- **[Memory across sessions][memory] (proposal).** Keep personal and project notes
  under `~/.fusor`, with a `MEMORY.md` index and topics read on demand. Offer
  opt-in, read-only access to memory under `~/.claude`.
- **[Saved pairs][save].** Name your own pairs and use `/model save` in chat
  to set personal defaults or [share a pair](setup.md#repository-settings)
  as `fusor init` does. Restore the last pair on resume and use `--fusion` in scripts.
  At a [plan limit][limit], switch sidekicks for this session only.
- **Gemini (no design yet).** Use a Google API key to choose Gemini as lead or sidekick.
- **[Cache counts for scripts][tiers].** Retire `cache_write_5m` and `cache_write_1h`.
  Scripts can read `cache_writes` in `fusor stats --json` and `-p` JSON model usage.

### What the lead delegates and reviews

- **[Shared instructions][g2].** Keep the same opening instructions across tasks
  so the sidekick can reuse the provider's cache.
- **[Recurring problems][b3].** Tell the lead when similar tasks in this session
  have needed repeated fixes or takeovers.
- **[Notes between steps][notes].** Optionally show the next sidekick which files
  earlier steps read or changed and which checks passed before merge.
- **[Lead effort][b2].** Vary reasoning effort for planning, review and takeovers.
- **[Lead-alone comparison][b4].** Show the sample's cost comparison in `fusor stats`
  and `/cost` only with enough evidence for your pair, level and build.
- **[Result check (B5)][b5].** Off by default until measured. Let the lead set
  one condition for accepting a routine edit in advance. Checks must pass and
  the sidekick model must confirm the condition from the report. Any doubt
  goes back to the lead.
- **[Two sidekicks at once][b1].** Opt in to parallel work on independent tasks
  with separate file lists. Keep merges one at a time.
- **[Instructions by model][g3].** Give a sidekick more freedom to choose an
  approach and challenge a brief only if measurements show that model benefits.

## Later

### Tools and context

These are in priority order. Several ideas here draw on Perplexity's
[The emerging computer architecture of intelligence](https://www.perplexity.ai/hub/blog/intelligence-architecture).

- **A code runtime for tools (design next).** Today a sidekick keeps intermediate
  results out of the lead's context during normal review. Let either model write
  a short program that calls core tools repeatedly with loops and conditions.
  Only the final result would enter that model's context.
- **Full output for programs (no design yet).** Today Fusor shortens long command
  output and gives the model a `ReadStored` pointer to what fits in storage.
  Give programs the full output and limit only what the model reads.
- **A small tool set (no design yet).** The lead has seven core tools today, twelve
  with delegation. Keep the set small and test each addition for regressions in
  task success and cost.
- **Instructions and [skills][extensions] on demand.** Start with a small index
  and fetch bodies as needed (no design yet for the combined index). Today the
  model starts with managed, personal and trusted folder `CLAUDE.md` files and
  unscoped rules. Fusor reads path-specific rules up front. They enter context
  with nested instructions as tools touch relevant paths and survive compaction.
- **[Stable conversation prefixes][prefix].** In a running session, only compaction
  rewrites earlier messages. Extend the test for this rule to new features so
  the provider can keep reusing earlier context.
- **[Cache-aware waits][timing].** During long commands or sidekick tasks, wake
  in time to refresh the cached prefix. This matters most on the short tier, the
  default for solo `-p` where available. Today's [tiers][lifetimes] are 5 minutes
  or 1 hour for Anthropic and 30 minutes or 12 hours for supported OpenAI API
  models, including through OpenRouter. For other models and ChatGPT plan
  requests, the provider decides (`auto`).
- **Wake conditions (no design yet).** Extend [B5's question about one result][b5]
  to a whole unattended run. Let the lead write event handlers in advance to
  wake it if a check fails or an expected report never arrives.
- **[Sidekick compaction][costs] (no design yet).** Let sidekicks summarise long
  tasks before they run out of room. Today only the lead compacts, with
  [background preparation](setup.md#automatic-compaction) on by default
  when automatic compaction is enabled and there is no dollar cap.
- **[Sidekick history][thread] (no design yet).** Carry a conversation across
  tasks only when the next task has permission to see it.
- **Model control of context (no design yet).** Let each model choose which details
  to keep in full, summarise or fetch again.
- **Compare harnesses (no design yet).** Go beyond [G1's comparison within Fusor][g1].
  Measure pass rate and cost per task across harnesses with the same model,
  effort and tasks. Fusor has no such comparison yet.

### Projects and the terminal

- **[Optional sandbox][safety] (on hold).** Restrict file and network access for
  commands. Add a separate [permission reviewer][reviewer] for `auto` mode.
- **[Project setup][projects].** Extend `fusor init` to approve checks and services.
  Give tasks separate services and support large files, submodules and
  [private registries][workflow].
- **[Extensions][extensions].** Reuse skills, commands, subagents, hooks and plugins.
  Connect local and then remote MCP servers and [find their tools on demand][workflow].
- **[Search][projects].** Fetch pages and search the web with permission. Consider
  a [symbol index][index] if finding definitions takes repeated searches.
- **[Terminal controls][terminal].** Search, fork and export chats, paste
  screenshots, customise keys and themes, run `/compact` and see changes with `/diff`.
- **[Review and rewind][workflow].** Review a branch or pull request, follow up on
  failed checks and rewind the conversation and files to an earlier prompt.
- **[Held changes][terminal].** Inspect held work in a read-only checkout.
- **[Diagnostics][workflow].** Check setup with `fusor doctor` and inspect
  a single task. [`fusor config`](setup.md#reading-fusor-config) already shows
  which file or flag supplied a setting.

### Longer runs and integrations

- **[Unattended goals][runs].** Approve a plan, budget and time limit for `/goal`.
  Get independent verification, resume after restarts and see pending approvals
  in `fusor runs`.
- **[Background work][workflow].** List and stop
  [background commands](#keeping-a-process-running-across-commands).
  Use [`/loop`][runs] to watch for a change, [schedule runs][rollout] and
  get notifications while you're away.
- **[Providers][costs].** Add local models, cloud accounts, key storage helpers
  and fallback models you approve.
- **[Cost reports][costs].** Total spending across sessions, explain cache misses
  and use [`fusor tune`][timing] to compare models and effort levels on your tasks.
- **[Sidekick pools][pools].** Route different tasks to different providers or
  let the lead plan parallel steps with a model for each.
- **[Streams][streams] (no design yet).** After [two sidekicks at once][b1],
  choose how many streams run independent parts of a job at the same time.
  Each stream has its own lead, worktree and share of the budget. A sidekick
  and a critic are optional. Merge one result at a time.
- **[Integrations][rollout].** Connect other applications through an SDK, export
  task logs by choice and share pairing profiles.
- **[Further possibilities][later] (no design yet).** Work across repositories,
  connect editor and remote clients, check results in a browser and add
  accessibility modes and native Windows support.

## Not planned

- [A hosted Fusor service, billing system or model training][non-goals].
- [Claude or Gemini subscription sign-in, or reuse of another app's login][scope].
- [A dollar estimate of what your own session would have cost with the lead alone][b4].

[login]: plans/2026-12-18-chatgpt-sign-in-step-5.md#later-parts
[chat]: specs/2026-12-15-chatgpt-sign-in.md#10-signing-in-and-out-from-the-chat
[device]: specs/2026-12-15-chatgpt-sign-in.md#11-the-device-code-sign-in-wanted-blocked-on-openai
[scope]: specs/2026-12-15-chatgpt-sign-in.md#scope
[picker]: specs/2026-12-19-model-picker.md
[critic]: specs/2026-12-19-model-picker.md#critic
[pairs]: specs/2026-12-15-live-model-pairing.md#2-fusions
[save]: plans/2026-12-17-fusion-picker-step-3.md#for-step-4
[limit]: specs/2026-12-15-live-model-pairing.md#9-the-sign-in-design
[models]: specs/2026-12-19-model-picker.md#settings-flags-and-commands
[startup]: specs/2026-12-17-first-run.md#3-every-other-stop
[first]: specs/2026-12-17-first-run.md#4-fusorfusormd
[defaults]: specs/2026-12-19-model-picker.md#defaults
[memory]: specs/2026-12-17-first-run.md#5-memory-a-sketch-not-for-this-build
[tiers]: specs/2026-12-14-provider-cache-tiers.md#7-what-a-person-sees
[lifetimes]: specs/2026-12-14-provider-cache-tiers.md#what-the-providers-offer
[g1]: specs/2026-12-17-delegation-next.md#g1-a-delegated-arm-for-the-eval-tool
[benchmarks]: plans/2026-12-19-benchmarks.md
[g2]: specs/2026-12-17-delegation-next.md#g2-what-a-sidekick-knows-of-earlier-steps
[notes]: specs/2026-12-17-delegation-next.md#part-2-step-notes
[thread]: specs/2026-12-17-delegation-next.md#the-thread-later
[g3]: specs/2026-12-17-delegation-next.md#g3-sidekick-tier-and-per-tier-instructions
[g4]: specs/2026-12-17-delegation-next.md#g4-three-wording-changes
[b1]: specs/2026-12-17-delegation-next.md#b1-two-sidekicks-at-once
[b2]: specs/2026-12-17-delegation-next.md#b2-lead-effort-by-turn-type
[b3]: specs/2026-12-17-delegation-next.md#b3-notes-from-the-journal
[b4]: specs/2026-12-17-delegation-next.md#b4-a-truthful-lead-alone-line-in-the-cost-report
[b5]: specs/2026-12-17-delegation-next.md#b5-a-small-check-before-the-lead-reads-a-result
[b6]: specs/2026-12-17-delegation-next.md#b6-a-critic-for-finished-work
[timing]: specs/2026-11-12-fusion-architecture.md#self-tuning
[prefix]: plans/2026-11-07-m0-harness.md#task-13-lead-loop
[costs]: plans/2026-11-15-m1-providers-and-cost.md#later
[safety]: plans/2026-11-15-m1-safety.md
[reviewer]: specs/2026-11-12-fusion-architecture.md#auto-reviewer
[projects]: specs/2026-11-12-fusion-architecture.md#working-with-real-repos
[workflow]: specs/2026-11-12-fusion-architecture.md#by-v1
[extensions]: specs/2026-11-12-fusion-architecture.md#claude-code-format-support
[index]: specs/2026-11-09-index-spike.md#recommendation
[terminal]: plans/2026-11-15-m1-tui.md#later
[runs]: specs/2026-11-12-fusion-architecture.md#autonomous-runs
[rollout]: specs/2026-11-12-fusion-architecture.md#rollout
[pools]: specs/2026-11-12-fusion-architecture.md#sidekick-pools-and-ultraflow
[streams]: specs/2026-12-19-model-picker.md#streams
[later]: specs/2026-11-12-fusion-architecture.md#later
[non-goals]: specs/2026-11-12-fusion-architecture.md#non-goals
