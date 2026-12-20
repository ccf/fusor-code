# Delegation next: closing the gaps and going further

**Status:** proposed, 2026-12-17. Five gaps and six extensions.

The lead-and-sidekick approach is described in Cognition's article "Introducing Fusion in Devin Desktop & CLI" (https://cognition.com/blog/local-fusion); Fusor is an independent implementation of that approach and shares no code or prompts with it.

Code references for B5, B6 and the permission reviewer are to `c3c6ca8`. The others are to `5ce10eb`.

## Two fusion patterns

Delegation and review are independent. The lead can work alone, with a sidekick, with a critic or with both. On a task with no code to write, the sidekick may just scout for the lead or have nothing to do. Both are normal.

- **Cost at near-lead quality.** Which configurations lower total cost per task while staying close to the pass rate of the lead working alone at the same effort? Count all roles, failed attempts and work the lead redoes.
- **Quality above the best single model.** Which configurations beat the pass rate of the best single model at high effort on the same task budget? Cost comes second.

In G1, **resolve rate** is the share of tasks that pass. The [benchmark plan](../plans/2026-12-19-benchmarks.md) asks both questions on each benchmark, with all four configurations.

## Rules this spec keeps

- **No borrowed numbers.** The earlier sample (`evals/results/2026-11-11-lead-only/summary.json`) covered the lead alone. Neither that sample nor another agent's results tell us whether delegation saves money.
- **No gate on evidence that cannot carry it.** Each comparison names one primary metric before it runs. A figure taken from too few delegated runs is reported as "too few to measure". A small task set can show a gross effect and nothing finer.
- **The person chooses who pays.** A trusted repository's [Fusor settings](2026-12-19-settings.md#what-runs) may name the models, including the critic in B6. Only the person can choose the account, provider endpoints and spending cap. Other new settings in this spec stay personal or take a launch flag.
- **Nothing a repository's author or a sidekick writes steers the lead or the person.** Anything the runtime tells the lead about past work is built from typed events: counts, names from closed lists and model ids.
- **`crates/fusor-policy` is frozen.** No item is designed to need a change there. Each plan must confirm that before it starts.
- **Breadth and usable features come before more security hardening.** Where a design has a safety rule, it is the smallest one that keeps an existing guarantee.
- **Nothing that claims a benefit becomes a default until G1 has measured it.**

## Summary

| Item | Today | Proposed | Depends on |
|---|---|---|---|
| G1. Delegated eval arm | The eval tool has one arm, lead alone (`crates/fusor-eval/src/main.rs:110-113`) | Arms as a binary plus flags; a check that the delegated arm really delegates inside the task images; paired runs with repeats; one primary metric per comparison; a floor for delegation figures; ceilings and a stated total spend | Nothing |
| G2. What a sidekick knows of earlier steps | Each attempt is a new session with nothing carried (`supervisor.rs:1847-2008`) | Part 1: a stable sidekick prefix. Part 2: runtime-built step notes in the task's first message. The full sidekick thread is not built under this spec; its six prerequisites are listed | Part 2: the multi-step task set |
| G3. Sidekick tier | No prompt text varies by model (`prompt.rs:27-44`) | A two-value tier in a small table of its own, selecting whole static prompt blocks. Built last, and only if a comparison shows two models respond differently and the blocks help the one marked `strong` | G1 on two sidekick models |
| G4. Three wording changes | `delegation.md` has one rule about briefs and none about takeover | Three exact texts in `delegation.md` | Nothing. G1 tests them afterwards |
| G5. Choosing and changing the pair | Planned in `docs/plans/2026-12-17-fusion-picker-step-3.md` | No new design. Three points where this spec touches that plan | That plan |
| B1. Two sidekicks at once | One sidekick slot (`supervisor.rs:323-324`, `:660`) | The lead marks a brief as independent; the runtime checks file overlap each time a task takes the slot; a limit of 2 | G1; the multi-step task set |
| B2. Lead effort by turn type | One lead effort per level (`profile.rs:57-58`) | The runtime fixes a lead turn's type when the turn starts and picks the effort from the profile | G1; one live check of the cache |
| B3. Notes from the journal | Counts exist only inside one session | A short runtime-built note on a `Delegate start` result, from this session's typed events only. No file across sessions yet | The multi-step task set to judge the note |
| B4. "Lead alone" line in the cost report | Always `null` (`stats.rs:868-869`) | The sample's own result for the measured pair, with no arithmetic on the person's session, or nothing | G1 |
| B5. A small check before the lead reads a result | A passing Edit goes to Review (`machine.rs:373-375`) | The lead can accept in the brief. Only a clean `routine` answer after gates pass can use that acceptance | G1 and the multi-step set (C8) |
| B6. A critic for finished work | The `sending code to` line names the lead and sidekick (`headless.rs:363-388`) | Offer a frontier model from another provider for an optional review. The lead decides what to fix. Test a wider review too | G1 (C9) |

## What exists today

These facts are shared by several items below.

- **The lead's prompt.** `lead.md`, then `delegation.md` when the lead tools are registered, then each instruction file. The last block carries the cache mark (`crates/fusor-agent/src/prompt.rs:25-33`, `:46-63`). No argument names a model.
- **The sidekick's prompt.** `sidekick.md`, then the plan's active steps, then the instruction files of the task's own checkout (`prompt.rs:35-44`; `crates/fusor-supervisor/src/supervisor.rs:1905-1909`). The plan text is a system block (`crates/fusor-protocol/src/plan.rs:123-133`), so the sidekick's system prompt changes whenever the plan does.
- **One attempt may be several sessions.** `run_sidekick` builds a new child session each time it runs, recorded with its task and attempt number (`supervisor.rs:1934-1949`). A crashed or malformed end reruns the same task and attempt in a new session (`supervisor.rs:1678-1679`, `:2079-2084`). So does a resume of a running task (`crates/fusor-supervisor/src/resume.rs:536-543`). An answer or a budget raise resumes the paused session in the same context. A retry starts a new session in the same `work/` directory with a note of what went wrong (`crates/fusor-supervisor/src/review.rs:4-9`). Compaction is off for sidekicks (`supervisor.rs:1927-1928`).
- **A sidekick's policy is built per task,** from the brief's own `capabilities` and the task's mode (`supervisor.rs:898-918`). Capabilities only narrow the session's grant (`crates/fusor-protocol/src/task.rs:211-212`). Two tasks in one session can have different policies.
- **Cache keys are per session.** Each session sends its own id as the request's key (`crates/fusor-agent/src/session.rs:1190`, `:1658`). One adapter sends it as `prompt_cache_key` and another ignores it (`crates/fusor-provider/src/provider.rs:35-37`; `openai/request.rs:283`). The request type has cache marks on system blocks and one mark for the conversation tail, and no other (`anthropic/request.rs:46`, `:57-58`).
- **Replay reads each request's messages from the session's own log.** It takes the first `message_count` messages and fails as corrupt when the log holds fewer (`crates/fusor-agent/src/rebuild.rs:304-316`).
- **The read-before-change rule covers two tools.** `check_fresh` guards `Write` and `Edit`, per session (`crates/fusor-tools/src/lib.rs:333-342`). `apply_patch` has no such check (`crates/fusor-tools/src/apply_patch.rs:109-131`), and sidekicks on OpenAI models, direct or through OpenRouter, get `apply_patch` in place of `Write` and `Edit` (`crates/fusor-tools/src/registry.rs:43-65`).
- **One sidekick at a time.** A semaphore of one (`supervisor.rs:323-324`, `:660`). It is taken in the task's driver, not at `Delegate start`, and again for each retry and answered task (`supervisor.rs:1663`, `hold_slot` at `:1708-1735`). Gate runs have their own semaphore of one (`supervisor.rs:325-326`).
- **Merging is serial.** The merge queue rebases each accepted result onto the integration tip, re-runs the gates on the merged tree, and sends a conflict or a failed merged-tree gate back to the lead (`crates/fusor-supervisor/src/queue.rs:1-27`, `:832-843`). The merged task's directory is deleted at `Merged` (`queue.rs:18-19`).
- **The brief.** `TaskBrief` has kind, goal, files, constraints, acceptance commands, `may_edit_tests`, capabilities, budget and hints (`task.rs:199-217`). An edit brief needs an acceptance command (`crates/fusor-supervisor/src/admit.rs:83-88`). In an unattended run an acceptance command that no allow rule covers is refused outright (`admit.rs:178-183`).
- **Gates** run "in a fresh checkout outside every task directory" and are judged against the same commands at a baseline commit (`crates/fusor-supervisor/src/gates.rs:1-2`).
- **Profiles.** One built-in profile per exact pair, else `generic` (`crates/fusor-supervisor/src/profile.rs:22-27`, `:179-185`). A level sets one lead effort, one sidekick effort, four limits and the routing rules (`profile.rs:53-74`). The schema is closed and has no prompt field (`profile.rs:30-31`). A repository's own Fusor settings file may set `profile.level` today (`settings.rs:74`; `docs/specs/2026-12-15-live-model-pairing.md:253`), and the trust question names it.
- **The journal.** One record per line, written before its effect (`crates/fusor-protocol/src/journal.rs:1-4`). `TaskMoved` carries the event name and attempt (`journal.rs:298-308`). `RouterOverride` records a start against the router's advice (`journal.rs:500-507`). The entry type has no catch-all variant (`journal.rs:266-269`), so an older build cannot read a journal that holds a newer variant.
- **The cost report.** `fusor stats` gives cost by model, sidekick spend, wasted spend, the share of plan steps delegated and router overrides (`crates/fusor-code/src/stats.rs:139-152`, `:582-612`, `:861-864`). It classifies a cache miss only when a request read nothing from the cache, and only against an earlier turn in the same log (`stats.rs:266-268`). A child session's first request is never classified.
- **The eval tool.** It runs `fusor --print=… --land in-place --trust --output-format json --model … --effort … --max-budget-usd …`, plus `--no-delegate` (`crates/fusor-eval/src/runner.rs:446-469`). It passes one provider key (`runner.rs:46`). It makes a new Fusor home for each task (`runner.rs:143-161`), so nothing stored there carries from one task to the next. The result row already has empty `takeover_rate` and `delegation_share` fields (`crates/fusor-eval/src/results.rs:43-45`).
- **No reviewer is wired.** `reviewer: None` (`crates/fusor-code/src/headless.rs:873`), so a sidekick's permission ask goes to the session's approver (`crates/fusor-supervisor/src/approvals.rs:191-194`).

---

## G1. A delegated arm for the eval tool

### Today

The `Arm` enum has one value, `LeadOnly` (`main.rs:110-113`), and the runner adds `--no-delegate` for it (`runner.rs:464`, `:902`). The runner passes no sidekick model and no level. It reads cost and turns from the result (`runner.rs:635-645`, in `record_result`, `:633-673`), and recovers spend from the session logs of the lead and its sidekicks when the result is missing (`runner.rs:561-575`). The summary has counts, resolve rate, total and mean cost and median wall time (`results.rs:100-138`). Two things state unmeasured figures as fact: the lead's prompt says a hand-off "costs about six turns of yours" (`crates/fusor-agent/prompts/delegation.md:7`), which comes from the architecture spec's cost model, and the cost report's `lead_only_range_usd` is always `null` (`stats.rs:868-869`).

