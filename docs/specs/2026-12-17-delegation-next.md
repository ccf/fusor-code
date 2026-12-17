# Delegation next: closing the gaps and going further

**Status:** proposed, 2026-12-17. Not yet reviewed. **Owner question:** "Is there anything we haven't implemented according to [the article's] description -- I'd like to make sure we're complete and in fact extend beyond in terms of how we can improve the design." The lead answered with a list of five gaps and four extensions. The owner approved turning that list into this spec.

The lead-and-sidekick approach is described in Cognition's article "Introducing Fusion in Devin Desktop & CLI" (https://cognition.com/blog/local-fusion); Fusor is an independent implementation of that approach and shares no code or prompts with it.

Every statement about today's code was read on `main` at `5ce10eb` and carries a file and line. Where something was not read, the text says so.

## Rules this spec keeps

- **No borrowed numbers.** Fusor states no saving, percentage or benchmark figure as its own unless Fusor measured it. Fusor has one measured run: 30 tasks, lead alone, 22 resolved, $7.35 in total (`evals/results/2026-11-11-lead-only/summary.json`). No delegated run has been measured. Nothing in this spec assumes delegation saves money.
- **A repository's settings never choose who pays or where code is sent.** Every new setting here is a launch flag or a user-level setting.
- **`crates/fusor-policy` is frozen.** No item is designed to need a change there. Each plan must confirm that before it starts.
- **Breadth and usable features come before more security hardening.** Where a design has a safety rule, it is the smallest one that keeps an existing guarantee.
- **Nothing that claims a benefit becomes a default until G1 has measured it.**

## Summary

| Item | Today | Proposed | Depends on |
|---|---|---|---|
| G1. Delegated eval arm | The eval tool has one arm, lead alone (`crates/fusor-eval/src/main.rs:110-113`) | Arms defined as a binary plus flags; paired runs with repeats; delegation counts per task; a run ceiling and a dry run; wording rules for claims | Nothing |
| G2. Sidekick memory across tasks | Each attempt is a new session with nothing carried (`supervisor.rs:1846-2008`) | A stable sidekick prefix first. Then a sidekick thread: the work of merged steps, seeded into each new attempt, bounded and reset by rule | G1 to become a default |
| G3. Sidekick tier | No prompt text varies by model (`prompt.rs:27-44`) | A two-value tier on the sidekick's model row, selecting whole static prompt blocks | G1 on two sidekick models; G5 for a mid-session change |
| G4. Three wording changes | `delegation.md` has one rule about briefs and none about takeover | Three exact texts in `delegation.md` | Nothing. G1 tests them afterwards |
| G5. Choosing and changing the pair | Planned in `docs/plans/2026-12-17-fusion-picker-step-3.md` | No new design. Two points where this spec touches that plan | That plan |
| B1. Two sidekicks at once | One sidekick slot (`supervisor.rs:323-324`, `:660`) | The lead marks a brief as independent; the runtime checks file overlap; a limit of 2 | G1; better with G2 |
| B2. Lead effort by turn type | One lead effort per level (`profile.rs:57-58`) | The runtime classifies a lead turn as plan, review or takeover and picks the effort from the profile | G1 |
| B3. Facts from the journal | Counts exist only inside one session | Typed rows kept per repository under the Fusor home; a short runtime-built note on a `Delegate start` result | Nothing to record; G1 to judge the note |
| B4. "Lead alone" line in the cost report | Always `null` (`stats.rs:868-869`) | A range from G1's paired runs, shown only for the measured pair and never as a saving | G1 |

## What exists today

These facts are shared by several items below.

- **The lead's prompt.** `lead.md`, then `delegation.md` when the lead tools are registered, then each instruction file. The last block carries the cache mark (`crates/fusor-agent/src/prompt.rs:25-33`, `:46-63`). No argument names a model.
- **The sidekick's prompt.** `sidekick.md`, then the plan's active steps, then the instruction files of the task's own checkout (`prompt.rs:35-44`; `crates/fusor-supervisor/src/supervisor.rs:1905-1909`). The plan text is a system block (`crates/fusor-protocol/src/plan.rs:123-133`), so the sidekick's system prompt changes whenever the plan does.
- **One attempt, one session.** `run_sidekick` builds a new child session for each attempt, recorded with its task and attempt number (`supervisor.rs:1934-1949`). Compaction is off for sidekicks (`supervisor.rs:1927-1928`). An answer or a budget raise resumes the paused session in the same context. A retry starts a new session in the same `work/` directory with a note of what went wrong (`crates/fusor-supervisor/src/review.rs:4-9`).
- **One sidekick at a time.** A semaphore of one (`supervisor.rs:323-324`, `:660`), taken in `hold_slot` (`supervisor.rs:1708-1735`). Gate runs have their own semaphore of one (`supervisor.rs:325-326`).
- **Merging is serial.** The merge queue rebases each accepted result onto the integration tip, re-runs the gates on the merged tree, and sends a conflict or a failed merged-tree gate back to the lead (`crates/fusor-supervisor/src/queue.rs:1-27`, `:832-843`).
- **The brief.** `TaskBrief` has kind, goal, files, constraints, acceptance commands, `may_edit_tests`, capabilities, budget and hints (`crates/fusor-protocol/src/task.rs:199-217`). An edit brief needs an acceptance command (`crates/fusor-supervisor/src/admit.rs:83-88`).
- **Profiles.** One built-in profile per exact pair, else `generic` (`crates/fusor-supervisor/src/profile.rs:22-27`, `:179-185`). A level sets one lead effort, one sidekick effort, four limits and the routing rules (`profile.rs:53-74`). The schema is closed and has no prompt field (`profile.rs:30-31`). The architecture spec intends profiles to hold "Prompts and thresholds per lead-sidekick pair" (`docs/specs/2026-11-12-fusion-architecture.md:161`).
- **The journal.** One record per line, written before its effect (`crates/fusor-protocol/src/journal.rs:1-4`). `TaskMoved` carries the event name and attempt (`journal.rs:298-308`). `RouterOverride` records a start against the router's advice (`journal.rs:503-509`). The entry type has no catch-all variant (`journal.rs:266-269`), so an older build cannot read a journal that holds a newer variant.
- **The cost report.** `fusor stats` gives cost by model, sidekick spend, wasted spend, the share of plan steps delegated and router overrides (`crates/fusor-code/src/stats.rs:139-152`, `:582-612`, `:861-864`). The `-p` result carries `model_usage`, `cost_by_model`, `sidekick_usd`, `delegation` and `profile` (`crates/fusor-code/src/output.rs:342-362`).
- **The eval tool.** It runs `fusor --print=… --land in-place --trust --output-format json --model … --effort … --max-budget-usd …`, plus `--no-delegate` (`crates/fusor-eval/src/runner.rs:446-469`). It passes one provider key, `ANTHROPIC_API_KEY` (`runner.rs:46`). The result row already has empty `takeover_rate` and `delegation_share` fields (`crates/fusor-eval/src/results.rs:43-45`).
- **No reviewer is wired.** `reviewer: None` (`crates/fusor-code/src/headless.rs:853`), so a sidekick's permission ask goes to the session's approver (`crates/fusor-supervisor/src/approvals.rs:191-194`).

