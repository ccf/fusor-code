# Evals

`fusor-eval` runs `fusor` over a sample task set and records, for each task, whether
it was resolved, what it cost and how long it took.

## Running a sample

Build both binaries, then run a manifest:

```sh
cargo build --release -p fusor-code -p fusor-eval
export ANTHROPIC_API_KEY=...   # the run spends real money
target/release/fusor-eval run \
  --tasks tasks.jsonl \
  --arm lead-only \
  --permissions evals/profiles/permissions.json \
  --out runs/2026-11-09-lead-only \
  --fusor-bin target/release/fusor \
  --limit 5
```

Other options:

- `--model` (default `claude-opus-5-5`) and `--effort` (default `medium`) are passed to
  every task.
- `--task-budget-usd` (default 10.00) is passed to every task as `--max-budget-usd`.
- `--task-timeout-s` (default 3600, at most 86400) stops a task's agent.
- `--container-fusor-bin` names the Linux x86_64 `fusor` build that SWE-bench tasks need.
- `--python` (default `python3`) is the interpreter with the pinned swebench installed,
  used for the version check, the dataset load and the harness. Give a venv's
  `bin/python` to use the venv.

Ctrl-C (SIGINT), SIGTERM or SIGHUP stops the run cleanly. The running agent, history
strip, diff or harness gets SIGTERM and then, after 5 seconds, SIGKILL. The agent's spend
is recovered from its session log, scratch clones and containers are removed, and the
rows so far and the summary are written. The run then exits 130. A run stopped before or
during grading leaves its SWE-bench rows `not_graded`. A third signal exits 130 at once
and skips that cleanup.

If the runner itself dies outright (SIGKILL, or a crash), a local task's agent gets
SIGTERM on Linux; on macOS nothing stops it. For a SWE-bench task, that SIGTERM reaches
only the `docker exec` client, and `fusor` keeps running inside its container. The
runner's containers are named `fusor-eval-<arm>-<timestamp>-<n>` and the harness's
`sweb.eval.<instance>.fusor-eval-<arm>-<timestamp>`. To find and remove what a dead run
left:

```sh
docker ps -a --filter name=fusor-eval-
docker rm -f -v $(docker ps -aq --filter name=fusor-eval-)
```

`--out` must be a new or empty directory. When the run finishes it holds:

- `results.jsonl`: one row per task, rewritten after each task, so a run that stops
  partway keeps the rows it finished;
- `summary.json`: counts, resolve rate, total and mean cost, and median wall-clock time;
- `predictions.jsonl`: the SWE-bench predictions, when the manifest has SWE-bench tasks;
- `logs/<task id>/`: setup, agent and acceptance output, the history strip and diff
  output for SWE-bench tasks, and the agent's Fusor home with its session log.

Each row of `results.jsonl` has `id`, `arm`, `resolved`, `exit_code`, `cost_usd`,
`wall_clock_s`, `num_turns`, `usage_by_model`, `model`, `effort`, `fusor_version`,
`fusor_git_sha`, `permissions_sha256`, `error_class`, `takeover_rate`,
`delegation_share` and `prior_error_class`.

`error_class` is `null` when everything ran; an unresolved task can still have none.
Otherwise it is Fusor's own error class, or how Fusor's session ended when it did not
complete (for example `max_turns`), or one of the runner's:

- `interrupted`: a signal stopped the run during this task;
- `timeout`: the agent ran past `--task-timeout-s`;
- `not_graded`: the task has a SWE-bench prediction but the harness never reported it,
  because grading failed or the run was stopped;
- `clone_failed`, `setup_failed`, `testbed_failed`, `agent_home_failed`,
  `agent_spawn_failed`, `invalid_agent_output`, `acceptance_files_failed`,
  `dataset_row_missing`, `dataset_row_invalid`, `diff_failed`, `harness_error`.

`prior_error_class` holds the class a row had before `not_graded` replaced it, and is
`null` otherwise.

## Comparing arms

`fusor-eval compare` runs every arm of an arms file over the same tasks, with repeats:

```sh
export ANTHROPIC_API_KEY=...   # the run spends real money, up to the ceiling
target/release/fusor-eval compare \
  --arms arms.json \
  --tasks tasks.jsonl \
  --permissions evals/profiles/permissions.json \
  --repeats 3 \
  --run-budget-usd 40 \
  --out runs/2026-12-23-lead-and-sidekick
```

The arms file names the arms and the one metric they will be judged by:

```json
{"primary_metric": "cost_usd",
 "arms": [
  {"name": "lead-only", "fusor_bin": "bin/fusor", "container_fusor_bin": "bin/fusor-linux",
   "delegate": false, "model": "claude-opus-5-5", "effort": "medium"},
  {"name": "delegated", "fusor_bin": "bin/fusor", "container_fusor_bin": "bin/fusor-linux",
   "delegate": true, "model": "claude-opus-5-5", "sidekick_model": "claude-haiku-5-5",
   "level": "standard"}
]}
```

- `primary_metric` is required, so it is fixed before anything runs. It is `cost_usd`,
  `resolved` or `wall_clock_s`. It is recorded and not yet computed: `compare` prints each
  arm's summary and draws no conclusion.