### Design

**An arm is a binary plus flags.** The prompts are compiled into the binary (`prompt.rs:10-16`). So a prompt variant is a different build, and the eval tool needs no switch inside Fusor to compare prompts. An arms file lists the arms of one comparison and its primary metric:

```json
{"primary_metric": "cost_usd",
 "arms": [
  {"name": "lead-only", "fusor_bin": "bin/a/fusor", "container_fusor_bin": "bin/a/fusor-linux",
   "delegate": false, "model": "claude-opus-5-5", "effort": "medium"},
  {"name": "delegated", "fusor_bin": "bin/a/fusor", "container_fusor_bin": "bin/a/fusor-linux",
   "delegate": true, "model": "claude-opus-5-5", "sidekick_model": "claude-haiku-5-5", "level": "standard"}
]}
```

`fusor-eval run --arm lead-only` keeps working as it does now. A new subcommand, `fusor-eval compare --arms arms.json --tasks … --repeats N --out DIR`, runs every arm. It refuses an arms file with no `primary_metric`.

**How each arm is launched.** Pass `--no-delegate` without a sidekick. With one, omit that flag and pass `--sidekick-model` and `--level`.

- **Landing mode.** Pass `--land in-place` only with a sidekick. In a `-p` run merged work stays on the integration branch until the end of the run and then lands (`delegation.md:28`). The task's diff against the starting commit is still the prediction. A run that ends with a held landing or failed final gates has `needs_you: true` (`results.rs:53-56`). Its diff is what reached the tree, which may be nothing. That counts as unresolved. It is the product's real behaviour and is not corrected for.
- **Permission profile:** the same file for every arm (`evals/README.md:214-216`). The run is unattended and no reviewer is wired, so the profile alone answers a sidekick's ask, and the profile alone decides whether a brief's acceptance command is admitted. See "The image check" below.
- **Lead effort.** When an arm names `level`, the eval tool passes `--level` and no `--effort`, so the profile sets both efforts. When the same lead runs without a sidekick, match its effort by name, with or without a critic. C9 also runs the best single model alone at high effort.
- **Critic.** With B6, pass `--critic-model` for each arm. It works with `--no-delegate` for the lead and critic. Use `none` in every arm without a critic so a saved choice cannot add one.
- **Keys:** for each arm the runner passes the provider keys of the models that arm names, and no others. Today that is one hard-coded key (`runner.rs:46`).
- **A fixed draw for the review sample.** The supervisor draws a 10% sample of results for a full review packet from a seed that is random per process (`headless.rs:865`). The eval tool sets it with a hidden launch flag, `--review-sample-seed`, accepted only with `--print`. It is never read from a settings file or from a settings file's `env` block.

**The image check.** This gates the sample comparisons of delegation. For C9 it only diagnoses problems. The delegated arm may never delegate inside the task images, for two reasons read from the code.

- The profile allows `pytest *`, `python *`, `python3 *` and `tox *` (`evals/profiles/permissions.json`). The earlier sample saw denials for the image's own interpreter and `pytest` by full path (`evals/results/2026-11-11-lead-only/tally.json`). An acceptance command written with that path is refused at admission. The lead then does the step itself, and the arm measures lead alone plus the delegation prompt.
- Gates run in a fresh checkout. The images install each package for the image's own tree. A repository with compiled parts may not import from a fresh checkout. This is inferred and was not run.

For comparisons that depend on a working hand-off, run this check first.

1. One task from each of the sample's 12 repositories runs in the delegated arm.
2. A repository passes when its run shows an edit brief admitted, its gates run, and its result merged and landed.
3. Tasks from a repository that fails are left out of both arms. The list of kept tasks is fixed before the paired run and written to `arms.json`.
4. If fewer than 15 tasks remain, no paired run is made on this sample. Delegation is then judged on the multi-step set alone, and nothing is said about the sample.

The check has its own ceiling of $40.

**What is recorded per task.** The row keeps every field it has today and gains these. Keep usage and cost by model and role even when there was no hand-off. Fields specific to delegation are `null` in an arm with delegation off.

| Field | Source |
|---|---|
| `sidekick_model`, `level`, `profile` | The arm, and the result's `fusor.profile` |
| `cost_by_model` | The result's `fusor.cost_by_model` (`crates/fusor-code/src/output.rs:345-352`) |
| `sidekick_usd`, `wasted_spend_usd`, `delegation_share`, `router_overrides` | `fusor stats` for the task's session |
| `by_role` (turns, input, cached and output tokens, and cost for the lead, sidekick and any critic) | The lead's log and each child log |
| `tasks`: started, by kind | `TaskClaimed` records |
| `briefs_refused`, by reason | `Delegate start` calls that admission refused, from the lead's log. `Refusal` is one string today (`admit.rs:22`); it gains a kind from a closed list so the count needs no text matching |
| `delegation_attempted`: true when at least one sidekick task was started | `TaskClaimed` records |
| `delegation_delivered`: true when at least one sidekick task merged or was delivered | `TaskMoved` records |
| `attempts`, `gate_failures`, `rejections`, `rebriefs`, `splits`, `blocked_reports`, `takeovers`, `takeovers_abandoned`, `give_ups`, `merge_conflicts`, `landings_held` | `TaskMoved` event names and the landing records |
| `handoff_lead_turns` and `handoff_lead_usd` | Lead turns that call `Delegate`, `TaskReview`, `ReadDiff` or `Landing`, or that the runtime resumed with a task event, divided by tasks started |
| `lead_rereads` | Lead `Read`, `Grep` and `ReadDiff` calls, after a merge, on paths that merge changed |
| `lead_tokens_before_first_brief` | The lead's log |
| `denied_tool_calls`, by role | The session logs, as `evals/tally.py` counts them today |
| `agent_wall_clock_s`, `sidekick_wall_clock_s` | The row's existing wall time; the step clocks' `elapsed` on `TaskMoved` (`journal.rs:303-306`) |

The summary gains `runs_that_attempted_delegation`, `runs_that_delivered` and the same two counts by task.

Every count in the table is kept for every run, whatever became of its tasks. A run whose sidekick attempts all failed keeps its wasted spend, rejections, takeovers and give-ups.

The counts come from one place. `fusor stats` gains a `delegation` object with the counts above, built from the journal next to `delegation_share` (`stats.rs:582-612`). The eval tool runs the arm's own `fusor stats` on the task's saved Fusor home (`evals/README.md:58-59`) and copies the object. A person gets the same counts for their own sessions. The exact command and its JSON flag were not read for this spec; the plan confirms them.

**One task set for both arms.** Every paired figure is taken over the same tasks in both arms. The primary metric of a comparison is taken over every kept task. A run with no hand-off counts with a zero for a figure such as wasted spend. No task is dropped from one arm, or from both, because of how its run ended.

**The floor.** Apply the floor to the hand-off cost, the lead-alone ratio and the counts that describe hand-offs. It does not apply to critic calls or total usage and cost by role. Compute each delegation figure over the tasks where delegation was attempted, in both arms, and never only over those where it delivered. A failed run stays in. Report the figure only when delegation was attempted on at least 10 tasks, in at least two of each one's three repeats. Below that the summary prints "too few to measure" in its place. Still compare cost and resolve rate over every kept task. Describe arms by the roles enabled, even if a role went unused.

**Pairing.** Every arm runs the same manifest in the same order: the kept tasks of `evals/sample/tasks.jsonl`, the 30 tasks drawn with seed `20261111` (`evals/README.md:156-158`). For each task the arms run one after another, in an order shuffled by a seed the run records, so a slow hour at a provider falls on both arms. Every arm uses the same host, the same permission profile and the same task budget. The lead-only arm is always run again in the same comparison. The 2026-11-11 figures are never the baseline, because the binary and the hash format have changed since (`evals/README.md:227-228`).

**Repeats.** A model's output is not fixed by a seed, so one run per arm cannot separate a prompt's effect from chance. The default is 3 repeats per arm. The unit of analysis is the task: each task's value in an arm is its mean over the repeats.

**What a comparison can and cannot show.**

- One task is 3.3 points of resolve rate on 30 tasks. A difference of one or two tasks between arms is not a finding.
- A few long tasks can drive total cost. The comparison reports the per-task paired difference of its primary metric, its median, and a seeded bootstrap 90% interval over tasks.
- A comparison supports a claim only for its primary metric, and only when that interval excludes zero and the sign is the same in every repeat taken by itself. Otherwise the summary says "no difference shown". Higher is better for C2's cached share and C9's resolve rate. Lower is better for the rest. A feature becomes a default only on a difference in the better direction. One in the worse direction is reported as a loss. Every other figure is descriptive and supports no claim.
- With several comparisons, chance alone can make a difference look real. A default is never changed on a comparison that was run once.
- Resolve rate is reported for each repeat by itself, as four counts: resolved in both arms, in neither, in the first only, in the second only. Repeat k of one arm is paired with repeat k of the other. Each task's share of resolved repeats in each arm is listed beside them. No single table merges the repeats.
- The tasks are single bug fixes in Python repositories. They say little about long sessions, other languages or a person's own work.

**The comparisons, each with its one primary metric.** The metric is fixed here, before any run.

| | Arms | Task set | Primary metric | Ceiling |
|---|---|---|---|---|
| C1 | Lead alone; delegated with the prompt text from before G4; delegated with G4. All three on one code base | The kept sample tasks | Lead alone against delegated with G4: cost per task. The two delegated arms: wasted spend per task. Both over every kept task | $225 |
| C2 | Before and after G2 part 1 | Multi-step | Cached share of the input tokens of each attempt's first request, after a session's first task | $100 |
| C3 | Journal notes off and on (B3) | Multi-step | Wasted spend per task | $100 |
| C4 | Step notes off and on (G2 part 2) | Multi-step | Sidekick cost per started task after a session's first, failed attempts included | $100 |
| C5 | Lead effort table off and on (B2) | Multi-step | Lead cost per task | $100 |
| C6 | One sidekick and two (B1) | Multi-step | Agent wall time per task | $100 |
| C7 | Two sidekick models, each with and without the `strong` blocks (G3) | The kept sample tasks if the floor was met in C1, else multi-step | The difference between the two models' paired differences in cost per task. The `strong` model's own paired difference is the second, fixed check | $300 |
| C8 | Same pair with B5 off and on | Multi-step | Lead model turns per eval task | Set before the run |
| C9 | Best single model alone at high effort, lead alone, lead and sidekick, lead and critic, all three with a critic on the same or another provider, wider review on the other provider (B6) | All sample tasks | Resolve rate at the same task budget | Set before the run |

**Total eval spend.** The image check and C1 to C7 come to $1,065 at their ceilings. C8 and C9 are outside that sum. Each needs its own ceiling before it can run. What a delegated or multi-step task costs is unknown. Worst case without ceilings, at a $10 task budget, C1 alone is 270 runs and $2,700, which is why `compare` requires a ceiling. Each comparison is a separate decision for the owner.

**The multi-step task set.** The sample's tasks are one step each. The prompt keeps short steps on the lead, so many runs will have no hand-off. G2 part 2, B1, B2, B3 and B5 need tasks of several steps.