---

## G1. A delegated arm for the eval tool

### Today

The `Arm` enum has one value, `LeadOnly` (`main.rs:110-113`), and the runner adds `--no-delegate` for it (`runner.rs:464`, `:902`). The runner passes no sidekick model and no level. It reads cost, turns, `model_usage`, `delegation` and `needs_you` from the result (`runner.rs:650-672`), and recovers spend from the session logs of the lead and its sidekicks when the result is missing (`runner.rs:561-575`). The summary has counts, resolve rate, total and mean cost and median wall time (`results.rs:100-138`). Two things state unmeasured figures as fact: the lead's prompt says a hand-off "costs about six turns of yours" (`crates/fusor-agent/prompts/delegation.md:7`), which comes from the architecture spec's cost model, and the cost report's `lead_only_range_usd` is always `null` (`stats.rs:868-869`).

### Design

**An arm is a binary plus flags.** The prompts are compiled into the binary (`prompt.rs:10-16`). So a prompt variant is a different build, and the eval tool needs no switch inside Fusor to compare prompts. An arms file lists the arms of one comparison:

```json
{"arms": [
  {"name": "lead-only", "fusor_bin": "bin/a/fusor", "container_fusor_bin": "bin/a/fusor-linux",
   "delegate": false, "model": "claude-opus-5-5", "effort": "medium"},
  {"name": "delegated", "fusor_bin": "bin/a/fusor", "container_fusor_bin": "bin/a/fusor-linux",
   "delegate": true, "model": "claude-opus-5-5", "sidekick_model": "claude-haiku-5-5", "level": "standard"}
]}
```

`fusor-eval run --arm lead-only` keeps working as it does now. A new subcommand, `fusor-eval compare --arms arms.json --tasks … --repeats N --out DIR`, runs every arm.

**How a delegated task is launched.** The same command line as today without `--no-delegate`, plus `--sidekick-model` and `--level`. Everything else is the same for every arm:

- **Landing mode:** `--land in-place`, as now. In a `-p` run merged work stays on the integration branch until the end of the run and then lands (`delegation.md:28`). The task's diff against the starting commit is still the prediction. A run that ends with a held landing or failed final gates has `needs_you: true` (`results.rs:53-56`); its diff is what reached the tree, which may be nothing. That counts as unresolved. It is the product's real behaviour and is not corrected for.
- **Permission profile:** the same file for every arm (`evals/README.md:214-216`). The run is unattended and no reviewer is wired, so a sidekick's ask is answered by the profile alone. The 2026-11-11 run had 118 of 599 tool calls denied (`evals/results/2026-11-11-lead-only/tally.json`), 62 of them `cd`. Proposal 2 asks whether to widen the profile before the first paired run. Whatever the answer, both arms use one profile and each row records its hash.
- **Lead effort:** when an arm names `level`, the eval tool passes `--level` and no `--effort`, so the profile sets both efforts. The lead-only arm of the same comparison is given the same lead effort by name.
- **Keys:** the runner passes the provider keys of the models the arms name, and no others. Today that is one hard-coded key (`runner.rs:46`).
- **A fixed draw for the review sample.** The supervisor draws a 10% sample of results for a full review packet from a seed taken from the clock (`headless.rs:865`). The eval tool sets it through a new environment variable read only when `--print` is given, so a repeat differs only by what the models do.

**What is recorded per task.** The row keeps every field it has today and gains these. All are `null` for an arm that did not delegate.

| Field | Source |
|---|---|
| `sidekick_model`, `level`, `profile` | The arm, and the result's `fusor.profile` |
| `cost_by_model` | The result's `fusor.cost_by_model` (`output.rs:345-352`) |
| `sidekick_usd`, `wasted_spend_usd`, `delegation_share`, `router_overrides` | `fusor stats` for the task's session |
| `by_role`: turns, input, cached and output tokens, and cost, for lead and sidekick | The lead's log and each child log |
| `tasks`: started, by kind | `TaskClaimed` records |
| `attempts`, `gate_failures`, `rejections`, `rebriefs`, `splits`, `blocked_reports`, `takeovers`, `takeovers_abandoned`, `give_ups`, `merge_conflicts`, `landings_held` | `TaskMoved` event names and the landing records |
| `handoff_lead_turns` and `handoff_lead_usd` | Lead turns that call `Delegate`, `TaskReview`, `ReadDiff` or `Landing`, or that the runtime resumed with a task event, divided by tasks started |
| `denied_tool_calls`, by role | The session logs, as `evals/tally.py` counts them today |
| `agent_wall_clock_s`, `sidekick_wall_clock_s` | The row's existing wall time; the step clocks' `elapsed` on `TaskMoved` (`journal.rs:303-306`) |

The counts come from one place. `fusor stats` gains a `delegation` object with the counts above, built from the journal next to `delegation_share` (`stats.rs:582-612`). The eval tool runs the arm's own `fusor stats` on the task's saved Fusor home (`evals/README.md:58-59`) and copies the object. A person gets the same counts for their own sessions. The exact command and its JSON flag were not read for this spec; the plan confirms them.

**Pairing.** Every arm runs the same manifest in the same order: `evals/sample/tasks.jsonl`, the 30 tasks drawn with seed `20261111` (`evals/README.md:156-158`). For each task the arms run one after another, in an order shuffled by a seed the run records, so a slow hour at a provider falls on both arms. Every arm uses the same host, the same permission profile and the same task budget. The lead-only arm is always run again in the same comparison. The 2026-11-11 figures are never the baseline, because the binary and the hash format have changed since (`evals/README.md:227-228`).

**Repeats.** A model's output is not fixed by a seed, so one run per arm cannot separate a prompt's effect from chance. The default is 3 repeats per arm. The unit of analysis is the task: each task's cost in an arm is its mean over the repeats, and a task counts as resolved in an arm by its share of resolved repeats.

**What 30 tasks can and cannot show.**

- One task is 3.3 points of resolve rate. A difference of one or two tasks between arms is not a finding.
- Cost per task is skewed: in the measured run the mean was $0.245 and the median $0.157. Totals are driven by a few long tasks. So the comparison reports the per-task paired difference, its median, and a seeded bootstrap 90% interval over tasks.
- A comparison supports a claim only when that interval excludes zero and the sign is the same in every repeat taken by itself. Otherwise the summary says "no difference shown".
- Resolve rate is reported as four counts: resolved in both arms, in neither, in the first only, in the second only.
- The tasks are single bug fixes in Python repositories. They say little about long sessions, other languages or a person's own work.

**Comparing prompt variants.** Build one binary per variant from its own commit. List them as arms that differ only in `fusor_bin`. Each row already records `fusor_git_sha` (`results.rs:38`). A variant is compared with the arm it changes, never with a run from another day.

