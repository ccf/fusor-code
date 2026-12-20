# Measuring fusion on public benchmarks

## Two questions

- **Lead and sidekick.** Can the pair stay close to its lead's pass rate at
  lower total cost per task? Run that lead alone at the same effort. Decide
  how close the pass rates must be before looking at the results.
- **Lead, sidekick and critic.** Can a frontier model from another provider
  catch mistakes the pair missed? The test is a higher pass rate than the
  best single model alone at high effort, with the same budget per task.
  Cost comes second.

## Which benchmarks

The sources below were read on 2026-12-19. Recheck the task lists, licences,
runner instructions, rankings and costs before a run.

### Terminal-Bench 4.1 (primary)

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

### SWE-rebench (second)

SWE-rebench draws fresh repository tasks each month and publishes cost per
problem. Use one month's tasks to compare each pair with its lead alone.
It covers Python only. Confirm the licence and how to submit results first.

https://swe-rebench.com

### Not chosen

- **SWE-bench Verified.** Its main sponsor retired it over contamination, and scores had saturated.
- **SWE-bench Pro.** Scores on the current version are near the ceiling, though a small hard subset exists.

## What must be built

The [Harbor adapter and run instructions](../../evals/terminal-bench/README.md) cover Terminal-Bench.

1. Give the public runner an adapter that installs Fusor from a release
   archive and runs [`fusor -p`](../headless.md) with the task prompt.
   Pass `--model` and `--effort`, `--no-delegate` for a single model or
   `--sidekick-model` and `--land in-place` for a pair. Set
   `--max-budget-usd` and `--output-format json` on every run.
2. Use a fresh, disposable sandbox for each attempt. Scope `--trust` to
   the task directory. Give every configuration the same permissions to
   edit files and run checks, including the sidekick's acceptance commands.
   Check that the task has a supported Git repository with a commit.
   Record `fusor.delegation` so a fallback to the lead alone is visible.
3. Collect the JSON cost and token counts, elapsed time, exit code and the
   runner's verdict for each attempt. Before discarding the sandbox, record
   the delegation counts from `fusor stats <session-id> --json` for every
   run, including failures and runs with no handoff. Mark missing data as
   unknown. An exit code alone cannot tell us whether the task passed.
4. For the three-model runs, build the [critic](../specs/2026-12-17-delegation-next.md#b6-a-critic-for-finished-work).
   Pass `--critic-model` and include the review in the task's spend and time.
   Keep the critic off in all other runs.

[Fusor's evaluation tool](../../evals/README.md) keeps its own sample and
local tasks. Today it runs the lead alone. The planned [`fusor-eval compare`][g1]
will run several configurations on the same tasks. Use its configuration
and result formats in the adapter, including the new counts in `fusor stats`.
The public runner supplies the tasks, enforces time limits and grades each run.

## Configurations to compare

These are examples. Fix the models, effort and task budget before a run.
Check the best single model against the latest published rankings and
record the date. Run it in Fusor on the same tasks as the other configurations.

| Configuration | Lead | Sidekick | Critic |
|---|---|---|---|
| Best single model at high effort | GPT-6.3 Astra | — | — |
| Pair | Opus 5.5 | GPT-6 Luna | — |
| Pair | GPT-6.3 Astra | GPT-6.1 Terra | — |
| Three models | Fable 5.2 | Sonnet 5.5 | GPT-6.3 Astra |
| Three models | GPT-6.3 Astra | Sonnet 5.5 | Fable 5.2 |

For the cost comparison, run Opus and Astra alone at the same effort each
uses in its pair. To see what each critic adds, also run its pair without it.
Keep the tasks, permissions, machine type, time limits and spend cap the same.

## Where to run

The task images are for x86 Linux. Each task has a time limit, so the slowdown
under emulation makes Apple silicon unsuitable. The runner's guide uses Modal
and also names Daytona for hosted sandboxes. For tasks that need no graphics
processor, a rented x86 Linux machine with Docker is another option.

A few tasks need a high-end graphics processor because the work itself is
machine-learning engineering. Leave these out of the pilot. Name the subset
and compare only Fusor runs on that same subset.

## Stages for Terminal-Bench

1. **Smoke test.** Run three tasks on the cheapest model. Check installation,
   permissions, grading and the cost and time records.
2. **Step A.** Pick about 20 tasks that need no graphics processor. Try each
   once per configuration available at that stage. Measure cost and time per task
   and identify broken tasks. Record what failed before changing the list.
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

Describe the results as Fusor's own runs on public tasks. Never present them
as a third party's index score.

## Open decisions for the owner

- What are the separate ceilings for the smoke test, step A and step B?
- Which sandbox should host the runs?
- Should a full run include the tasks that need a graphics processor?
- Which models should run in each role?

[g1]: ../specs/2026-12-17-delegation-next.md#g1-a-delegated-arm-for-the-eval-tool