- An arm with `delegate: false` needs `effort`. An arm with `delegate: true` needs
  `sidekick_model` and `level`, and takes no `effort`, because the level sets the lead's
  and the sidekick's.
- Binary paths are relative to the arms file. A `fusor_bin` with no directory part is
  looked up on `PATH`. SWE-bench tasks need `container_fusor_bin`.

Both kinds of arm run with `--critic-model none`. The lead alone gets `--no-delegate` and
no `--land`; a pair gets `--land in-place`, `--sidekick-model` and `--level`. Each arm gets
the keys of the providers its own models use, and the run is refused if one is missing.

For each repeat and task the arms run one after another, in an order shuffled by `--seed`
(from the clock by default). `--repeats` defaults to 3. A run that ends with `needs_you`,
such as a held landing, counts as unresolved.

`--run-budget-usd` is required. Before each task the runner adds the spend so far to one
`--task-budget-usd`. If the sum is over the ceiling it grades and writes what it has and
exits 130. A task with an unknown cost counts as a full task budget. Fusor checks a task's
budget before each request, so a task's last request can take it a little over.

`--out` then holds `arms.json` (the arms as run, the seed, repeats, budgets, task ids and
the manifest's SHA-256) and a directory for each arm:

- `results.jsonl`: one row per task and repeat, with the fields above plus `repeat`, and
  `sidekick_model` and `level` for a pair, whose `effort` is `null`;
- `summary.json`: the arm's summary over every run, with `repeats` and `stopped`, which is
  `null`, `interrupted` or `run_budget`. Arms of a stopped comparison may not have run the
  same tasks;
- `repeat-<k>/`: that repeat's `logs/` and SWE-bench `predictions.jsonl`.

A row's `delegation` says whether Fusor had delegation on. It does not say that the lead
handed anything over, so read the logs before crediting a figure to the sidekick.

## The summary is a small sample

A sample of a few dozen tasks shows large problems, such as a broken tool or a cost
several times what was expected. It cannot show small differences between arms or
versions: one task flipping moves the resolve rate by several points. `summary.json`
says so in its `note`.

Cost is what Fusor reports for each task, summed. When a task times out, is
interrupted, or its result cannot be read, its cost is recovered from its session log,
summed as `fusor stats` sums it. When any task's cost is still unknown (no readable
session log), the total
and mean are `null` and `unknown_cost_rows` counts those rows, rather than reporting a
smaller number. If every cost is known but the sum is too large to represent, the total
and mean are `null` and `cost_overflow` is `true`.

## Manifest

JSONL, one task per line, tagged by `runtime`.

A local task:

```json
{"id": "fix-parse-1", "source": "internal", "licence": "Apache-2.0", "runtime": "local",
 "repo": "https://github.com/example/proj", "commit": "<sha>", "prompt": "Fix ...",
 "setup": ["cargo fetch"],
 "acceptance": [{"command": "cargo test parse", "timeout_s": 600}],
 "acceptance_files": [{"path": "tests/parse_fix.rs", "from": "hidden/parse_fix.rs"}]}
```

`repo` is a URL (`https://...`, `ssh://...`, or scp-style `git@host:path`) or a path; a
relative path is relative to the manifest's directory. Each local task gets a fresh clone
at `commit` in a scratch directory, deleted after the task. The clone copies objects
(`--no-local`), and as for SWE-bench its history is stripped back to `commit` before
setup, so the clone holds no later commit. A clone that
borrows objects through git alternates is refused. `setup` runs before the agent.
`acceptance_files` (optional) are copied into the clone after the agent exits, from
paths relative to the manifest's directory. They are absent from the clone while the
agent runs, but they are not hidden from it: see the isolation notes below. The task
is resolved when every `acceptance` command exits 0 within its timeout.

A SWE-bench task:

```json
{"id": "django__django-11099", "source": "SWE-bench Verified", "licence": "MIT",
 "runtime": {"swebench": {"dataset": "SWE-bench/SWE-bench_Verified",
  "instance_id": "django__django-11099",
  "image": "swebench/sweb.eval.x86_64.django_1776_django-11099:latest"}}}
```

The prompt, repo and base commit come from the dataset row. The agent sees the
instance's `problem_statement` only, with no hints and no test patch. Before it starts,
every ref but `HEAD` is deleted and the history pruned, so the fix is not in the
container's git history.

The images put one setup commit on top of the base commit, and `HEAD` may be that
commit. It is accepted only when all of these hold; otherwise the task stops with
`testbed_failed` before the agent starts:

- it is the only commit after the base commit, and its only parent is the base commit;
- its message is exactly `SWE-bench`;
- its author and committer addresses are both `setup@swebench.com` or
  `setup@swebench.config`, compared as exact strings;
- it leaves unchanged the content of every file the instance's test patch or gold patch
  names. Contents are compared by blob, so a change of file mode alone is allowed.

The file names come from the patches' `diff --git` headers. A header that cannot be read
unambiguously, such as a quoted path, stops the task with `dataset_row_invalid`.