**What is written to `evals/results`.** One directory per comparison, `evals/results/YYYY-MM-DD-<name>/`:

- `arms.json`, with each binary's version and commit, the manifest's hash, the seeds, the repeat count and the host architecture;
- `<arm>/results.jsonl` and `<arm>/summary.json`, one row per task and repeat;
- `compare.json`: for each pair of arms, the four resolve counts, the paired cost difference with its interval, cost per resolved task, and the medians of the delegation counts;
- `calibration.json`: the two figures described below.

Logs are not committed. They hold code from the task repositories.

**Cost ceiling and dry run.**

- `--task-budget-usd` stays, passed as `--max-budget-usd`, which covers lead, sidekicks and takeover (`main.rs:59-61`; `crates/fusor-supervisor/src/limits.rs:35-37`).
- `--run-budget-usd` is new and required for `compare`. Before each task the runner adds the known spend so far to one task budget. If the sum is over the ceiling it stops, writes what it has, and exits as an interrupted run does. A row with an unknown cost counts as a full task budget.
- `--dry-run` makes no model call. It prints the number of task runs, the command line of each arm, the keys it would pass, the images it needs, and the worst-case spend (runs times the task budget).
- `--limit 3` remains the small paid check. The first three tasks are one from each difficulty band (`evals/README.md:167-168`).

**Calibrating the two figures.**

- **Hand-off cost.** `calibration.json` gives the median and the 10th to 90th percentile range of `handoff_lead_turns` across delegated tasks. The line in `delegation.md` is then rewritten from that file: with the measured figure if the range is narrow, or with no figure ("a short step is cheaper done yourself") if it is wide. Until then the line stays as it is and this spec records that it is modelled.
- **Lead-alone range.** For each task, the ratio of the lead-only arm's cost to the delegated arm's cost. `calibration.json` gives the 10th, 50th and 90th percentile of that ratio, with the pair, level, commit, date and task count. B4 says what the cost report may do with it.

**Wording rules for any claim made from results.**

1. Name the pair, the level, the Fusor commit, the date, the task set, the task count and the repeat count.
2. Give the figure with its interval. Never write "up to".
3. Say "on this sample" in the same sentence. Never extend a result to other pairs, other task sets or a person's own sessions.
4. Give cost and resolve rate together, never one without the other.
5. Say that costs are computed from the bundled price table and were not checked against a provider's bill, until someone has checked them (`docs/specs/2026-11-11-m0-sample-results.md`, open item).
6. A README or release note may quote only what a committed `compare.json` shows.

### What a person sees

`fusor-eval compare --dry-run` prints the plan and the worst case. A run prints one line per finished task run and the spend so far against the ceiling. `fusor stats` shows the new counts under the existing delegation lines.

### On disk and compatibility

New optional fields on the result row. `evals/tally.py` reads session logs, not rows, and is not affected. `fusor stats` JSON gains one object. No journal change.

### Failure modes

- A task's checkouts may not fit in a container: a task needs 5 GiB free to start (`limits.rs:58-59`, `:96`). The three-task check finds this before the full run.
- A provider outage halfway makes arms unequal. The interleaved order limits it; a repeat with more than a fifth of its rows carrying an `error_class` is marked invalid and not compared.
- The delegated arm may hold a landing where the lead-only arm would have written the file. That shows as a lower resolve rate and is reported, not hidden.
- Only one provider path has run against a live key (`README.md:233`). The first paired run should use a sidekick on that path.

### Tests

Unit tests for the arms file, the argv of each arm, the key allowlist, the run ceiling (with a scripted cost per task), the dry run (no process started), the paired statistics on fixed rows, and the counts in `fusor stats` on a scripted journal. One ignored test runs the three-task check live.

### Cost and dependencies

About 1,400 lines in three pull requests: counts in `fusor stats` (350); arms, launch, keys, ceiling and dry run (600); pairing, statistics and the results layout (450). Depends on nothing. The first paired run is the owner's spend; see proposals 1 to 3.

---

## G2. Sidekick memory across tasks

### Today

Every attempt builds its system prompt, its policy, its tool list and a new child session from nothing (`supervisor.rs:1846-2008`). Nothing a sidekick read in one task is known to the next. The sidekick's system prompt holds the plan and the checkout's instruction files, so it is rarely the same bytes for two tasks, and a later task seldom reads an earlier task's cached prefix. The conversation tail is marked for caching on every request (`crates/fusor-provider/src/anthropic/request.rs:46`, `:58`), so turns inside one attempt do hit the cache.

The article describes each agent as having a persistent context. This is the largest structural difference between the article and Fusor.

### Design, part 1: a stable sidekick prefix

This part carries no memory and changes no behaviour a person sees. It makes the first request of every task in a session read the same cached prefix.

- The plan's active steps move out of the system prompt into the task's first user message, ahead of the brief. `sidekick.md:21` changes from "The plan so far follows this text" to "The plan so far comes before your brief".
- The instruction files are shown with paths relative to the project root, so a path does not name one task's checkout. Whether today's paths name the checkout was not confirmed; `instruction_text` prints the path it is given (`prompt.rs:66-72`) and the sidekick's project root is the task's `work/` (`supervisor.rs:1905-1907`).
- The system prompt is then `sidekick.md` plus instruction files. It is the same bytes for every task whose base commit has the same instruction files.

### Design, part 2: the sidekick thread

**What it is.** One thread per lead session and sidekick model. The thread is an ordered list of *segments*. Each segment is the conversation of one edit step that merged: the sidekick's turns and the tool results it saw. A new attempt starts with the thread's messages already in its context, followed by its own plan text and brief.

**Each attempt is still its own session.** The attempt keeps its child session, its own log, its task and attempt number, its own checkout and policy, its own budget clock and its own gates. Nothing in the machine, the gates, the merge queue or the takeover changes. What changes is the first request: it holds the thread before the brief. The child log records which thread position it was seeded from. It does not copy the messages, so spend is counted once and a takeover stores only the attempt's own transcript (`crates/fusor-supervisor/src/takeover.rs:5-8`).

**When the thread grows.** At the moment `Merged` is journalled for an edit task (`queue.rs:18-19`), and only if the task's final attempt was seeded from the thread's current end. Then that attempt's conversation becomes the next segment. A task seeded from an older position merges normally and adds nothing. This rule needs no ordering between tasks and still holds with two sidekicks (B1).

**What a segment keeps and what it drops.**

| Kept | Dropped, and how |
|---|---|
| The goal line of the brief | The brief's constraints, hints, budget, acceptance commands and attempt note. The runtime replaces the brief message with a closed stub: task, step, base, goal, and "closed: merged as `<sha>`" |
| The sidekick's turns and tool results of the attempt that merged | Every earlier attempt of the same task. A retry is seeded from the thread, never from the failed attempt, as retries start fresh today (`review.rs:6-8`) |
| | Anything from a task that was rejected and not retried, taken over, cancelled, parked, abandoned or given up. Such a task never merges as the sidekick's work, so it never becomes a segment |
| | The final `Report` call's notes. They are the sidekick's account for the lead and have no further use |

