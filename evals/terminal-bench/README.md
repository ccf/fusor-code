# Run Fusor on Terminal-Bench 4.1

[Harbor](https://www.tbench.ai/run) supplies the task, sandbox, timeout and
grader. The adapter installs a pinned Fusor build and runs one
[`fusor -p`](../../docs/headless.md) per attempt. The
[benchmark plan](../../docs/plans/2026-12-19-benchmarks.md) defines the
comparisons and stages.

Use an **x86 Linux host with Docker** or an x86 Linux hosted sandbox such as
Modal or Daytona. Task images target x86 Linux. Emulation on Apple silicon
can change which attempts time out. Give each attempt a fresh disposable
sandbox. Never mount personal credentials into it.

**Wait for a release that meets the [benchmark prerequisites](../../docs/plans/2026-12-19-benchmarks.md#before-any-run)
before running even the smoke test.** Then run the same tasks in all four
configurations at each stage.

| Configuration | Status |
|---|---|
| Lead alone | Available |
| Lead and sidekick | Available |
| Lead and critic | Waiting for the critic |
| Lead, sidekick and critic | Waiting for the critic |

Today, without a commit at `HEAD`, the lead cannot delegate queries or edits.
Fusor logs the reason and continues with the lead. Check `delegation` in
`fusor-run.json`. An available sidekick may also have little or no work.

## Before spending anything

- Set a dollar cap per attempt, shared by all roles. The adapter requires
  `max_budget_usd` even for a smoke test. Fusor checks before the next
  request, so the final request can overshoot the cap.
- Have the owner set a separate ceiling for **each stage** before it starts.
  Keep a running account across configurations, failures and repeats. Reserve
  the next attempt's full cap before starting it. For a batch, reserve all
  its attempts up front. Charge unknown costs at the full cap. Reconcile
  actual spend, including overruns, before launching more work. Stop when
  the remaining ceiling cannot cover the reservation. The operator manages
  this ceiling outside Harbor. Run nothing without both limits.
- Use dedicated provider keys with provider-side spending limits. Supply
  `OPENAI_API_KEY`, `ANTHROPIC_API_KEY` or `OPENROUTER_API_KEY` through the
  runner's secret environment or the host environment. For each provider
  the adapter checks Harbor's `extra_env` first, then the host. Only keys for
  the selected roles go to the Fusor invocation. Keep values out of command
  lines (including literal `--ae` arguments), task files and logs.

## Install and select tasks

From the repository root, in Bash with `uv` installed, run

```bash
uv tool install harbor                 # for Modal use uv tool install 'harbor[modal]'
export PYTHONPATH="$PWD/evals/terminal-bench${PYTHONPATH:+:$PYTHONPATH}"
harbor run --help
```

Choose a release and replace the cap placeholder with the agreed USD amount.
The commands below share these settings. `-k 1` asks for one attempt per task.
Every `-t` filter needs the full `terminal-bench/<task>` name. A short name
gives `No tasks matched the filter(s)`.

```bash
VERSION='<X.Y.Z>'
CAP_USD='<USD-per-attempt>'
SANDBOX=docker

run_fusor_bench() {
    local task
    local -a filters=()
    for task in "${tasks[@]}"; do
        [[ "$task" == terminal-bench/?* ]] || return 1
        filters+=(-t "$task")
    done
    (( ${#filters[@]} )) || return 1
    harbor run -d terminal-bench/terminal-bench@4.1.0 -e "$SANDBOX" \
        -a fusor_agent:FusorAgent -k 1 --n-concurrent 1 --max-retries 0 \
        --ak version="$VERSION" --ak max_budget_usd="$CAP_USD" \
        "${filters[@]}" "$@"
}
```

The adapter asks Harbor for curl, tar, CA certificates, coreutils, Git
and Bash. It selects the container's x86_64 or aarch64 Linux release,
checks the matching entry in `SHA256SUMS` and installs
`/installed-agent/fusor`. For an install-only check of an unreleased build,
keep the explicit version and add `--ak local_archive=/opt/build/fusor.tar.gz`. This
trusted archive must already exist **inside** the sandbox, with a top-level
`fusor` executable. It skips the release download and checksum lookup.
The installer hashes and extracts the same private copy of the local archive.
For a release it saves the digest that passed verification.

Both paths install `/installed-agent/archive.sha256` alongside the binary.
If using `--ak skip_install=true`, keep these two files together from the
same installation. Before starting the task, the adapter reads the digest
and runs `/installed-agent/fusor --version` as the agent without provider
keys. Missing or invalid build information stops the run before it spends.

## Smoke test

Choose three CPU-only tasks. Luna and Haiku have the joint lowest base
rates in [Fusor's price table](../../crates/fusor-provider/prices.json).
Reserve three caps per configuration against the smoke ceiling before running.

```bash
tasks=('terminal-bench/<task-1>' 'terminal-bench/<task-2>' 'terminal-bench/<task-3>')
run_fusor_bench -m openai/gpt-6-luna --ak sidekick=none
run_fusor_bench -m openai/gpt-6-luna --ak sidekick=anthropic/claude-haiku-5-5
```

For the other two configurations, repeat both commands with the same
`--ak critic=provider/model`.
Check installation, edits, commands and grading. Check costs, times and
delegation against the trial logs before starting step A.

## Step A and configurations

Fix about 20 tasks without GPU requirements in `step-a.txt`, one full
`terminal-bench/<task>` per line. Record broken tasks before changing the
list. Set the new ceiling and run this high-effort baseline once on each task.

```bash
tasks=()
while IFS= read -r task || [[ -n "$task" ]]; do
    tasks+=("$task")
done < step-a.txt
run_fusor_bench -m openai/gpt-6.3-astra --ak effort=high --ak sidekick=none
```

Use the same task list, machine type, time limits and cap for each
configuration. The baseline also serves as Astra's solo control. Run each
command separately after checking the stage balance.

```bash
# Opus alone and with Luna
run_fusor_bench -m anthropic/claude-opus-5-5 --ak effort=high --ak sidekick=none
run_fusor_bench -m anthropic/claude-opus-5-5 --ak effort=high --ak sidekick=openai/gpt-6-luna

# Astra with Terra
run_fusor_bench -m openai/gpt-6.3-astra --ak effort=high --ak sidekick=openai/gpt-6.1-terra

# Controls for the critic runs
run_fusor_bench -m anthropic/claude-fable-5-2 --ak effort=high --ak sidekick=none
run_fusor_bench -m anthropic/claude-fable-5-2 --ak effort=high --ak sidekick=anthropic/claude-sonnet-5-5
run_fusor_bench -m openai/gpt-6.3-astra --ak effort=high --ak sidekick=anthropic/claude-sonnet-5-5
```

The following comparisons require the critic. If `fusor --help` lacks
`--critic-model`, the adapter stops with `this Fusor version has no critic`
before starting the task.

```bash
# Lead and critic
run_fusor_bench -m anthropic/claude-fable-5-2 --ak effort=high \
    --ak sidekick=none --ak critic=openai/gpt-6.3-astra
run_fusor_bench -m openai/gpt-6.3-astra --ak effort=high \
    --ak sidekick=none --ak critic=anthropic/claude-fable-5-2

# Lead, sidekick and critic
run_fusor_bench -m anthropic/claude-fable-5-2 --ak effort=high \
    --ak sidekick=anthropic/claude-sonnet-5-5 --ak critic=openai/gpt-6.3-astra
run_fusor_bench -m openai/gpt-6.3-astra --ak effort=high \
    --ak sidekick=anthropic/claude-sonnet-5-5 --ak critic=anthropic/claude-fable-5-2
```

For step B use all CPU-only tasks. For repeats budget three or five attempts
per task and change `-k` for every configuration, including the baseline.

## Permissions in the sandbox

Use `provider/model` for each role. Only the first slash changes to a colon,
so `openrouter/openai/gpt-6-luna` selects `openrouter:openai/gpt-6-luna`.
`--ak effort=high` sets the lead's `--effort high`. Omit it for Fusor's default.

Each attempt has a fresh `FUSOR_HOME`, Claude config directory and task
checkout directory. Update checks and the launch banner are off.
`--trust .` scopes the grant to the task and loads its repository settings.

The default is `--permission-mode bypassPermissions`. **Never use this
mode outside a disposable sandbox.** Terminal-Bench tasks can require
package installation, compilers, proof assistants and services. The lead
can run ordinary commands and edit files outside the project with the
container user's privileges. This makes the comparison closer to other
agents that have broad command access inside their task containers.

Print mode needs no extra acknowledgment for bypass. The adapter's
[deny-only profile](deny-only.json) blocks direct Git pushes and common
package and image publishing commands. Fusor also enforces deny rules,
secret and ignored paths, and built-in command restrictions. It refuses
protected writes it recognizes, explicit requests for approval and shell
commands it cannot parse. These checks cannot cover every effect of a
program or script. The container provides isolation. Bypass also leaves
the Bash tool's process cleanup in place. Don't rely on a background
service surviving the command that started it.

For a stricter comparison, add `--ak permission_mode=acceptEdits` to any
command. This selects the [shared eval profile](../profiles/permissions.json)
with its build and test allowlist. Calls that would need approval are denied.
**This is a different measurement.** Keep it separate from default runs.

### Delegation and landing

An absent sidekick or `none` sets `--no-delegate`. A pair needs Git 2.40
or newer, a supported work tree with a readable commit and a successful
initial snapshot. Partial clones, sparse checkouts and `core.autocrlf=true`
disable delegation. Start at the project root so `--trust .` matches it.
Fusor refuses to trust the home directory, its parents or `/`.
Leave at least 5 GiB free on the tasks filesystem for task admission.

The sidekick inherits the mode and rules. A task brief can add denials.
**A sidekick cannot run arbitrary commands across the container.** It
works in a private checkout. Even in bypass mode, Fusor restricts paths
outside the task, permits some toolchain reads and refuses direct edits
to the original tree. It also restricts inline interpreter commands and
write targets resolved only at runtime. No setting removes these limits.
Work that needs direct system-wide changes must stay with the lead.

Delegated edits need acceptance commands. Fusor screens them against the
lead's policy and runs admitted checks in fresh checkouts. With
`--land in-place`, merged changes reach the graded tree after final checks
pass, provided the branch still matches and the changes apply cleanly.
The lead's own edits already affect that tree.

Default pairs also pass `--approve-exec-config` so delegated build scripts
and other executable configuration can merge and land unattended. This
separate approval leaves tool-call restrictions intact. Removed tests,
overridden gates, filtered paths, submodules and secret content can still
hold a landing. Solo and stricter runs omit this approval.

## Read a job

In the trial's agent log directory, `fusor-result.json` holds the redacted
result and `fusor-stderr.txt` the redacted diagnostics. A missing result is
`null`. Any malformed stdout is kept in `fusor-stdout.txt`. Harbor receives
input, cache-read and output tokens and USD cost in total and per model.
Cache writes stay separate in the result.

`fusor-run.json` records the configuration, wall time around the Fusor
command, process exit, subtype, outcome, cost and delegation. The top-level
`git_commit` identifies the commit at Fusor launch, or is `null` without one.
Look inside `configuration` to identify the Fusor build.

| Field | Meaning |
|---|---|
| `version` | Requested version pin |
| `archive_sha256` | Full SHA-256 of the installed `.tar.gz` archive |
| `fusor_version` | Version line printed by the installed binary, including its commit when available |

The `configuration` object includes `permission_mode`, `permission_profile`
(relative to `evals/`) and `approve_exec_config`. The collector includes
these fields in both its grouping and its output.

**`cost_usd` is the cost of one attempt.** It includes `sidekick_usd`.
`cost_by_model` breaks down that same total. The adapter calls
`fusor stats <session-id> --json` even after failures, using `last` in the
fresh home if the ID is missing. Current builds report `child_sessions`
and `router_overrides`. The adapter counts `landed` and `held` landings
from the result and copies any future `stats.delegation` counts. Missing
measurements remain unknown. Enabled delegation alone doesn't prove a
handoff occurred.

| Fusor exit | Adapter action after recording |
|---|---|
| 0 completed | Return for grading. Missing or invalid result JSON raises an error. |
| 4 paused, 5 turn or spend limit, 7 work left for a person | Return for grading, even if the result is incomplete. |
| 1 failed, 2 usage, 3 untrusted, 6 refused, 130 interrupted, other nonzero | Report an agent error to Harbor. |

Only the verifier determines pass or fail. To print a table on stderr and
save the JSON summary from stdout, run

```bash
python3 evals/terminal-bench/collect.py 'jobs/<job-name>' > summary.json
```

The collector groups graded attempts by the full configuration, including
both build fields. Different archives stay separate even when they report
the same version and commit. The table's `Archive` column shows the first
12 hex digits. The details below the table and each JSON `configuration`
give the full digest and version line. Older trials without build information
stay separate from identified builds and show `?` in the table.

The collector includes failed attempts and repeats in cost and time.
It reports skipped trials separately.
If any graded cost is unknown, the group's total and mean cost are `null`.
Check skipped attempts separately when accounting for stage spend.

## Offline checks and first-run assumptions

```bash
python3 -m pytest -q evals/terminal-bench/tests
```

The tests use pytest, the standard library, local shell tools and a Harbor
stand-in. An install-only trial with the real Harbor runner installed a
Fusor release and recorded the agent and version without calling a model.
Check repeated `-t` filters, retry flags and `--ak` forwarding against
the installed CLI. The adapter assumes a suitable task working directory,
release access during installation, separate complete stdout and stderr
from agent exec, private environment passing, and a writable host
`logs_dir` that survives sandbox teardown. It assumes Harbor can construct
its per-model usage objects from the four usage fields. A timeout before
exec returns can leave a partial trial.

The assumed job layout is isolated in [`read_trial`](collect.py). Each
immediate trial directory holds `agent/fusor-run.json` and `result.json`.
The collector expects `verifier_result.rewards.reward` in `result.json` to
be 1 for pass and 0 for fail. On the first graded run, verify these paths
and values and check whether Harbor grades incomplete attempts after
Fusor exits 4, 5 or 7.