The agent's diff against `HEAD` as it was before the agent ran becomes the prediction,
since the harness applies it to the same image. After all tasks the official harness
grades the predictions. All SWE-bench tasks in one
manifest must name the same dataset.

## The M0 sample

`sample/tasks.jsonl` holds 30 SWE-bench Verified (MIT) instances, drawn by
`sample/draw.py` with seed `20261111` from `SWE-bench/SWE-bench_Verified` at revision
`78f471bf655a`. `sample/selection.csv` lists each instance's repository and difficulty band.

- **Bands:** 11 tasks under 15 minutes, 14 from 15 minutes to an hour, and 5 from 1 to 4
  hours, by the dataset's `difficulty` field. The two short bands follow the dataset's
  proportions (194 and 261 of 500). The 1 to 4 hour band (42 of 500) gets 5 so it is
  seen at all. The 3 tasks over 4 hours are left out.
- **Repositories:** within each band, each pick takes the repository picked least so far
  across all bands, with ties broken by a seeded shuffle, and a random instance from it.
  All 12 repositories appear, with 1 to 3 tasks each.
- **Order:** the bands are interleaved, so the first 3 tasks (a `--limit 3` dry run) are
  one from each band.
- **Images:** each task names its instance's prebuilt image from the dataset's `image`
  field, `swebench/sweb.eval.x86_64.<instance id, "__" as "_1776_">:latest`.

The dataset is `SWE-bench/SWE-bench_Verified`, not the older `princeton-nlp` upload. Both
hold the same 500 instances, base commits and problem statements, but the pinned harness
needs the `image`, `eval_script` and `log_parser` fields that only the `SWE-bench` upload
has. To redraw, run `python3 evals/sample/draw.py` from the repository root with a Python
that has `datasets`, such as the swebench venv below.

## SWE-bench needs Docker and the pinned harness

Grading uses the official harness pinned at `swebench==5.0.2`; the run checks the
installed version before it starts:

```sh
python3 -m venv .venv-swebench
.venv-swebench/bin/python -m pip install swebench==5.0.2
fusor-eval run ... --python .venv-swebench/bin/python
```

Without `--python`, the run uses `python3` from `PATH`. Ubuntu 24.04 ships no `python`.

It also needs Docker, and a Linux x86_64 `fusor` build for `--container-fusor-bin`,
which is mounted read-only at `/opt/fusor/fusor` in each container.

SWE-bench images are x86_64. Run full SWE-bench samples on a Linux x86_64 host. On
Apple silicon the images run under emulation: results are valid, but wall-clock times
are not comparable with runs on x86_64.

## Environment and permissions

Every task's agent runs with:

- a fresh temporary `FUSOR_HOME` whose `settings.json` is the `--permissions` profile,
  and an empty `CLAUDE_CONFIG_DIR`, so your own settings do not change the result;
- your environment with provider keys and secret-named variables removed, plus
  `ANTHROPIC_API_KEY`, the only provider key passed through (`compare` passes the keys
  [each arm needs](#comparing-arms));
- `--trust --output-format json`, and `--land in-place` except for a lead alone in
  `compare`.

The endpoint comes only from the profile (`providers.anthropic.baseUrl`), never from the
environment.

`setup` and `acceptance` commands get the same scrubbed environment as the agent's own
tools, without the key.

`profiles/permissions.json` allows common build and test commands, `python` and
`python3`, and accepts edits. It denies `git push`, publishing and network deploy tools.
Every arm uses the same profile.

`--trust` also makes Fusor read permissions from `.fusor/settings.local.json`,
`.claude/settings.local.json`, `.fusor/settings.json` and `.claude/settings.json`
in the task repo, in that order. Only the two Fusor files can set models,
effort, level or compaction in the fresh checkout.
Each result row's `permissions_sha256` covers the profile and those four
files, read from the repo after `setup` and just before the agent starts, so rows that
share a hash ran under the same permission settings. The hash is the SHA-256 of five
parts in that fixed order, the profile first. Each part is its label (`profile`, or the
file's repo-relative path) and a newline, followed by either `absent` or `unreadable`
and a newline, or the content's length in bytes, a newline, the bytes and a newline. A
row whose agent never started carries the hash with all four repo files absent.
Hashes from older formats that omitted `.fusor/settings.local.json` differ even
when that file is absent. Compare only hashes made with the same format.

## What the runner does not isolate

M0 has no sandbox; the M1 sandbox closes these gaps. Until then:

- The agent runs unsandboxed as you. Its commands can read any file you can, including
  the manifest's `acceptance_files`, the source repo of a local task, and the logs of
  earlier tasks in the output directory.
- A local task's source repo must not contain the fix, on any ref or in any object. The
  history strip cleans the clone, but the agent can read the source directly.
- `setup` and `acceptance` commands run as you, with your real `HOME`.
- `--trust` makes Fusor load the task repo's own settings, so a repo's
  `.claude/settings.json` can add allow rules. `permissions_sha256` covers those files,
  but not managed settings on the host, which apply to every arm alike.
- Manifests and task repos are trusted code: `setup`, `acceptance` and anything the repo
  configures run on your machine.