After each segment the runtime adds one fixed message: the step is merged, its brief is closed and none of its limits apply to later work, the next task is in a new checkout at a new base, and files seen earlier may have changed.

**Files from another checkout.** Words are not enough here, so the runtime enforces it. The rule that `Write` over an existing file and `Edit` need a `Read` in this session (`sidekick.md:9`) is tracked per attempt. A read in a segment does not count for a later task. The sidekick must read a file in the new checkout before it changes it.

**Query tasks stay one attempt, one session.** A query attempt is seeded from the thread, so it benefits from what merged steps learned. It never adds a segment. Two reasons: no gate shows that a query's reading was right, only that its citations exist (`crates/fusor-supervisor/src/citations.rs:1-9`); and a query reads widely, which would fill the thread with text most later steps do not need.

**Retries.** A retry after a rejection or a gate failure is a new session seeded from the thread, with the same retry note as today. The rejected attempt's reasoning is not carried. An answer or a budget raise resumes the paused session as today (`review.rs:5-6`).

**Bounding and folding.** The thread has a size limit in tokens: the smaller of 100,000 and a quarter of the sidekick model's context window (`crates/fusor-provider/src/pricing.rs:76-79`). When a new segment would pass it, the oldest segments are folded into one runtime-built digest: the paths read, the files changed, and the command lines that exited 0. No model writes the digest. A model with no known context window gets no thread. Sidekick compaction stays off inside an attempt, as now.

**Caching.** Part 1 makes the system prompt stable. The thread sits between it and the task's own text, so every attempt's request starts with the same bytes up to the thread's end. The thread carries a second cache mark at its last message. Closing a brief rewrites that segment once, which costs one cache write of the segment at the sidekick's rate; a fold costs one write of the digest. Nothing in the thread ever changes otherwise. With two sidekicks, the second starts after the first one's first response begins, so it reads the entry the first one wrote (`fusion-architecture.md:593`).

**When the thread starts again from empty.** The runtime decides, from typed events:

- the sidekick's model or provider changes (see G5);
- the policy is rebuilt (`PolicyRebuilt`), or the session's ignore rules change: the thread may hold text read under rules that no longer allow it;
- a base commit's instruction files differ from the thread's;
- a step whose segment is in the thread is retracted: the thread is cut back to before that segment;
- a task seeded from the thread ends in a takeover or a give-up, or two tasks in a row seeded from it fail their first attempt. A thread that misleads keeps misleading, and the runtime cannot tell which segment did it;
- a segment's log cannot be read on resume.

**Resume.** The thread is rebuilt from the journal's thread records and the child logs they name. The first task after a resume pays to write the thread to the cache again; the cost report already counts that as a cold resume (`stats.rs:129`).

**Default.** Part 1 ships on. Part 2 ships behind `--sidekick-memory on` and the user-level setting `sidekick.memory`, off by default, until G1 shows a benefit on two sidekick models. A repository's settings cannot turn it on.

**Measuring it with G1.** Three arms on one binary: memory off, part 1 only (it is always on once shipped, so this arm is the commit before), and memory on. The SWE-bench tasks are one step each, so they cannot show memory across steps. G1 needs a second, small task set of multi-step tasks in one repository (local tasks, `evals/README.md:100-119`). The figures to compare: sidekick turns and tokens per task after the first, first-attempt gate failures, rejections, cache reads on each attempt's first request, and cost per resolved task.

### What a person sees

`/status` gains one line: `sidekick memory: 3 steps, 41k tokens`, or `off`. A reset is one line in the chat: `sidekick memory cleared: step S4 was taken over`. Nothing else changes.

### On disk and compatibility

- A new journal record, `SidekickThread`, with an action (`added`, `skipped`, `folded`, `cut`, `cleared`), the task, the child session and a typed reason.
- A new optional field on a child session's start record: the thread position it was seeded from.
- A session written by an older build has no thread records and resumes with an empty thread. An older build cannot read a journal that holds the new record, as with every variant added before (`journal.rs:266-269`). With memory off, no such record is written, so sessions stay readable by older builds.

### Failure modes

- **Stale knowledge.** The sidekick trusts a file's old content. Limited by the per-attempt read rule and by the base note.
- **A closed constraint is followed anyway,** or an open one is ignored because an old task had none. The stub removes the text; the measure is rejections for scope.
- **Cost rises.** Every turn of every later attempt re-reads the thread at the cache-read rate. The size limit bounds this, and G1 reports sidekick cost per task with memory on and off.
- **Reasoning records.** A segment may hold a provider's reasoning records, which only the same model can read back. That is why a model change clears the thread.
- **Secrets.** A segment holds only what was already sent to the same provider under the same policy. A policy change clears it.

### Tests

Scripted-provider tests in `fusor-supervisor`: the first request of a second task holds the first task's segment with a closed stub; a rejected, taken-over or cancelled task adds nothing; a query adds nothing; an edit without a read in the new checkout is refused; each reset rule clears the thread and journals why; resume rebuilds the same bytes; the prefix of two tasks is byte-identical (part 1). One prefix test per provider adapter that the second cache mark is sent.

### Cost and dependencies

Part 1: about 250 lines, one pull request. Part 2: about 1,800 lines in four pull requests (seeding and the log reference; growth, stubs and the read rule; bounds, folding and resets; resume, status and the flag). Part 2 depends on G1 to become a default, and on the multi-step task set.

---

## G3. Sidekick tier and per-tier instructions

### Today

There is no single catalogue of models. Three places know about a model: the price row, `ModelPrice`, which also holds the context window (`pricing.rs:70-79`; `crates/fusor-provider/prices.json`); the alias table (`crates/fusor-provider/src/models.rs:13`); and the chat's display names (`crates/fusor-tui/src/models.rs:30-32`). Profiles match an exact pair and hold no prompt text (`profile.rs:30-74`). In the four shipped profiles the limits and routing are the same, and the only difference is the sidekick's effort at the Max level.

The article tunes instructions per pair. A table per pair would need a measured variant for every pair a person can choose. The smallest useful form is a tier on the sidekick alone.

### Design

**The tier.** Two values: `standard` and `strong`. Absent means `standard`.

**Where it lives.** On the model's price row, as `sidekick_tier`, read into `ModelPrice`. The row already holds one fact that changes behaviour and is not a price: the context window, whose absence turns compaction off (`pricing.rs:76-78`). The chat's name table is in a crate the supervisor cannot depend on, and a profile is per pair, which is the table this design avoids.

**How it is chosen,** first match wins:

1. `--sidekick-tier`, a launch flag;
2. the user-level setting `sidekick.tier`;
3. `sidekick_tier` in the pair's profile level, a new optional field;
4. the sidekick model's row;
5. `standard`.