- 12 local tasks (`evals/README.md:100-119`) of 3 to 5 steps each, in one repository whose licence allows it.
- It is committed, with its hash recorded, before any feature it judges is built. A task set written after a feature would be fitted to it.
- It is written by this project, by people who know the designs. That is a selection bias the commit order reduces and does not remove.
- 12 tasks show gross effects only. A gross effect is: the primary metric's interval excludes zero, the sign is the same in every repeat, and at least 9 of the 12 tasks move that way. A feature becomes a default only on a gross effect in the better direction, with no gross loss in resolved tasks. A gross effect in the worse direction is reported as a loss. Anything less stays opt-in and is not called harmful or helpful.

**Comparing prompt variants.** Both variants are built from the same code, the code that has the eval arm, the seed flag and the new counts. They differ in the prompt files alone. The variant under test is a commit. Its baseline is a second commit made from it whose only change is the prompt files, and the test that pins their bytes, restored to the earlier text. An older binary is never an arm: it could not take the seed flag or produce the counts. `fusor --version` gains a hash of the compiled prompt files. `arms.json` records both commits, both prompt hashes and the list of files that differ between them.

Build both binaries of each variant from its commit: the host binary and the container binary. An arm names both, and the task images run `container_fusor_bin` (`runner.rs:859`). Before the first task, the runner asks both binaries of each arm for their commit and prompt hash, as it asks one for its commit today (`fusor --version`, `runner.rs:490-496`), and stops if they differ, or if two arms that should differ report the same prompt hash. Each row records `fusor_git_sha` (`results.rs:38`). A variant is compared with the arm it changes, never with a run from another day.

**What is written to `evals/results`.** One directory per comparison, `evals/results/YYYY-MM-DD-<name>/`:

- `arms.json`, with the primary metric, each binary's version, commit and prompt hash, the kept task list and the manifest's hash, the seeds, the repeat count and the host architecture;
- `<arm>/results.jsonl` and `<arm>/summary.json`, one row per task and repeat;
- `compare.json`: for each pair of arms, the primary metric's paired difference with its interval, the four resolve counts per repeat, cost per resolved task, and the delegation counts or "too few to measure";
- `calibration.json`: the two figures described below, or `null` for each one under the floor.

Logs are not committed. They hold code from the task repositories.

**Cost ceiling and dry run.**

- `--task-budget-usd` stays, passed as `--max-budget-usd`, which covers lead, sidekicks and takeover (`main.rs:59-61`, `crates/fusor-supervisor/src/limits.rs:35-37`). B6 must charge the critic to that same budget.
- `--run-budget-usd` is new and required for `compare`. Before each task the runner adds the known spend so far to one task budget. If the sum is over the ceiling it stops, writes what it has, and exits as an interrupted run does. A row with an unknown cost counts as a full task budget.
- `--dry-run` makes no model call. It prints the number of task runs, the command line of each arm, the keys it would pass to each arm, the images it needs, and the worst-case spend (runs times the task budget).
- `--limit 3` remains the small paid check. The first three tasks are one from each difficulty band (`evals/README.md:167-168`).

**Calibrating the two figures.** Both are delegation figures, so both obey the floor.

- **Hand-off cost.** `calibration.json` gives the median and the 10th to 90th percentile range of `handoff_lead_turns` across runs that attempted delegation, failed ones included. The range is narrow when its 90th percentile is no more than twice its 10th. The line in `delegation.md` is then rewritten: with the measured median if the range is narrow, or with no figure ("a short step is cheaper done yourself") if it is wide or under the floor. Until then the line stays as it is and this spec records that it is modelled.
- **Lead-alone ratio.** For each task where delegation was attempted, whether or not it delivered, the ratio of the lead-only arm's cost to the delegated arm's cost. `calibration.json` gives the median ratio and its bootstrap 90% interval, with the pair, level, commit, prompt hash, date, task set and the count of those tasks. B4 says what the cost report may do with it.

**Wording rules for any claim made from results.**

1. Name each role and its model and effort, the level if used, the Fusor commit, the date, the task set, the task count and the repeat count. When the image check left repositories out, say how many tasks were kept and why the rest were excluded.
2. Give the figure with its interval. Never write "up to".
3. Say "on this sample" in the same sentence. Never extend a result to other pairs, other task sets or a person's own sessions.
4. Give cost and resolve rate together, never one without the other.
5. Say that costs are computed from the bundled price table and were not checked against a provider's bill, until someone has checked them (`docs/specs/2026-11-11-m0-sample-results.md`, open item).
6. A README or release note may quote only a primary metric that a committed `compare.json` shows.

### What a person sees

`fusor-eval compare --dry-run` prints the plan and the worst case. A run prints one line per finished task run and the spend so far against the ceiling. `fusor stats` shows the new counts under the existing delegation lines.

### On disk and compatibility

New optional fields on the result row. `evals/tally.py` reads `results.jsonl` and `summary.json` from the run's directory (`evals/tally.py:85-90`); the new layout puts them one level down, so it gains an argument for the arm's directory. `fusor stats` JSON gains one object. No journal change.

### Failure modes

- A task's checkouts may not fit in a container: a task needs 5 GiB free to start (`limits.rs:58-59`, `:96`). The image check finds this before the paired run.
- A provider outage halfway makes arms unequal. The interleaved order limits it; a repeat is marked invalid, in every arm at once, only when more than a fifth of its rows carry an error class that names a provider outage. Any other error is a failed run: it stays in, as unresolved and at its cost. `compare.json` gives the error rows per arm and class, so an arm that fails more often cannot hide it. The plan confirms the classes.
- The delegated arm may hold a landing where the lead-only arm would have written the file. That shows as a lower resolve rate and is reported, not hidden.
- Only one provider path has run against a live key (`README.md:233`). The first paired run uses a sidekick on that path.
- **The lead's side is measured and not changed.** The article also describes a lead that manages too closely and redoes work. This spec adds no mechanism for it. `lead_rereads` and `lead_tokens_before_first_brief` record it, so a later variant has something to be judged by.

### Tests

Unit tests for the arms file (and its refusal without a primary metric), the argv of each arm, the key list per arm, the commit check of both binaries, the run ceiling (with a scripted cost per task), the dry run (no process started), the paired statistics and the floor on fixed rows, and the counts in `fusor stats` on a scripted journal. One ignored test runs the three-task check live.

### Cost and dependencies

About 3,900 lines in three pull requests, tests and the usual overrun included: counts in `fusor stats` and the refusal kind (1,100); arms, launch, keys, the seed flag, ceiling and dry run (1,400); pairing, statistics, the floor, the results layout and `tally.py` (1,400). The image check is a run plus a profile change of about 100 lines. The multi-step task set is about 1,200 lines of manifests and fixture code in one pull request. Depends on nothing. See proposals 1 to 6.

---

## G2. What a sidekick knows of earlier steps

### Today

Every run of `run_sidekick` builds its system prompt, its policy, its tool list and a new child session from nothing (`supervisor.rs:1847-2008`). Nothing a sidekick read in one task is known to the next. The sidekick's system prompt holds the plan and the checkout's instruction files, so it is rarely the same bytes for two tasks. The conversation tail is marked for caching on every request (`anthropic/request.rs:46`, `:58`), so turns inside one session do hit the cache.

The article describes each agent as having a persistent context. This is the largest structural difference between the article and Fusor.

### What the review changed

The first text of this spec proposed a sidekick thread: the conversation of each merged step, placed in front of every later attempt. The review showed that design could not work as written, in six ways. Each is listed under "The thread, later" with what it would cost to put right. Together they are more work than every other item in this spec, and nothing measured says a thread would pay for it.

So this spec builds two smaller things. Part 1, the stable prefix, is the only piece of the first design that survives intact, and it needed one addition. Part 2 is new: runtime-built step notes. It carries far less than a thread and avoids all six problems. The thread is a later step, to be designed only if part 2 shows a gross effect.

### Part 1: a stable sidekick prefix

This part carries no memory. It makes the first request of every task in a session start with the same bytes.

- The plan's active steps move out of the system prompt into the task's first user message, ahead of the brief. `sidekick.md:21` changes from "The plan so far follows this text" to "The plan so far comes before your brief".
- The instruction files are shown with paths relative to the project root, so a path does not name one task's checkout. Whether today's paths name the checkout was not confirmed; `instruction_text` prints the path it is given (`prompt.rs:66-72`) and the sidekick's project root is the task's `work/` (`supervisor.rs:1905-1907`).
- The system prompt is then `sidekick.md` plus instruction files. It is the same bytes for every task whose base commit has the same instruction files.
- **One cache key for a session's sidekicks.** Every sidekick session of one lead session and one sidekick model sends the same key, built from the lead session's id and the model id, in place of its own id. Without this, each new session presents a new key to the adapter that sends one. A model change gives a new key.

**What it is worth.** Little, by the only figure there is. The architecture spec's cost model puts the gain from a cached sidekick prefix at "about a cent per attempt" on one model (`docs/specs/2026-11-12-fusion-architecture.md:243`). That is modelled, not measured. Part 1 is built because part 2 and B1 want a stable prefix under them, and because it is small. C2 measures it. It claims no benefit. It ships on unless C2 shows a gross loss by the multi-step set's rule.

**Tests.** The system prompt of two tasks in one session is byte-identical. The first message holds the plan and then the brief. Two sidekick sessions of one lead session send the same key, and a model change sends another. For the adapter that has cache marks, the pinned request bytes still mark the system block.

