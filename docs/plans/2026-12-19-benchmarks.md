# Measuring fusion on public benchmarks

## Before any run

Do not run either benchmark, even the smoke test, until a Fusor release
includes all four capabilities.

- [The critic][critic-roadmap] makes all four configurations available.
- [Delegation works in folders without Git history][history].
- [The sidekick can scout wherever the lead can work][scout].
- [A process can keep running across commands][background].

In an install-only trial with the real Harbor runner, the [adapter][adapter]
installed a Fusor release and Harbor recorded the agent and version. No model
was called.

On the first graded run, confirm that the [collector][collector] can read
`verifier_result.rewards.reward` in each trial's `result.json` (1 for pass,
0 for fail). Check whether Harbor grades incomplete attempts or reports an
agent error after exit 4 (paused), 5 (turn or spend limit) or 7 (work left
for a person).

## One harness, two questions

Run all four configurations on the same tasks **within each benchmark**.
The lead decides how much help to use. A missing capability is a product
gap to record and fix. Keep the configuration in the comparison.

| Configuration | Terminal-Bench 4.1 | SWE-rebench |
|---|---|---|
| Lead alone | Every stage | Every stage |
| Lead and sidekick | Every stage | Every stage |
| Lead and critic | Every stage | Every stage |
| Lead, sidekick and critic | Every stage | Every stage |

Ask both questions separately on each benchmark.

- **Cost at near-lead quality.** Which configurations lower total cost per
  attempted task while staying close to the lead's pass rate? Run each
  lead alone at the same effort. Decide how close the pass rates must be
  before looking at results.
- **Quality above the best single model.** Which configurations beat the
  best single model's pass rate at the same task budget? Choose that model
  from published rankings before the run, record the source and date, and
  run it alone at high effort in the same harness. Cost comes second.

To measure what the critic adds, compare the lead and critic with the lead
alone, and all three with the same lead and sidekick. To measure what the
sidekick adds, make the comparison with and without it at each critic setting.
Fix models, effort, permissions, machine type, time limits and spend cap
before the run. Change only the roles under comparison.

## Which benchmarks

The sources below were read on 2026-12-19. Recheck the task lists, licences,
runner instructions, rankings and costs before a run.

### Terminal-Bench 4.1

Terminal-Bench 4.1 is current and open under Apache-2.0. Its public runner
accepts any command-line agent given an install step and a command it can
run unattended. Use that runner to set up the tasks and grade the results.

The 66 tasks cover software work, formal proofs, science and engineering,
finance and operations, and machine learning. The best published single-model
scores are near 72 percent, leaving room to improve.

https://www.tbench.ai/run

https://github.com/harbor-framework/terminal-bench

Part of every score reflects what a model knows about a field. That breadth
suits a test of whether different models catch one another's mistakes. It
tells us less about how well Fusor itself edits code.

Terminal-Bench is one of three parts of the widely read Artificial Analysis
Coding Agent Index. The other public part is a question-answering set graded
by a judge model. The third is private.

https://artificialanalysis.ai/methodology/coding-agents-benchmarking

### SWE-rebench

SWE-rebench draws fresh repository tasks each month and publishes cost per
problem. Pin the same month's tasks for every configuration.
It covers Python only. Confirm the licence and how to submit results first.

https://swe-rebench.com

### Not chosen

- **SWE-bench Verified.** Its main sponsor retired it over contamination, and scores had saturated.
- **SWE-bench Pro.** Scores on the current version are near the ceiling, though a small hard subset exists.

## What the pair can and cannot do on these tasks today