A repository's settings cannot set it. The resolved tier is recorded in the `-p` result next to `profile`.

**Which prompt blocks vary.** Each variant is a whole static file in `crates/fusor-agent/prompts`, chosen once when a session's prompt is built. `standard` adds no block, so today's prompts stay byte for byte, the same pattern as the delegation block (`prompt.rs:25-26`).

| Block | Where | `standard` | `strong` (proposed text) |
|---|---|---|---|
| Brief detail | Lead, a block after `delegation.md` | none | "This sidekick is a strong model. In a brief, state the outcome, the constraints and the acceptance commands, and leave the approach to the sidekick. Name functions and steps only where the design depends on them." |
| Who explores | Lead, same block | none (`delegation.md:7` keeps exploration on the lead) | "For a broad question about unfamiliar code you may send a Query brief first and plan from its checked citations. The design choice is still yours." |
| Pushback | Sidekick, a block after `sidekick.md` | none (`sidekick.md:5`: do exactly the step) | "If the brief's approach looks wrong for the code you find (it would break a caller, repeat a helper that exists, or cannot meet its acceptance commands), stop before editing and report blocked, with the reason and the alternative." |

If G1 shows that `standard` sidekicks need more prescriptive briefs than today's text gives, that becomes a `standard` block, and the empty case becomes a third value. This spec does not assume it.

**Profiles and the architecture spec.** The architecture spec says profiles hold prompts. This design keeps the text in compiled files and lets a profile name a tier. A profile is JSON embedded in the binary with a closed schema and there are no user profile files (`profile.rs:1-3`), so text in a profile would gain nothing over a file, and a tier keeps the number of texts at two. The architecture spec's line is amended to say "a tier that selects prompt blocks, and thresholds".

**The cached prefix.** A block is static and chosen at session start, so the prefix is stable for the session. Moving between tiers changes the lead's system prompt, which rewrites the lead's whole cached history once.

**A sidekick change mid-session.** The sidekick's block follows the new model at once, since each attempt builds its own prompt. The lead's block stays as launched until the lead's cache is being rewritten anyway: a lead change, a compaction or a resume. Then it follows the pair in use. Until then `/status` says so: `brief guidance: standard (sidekick is strong; applies after the next compaction)`.

**The shipping rule.** No `strong` block ships, and no model row is marked `strong`, until G1 shows on at least two sidekick models that the block helps the model it is meant for and that the comparison differs in direction or size between the two. If both models respond the same way, the text goes into the one prompt for everyone and the tier is not built.

### What a person sees

`/status` shows the tier beside the sidekick. `fusor setup` does not ask about it.

### On disk and compatibility

`prices.json` gains an optional field; a user's own price file without it reads as before. The profile schema gains an optional field and each shipped profile's version rises. The `-p` result gains `sidekick_tier`. Sessions started before the change resume on `standard`, which is their prompt.

### Failure modes

- A `strong` sidekick reports blocked too often; the lead answers each one and decisions run out (`limits.rs:15-16`, `:77`). Measured as blocked reports the lead overrides.
- A model is marked `strong` and is not. The flag and the setting correct it for one person; a release corrects the row.
- A person's own price file sets a tier. That is a user-level file and is allowed.

### Tests

The `standard` prompts are byte-identical to today's (extend the pinned-bytes test, `crates/fusor-code/src/launch.rs:2480`). Each tier builds the expected blocks. The order of the five sources. A sidekick change leaves the lead's blocks alone until a compaction.

### Cost and dependencies

About 450 lines in two pull requests: the tier and its sources (250); the blocks and status (200). Depends on G1 with two sidekick models, and on G5 for the mid-session case.

---

## G4. Three wording changes

These change only text in `crates/fusor-agent/prompts/delegation.md`. They may be built before G1. Each changes the lead's cached prefix once, on upgrade, and each needs the pinned-bytes test updated (`launch.rs:2480`).

### (a) What a brief must contain

**Today.** The one rule about a brief is line 9: an edit task needs an acceptance command. The schema has `constraints` (`task.rs:205-206`) but nothing asks for scope or for what the report must say.

**Proposed,** a new bullet after line 9:

> - Write each brief so that a reader who has not seen this conversation could do the step. Put what is out of scope in a constraint (for example "do not change the public API of X"). If you need more than the change itself, such as a choice the sidekick made or a doubt it was left with, say in a constraint what its report must tell you.

**G1 test.** Attempts per task, rejections, rebriefs, blocked reports, wasted spend and lead tokens per brief, against the build before.

### (b) Done means accepted and merged

**Today.** Line 15 tells the lead to review from the packet and `ReadDiff`. `lead.md:25` asks for a summary when the task is done. Nothing ties "done" to a merge.

**Proposed,** a new bullet after line 15:

> - Do not tell the user a step is done until you have accepted its result and the runtime has told you it merged. Before you accept, read the hunks of the files the brief named, using ReadDiff for any the packet left out. When a landing is held, say that it is waiting for the user, not that it is done.

**G1 test.** The count of runs whose final answer comes before the last `Merged` record, and the count of unresolved tasks whose final answer says the work is done.

### (c) When to take a task over

**Today.** `TaskReview` lists `take_over` (`crates/fusor-supervisor/src/tools.rs:526-530`). The limits force a takeover or a give-up after three decisions (`limits.rs:15-16`, `:77`). The prompt gives no guidance.

**Proposed,** a new bullet after (b):

> - Take a task over when a second attempt fails for the same reason, when the report shows the sidekick misread the design and did not just miss a detail, or when the fix is smaller than a new brief. Otherwise reject it with a hint that names the exact problem.

**G1 test.** Takeovers, attempts before a takeover, wasted spend and resolve rate.

**Not in this item.** The fourth recommendation, "delegate early and do not redo accepted work", changes when the lead delegates and conflicts with the hand-off rule on line 7. It waits for G1 and is the first variant G1 should compare.

### Cost and dependencies

About 60 lines with tests, one pull request. Depends on nothing.

---

## G5. Choosing and changing the pair

`docs/plans/2026-12-17-fusion-picker-step-3.md` covers the list of pairs, changing the sidekick in a running session, the question asked before work goes somewhere new, and what happens to running tasks. This spec adds no design. Two things touch that plan:

1. **The tier (G3).** That plan makes the sidekick's effort follow the pair and leaves the lead's code alone (its correction 12 and decision D10). G3's sidekick block can follow the pair the same way with no change to that plan. G3's lead block cannot follow at once without rewriting the lead's cache, so it follows at the next compaction, lead change or resume. If G3 is built after step 3, the plan's `/status` rows gain the tier line; nothing in the plan's design changes.
2. **The sidekick thread (G2).** A sidekick change clears the thread. The plan restarts tasks in progress as "a new attempt that uses none of the attempt limit" (its D22). Those restarted attempts are seeded from the empty thread. The clear is journalled in the same state lock as the plan's change of sidekick, after its record.

G2 part 2 and G3 should be built after step 3 lands, or their plans must name these two points.