**Cost.** About 900 lines, one pull request. It edits `run_sidekick`, which parts 3c to 3e of the picker plan also rewrite (that plan's line 105). Part 1 lands after 3e. See proposal 20.

### Part 2: step notes

**What it is.** A short block the runtime writes into a task's first user message, after the plan and before the brief. It lists the edit steps of this session that have merged. For each one:

- the step's id;
- the files its merged change touched, from the merge's own diff, relative to the project root;
- up to 20 paths the sidekick read, from the `Read` calls in the sessions of the attempt that merged, relative to the project root;
- the brief's acceptance commands that passed their gates.

No model writes any of it. It holds no file content, no report, no reasoning, no tool result and no absolute path. A path is shown only if it matches `[A-Za-z0-9._/-]` and is at most 120 characters.

**Why this avoids the six problems.**

- **Capabilities.** An entry's read paths are shown to an attempt only when its brief's `capabilities` and mode equal those of the task that produced the entry. `Capabilities` already compares by value (`task.rs:237`). Otherwise the entry shows the changed files only, which are in the merged tree the new task starts from. A task that was given a grant for itself alone contributes changed files only. Nothing needs the policy crate.
- **Cache.** The notes are part of the first message, not of the prefix. Part 1's prefix is untouched, and no new cache mark is needed.
- **Sessions, reruns and replay.** The notes are an ordinary part of the first message in the child's own log, so replay reads them as it reads any message. A rerun or a resumed attempt builds its notes again from the journal. They may then list one more merged step, which is true.
- **Old checkouts.** The notes hold project-relative paths only, so no path names a deleted task directory and no stored pointer appears.
- **The read rule.** The notes say a file was read or changed, never what it held. The sidekick must still read a file to know it, with either edit tool.
- **Merges that should not count.** A step merged by `override_gate` (`queue.rs:4-5`) is listed with "merged with a gate overridden" and no commands. A step whose landing the person reverted (`LandingReverted`, `journal.rs:414`), or that the lead retracted, is left out.

**Bounds.** The newest 10 steps, and at most 8,000 characters. Older steps are dropped whole.

**Queries, retries and failures.** A query attempt gets the notes and adds nothing to them. A retry gets the same notes as a first attempt, and the same retry note as today. A task that was rejected and not retried, taken over, cancelled, parked, abandoned or given up never merges as the sidekick's work and never appears.

**Default.** Off. `--sidekick-memory notes` and the user-only setting `sidekick.memory` turn it on. It becomes a default only if C4 shows a gross effect on the multi-step set, committed before part 2 is built.

**What a person sees.** `/status` gains one line: `sidekick notes: 3 steps`, or `off`.

**On disk and compatibility.** No journal record and no log field: the notes are built from records that exist. The setting is a new user-only key.

**Failure modes.**

- **The notes do not help.** They are short and hold no content. That is the price of being safe. C4 decides.
- **A stale pointer.** A listed file has changed since. The sidekick reads it afresh in its own checkout; the notes hold no content to trust.
- **The lead starts the next step before it accepts the last.** The unmerged step is not in the notes. That is the correct reading: its work is not in the new task's base either.
- **Text in a file name.** The character rule and the length limit bound what a name can say. The notes go to the sidekick, never to the lead.

**Tests.** Scripted-provider tests in `fusor-supervisor`: a second task's first message lists the first task's merged step; a rejected, taken-over, cancelled or reverted step is absent; an overridden gate is marked; narrower capabilities hide read paths; a path that fails the character rule is absent; the bounds hold; a rerun rebuilds the notes; replay of the child log succeeds.

**Cost.** About 1,300 lines, one or two pull requests.

### The thread, later

Not built under this spec. A design for it must first settle each of these. All six were found by reading the code.

| Problem | What a correct design needs |
|---|---|
| Policies differ between tasks. A later task may deny what an earlier one read | Seed an attempt only when its capabilities are no narrower than those of every task in the thread; otherwise seed nothing. The same for a grant a person gave to one task |
| Cache keys are per session, and there is no mark inside the conversation | Part 1's shared key, plus a new "cache up to message N" field on the model request. Only the adapters that have marks can be tested for it. What the others do with a shared prefix is their provider's behaviour and is unknown |
| An attempt may be several sessions, and replay needs every message in the session's own log | Take a segment (one merged step's conversation) from the last session of the merged attempt, and only if every session of that attempt was seeded from the same thread id and position. Record the seed count in the session's start record and teach replay to read it. Give each thread an id that changes on every clear |
| Merges that should not grow it | Rules for `override_gate` merges and for reverted landings |
| A merged task's directory is deleted, and stored pointers belong to one session (`crates/fusor-tools/src/read_stored.rs:87-93`) | Rewrite every path in a segment to a project-relative one when the segment closes. Say that stored pointers in a segment are dead |
| `apply_patch` has no read-before-change check | Add the check for seeded attempts, or accept that context matching is the only guard on that tool |

Other costs a thread would bring: the cache lifetime may pass between tasks, so the whole thread is written again; a long thread reaches a model's long-prompt price threshold sooner (`crates/fusor-provider/src/pricing.rs:69-74`); text injected from a file in one task stays in front of every later task; and a provider's reasoning records can be read back only by the same model. A rough size is 5,000 lines or more, across the supervisor, the session store, replay, the request type and two adapters.

---

## G3. Sidekick tier and per-tier instructions

### Today

There is no single catalogue of models. Three places know about a model: the price row, `ModelPrice`, which also holds the context window (`pricing.rs:70-77`; `crates/fusor-provider/prices.json`); the alias table (`crates/fusor-provider/src/models.rs:13`); and the chat's display names (`crates/fusor-tui/src/models.rs:30-32`). Profiles match an exact pair and hold no prompt text (`profile.rs:30-74`). In the four shipped profiles the limits and routing are the same, and the only difference is the sidekick's effort at the Max level.

The article tunes instructions per pair. A table per pair would need a measured variant for every pair a person can choose. The smallest useful form is a tier on the sidekick alone.

### Design

**The tier.** Two values: `standard` and `strong`. Absent means `standard`.

**Where it lives.** In a small table of its own, embedded in `fusor-provider`: model id to tier. Not on the price row, for two reasons. The price entry refuses unknown fields (`pricing.rs:128-140`), so a person's price file that named a tier would make an older build refuse the whole file. And a person's price row replaces the built-in row whole (`pricing.rs:4-5`, `:317`), which would silently drop a shipped tier.

**How it is chosen,** first match wins:

1. `--sidekick-tier`, a launch flag, for the sidekick the session starts with;
2. the user-only setting `sidekick.tiers`, a map from model id to tier;
3. the embedded table;
4. `standard`.

A repository's settings cannot set it, and neither can a profile. The resolved tier is recorded in the `-p` result next to `profile`.

**Which prompt blocks vary.** Each variant is a whole static file in `crates/fusor-agent/prompts`, chosen when a prompt is built. `standard` adds no block, so today's prompts stay byte for byte, the same pattern as the delegation block (`prompt.rs:25-26`).

| Block | Where | `standard` | `strong` (proposed text) |
|---|---|---|---|
| Brief detail | Lead, a block after `delegation.md` | none | "This sidekick is a strong model. In a brief, state the outcome, the constraints and the acceptance commands, and leave the approach to the sidekick. Name functions and steps only where the design depends on them." |
| Who explores | Lead, same block | none (`delegation.md:7` keeps exploration on the lead) | "For a broad question about unfamiliar code you may send a Query brief first and plan from its checked citations. The design choice is still yours." |
| Pushback | Sidekick, a block after `sidekick.md` | none (`sidekick.md:5`: do exactly the step) | "If the brief's approach looks wrong for the code you find (it would break a caller, repeat a helper that exists, or cannot meet its acceptance commands), stop before editing and report blocked, with the reason and the alternative." |

**Profiles.** The architecture spec says profiles hold prompts. They hold none, and this design keeps it so: a profile is JSON embedded in the binary with a closed schema and there are no user profile files (`profile.rs:1-3`), so text in a profile would gain nothing over a file. See "Amends".

**A sidekick change mid-session.** The sidekick's block follows the new model at once, since each attempt builds its own prompt. The lead's block is fixed when the session starts and stays for the session's life, because changing it would rewrite the lead's whole cached history. `/status` says when the two differ: `brief guidance: standard (the sidekick is now strong)`. How the lead's system blocks could be swapped at a compaction was not read and is not designed.

**The shipping rule.** No `strong` block ships, and no model is marked `strong`, until C7 shows both of these:

1. The two sidekick models respond differently: the interval of the difference between their paired differences excludes zero.
2. The blocks help the model that would be marked `strong`. That model's own paired difference in cost per task, with the blocks against without, excludes zero in the better direction, with the same sign in every repeat and no gross loss in resolved tasks.

The first alone is not enough: both models could get worse by different amounts and still differ. A sample of 30 tasks, or a set of 12, will seldom show both. If it does not, the tier is not built. Any block that helped both models may then go into the one prompt for everyone, after its own comparison.

**The second model.** C7 needs two sidekick models. Only one provider path has run live (`README.md:233`). The default second model is `claude-sonnet-5-5`, on that path. See proposal 10.

### What a person sees

`/status` shows the tier beside the sidekick. `fusor setup` does not ask about it.

### On disk and compatibility

A new embedded table; price files are untouched. A new user-only setting. The `-p` result gains `sidekick_tier`. Sessions started before the change resume on `standard`, which is their prompt.

### Failure modes

- A `strong` sidekick reports blocked too often; the lead answers each one and decisions run out (`limits.rs:16-17`, `:77`). Measured as blocked reports the lead overrides.
- A model is marked `strong` and is not. The flag and the setting correct it for one person; a release corrects the table.

### Tests

The `standard` prompts are byte-identical to today's (extend the pinned-bytes test, `crates/fusor-code/src/launch.rs:2480`). Each tier builds the expected blocks. The order of the four sources. A repository file that sets `sidekick.tiers` is refused. A sidekick change leaves the lead's blocks alone.

### Cost and dependencies

About 1,100 lines in two pull requests: the table, its sources and the setting (600); the blocks and status (500). Depends on C7, and on the picker plan for the mid-session case. It is the last step and may never be built.

---

## G4. Three wording changes

These change only text in `crates/fusor-agent/prompts/delegation.md`. They may be built before G1. Each changes the lead's cached prefix once, on upgrade, and each needs the pinned-bytes test updated (`launch.rs:2480`). C1 compares the three together against the earlier text, built on the same code (see "Comparing prompt variants"); it cannot tell them apart.

### (a) What a brief must contain

**Today.** The one rule about a brief is line 9: an edit task needs an acceptance command. The schema has `constraints` (`task.rs:205-206`) but nothing asks for scope or for what the report must say.

**Proposed,** a new bullet after line 9:

> - Write each brief so that a reader who has not seen this conversation could do the step. Put what is out of scope in a constraint (for example "do not change the public API of X"). If you need more than the change itself, such as a choice the sidekick made or a doubt it was left with, say in a constraint what its report must tell you.

### (b) Done means accepted and merged

**Today.** Line 15 tells the lead to review from the packet and `ReadDiff`. `lead.md:25` asks for a summary when the task is done. Nothing ties "done" to a merge. A query task never merges: it ends as delivered once its citations are checked (`crates/fusor-supervisor/src/machine.rs:319`).

**Proposed,** a new bullet after line 15:

> - Do not tell the user an Edit step is done until you have accepted its result and the runtime has told you it merged. Before you accept, read the hunks of the files the brief named, using ReadDiff for any the packet left out. A Query step is done when the runtime delivers its answer. When a landing is held, say that it is waiting for the user, not that it is done.

### (c) When to take a task over

**Today.** `TaskReview` lists `take_over` (`crates/fusor-supervisor/src/tools.rs:526-530`). The limits force a takeover or a give-up after three decisions (`limits.rs:16-17`, `:77`). The prompt gives no guidance.

**Proposed,** a new bullet after (b):

> - Take a task over when a second attempt fails for the same reason, when the report shows the sidekick misread the design and did not just miss a detail, or when the fix is smaller than a new brief. Otherwise reject it with a hint that names the exact problem.

**A risk in (c).** It may raise takeovers, and three takeovers of one kind stop delegation of that kind for the rest of the session (`admit.rs:69-82`). Single-step tasks cannot show that. The multi-step set records takeovers per session and whether the stop was reached.

**Not in this item.** The fourth recommendation, "delegate early and do not redo accepted work", changes when the lead delegates and conflicts with the hand-off rule on line 7. It waits for G1 and is the first variant G1 should compare. It is judged by `lead_rereads` and `lead_tokens_before_first_brief`.

### Cost and dependencies

About 150 lines with tests, one pull request. Depends on nothing.

---

## G5. Choosing and changing the pair

`docs/plans/2026-12-17-fusion-picker-step-3.md` covers the list of pairs, changing the sidekick in a running session, the question asked before work goes somewhere new, and what happens to running tasks. This spec adds no design. Three things touch that plan:

1. **G2 part 1.** It edits `run_sidekick`, which the plan's parts 3c to 3e rewrite. Part 1 lands after 3e. The plan's D7 has an attempt read the model, the effort and the cache intent once; it then also reads the shared cache key, which changes with the model.
2. **The tier (G3).** The plan makes the sidekick's effort follow the pair and leaves the lead's code alone (its correction 12 and decision D10). G3's sidekick block follows the pair the same way. G3's lead block does not follow at all within a session.
3. **Lead effort (B2).** The plan's correction 12 pins "every shipped profile gives the lead the same effort at each level" with a test. B2's mechanism ships with no per-type values, so the test still holds. The day a profile sets a review or takeover effort, that test and D10's re-tuning must be rewritten for the plan effort.

Step notes need nothing from the plan: a restarted attempt builds its notes as any attempt does.

---

## B1. Two sidekicks at once

### Today

One sidekick runs at a time (`supervisor.rs:323-324`, `:660`). `Delegate start` returns at once, and the task's driver waits for the slot later (`supervisor.rs:1663`, `:1708-1735`). The architecture spec intends more: "Independent ones run in parallel, and steps that overlap run in sequence" (`fusion-architecture.md:343`), with parallel sidekicks listed for a later milestone (`:644`).

Much of what parallel work needs is already there:

- each task has its own checkout, policy overlay, budget share and cancel token (`supervisor.rs:1858-1900`);
- the merge queue takes one entry at a time, rebases it onto the tip, and re-runs the gates on the merged tree (`queue.rs:1-19`);
- a conflict goes back to the lead as a decision with the conflicting paths (`queue.rs:832-843`);
- a changed patch after rebase goes back to review (`queue.rs:13`);
- a grant a person gives for the whole session reaches every task (`supervisor.rs:1882-1883`);
- a rate limit releases the slot and stops the step clock (`supervisor.rs:1917-1922`).

### Design

**What "independent" means.** Two steps are independent when neither needs the other's result and they change different files. The first half is a judgement and the lead makes it. The second half is a fact and the runtime checks it.

**The brief** gains `parallel: bool`, default false: "this step does not depend on any step that is running or waiting to merge".

**Where the check runs.** Not at `Delegate start`. What is running or unmerged changes while a task waits, and the slot is taken again for each retry and each answered task. So the rules are checked each time a task takes the slot. The semaphore becomes a gate with two ways to hold it: shared or alone. A task takes it shared only if all of these hold at that moment:

1. its brief says `parallel` and names at least one file;
2. every task holding the gate holds it shared;
3. no file or directory in its brief is the same as, or contains, one in the brief of a task that holds the gate or that has reported and not yet merged;
4. fewer than `sidekicks_at_once` tasks hold the gate;
5. the session ceiling's remainder covers the unspent budgets of this task and of every task holding the gate (`limits.rs:35-37`).

Otherwise it waits and takes the gate alone, as every task does today. Waiters are served in order, and a task waiting to run alone stops later tasks from joining, so it cannot wait for ever. The check is on the briefs' `files`, which are "starting points, not a fence" (`task.rs:203-204`). So it is a filter, not a proof.

**Reporting a hold.** A tool result at start cannot say which rule will hold a task, so it does not try. The task's status row shows `waiting: overlap with t3`, `waiting: not marked parallel`, `waiting: limit` or `waiting: budget`, from a closed list, and the same word is on the event the lead gets when the task starts running.

**The limit.** A new limit, `sidekicks_at_once`, default 1. `--sidekicks 2` and the user-only setting `sidekick.atOnce` raise it. The most is 2. Gate runs stay one at a time (`supervisor.rs:325-326`).

**What else is needed.**

- **Conflicts between two results.** Unchanged. The second to merge is rebased; a conflict or a failed merged-tree gate goes back to the lead. When a parallel task reports changes outside its brief's files that overlap another unmerged task, the existing `OutsideBrief` flag (`task.rs:469`) is on its result, and its event names the other task.
- **The lead's review queue.** Results reach the lead as events in arrival order. When two arrive in one message, the inline diff limit (`limits.rs:48-49`, `:92`) is shared between them and the rest is read with `ReadDiff`. Decisions are per step, as now.
- **Approval prompts.** Asks from two sidekicks queue and are shown one at a time. Each names its task and step. While one waits, its own task's clock is stopped (`approvals.rs:5-7`); the other task keeps working until it asks too.
- **Status.** One row per running task: task, step, state and elapsed time. A sidekick's progress shows through the journal today, not live (`supervisor.rs:1999-2000`); that stays.
- **Cache.** With G2 part 1, both sessions send the same prefix under the same key.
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
- **Ports and services.** The architecture spec gives each task its own ports (`fusion-architecture.md:417`). A search of the supervisor found no code for it. Two tasks whose tests bind one port will fail each other, and the plan must settle that first.
- **Review load.** Two results at once may make the lead's review shallower. Measured by rejections after merge-gate failures.

### Tests

Supervisor tests with scripted sidekicks: two parallel briefs with separate files run together; overlap, a missing flag, an empty file list or a short ceiling makes the second wait, and its row says why; a retry is checked again when it takes the gate; a task waiting to run alone is not passed by later ones; a conflict returns to the lead; two asks queue and each is labelled. One terminal test for the two status rows.

### Cost and dependencies

About 3,300 lines in three pull requests: the brief field, the gate and its rules (1,200); budget, events and approvals (1,200); status and the flag (900). The picker plan sizes supervisor parts of this kind at 775 to 1,035 lines before overrun. Depends on G1 and the multi-step set (C6), and on the ports question.

---

## B2. Lead effort by turn type

### Today

A level has one `lead_effort` (`profile.rs:57-58`), and `--effort` or the `effortLevel` setting overrides it. The architecture spec says "Lead effort per turn type (brief, review, takeover) is a profile setting" (`fusion-architecture.md:586`). Effort is a field of every model request (`provider.rs:33`), and each adapter sends it per request: `anthropic/request.rs:61`, `openai/request.rs:223` (clamped to what the model accepts, `:86-93`) and `openrouter/request.rs:182`. So a provider already takes a different effort on each request, and nothing in Fusor's code stops it changing mid-session.

### Design

**The runtime names the turn type, once, when the turn starts.** A turn runs from one input to the lead until the lead ends it, and may hold many requests. Every request of the turn uses the turn's type.

| Type | Rule when the turn starts |
|---|---|
| `takeover` | A task is in the Takeover state |
| `review` | Otherwise: the input holds no message from the person, and at least one task waits for a `TaskReview` decision |
| `plan` | Everything else, including the turn that writes a brief |

So effort does not flip after a `ReadDiff` inside a review, and a result that arrives in the middle of a plan turn does not lower the effort of that turn. Any message from the person makes the turn `plan`.

The architecture spec's "brief" type is folded into `plan`. The runtime cannot know that the lead is about to write a brief before the request is made, and the choice to delegate is part of planning.

**The profile.** A level gains an optional `lead_effort_by_turn` with `review` and `takeover`. `lead_effort` remains the `plan` effort. An explicit `--effort` or `effortLevel` applies to every type, as it overrides the profile today. A repository may set `profile.level` today, and a level would then choose more than it does now; see proposal 19.

**The default table.** Shipped profiles set no per-type value at first, so behaviour is unchanged. The table C5 tests:

| Level | plan | review | takeover |
|---|---|---|---|
| Standard | medium | low | medium |
| Max | high | medium | high |

The reasoning to test: a review reads a packet the runtime built and chooses among fixed actions; a takeover is real coding and should not be starved.

**What changing effort does to the cache.** Fusor's own record of the cached prefix is the tools and the system blocks, and "does not depend on messages or effort" (`crates/fusor-provider/src/prefix.rs:44-45`). Whether a provider still reads the cached conversation after the effort changes between two requests is not something the repository shows. If it does not, switching effort on a long lead history costs more than it saves.

The cost report's miss count cannot answer this. It flags a miss only when a request read nothing from the cache (`stats.rs:266-268`). A provider that kept the tools and system prefix and dropped only the conversation would read something, and nothing would be flagged. So the check is its own:

- on each request where the turn type changed, compare `cache_read` with the previous request's prompt size;
- one live session per provider path, before C5, decides it. If the cached share falls on those requests, per-type effort is turned off for that provider in code, and this section is amended.

### What a person sees

`/status` shows `lead effort: medium (review: low)` when a profile sets a per-type value. The cost report is unchanged.

### On disk and compatibility

The profile field is optional and profiles are embedded, so there is nothing to migrate. Each lead turn's log record already holds its effort or gains it as an optional field; this was not read and the plan confirms it.

### Failure modes

- A low-effort review accepts bad work. Measured by merge-gate failures and by resolve counts.
- The cache is lost on each switch, as above.

### Tests

The classifier on scripted states: a review turn stays `review` across a `ReadDiff`; a result that arrives mid-turn leaves the type alone; a message from the person forces `plan`. The request's effort for each type. An explicit `--effort` wins everywhere. The cache check on scripted usage records.

### Cost and dependencies

About 900 lines, one pull request, plus a profile version bump when values ship. Depends on G1, the multi-step set and the live check.

---

## B3. Notes from the journal

### Today

The journal records what happened to every task: each move with its event name and attempt (`journal.rs:298-308`), each result with its flags (`TaskResult`, `task.rs:348-360`), gate runs and overrides, spend per step, router overrides (`journal.rs:500-507`), cancels and parks. Inside one session the supervisor counts takeovers per task kind and stops delegating a kind after three (`admit.rs:69-82`). Nothing else is learned.

### Design

**The note.** When the lead starts a task, the `Delegate start` result may carry up to three lines of fact, for example:

> In this session, 2 of the last 3 edit tasks given to this sidekick model were taken over. Both failed their gates twice.

**It is built by the runtime from typed events, never from anyone's prose.** A sentence is a fixed template. Its slots hold only:

- counts;
- names from closed lists: task kind, state, event name, flag name, gate outcome, reject reason;
- a model id.

No slot holds a path. Never in a note: a sidekick's report or notes, the lead's reject hints, a brief's goal, constraints or files, a command line, a gate log, a diff, a commit message, a file's name or content. So neither a sidekick nor the repository's author can place a word in it.

**A typed reason for a rejection.** `TaskReview` already has a free-text `reason`, used by `override_gate` (`tools.rs:541`). So `reject` gains a separate optional property, `reject_reason`, from a closed list: `wrong_approach`, `incomplete`, `out_of_scope`, `broke_tests`, `style`, `other`. The free-text `hints` stay (`tools.rs:537`) and still go only to the sidekick.

**Within a session only.** The note is built from the session's own journal. There is no file and no store. A resumed session rebuilds its counts from the journal.

**When a note is shown.** Only when at least two finished tasks in the session match the new brief's kind and the current sidekick model, and the outcome is one the lead can act on (rejections, gate failures, takeovers, conflicts). A good record produces no note.

**Where it is shown.** In the tool result, not the system prompt, so the cached prefix is untouched. It is information for the lead. The router's advice stays separate and still reads no file (`crates/fusor-supervisor/src/router.rs:1-6`).

**Default.** Off, behind the user-only setting `delegation.notes`, until C3 shows a gross effect on the multi-step set. The sample cannot judge it: its tasks are one step each and seldom finish two matching tasks.