The [lead's instructions][prompt] and [delegation tools][delegate] let the
lead use `Plan` and `Delegate start` to hand off a step of either kind.

- **Edit.** In a supported repository with history, the sidekick edits a
  [private checkout][checkout]. The [brief][admit] needs at least one
  acceptance command. Fusor checks the edit, the lead reviews it and
  accepted changes can land in the graded tree. The sidekick cannot edit
  that tree directly.
- **Query.** The sidekick can [scout for the lead][scout] in the same private
  checkout. The [files in the brief][brief] are starting points. It can
  read and search other permitted files with `Read`, `Glob` and `Grep`, read
  its own stored output with `ReadStored` and run policy-approved `Bash`
  commands such as tests. The [supervisor][tools] gives both kinds the
  [same tools][registry], including `Write` and `Edit` (or `apply_patch`
  for OpenAI) and `Report`. A query is read-only in effect. It takes no
  acceptance commands and Fusor discards any edits. Each finding in the
  [report][query] must cite a regular text file at the task's base commit
  by repository-relative path, line range and exact quote. The [citation
  check][citations] drops mismatches. Command output alone cannot support
  a finding.

Three limits matter for the comparison.

- **[No Git history][history].** [Repository discovery][repo] needs a work
  tree and a readable commit at `HEAD`. Outside a repository or before
  the first commit, [launch][launch] turns off [all delegation][startup]
  and the lead works alone. Scouting itself needs no history. Queries
  depend on it today because both the [checkout][checkout] and the
  [citation check][supervisor] use a pinned base commit.
- **[Work outside the task folder][scout].** The [worker policy][worker]
  roots the sidekick in `work/`. It inherits the lead's rules and the brief
  can narrow them. Subject to secret and ignore rules, it can read within
  its task directory and in listed toolchain and cache directories.
  Other outside paths, [write targets known only at run time][commands]
  and [interpreter scripts outside `work/`][scripts] need approval, so an
  unattended run denies them even in `bypassPermissions`. Fusor denies
  direct writes to the original repository and its `.git`, the Fusor and
  Claude config directories and other tasks. Work elsewhere in the
  container stays with the lead.
- **[Processes between commands][background].** For both roles,
  [Bash][bash] rejects `run_in_background` and [stops processes][cleanup]
  left in the command's process group even after normal exit. A server
  started with `&` cannot be counted on for a later command.

## Running the comparison

Use one harness for model selection, budgets and reporting. Each public
runner supplies its tasks, enforces time limits and grades the result.
The [Harbor adapter][adapter] covers Terminal-Bench. Connect SWE-rebench's
runner to the same comparison once its terms are confirmed.

1. Use a fresh disposable sandbox per attempt. Scope `--trust` to the task
   directory. Give all configurations the same permission profile for
   edits and checks, including acceptance commands.
2. Run the pinned build with the task prompt through [`fusor -p`](../headless.md).
   Set `--model`, `--effort`, `--max-budget-usd` and `--output-format json`.
   With a sidekick pass `--sidekick-model` and `--land in-place`. Without
   one pass `--no-delegate`. Select the [critic][critic] independently
   with `--critic-model` and count review time and spend.
   Use `--critic-model none` in the controls.
3. Collect the runner's verdict, JSON cost and token counts, elapsed time
   and exit code for every attempt, including failures. Only the grader
   decides whether the task passed. Save `fusor.delegation` and the counts
   from `fusor stats <session-id> --json` before discarding the sandbox.

[Fusor's evaluation tool](../../evals/README.md) keeps its own sample and
local tasks. [`fusor-eval compare`](../../evals/README.md#comparing-arms) runs the
lead alone and the lead with a sidekick on the same tasks. Arms with a critic and
the new counts in `fusor stats` are [still to come][g1]. Use its configuration and
result formats in the adapter.

## Where to run

Terminal-Bench task images are for x86 Linux. Each task has a time limit,
so the slowdown under emulation makes Apple silicon unsuitable. The runner's
guide uses Modal and also names Daytona for hosted sandboxes. For tasks that
need no graphics processor, a rented x86 Linux machine with Docker is another
option.

A few tasks need a high-end graphics processor because the work itself is
machine-learning engineering. Leave these out of the pilot. Name the subset
and compare only Fusor runs on that same subset.

## Stages for both benchmarks

After the [release requirements](#before-any-run) are met, use the same
tasks for all four configurations at each stage.

1. **Smoke test.** Run three tasks with low-cost models in all four
   configurations. Check installation, permissions, grading and the cost,
   time and delegation records.
2. **Step A.** Pick about 20 tasks that need no graphics processor. Try each
   once per configuration. Measure cost and time per task and identify
   broken tasks. Record what failed before changing the list.
3. **Step B.** Run every task that needs no graphics processor once per
   configuration. Keep failures in the results.
4. **Repeats.** Reserve three or five attempts per task, the norm for published
   results, for comparisons worth a public statement. Repeat the baseline too.

For a fixed budget, one attempt on many tasks compares the configurations on
more kinds of work than repeating a few tasks would. One attempt cannot show
how often the same task would pass again or whether a small lead would hold.

## Money and safety

Every run has a spend cap covering all roles. The owner sets a separate
ceiling for each stage, including repeats, before it starts. Nothing runs
without both limits. Before starting another task, reserve its full cap
against the ceiling. Count a run with unknown cost at its cap for this check.

Use dedicated provider keys inside the sandboxes with spending limits set
at the providers. Give each run only the keys it needs. Fusor checks the cap
before the next request, so the last request can take spending over it.

Vals AI reports about US$5.50 per task on Astra and US$14.50 on Fable for a
minimal agent on Terminal-Bench 4.1. Fusor's own cost on these tasks is
unmeasured.

https://www.vals.ai/benchmarks/terminal-bench-4-1

## Reporting results

Name the benchmark version, subset and exclusions. For each configuration
show tasks attempted and passed, pass rate, total cost, cost per attempted
task and elapsed time. Include failed attempts in cost and time. For repeats,
show each attempt's results and compare the same tasks across configurations.
Draw no conclusion from a difference of one or two tasks.

For **every run**, report these descriptive figures.

- Give the number of tasks handed to the sidekick, broken down into queries
  and edits. Count each [claimed task][claim] once, even if retried.
- Give the sidekick's share of all tokens ([prompt tokens][tokens] plus
  output) and its share of total spend. Include retries. Keep roles separate
  even if they use the same model.

A low or zero share is expected on some tasks, especially when there is no
code to write. The lead may need only a lookup or no help at all.

Distinguish an absent sidekick, delegation disabled at launch and an
available sidekick given no work. Record known zeros and mark missing
measurements or shares with a zero denominator as unknown. Today's
[`child_sessions` and `delegation_share`][stats] count sessions and the
share of plan steps delegated. Neither gives the breakdown by task kind.
Use the planned [G1 counts and usage by role][g1] for that report.

Attribute published figures to their sources. A run on a public task set
does not give a third party's index score.

## Open decisions for the owner

- What are the separate ceilings for the smoke test, step A and step B?
- Which sandbox should host the runs?
- Should a full run include the tasks that need a graphics processor?
- Which models should run in each role?

[g1]: ../specs/2026-12-17-delegation-next.md#g1-a-delegated-arm-for-the-eval-tool
[critic]: ../specs/2026-12-17-delegation-next.md#b6-a-critic-for-finished-work
[adapter]: ../../evals/terminal-bench/README.md
[collector]: ../../evals/terminal-bench/collect.py#L18-L30
[critic-roadmap]: ../roadmap.md#the-critic
[history]: ../roadmap.md#delegation-without-git-history
[scout]: ../roadmap.md#the-sidekick-as-a-scout
[background]: ../roadmap.md#keeping-a-process-running-across-commands
[prompt]: ../../crates/fusor-agent/prompts/delegation.md
[delegate]: ../../crates/fusor-supervisor/src/tools.rs#L313-L404
[brief]: ../../crates/fusor-protocol/src/task.rs#L186-L213
[admit]: ../../crates/fusor-supervisor/src/admit.rs#L83-L97
[checkout]: ../../crates/fusor-supervisor/src/supervisor.rs#L1795-L1825
[tools]: ../../crates/fusor-supervisor/src/supervisor.rs#L1985-L1998
[registry]: ../../crates/fusor-tools/src/registry.rs#L22-L64
[query]: ../../crates/fusor-supervisor/src/task.rs#L297-L305
[citations]: ../../crates/fusor-supervisor/src/citations.rs#L1-L9
[repo]: ../../crates/fusor-git/src/user_repo.rs#L67-L149
[launch]: ../../crates/fusor-code/src/launch.rs#L870-L905
[startup]: ../../crates/fusor-code/src/launch.rs#L1545-L1585
[supervisor]: ../../crates/fusor-supervisor/src/supervisor.rs#L2279-L2338
[worker]: ../../crates/fusor-policy/src/worker.rs#L1-L26
[commands]: ../../crates/fusor-policy/src/evaluate.rs#L4533-L4540
[scripts]: ../../crates/fusor-policy/src/evaluate.rs#L4602-L4641
[bash]: ../../crates/fusor-tools/src/bash.rs#L489-L494
[cleanup]: ../../crates/fusor-tools/src/bash.rs#L666-L695
[claim]: ../../crates/fusor-protocol/src/journal.rs#L293-L297
[tokens]: ../../crates/fusor-protocol/src/usage.rs#L151-L157
[stats]: ../../crates/fusor-code/src/stats.rs#L936-L941