---

## B1. Two sidekicks at once

### Today

One sidekick runs at a time (`supervisor.rs:323-324`, `:660`). `Delegate start` returns at once, so a second task waits in the queue for the slot (`hold_slot`, `supervisor.rs:1708-1735`). The architecture spec intends more: "Independent ones run in parallel, and steps that overlap run in sequence" (`fusion-architecture.md:343`), with parallel sidekicks listed for a later milestone (`:644`).

Much of what parallel work needs is already there:

- each task has its own checkout, policy overlay, budget share and cancel token (`supervisor.rs:1858-1900`);
- the merge queue takes one entry at a time, rebases it onto the tip, and re-runs the gates on the merged tree (`queue.rs:1-19`);
- a conflict goes back to the lead as a decision with the conflicting paths (`queue.rs:832-843`);
- a changed patch after rebase goes back to review (`queue.rs:12`);
- a grant a person gives for the whole session reaches every task (`supervisor.rs:1876-1877`);
- a rate limit releases the slot and stops the step clock (`supervisor.rs:1917-1922`).

### Design

**What "independent" means.** Two steps are independent when neither needs the other's result and they change different files. The first half is a judgement and the lead makes it. The second half is a fact and the runtime checks it.

**Who decides.** The brief gains `parallel: bool`, default false: "this step does not depend on any step that is running or waiting to merge". At `Delegate start` the runtime allows a second running sidekick only if:

1. both briefs say `parallel`;
2. both name at least one file;
3. no file or directory in one brief is the same as, or contains, one in the other. The same check runs against tasks that have reported and not yet merged.

Otherwise the task waits its turn, as today, and the tool result says which rule held it. The check is on the briefs' `files`, which are "starting points, not a fence" (`task.rs:203-204`). So it is a filter, not a proof.

**The limit.** A new limit, `sidekicks_at_once`, default 1. `--sidekicks 2` and the user-level setting `sidekick.atOnce` raise it. The most is 4. Gate runs stay one at a time (`supervisor.rs:325-326`).

**What else is needed.**

- **Conflicts between two results.** Unchanged. The second to merge is rebased; a conflict or a failed merged-tree gate goes back to the lead. When a parallel task reports changes outside its brief's files that overlap another unmerged task, the existing `OutsideBrief` flag (`task.rs:469`) is on its result, and its event names the other task.
- **Budget.** Each brief has its own budget. Against the session ceiling (`limits.rs:35-37`), a second sidekick starts only when the ceiling's remainder covers the unspent budgets of both tasks. Otherwise it waits.
- **The lead's review queue.** Results reach the lead as events in arrival order. When two arrive in one message, the inline diff limit (`limits.rs:48-49`, `:92`) is shared between them and the rest is read with `ReadDiff`. Decisions are per step, as now.
- **Approval prompts.** Asks from two sidekicks queue and are shown one at a time. Each names its task and step. While one waits, its own task's clock is stopped (`approvals.rs:5-7`); the other task keeps working until it asks too.
- **Status.** One row per running task: task, step, state and elapsed time. A sidekick's progress shows through the journal today, not live (`supervisor.rs:1998`); that stays.
- **Cache.** With G2, both attempts are seeded from the same thread, and the second starts after the first one's first response begins.
- **Unattended runs.** The same rules. Work still lands at the end of the run.

### What a person sees

Two task rows in the status area. Approval prompts labelled with the task. In the cost report, wasted spend now includes attempts lost to a conflict.

### On disk and compatibility

`TaskBrief.parallel` with a serde default, so old journals parse (`journal.rs:3-4`). No new journal record: `TaskClaimed` and `TaskMoved` already describe each task. With the limit at 1, nothing differs from today.

### Failure modes

- **A hidden dependency.** The lead marks two steps independent and they are not. The merged-tree gates catch what the tests cover. The rest reaches review. This is the main risk and the reason the default limit is 1.
- **More wasted spend.** A conflict discards an attempt that serial work would not have lost.
- **Rate limits.** Two sidekicks on one key reach a provider's limit sooner.
- **Disk.** Each checkout needs space; the free-space check runs per start (`limits.rs:58-59`).
- **Ports and services.** The architecture spec gives each task its own ports (`fusion-architecture.md:417`). Whether that is built was not checked. If it is not, two tasks whose tests bind one port will fail each other, and the plan must settle it first.
- **Review load.** Two results at once may make the lead's review shallower. Measured by rejections after merge-gate failures.

### Tests

Supervisor tests with scripted sidekicks: two parallel briefs with separate files run together; overlap, a missing flag or an empty file list makes the second wait; a conflict returns to the lead; the ceiling holds a start back; two asks queue and each is labelled. One terminal test for the two status rows.

### Cost and dependencies

About 1,100 lines in three pull requests: the brief field, the overlap check and the limit (400); budget, events and approvals (400); status and the flag (300). Depends on G1 for wall time and wasted spend with multi-step tasks. Better after G2, for the shared cache.

---

## B2. Lead effort by turn type

### Today

A level has one `lead_effort` (`profile.rs:57-58`), and `--effort` or the `effortLevel` setting overrides it. The architecture spec says "Lead effort per turn type (brief, review, takeover) is a profile setting" (`fusion-architecture.md:586`). Effort is a field of every model request (`crates/fusor-provider/src/provider.rs:33`), and each adapter sends it per request: `anthropic/request.rs:61`, `openai/request.rs:223` (clamped to what the model accepts, `:86-93`) and `openrouter/request.rs:182`. So a provider already takes a different effort on each request, and nothing in Fusor's code stops it changing mid-session.

### Design

**The runtime names the turn type, not the model.** Before each lead request the supervisor knows what the request answers:

| Type | Rule |
|---|---|
| `takeover` | A task is in the Takeover state |
| `review` | The pending input holds a task result or a gate outcome waiting for a `TaskReview` decision |
| `plan` | Everything else, including the turn that writes a brief |

The spec's "brief" type is folded into `plan`. The runtime cannot know that the lead is about to write a brief before the request is made, and the choice to delegate is part of planning.

**The profile.** A level gains an optional `lead_effort_by_turn` with `review` and `takeover`. `lead_effort` remains the `plan` effort. An explicit `--effort` or `effortLevel` applies to every type, as it overrides the profile today.

**The default table.** Shipped profiles set no per-type value at first, so behaviour is unchanged. The table G1 should test:

| Level | plan | review | takeover |
|---|---|---|---|
| Standard | medium | low | medium |
| Max | high | medium | high |

The reasoning to test: a review reads a packet the runtime built and chooses among fixed actions; a takeover is real coding and should not be starved.

**What changing effort does to the cache.** Fusor's own record of the cached prefix is the tools and the system blocks, and "does not depend on messages or effort" (`crates/fusor-provider/src/prefix.rs:44-45`). Whether a provider still reads the cached conversation after the effort changes between two requests is not something the repository shows. If a provider treats it as a miss, switching effort on a long lead history costs more than it saves. So:

- the first paired run of this item checks the cost report's unexpected misses (`stats.rs:131`) on the turns where the type changed;
- if a provider shows misses there, per-type effort is turned off for that provider in code, and this section is amended.

### What a person sees

`/status` shows `lead effort: medium (review: low)` when a profile sets a per-type value. The cost report is unchanged.

### On disk and compatibility

The profile field is optional and profiles are embedded, so there is nothing to migrate. Each lead turn's log record already holds its effort or gains it as an optional field; this was not read and the plan confirms it.

### Failure modes

- A low-effort review accepts bad work. Measured by merge-gate failures and by resolve rate.
- A cache miss on each switch, as above.
- A turn is misclassified: a message from the person arrives with a task result. Rule: any message from the person makes the turn `plan`.

### Tests

The classifier on scripted states. The request's effort for each type. An explicit `--effort` wins everywhere. A user message forces `plan`.

### Cost and dependencies

About 350 lines, one pull request, plus a profile version bump when values ship. Depends on G1.

---

## B3. Facts from the journal

### Today

The journal records what happened to every task: each move with its event name and attempt (`journal.rs:298-308`), each result with its flags (`task.rs:461-490`), gate runs and overrides, spend per step, router overrides (`journal.rs:503-509`), cancels and parks. Inside one session the supervisor counts takeovers per task kind and stops delegating a kind after three (`admit.rs:69-80`). Nothing else is learned, and nothing is carried to the next session in the same repository.

### Design

**The note.** When the lead starts a task, the `Delegate start` result may carry up to three lines of fact, for example:

> In this repository, 2 of the last 3 edit tasks under `crates/parser` given to this sidekick model were taken over. Both failed their acceptance commands twice.

**It is built by the runtime from typed events, never from model prose.** A sentence is a fixed template. Its slots hold only:

- counts;
- names from closed lists: task kind, state, event name, flag name, gate outcome;
- a model id;
- a path prefix: the first two components of a path from the brief's `files`. It is shown only if it matches `[A-Za-z0-9._/-]` and is at most 80 characters. Otherwise the sentence says "one area" and gives no path.

Never in a note: a sidekick's report or notes, the lead's reject hints, a brief's goal or constraints, a command line, a gate log, a diff, a commit message, or a file's content. So neither a sidekick nor the repository's author can place a sentence in it. The most an author controls is a directory name that passes the character rule.

**A typed reason for a rejection.** To say why work was rejected without quoting the lead, `TaskReview reject` gains an optional `reason` from a closed list: `wrong_approach`, `incomplete`, `out_of_scope`, `broke_tests`, `style`, `other`. The free-text `hints` stay (`tools.rs:537`) and still go only to the sidekick.

**Within a session.** Built from the session's own journal. No store.

**Across sessions.** One file per repository under the Fusor home, beside that repository's harness copy (`crates/fusor-git/src/runner.rs:316`), readable only by the person. It is never inside the repository, so the repository's author cannot write it and it is never committed. One row per finished task:

```json
{"ts": "...", "session": "<tag>", "lead": "anthropic:claude-opus-5-5", "sidekick": "openai:gpt-6-luna",
 "kind": "edit", "prefix": "crates/parser", "outcome": "takeover", "attempts": 2,
 "gate_failures": 2, "flags": ["OutsideBrief"], "reject_reason": null, "fusor": "0.3.0"}
```

**When a note is shown.** Only when at least two rows match the new brief's kind, path prefix and current sidekick model, and the outcome is one the lead can act on (rejections, gate failures, takeovers, conflicts). A good record produces no note.

**Where it is shown.** In the tool result, not the system prompt, so the cached prefix is untouched. It is information for the lead. The router's advice stays separate and still reads no file (`crates/fusor-supervisor/src/router.rs:1-6`).

**Privacy.** The file holds model ids, counts, closed-list names and path prefixes. It stays on the machine. The note goes to the lead's provider, which already sees the repository's paths. `fusor stats` gains a way to print the file's rows, and deleting the file is safe. The user-level setting `delegation.facts` turns recording, notes, or both off.

**Ageing.** Rows older than 30 days are dropped when the file is next written, and the file keeps at most 500 rows. A row counts only for the sidekick model it names, so a new model starts clean. Rows from a Fusor version with a different major or minor number are ignored: the prompts that produced them have changed.

**The memory system.** The owner wants a memory system later. This is not it. This is a store of counters with a fixed schema. When a memory system is designed, this file can be one of its read-only sources. The rule it should inherit: anything shown to a model as fact about past sessions is built by the runtime from typed records.

### What a person sees

Nothing in the chat, unless they open a `Delegate` call's result. `fusor stats` can list the rows. A setting turns it off.

### On disk and compatibility

A new file per repository under the Fusor home. `TaskReview` gains an optional field. `TaskMoved` gains an optional `reason` with a serde default (`journal.rs:3-4`), so old journals parse and older builds ignore it.

### Failure modes

- **A self-fulfilling note.** The lead reads "taken over twice" and stops delegating an area that would now work. Limited by ageing and by the per-model rule. G1 compares delegation share and cost with notes on and off.
- **A wrong prefix.** Two components may be too coarse or too fine for a repository. The rows keep the brief's first file in full so the grouping can change later without losing history.
- **A corrupt or oversized file.** It is ignored and rewritten; a session never fails because of it.
- **A moved repository.** The file is keyed as the harness copy is, so it follows the same rule as that copy.

### Tests

Template tests: every slot type, a path that fails the character rule, no note under two rows, no note for good outcomes. A test that a sidekick's report text, a reject hint and a brief constraint, each holding a marker string, never appear in a note or a row. Ageing and the row cap. A corrupt file.

### Cost and dependencies

About 700 lines in two pull requests: rows, the reason field and the listing (350); notes and the setting (350). Recording depends on nothing. Showing notes by default depends on G1.

---

## B4. A truthful "lead alone" line in the cost report

### Today

`lead_only_range_usd` is `null` in every report, with the comment "The modelled range still lacks calibration from sample runs" (`stats.rs:868-869`). The text report has no such line.

### Design

**The source.** G1's `calibration.json` holds, for one pair at one level on one commit, the 10th, 50th and 90th percentile of the per-task ratio of lead-alone cost to delegated cost, with the date, the task set and the task count. A release embeds the calibration files chosen for it, as the price table is embedded (`pricing.rs:26`).

**When the line appears.** All of these must hold. Otherwise the field stays `null` and the text report prints nothing.

- The session delegated at least one step.
- Every cost in the session is known, and none is metered on a subscription plan.
- An embedded calibration exists for exactly this lead, this sidekick and this level.
- That calibration was measured on the same minor version of Fusor, under a price table no older than the session's.
- The session used one pair throughout.

**What it may say.** A range and where it came from:

> Lead alone, by Fusor's sample: $1.90 to $4.10 for a session that cost $2.60. Basis: 30 tasks, 3 repeats, 2026-12-28, this pair at standard. Your work may differ from the sample.