**Across sessions: not yet.** The first text proposed a file of rows per repository. It is deferred, for three reasons. The eval tool makes a new Fusor home per task, so no comparison could ever see the file's effect. A file format written now is a migration when the memory system is designed. And a file needs answers this spec does not have: a lock for two sessions in one repository, and a check of every slot against its closed list on each read, because without an operating-system sandbox a sidekick's process could write the file. The rule a later design inherits: anything shown to a model as fact about past sessions is built by the runtime from typed records, and checked again when read.

### What a person sees

Nothing in the chat, unless they open a `Delegate` call's result. A setting turns it on.

### On disk and compatibility

`TaskReview` gains an optional property. `TaskMoved` gains an optional `reject_reason` with a serde default (`journal.rs:3-4`), so old journals parse and older builds ignore it. No new file.

### Failure modes

- **A self-fulfilling note.** The lead reads "taken over twice" and stops delegating a kind that would now work. The note counts one session and one sidekick model only. C3 compares delegation share and wasted spend with notes on and off.
- **Too coarse.** With no path, a note cannot say which part of a repository went badly. That is the cost of keeping a repository's names out of it.

### Tests

Template tests: every slot type, no note under two matching tasks, no note for good outcomes. A test that a sidekick's report text, a reject hint, a brief constraint and a file name, each holding a marker string, never appear in a note. `reject_reason` refuses a value outside the list and leaves `reason` alone.

### Cost and dependencies

About 1,100 lines, one pull request. Depends on the multi-step set to be judged.

---

## B4. A truthful "lead alone" line in the cost report

### Today

`lead_only_range_usd` is `null` in every report, with the comment "The modelled range still lacks calibration from sample runs" (`stats.rs:868-869`). The text report has no such line.

### Design

**No arithmetic on a person's session.** G1's wording rule 3 forbids extending a result to a person's own sessions. So the report never multiplies a session's cost by a sample figure, and never prints a dollar range for the session. `lead_only_range_usd` stays `null` and is documented as never set. The spread of a ratio across the sample's tasks is not an interval for one session's total, and a dollar range above the session's cost would read as a saving nobody measured.

**What it shows instead.** The sample's own result, as a ratio, from G1's `calibration.json`: the median, over tasks where delegation was attempted, of lead-alone cost divided by delegated cost, with its bootstrap 90% interval. A release embeds the calibration files chosen for it, as the price table is embedded (`pricing.rs:26`). A new field, `lead_only_sample`, holds `low`, `high` and `basis`.

**When the line appears.** All of these must hold. Otherwise the field is `null` and the text report prints nothing.

- The session delegated at least one step.
- An embedded calibration exists for exactly this lead, this sidekick and this level.
- That calibration met G1's floor: delegation was attempted on at least 10 tasks. Runs whose hand-offs all failed are in the ratio.
- The running binary's prompt hash equals the hash the calibration recorded. The hash covers every compiled prompt file and the profile's version. A version number is not enough: a prompt may change inside one minor version.
- The session used one pair throughout.

**What it may say.** Fill in the measured values in this template.

> On this sample, the lead alone cost {low} to {high} times what this pair cost. We tried delegation on {tasks} tasks with {repeats} repeats, this pair at {level} and this build's prompts. The sample does not show that either is cheaper. This says nothing about your session.

The sentence "The sample does not show that either is cheaper" is printed whenever the interval includes 1.

**What it must never say.**

- Anything in dollars, or anything about this session's cost.
- "Saved", "savings", "cheaper by", or a percentage.
- Anything for a pair, level or build that was not measured.
- Anything built from the architecture spec's cost model or from another party's published figures.
- A total across sessions.

Pricing the sidekick's tokens at the lead's rates is also not built. It is exact arithmetic, but a lead working alone would not use the same tokens, and the line would be read as a saving.

### What a person sees

One more line in `fusor stats` and `/cost` for sessions on a measured pair and build. For every other session, nothing.

### On disk and compatibility

`fusor stats` JSON gains `lead_only_sample`, `null` or an object. `lead_only_range_usd` keeps its name and stays `null`. `docs/costs.md` does not mention either field today and gains both.

### Failure modes

- The sample is unlike the person's work. The line says so, and the sample is named.
- A calibration goes stale after a prompt change. The hash rule empties the line until a new run.
- No calibration ever meets the floor. Then the line never appears, which is the truthful result.

### Tests

Each condition, taken away one at a time, gives `null`. A changed prompt file changes the hash. The sentence for an interval that includes 1. No output string contains "$", "sav" or "%".

### Cost and dependencies

About 700 lines, one pull request. Depends on a committed C1 whose delegation figures met the floor.

---

## B5. A small check before the lead reads a result

### Today

An Edit brief needs an acceptance command (`crates/fusor-supervisor/src/admit.rs:83-95`). The brief has no field for accepting the result in advance (`crates/fusor-protocol/src/task.rs:199-218`). A Query goes through citation checks to delivery. A blocked report goes to Lead decision (`machine.rs:311-319`). A passing Edit goes to Review (`machine.rs:373-375`). Even a pass can carry a flag. An acceptance command that passed on the base is one example (`gates.rs:348-351`).

The supervisor builds the review packet, journals the result and queues the report and diff for the lead (`supervisor.rs:2641-2666`, `:3187-3194`, `:3212-3232`). Report text, paths and hunks arrive in untrusted-data envelopes (`events.rs:3-9`). The lead reviews the packet, reads more with `ReadDiff` if needed and decides with `TaskReview` (`crates/fusor-agent/prompts/delegation.md:14-20`).

In Review the lead can accept a delivered result, reject it or take over (`tools.rs:477-504`, `machine.rs:364-375`). A rejection retries while attempts remain (`machine.rs:501-514`). In Lead decision the lead can answer, rebrief, split or give up (`tools.rs:526-530`, `machine.rs:321-344`, `:364-365`). Only `Accept` takes a passing Edit from Review to the merge queue (`machine.rs:373-375`).

**What one acceptance costs.** If the packet suffices, one lead model turn can read it and call `TaskReview accept`. The next model turn gets the tool result and can give the final reply. That is the sequence in the scripted test (`crates/fusor-code/tests/delegation.rs:106-129`, `crates/fusor-agent/src/session.rs:1484-1496`, `:1538-1539`). The merge can arrive with the tool result or later (`queue.rs:1725-1730`). Events can join a request the lead was making anyway or wake a waiting lead (`session.rs:1186-1197`, `:1511-1519`, `:1631-1638`, `delegation.md:14`). There is no fixed number of extra turns per acceptance.

### Design