The range is the session's total times the 10th and 90th percentile ratios. If the range includes the session's own cost, the line says so in words: "The sample does not show that either is cheaper."

**What it must never say.**

- A single figure.
- "Saved", "savings", "cheaper by", or a percentage.
- Anything for a pair, level or version that was not measured.
- Anything built from the architecture spec's cost model or from another party's published figures.
- A total across sessions.

**An arithmetic line that is not offered.** One could price the sidekick's tokens at the lead's rates. That is exact arithmetic, but a lead working alone would not use the same tokens, and the line would be read as a saving. It is not built. See proposal 13.

### What a person sees

One more line in `fusor stats` and `/cost` for sessions on a measured pair. For every other session, nothing.

### On disk and compatibility

`lead_only_range_usd` changes from always `null` to `null` or an object with `low`, `high` and `basis`. Any reader that expects only `null` must be checked. `docs/costs.md` does not mention the field today and gains its shape.

### Failure modes

- The sample is unlike the person's work, so the range misleads. The line says so, and the sample is named.
- A calibration goes stale after a prompt change. The version rule empties the line until a new run.
- The range is wide enough to be useless. Then it is still true, and the line stays.

### Tests

Each condition, taken away one at a time, gives `null`. The text for a range that includes the session's cost. No output string contains "sav" or "%".

### Cost and dependencies

About 250 lines, one pull request. Depends on a committed G1 comparison.

---

## Build order

| Step | Item | Why here |
|---|---|---|
| 1 | G4, the three wording changes | The cheapest change, with no design risk. Built first so the first paired run measures the prompt that will ship |
| 2 | G1, the delegated arm, then the first paired run | Nothing else in this spec may claim a benefit without it. It also replaces the two unmeasured figures |
| 3 | G2 part 1, the stable sidekick prefix | Small, carries no memory, and is needed by part 2 and by B1 |
| 4 | G2 part 2, the sidekick thread, behind a flag | The largest gap against the article and the largest build. It needs G1's multi-step task set to be judged |
| 5 | G3, the tier | Only after G1 has run on two sidekick models, and only if they differ |
| 6 | B4, the lead-alone line | Small once G1's calibration is committed |
| 7 | B3, facts from the journal | Recording can start any time after step 2; notes are judged with G1 |
| 8 | B2, lead effort by turn type | Needs G1 and one live check of the cache question |
| 9 | B1, two sidekicks | The most new failure modes. Better with G2's shared prefix, and needs multi-step tasks to measure |

G5 is not in the table: it has its own plan, and steps 4 and 5 should follow it.

Rough total: about 6,800 lines in 18 pull requests, not counting eval spend.

## Out of scope

- Any change to `crates/fusor-policy`, the sandbox, or the permission model.
- A per-request model router, or choosing a model per step.
- A table of instructions per pair. G3's tier is the whole of per-pair tuning in this spec.
- Wiring the reviewer for sidekick asks.
- The memory system. B3 only names the rule it should inherit.
- User-written profile files.
- New benchmarks beyond the 30-task sample and one small multi-step set.
- Sidekick compaction inside an attempt.
- Changing README claims. The README changes only when a committed comparison supports a sentence, under G1's wording rules.
- The picker and the mid-session sidekick change, which are G5's plan.

## Proposals for the owner

Answer by number. Each has a default, which is what gets built if there is no answer.

1. **First pair to measure.** Default: the lead with `claude-haiku-5-5` as sidekick, because only that provider path has run against a live key. Alternative: the default pair with `gpt-6-luna` first, which means the first live run of that path happens inside an eval.
2. **The eval permission profile.** Default: widen it before the first paired run so that `cd` and the task image's own Python are allowed, since 118 of 599 calls were denied in the measured run, and re-run the lead-only arm under it. Alternative: keep the profile as it is, so denials are part of what both arms are measured under.
3. **Repeats and the ceiling.** Default: 3 repeats per arm and a run ceiling of $150 for a two-arm comparison, with a $10 task budget. Alternative: 1 repeat and $50, which shows only gross problems.
4. **A multi-step task set.** Default: write a small local set (about 10 tasks of 3 to 5 steps in one repository) for G2, B1 and B3. Alternative: judge those items on SWE-bench tasks alone, which cannot show memory or parallel work.
5. **The hand-off figure in the lead's prompt.** Default: leave "about six turns" until G1 measures it, then replace it with the measured figure or with no figure. Alternative: remove the figure now, in G4's pull request, because it is unmeasured.
6. **What the sidekick thread carries.** Default: the merged attempt's turns and tool results, with the brief closed by a stub. Alternative A: a runtime-built digest only (paths, files changed, commands that passed), which carries less and risks less. Alternative B: build only part 1, the stable prefix, and stop there.
7. **Sidekick memory default.** Default: off behind a flag until G1 shows a benefit on two sidekick models. Alternative: on for the pair G1 measured first, as soon as that pair shows a benefit.
8. **Query tasks and the thread.** Default: a query reads the thread and never adds to it. Alternative: a delivered query adds a segment too, so exploration is remembered.
9. **Where the tier lives.** Default: `sidekick_tier` on the model's price row. Alternative: a new small model table in `fusor-provider`, separate from prices, which also gives the display names and aliases one home later.
10. **The tier's shipping rule.** Default: no `strong` text ships until two sidekick models respond differently in G1. Alternative: ship the `strong` pushback block for one model once it helps that model alone.
11. **Parallel limit.** Default: build B1 with a default of 1 and an opt-in of 2. Alternative: do not build B1 until G2 is on by default.
12. **Lead effort table.** Default: ship the mechanism with today's efforts and test "review one level lower" in G1. Alternative: ship the lower review effort at once at the Standard level.
13. **Facts across sessions.** Default: record rows at once, show notes only after G1 compares them. Alternative: within-session notes only, and no file, until the memory system is designed.
14. **A typed reject reason.** Default: add the optional closed-list `reason` to `TaskReview reject`. Alternative: leave the tool alone and let notes say only "rejected", never why.
15. **The lead-alone line.** Default: a range for the measured pair only, with no arithmetic line. Alternative: also show "the sidekick's tokens at the lead's prices", labelled as arithmetic and not an estimate.
16. **Journal readability by older builds.** Default: accept that a session that used a new feature cannot be resumed by an older build, as today. Alternative: first add a catch-all journal variant, so that older builds from then on skip records they do not know.

## Not settled by reading the code

- Whether a provider keeps its cached conversation when the effort changes between requests (B2). It needs one live run.
- Whether instruction-file paths in a sidekick's prompt name the task's checkout today (G2 part 1).
- Whether each task gets its own ports (B1).
- The exact `fusor stats` command line the eval tool should run, and whether each lead turn's log record holds its effort.
- How large a sidekick's context is after a typical step. That decides the thread's size limit, and only G1 can show it.
- `landing.rs` and the body of `queue.rs` were read at their headers and at the conflict path only.