In [The emerging computer architecture of intelligence](https://www.perplexity.ai/hub/blog/intelligence-architecture) (17 December 2026), Perplexity separates action complexity from decision complexity. Many operations can follow from one easy choice. The frontier model says one call earlier when it wants control back. In Perplexity's example it writes "Does this describe a user-facing regression?" A small model, the Decider, answers for each report. Only a yes returns control.

**The brief.** Off by default. If the person passes `--check-results`, the lead may add one question to an Edit brief at `Delegate start`. For a rename it might write `"accept_unless": "Does the report say any caller still needs the old name?"`.

This means "I accept this edit if the gates pass and the answer is clearly no." If either the flag or the question is missing, the lead reviews the result. Keep the question out of the sidekick's work instructions. Advance acceptance is the sole exception to G4(b)'s rule to read the hunks first. The lead still waits for the merge before calling the step done.

**Which results.** Check only the first attempt, after `GatesPassed` has put the task in Review. Require an active step, a complete report with no open questions and a packet built without error. If the flags could not be computed, send the result to the lead. Leave flagged and sampled results with the lead. Both call for a full packet (`packet.rs:81-88`). Never check a retry, an override, a superseded step or a patch returned by the queue. Leave other paths alone, including a failed gate that retries without waking the lead (`supervisor.rs:2720-2727`).

**One question.** Before queuing the result event, keep the task busy and make one request without tools or history. Use the same model, provider and key or plan as the sidekick that wrote the report (`supervisor.rs:1922-1926`, `:1956-1966`). Code goes nowhere new. The runtime supplies the saved question and fixes the two answers, `routine` and `lead_should_look`. The only other input is the report inside fresh `<untrusted-data>` envelopes. Nothing in it can set the question or add an answer. A yes, missing evidence or any doubt means `lead_should_look`. Only a clear no means `routine`. With `lead_should_look` the full report and packet go straight to the lead.

**One possible move.** Only the exact answer `routine` can use the lead's advance acceptance. A rule can require approval for `TaskReview` or deny it (`crates/fusor-policy/src/worker.rs:41-43`). Require the current policy to allow `TaskReview accept` outright. Otherwise send the result to the lead.

Under the state lock, check the task, attempt, active step, head and Review state again. Keep the result and flags. For a match, apply the ordinary `Accept` move once (`supervisor.rs:1119-1137`, `:1179-1183`). Clear the busy flag and leave `delivered` false. That bit means the result reached the lead (`crates/fusor-supervisor/src/task.rs:97-99`). The check cannot judge or override a gate, reject work or change the plan. If any condition fails, keep the ordinary path for the task's current state.

The queue still checks approvals, rebases and runs the gates on the merged tree (`queue.rs:8-19`). A changed patch goes back to Review. A conflict, a failed merged-tree gate or a superseded step goes to Lead decision (`machine.rs:378-381`, `:388-389`). Send the lead the full report and the current packet with any such return. The advance acceptance is spent.

### What a person sees

One line per result passed on, for example `t3: routine, queued under the brief's acceptance`. The lead gets the same line with its next input, usually the merge or a problem in the queue. The line holds only runtime values and never wakes the lead by itself. The cost report shows `result checks` as a row within sidekick spend. Plan calls show turns and tokens without a dollar figure (`crates/fusor-code/src/stats.rs:98-112`).

### On disk and compatibility

The brief field is optional. Old briefs mean review by the lead. Journal the full result and the pending check together before the call. Key the check by task, attempt and head. Record the question, model, access, answer or failure, usage, cost and what followed. Mark an `Accept` given in advance on the move itself.

Today, resume treats a `TaskResult` as delivered (`resume.rs:359-370`). Keep a pending check distinct. Only a recorded `Accept` puts this result in the queue on resume. If the check was interrupted and the task still awaits review, give the lead the full result. Restore any pending notice. Never repeat the call. `fusor stats` replays the same records. Older builds refuse unknown records (`crates/fusor-store/src/jsonl.rs:175-192`, proposal 18).

### Failure modes

- **Prompt injection.** A report can argue that it is routine. The check can believe it. Gates still run on the merged tree and the lead sees every pass. A mistake the gates miss can still land.
- **No clear answer.** A timeout, error, extra text, unknown answer, missing input or exhausted budget gives the full result to the lead. Treat an ended sign-in or plan limit the same way. Never switch from a plan to a key. Discard a late answer if the task changed or was cancelled.
- **No saving.** The check costs a call and the lead may have been awake anyway. A result passed on may be worse than one the lead read.

### Tests

Script both answers, uncertainty, a timeout, a plan stop and malformed output. Put a forged question and closing tag in a report. Check the envelopes, answer list, model and access. Exercise each exclusion, a policy ask or denial, cancellation during the call, a changed patch and a failed merged-tree gate. Check for one queue entry, one notice and no extra wake. Resume on either side of `Accept`. Replay spend without counting the check twice.

### Cost and dependencies

One call per eligible result, charged against the sidekick's step budget and the session ceiling. B5 is the smaller change. It needs no new destination. See proposal 21.

**C8.** G1 runs the same pair and level with the check off and on, without a critic. The primary metric is **lead model turns per eval task**, counted from `ModelTurn` in the lead's log (`session.rs:1496-1505`). Include failures and runs without a hand-off. Count eligible results, checks by answer and failure, results passed on, lead turns resumed by an event, `ReadDiff` calls, merge conflicts, failed merged-tree gates and reverts. Show separately how many tasks with an advance acceptance went unresolved. Report resolved tasks, check spend, total cost and wall time alongside. Keep it off by default unless the multi-step set shows a gross reduction with no gross loss in resolved tasks.

---

## B6. A critic for finished work

### Today

The `reviewer` is for a sidekick's permission asks. It is `None`, so those asks go to the session's approver (`crates/fusor-code/src/headless.rs:873`, `crates/fusor-supervisor/src/approvals.rs:177-179`, `:191-199`). The status row says `Auto reviewer: Off` when it fits (`crates/fusor-tui/src/status.rs:275-285`).

The picker changes the lead (`crates/fusor-tui/src/models.rs:1`, `commands.rs:249-267`). `--sidekick-model` names the sidekick (`headless.rs:406-409`). The `sending code to` line in `-p` groups the two roles by provider (`headless.rs:363-388`, `crates/fusor-code/src/launch.rs:1149-1156`). Chat lists the destinations in `/status` (`commands.rs:548-551`).

A sidekick's passing Edit waits for acceptance (`machine.rs:373-375`). A takeover has no second acceptance. `finish_takeover` starts its gates and a pass puts it straight in the merge queue (`takeover.rs:324-350`). A solo lead edits the working tree directly, has no delegation tools (`headless.rs:403-405`, `:725-731`) and can finish with its reply (`session.rs:1511-1519`).

### Design

In the article cited in B5, Perplexity used a critic from another provider. Its score alone cannot tell us what the critic added. C9 tests adding a critic to the lead alone and to the lead with a sidekick.

The sidekick and critic are independently optional. The lead can work alone. If both roles are enabled, the sidekick may have little to do. The critic can review the lead's own work even with `--no-delegate` or in a folder with no Git history. With no safe diff, record the skip as described below.

**Who chooses.** The critic stays off until the person turns it on. When offering a critic, prefer a frontier model from a different provider than the lead if one has a price and usable access. A different model on the same provider is also a choice. Exclude the lead even under another name or route. A change of lead that would make it its own critic leaves the critic off until the person chooses again.

Resolve `critic.model` in [settings order](2026-12-19-settings.md#precedence). A trusted repository's Fusor settings may name a critic. A local choice overrides the shared one and `--critic-model provider:model` overrides a saved choice. Use `none` to turn it off. A brief or a model cannot turn it on or choose who pays.

**Before sending code.** Show the model, the source of the choice, the destination and who pays, in chat and on standard error in `-p`. Ask before the first use of a new destination. Say what will leave, including the goal and redacted diff, and name the upstream vendor for OpenRouter. In the [picker](2026-12-19-model-picker.md#critic), compare with the current critic's destination, or the lead's if there is no critic. If the person declines, send nothing there.

At launch, use a choice the person has already approved by flag or in trusted settings without asking twice. An unattended run needs that choice in advance. Leave the critic off if the repository names a destination the person has yet to approve.

**When to review.** At most one round per task, shared across attempts, takeover, changes of critic and resume. Choosing a critic turns B5 off. Clearing the critic leaves B5 off. The lead may set `skip_critic` in a brief or call `TaskReview skip_critic` for its own work before finishing. With a critic and no sidekick, expose only that action of `TaskReview`. It applies to the current request without a task id. A marked task gets no call. Neither B5 nor B6 needs a change to `crates/fusor-policy`.

- **Sidekick.** Before handing the lead the first Edit packet in Review, ask about the diff from its base to its captured head and the brief's goal. Send the findings with the packet. Wait for the lead's decision.
- **Takeover.** If the round is still available, use the brief's goal and the diff against the task's base at the first `finish_takeover`. Return the findings while the lead can still edit. The lead fixes the work or goes on, then calls `finish_takeover` again. Run the usual capture and gates.
- **Lead's own work.** Use the person's request as the goal, even when there was no brief, the sidekick only answered a query or the lead has no sidekick. Compare the files at the start of the request with those at the proposed final reply. Include only the lead's own changes for that request. Leave out delegated edits and takeovers already covered above. Hold the reply until the lead has considered the findings. This cannot undo a write.

**One request.** The first design aimed to keep the check cheap. Give the critic only the goal and the redacted diff. Put the entire diff, paths included, inside untrusted-data envelopes. Apply the same withholding rules as for a review packet (`packet.rs:72-79`) and the same check for secrets before sending (`crates/fusor-agent/src/scanning.rs:19-20`). No history, tools or permission asks. The critic cannot write, accept, reject, change the plan or merge.

**A wider review to measure in C9.** A diff can leave out a check earlier in the same function. In a separate trial, include the surrounding function from the same snapshot in that one request, up to a fixed token limit. Omit any context that includes unrelated local edits. Say what extra code will go to the critic before the person agrees. Apply the same withholding, redaction and untrusted-data rules. More context may expose unrelated code or misleading instructions. It also takes time and tokens the lead could have used to fix the work.

**One answer.** The only field is `findings`, a list which may be empty. Each entry has exactly `path`, `line`, `severity` (`major` or `minor`) and `problem`. Require a path and line in the diff and a short description. Refuse any other shape. Give the lead the findings inside a fresh untrusted-data envelope. Even a valid finding may be wrong. The lead can fix its own work or go on. For a sidekick it can also reject with hints, take over or rebrief where the state allows it. An empty list accepts nothing.

### What a person sees

The picker's Critic column starts at `None` unless a choice is in force. Mark a new destination `new`. Show the active model and destination or `Critic: Off` in `/status`. The status row gains `Critic: On` when it fits. `Auto reviewer` stays separate. The cost report gives `critic` its own row, even if the model also did the work. Show plan usage separately, without a dollar figure.

### On disk and compatibility

Log each skip. Record each critic request in the session log before sending it. Use the person's request id for the lead's own work and the task id for a delegated edit or takeover. Keep the model, destination, access, goal, diff and any extra context as sent, then the findings or failure, usage and cost. Count the round on request, even if interrupted. On resume keep the skip for the task. Reuse the enveloped findings only for the same task and identical inputs. `fusor stats` counts the call once. Old logs have no critic. Older builds refuse logs with the new records (`jsonl.rs:175-192`, proposal 18).

### Failure modes

- **Plan limit or sign-in ended.** Name the cause to the person and the lead. Skip the critic for the rest of the run. Never fall back to a key or another provider. The lead can continue only on its own available access.
- **No safe diff.** Send nothing if the diff is empty, withheld or too large, or if the task's edits cannot be separated from the person's. Report the skipped round. A timeout, a malformed answer or a stale diff also leaves the decision with the lead. None counts as a clean review.
- **Bad advice.** Text in a diff can steer the critic. The lead checks the findings against the work. No finding can waive a gate or an approval.

### Tests

Script a finding and an empty list on each of the three paths. Check the order against acceptance, takeover gates and the lead's final reply. Test the lead's own edits with no sidekick, an idle sidekick and a query only. Check that a task without a diff records a skip. A skip, a retry after a round and a resume after a request make no call. Test a dirty tree, forged instructions in the diff and findings, an unknown field and a line outside the diff. Check the wider review's limit and redaction.

Try a trusted repository's choice, a local `none` and a flag. Check the preference with and without another provider available, the exclusion of the lead, refusal of a new destination and an unattended run with no prior approval. Check both destination displays, the picker, the status row, both plan stops and cost by role when two roles share a model.

### Cost and dependencies

One critic request at most per task, plus the lead's turn to consider it where needed. Charge metered spend once to the session ceiling, separately from any sidekick spend. Depends on G1. See proposals 22 to 24.

**C9.** Choose the best single model from the published rankings before the run. Record the ranking and date. Run every arm on the full sample. Record problems found by the image check and keep those tasks in every arm.

1. The best single model alone at high effort.
2. The lead alone.
3. The lead with a sidekick on the lead's provider.
4. The same pair with a critic on the lead's provider.
5. The same pair with a frontier critic from another provider.
6. The same three models as in arm 5 with the wider review.
7. The lead and critic from arm 5, without a sidekick.

Fix the lead's effort across arms 2 to 7. Keep the same sidekick, effort and level wherever a sidekick is enabled. Match the critic's effort and review scope in arms 5 and 7. Allow at most one round per task, include its spend in the task budget and leave B5 off in every arm.

The primary metric is **resolve rate at the same task budget** over every task, including runs with no hand-off or no critic call. The main comparison is arm 5 against arm 1, the best single model. Compare arms 6 and 7 with arm 1 too. Use the mean paired difference in each task's share of resolved repeats for the interval. Keep G1's resolve counts by repeat.

- To measure what a critic adds, compare arm 7 with 2 and arms 4, 5 and 6 with 3.
- To measure what a sidekick adds, compare arm 3 with 2 and arm 5 with 7.
- Compare arms 4 and 5 for the choice of critic and arms 5 and 6 for the extra context.

Report calls, skips by reason, findings, fixes, critic spend, total cost and cost per resolved task alongside. A higher resolve rate can still cost more per resolution. If the critic models differ, the comparison can rank those choices for this pair. It cannot isolate the provider's effect.

---

## Amends

Each line below is changed by this spec. The change takes effect when the named item merges, and that pull request edits the line.

**`docs/specs/2026-11-12-fusion-architecture.md`**

| Line | Old | New | By |
|---|---|---|---|
| 158 | "One task directory per worker; fresh context per task" | "One task directory per worker; a new conversation per task. With step notes on, its first message also lists the merged steps, written by the runtime" | G2 part 2 |
| 161 | "Prompts and thresholds per lead-sidekick pair and effort level" | "Thresholds per lead-sidekick pair and effort level. Prompt text is compiled into the binary. If a sidekick tier is built, it selects whole prompt blocks" | G3; true of the code today |
| 243 | "sidekicks get the full plan as a stable prefix, with their step appended. … Caching saves only about a cent per attempt on Luna, so cost is not the reason." | "sidekicks get the full plan in the task's first message, ahead of their brief. The system prompt no longer holds the plan, so it is the same for every task. The 'about a cent per attempt' figure is modelled and not measured." | G2 part 1 |
| 343 | "Independent ones run in parallel, and steps that overlap run in sequence." | "Steps the lead marks independent run in parallel when the runtime finds no file overlap, two at most and one by default. All others run in sequence." | B1 |
| 407 | "A retry uses the same task directory with a fresh context, the failure output, the hints and a pointer to the prior transcript." | The same, with "and, with step notes on, the same runtime-built notes as a first attempt" added | G2 part 2 |
| 586 | "Lead effort per turn type (brief, review, takeover) is a profile setting." | "Lead effort per turn type (plan, review, takeover) is a profile setting. The runtime names the type when the turn starts; writing a brief is part of plan." | B2 |

**`docs/specs/2026-12-15-live-model-pairing.md`**

| Line | Old | New | By |
|---|---|---|---|
| 166 | "The system prompt and the lead's tools do not depend on the model." | "The lead's tools do not depend on the model. The system prompt does not depend on the lead's model. If a sidekick tier is built, one block of it depends on the tier of the sidekick the session started with." | G3 |
| 215 | "Only efforts follow the pair: a new attempt takes the new profile's sidekick effort." | "Efforts follow the pair: a new attempt takes the new profile's sidekick effort. If a sidekick tier is built, a new attempt also takes the new sidekick's prompt block. The lead's block does not follow." | G3 |

**`docs/plans/2026-12-17-fusion-picker-step-3.md`**

| Line | Old | New | By |
|---|---|---|---|
| 68 (correction 12) | "A test pins the fact, and fails the day a profile gives the lead another effort." | The same, with "A review or takeover effort set under `lead_effort_by_turn` is not another lead effort for this test; the test pins the plan effort" added | B2, when values ship |
| 105 | "`run_sidekick` reads it once, in the block that marks the session live" | The same, with "The stable sidekick prefix edits the same function and lands after 3e" added | G2 part 1 |
| 143 (D7) | "An attempt reads the model, the effort and the cache intent once" | "An attempt reads the model, the effort, the cache intent and the sidekicks' shared cache key once" | G2 part 1 |

## Build order

Each step is usable without the ones after it. Sizes count code and tests and include the overrun this repository usually sees. They were checked against merged work: the last 18 merged feature pull requests ran from about 500 to 3,200 added lines, with a median near 1,650, and the picker plan sizes its supervisor parts at 775 to 1,035 lines before a 40 per cent overrun.

| Step | Item | Lines | Pull requests | Why here |
|---|---|---|---|---|
| 1 | G4, the three wording changes | 150 | 1 | The cheapest change. Built first so the prompt that ships is the one measured. C1's baseline arm is not an older binary: it is the measured code with only the prompt files restored |
| 2a | G1, the delegated arm | 3,900 | 3 | Nothing else in this spec may claim a benefit without it |
| 2b | B6, a critic for finished work | — | — | The picker's Critic column depends on B6. C9 measures it after the image check |
| 3 | The image check, then C1 | 100 | 1 | A gate: no paired run until the delegated arm is shown to delegate inside the images |
| 4 | The multi-step task set | 1,200 | 1 | Committed before any feature it judges is built |
| 5 | G2 part 1, the stable sidekick prefix | 900 | 1 | Small, carries no memory. After part 3e of the picker plan |
| 6 | B3, notes from this session's journal | 1,100 | 1 | No store, no new failure mode outside the lead's tool result |
| 7 | G2 part 2, step notes | 1,300 | 1 or 2 | The smallest true form of memory across steps |
| 8 | B2, lead effort by turn type | 900 | 1 | Needs one live check of the cache first |
| 9 | B4, the sample's lead-alone line | 700 | 1 | Only if C1's delegation figures met the floor |
| 10 | B5, a check before review | — | — | Smaller than B6. Uses the sidekick's own model and the merge queue. Off by default pending C8 |
| 11 | B1, two sidekicks | 3,300 | 3 | The most new failure modes, and the ports question is open |
| 12 | G3, the tier | 1,100 | 2 | Only if C7 shows two models respond differently and the `strong` one improves. It may never be built |

G5 is not in the table: it has its own plan, and step 5 follows its part 3e.

Excluding B5 and B6, the estimate is about 14,700 lines in 16 or 17 pull requests. Steps 1 to 9 are about 10,300 of them. Both new items follow G1. B5 stays off by default pending C8. The critic stays opt-in even after C9. The $1,065 in proposed eval ceilings covers the image check and C1 to C7 only.

Not in the total: the sidekick thread (5,000 lines or more) and a notes file across sessions.

## Out of scope

- Any change to `crates/fusor-policy`, the sandbox, or the permission model.
- The sidekick thread: a sidekick's conversation carried across tasks. "The thread, later" lists what a design must settle first.
- A file of journal facts across sessions, until the memory system is designed.
- The memory system itself.
- A dollar figure for what a person's session would have cost with the lead alone.
- A mechanism against a lead that manages too closely. G1 records two figures for it and nothing more.
- A per-request model router, or choosing a model per step.
- A table of instructions per pair, and prompt text in a profile.
- Swapping the lead's prompt blocks in a running session.
- Wiring the reviewer for sidekick asks.
- User-written profile files.
- Runs on public benchmarks beyond the sample and the multi-step set belong to the [benchmark plan](../plans/2026-12-19-benchmarks.md).
- Sidekick compaction inside an attempt.
- Background compaction of the lead's context is a separate question and is not designed here.
- Claims about measured results in the README. Any such claim needs a comparison that meets G1's wording rules.
- Choosing the pair and changing the sidekick mid-session. G5's plan covers both.

## Proposals for the owner

For open items use the stated default unless the owner chooses otherwise. Spending ceilings always need the owner's approval.

1. **First pair to measure.** Default: the lead with `claude-haiku-5-5` as sidekick, because only that provider path has run against a live key. Alternative: the default pair with `gpt-6-luna` first, which means the first live run of that path happens inside an eval.
2. **The eval permission profile.** Default: add allow rules for `cd` and for the task images' own interpreter and test runner by full path, so an acceptance command written that way is admitted, and re-run the lead-only arm under the same profile. Alternative: keep the profile as it is. Briefs with such commands are then refused, and the delegated arm mostly measures the lead alone.
3. **The image check as a gate.** For sample comparisons that depend on delegation, first try one delegated task per repository. By default, if that run cannot admit, gate and merge a task, exclude the repository from every arm. Under 15 kept tasks, skip the paired run on the sample. The alternative is to run all 30 and report `briefs_refused`. That costs less up front and risks a comparison that says nothing about delegation. C9 always uses the full sample.
4. **Repeats and spending ceilings (open).** The proposal is 3 repeats per arm, a $10 task budget and $1,065 in ceilings for the image check and C1 to C7. C8 and C9 each need a separate ceiling. The owner also sets a ceiling for each public benchmark stage before it starts.
5. **The floor for delegation figures.** Default: delegation attempted on at least 10 tasks, in two of three repeats, else "too few to measure"; a run whose hand-offs all failed counts and is never dropped. Alternative: 15, which is safer and more likely to leave the hand-off figure and the lead-alone line empty.
6. **The multi-step task set.** Default: 12 local tasks of 3 to 5 steps in one repository, committed before step 5, read for gross effects only. Alternative: no such set. Then G2 part 2, B1, B2, B3 and B5 cannot be judged and stay off or unbuilt.
7. **The hand-off figure in the lead's prompt.** Default: leave "about six turns" until G1 measures it, then replace it with the measured median or with no figure. Alternative: remove the figure now, in G4's pull request, because it is unmeasured.
8. **What is carried between tasks.** Default: runtime-built step notes (G2 part 2), and the thread only as a later design. Alternative A: part 1 alone, and no notes. Alternative B: design the thread now with its six prerequisites, at 5,000 lines or more before anything measures it.
9. **Step notes default.** Default: off behind a flag until C4 shows a gross effect. Alternative: on once built, since the notes hold only names and commands. That breaks the rule that nothing claiming a benefit ships on unmeasured.
10. **The second sidekick model for the tier comparison.** Default: `claude-sonnet-5-5`, on the path that has run live. Alternative: `gpt-6-luna`, after that path has had a live run outside an eval.
11. **Where the tier lives.** Default: a small embedded table of its own, model id to tier. Alternative: `sidekick_tier` on the price row, with two fixes: an older build refuses a person's price file that names it, and a person's row must keep the built-in tier when it does not name one.
12. **The tier's shipping rule.** Default: no `strong` text ships until C7 shows both that the two models respond differently and that the model marked `strong` improves on the primary metric with the blocks; expect that it will not, and that the tier is not built. Alternative: ship the `strong` pushback block for one model once a comparison on that model alone shows its primary metric improve.
13. **Two sidekicks.** Default: build B1 last, with a default of 1, an opt-in of 2 and no higher. Alternative: do not build B1 until a person asks for it or a comparison shows wall time is the complaint.
14. **Lead effort table.** Default: ship the mechanism with today's efforts and test "review one level lower" in C5. Alternative: ship the lower review effort at once at the Standard level, unmeasured.
15. **Journal notes.** Default: within one session only, no file, off until C3. Alternative: also record rows per repository under the Fusor home now, accepting a migration when the memory system arrives and that no eval can judge it.
16. **A typed reject reason.** Default: add the optional closed-list `reject_reason` to `TaskReview reject`. Alternative: leave the tool alone and let notes say only "rejected", never why.
17. **The lead-alone line.** Default: the sample's own ratio with its interval and basis, for the measured pair and build only. Alternative: print nothing and keep both fields `null` until a multi-step calibration exists.
18. **Journal readability by older builds.** Default: accept that a session that used a new feature cannot be resumed by an older build, as today. Alternative: first add a catch-all journal variant, so that older builds from then on skip records they do not know.
19. **`profile.level` from a repository.** A repository's settings may set the level today, and the level sets efforts, which change cost. B2 would make it set more. Default: make `profile.level` user-only in the pull request that ships B2. Alternative: leave it, and have B2's per-type efforts apply only when the level came from a flag or the user's settings.
20. **G2 part 1 against the picker plan.** Default: part 1 lands after the plan's part 3e, since both rewrite `run_sidekick`. Alternative: part 1 first, and the plan's parts 3c to 3e rebase over it.
21. **May a result reach the merge queue without a lead turn to review it (B5)?** By default keep the review turn outside C8. The alternative is to let a person enable B5 for briefs that carry advance acceptance.
22. **Name of the role for finished work (B6).** The default is `critic`. Keep `reviewer` for permission asks.
23. **Choosing a critic (decided).** Keep it off until the person turns it on. Prefer another provider when available. A trusted repository may name a critic. Ask before first use of a new destination.
24. **Critic rounds per task (B6).** Keep one round at most and none on a skip. Test whether giving the critic more context in that round helps.
25. **Priority (decided).** B6 moves to Now with G1. The picker's Critic column follows B6.
26. **Two patterns, two measures (decided).** The sidekick and critic are independently optional. On each public benchmark compare all four configurations for cost at near-lead quality and for resolve rate against the best single model at the same task budget.

## Not settled by reading the code

- Whether a provider keeps its cached conversation when the effort changes between requests (B2). It needs one live run per provider path.
- Whether a sidekick session with a shared key and an identical prefix reads another session's cache entry, on each provider (G2 part 1). C2 measures it.
- Whether gates pass in a fresh checkout inside the task images, above all for repositories with compiled parts (G1). The image check answers it.
- Whether instruction-file paths in a sidekick's prompt name the task's checkout today (G2 part 1).
- Whether each task gets its own ports (B1). A search found no code for it.
- The exact `fusor stats` command line the eval tool should run, where a refused brief's kind is best recorded, and whether each lead turn's log record holds its effort.
- How the lead's system blocks could change at a compaction (G3). Not designed.
- What a delegated or a multi-step task costs. Every ceiling here is a limit, not an estimate.
- Whether B5 saves any lead turns and whether the results passed on without review are worse. C8 measures turns. Gate failures, reverts and unresolved tasks can miss regressions.
- Whether a lead and critic, with or without a sidekick, beat the best single model at the same task budget, and whether a different critic or a wider review helps (B6). C9 compares the chosen models.
