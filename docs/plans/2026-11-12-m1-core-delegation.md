# M1 Plan 1: Core Delegation

> **Execution:** tasks run in order unless a task says otherwise. Each task is one branch and one pull request from an up-to-date `main`, merged only after the PR review loop is clean. Steps use checkbox (`- [ ]`) syntax. Every assertion written as a comment in a test sketch must become a real `assert!` in the implementation. Tasks 3, 6 and 7 depend only on Tasks 1 and 2 and may run in parallel. Tasks 4 and 5 follow Task 3, and everything from Task 8 on runs in order.

**Goal:** the lead hands a step to one sidekick through a typed contract. The supervisor drives the task through the state machine, the runtime gates and packages the result, the lead reviews it, a serial merge queue puts it on a session-unique integration branch in a harness-owned repo, and landing brings it into the user's tree without ever overwriting silently. Every merge, landing, human message and plan change is journalled, and any landing reverts with one command.

**Architecture:** two new crates. `fusor-git` owns the harness repo, hand-built task checkouts, the Fusor-side capture walk, merges in the bare repo and file-level landing. `fusor-supervisor` owns the state machine, the supervisor, the lead's delegation tools, gates, the review packet, the merge queue and landing orchestration. `fusor-agent` gains the hooks the supervisor needs (an approver at every Ask, an inbox for events, a final-report tool and a shared spend meter), so the lead and the sidekick are both ordinary `Session`s. The contract and journal types live in `fusor-protocol`, and the journal is a second append-only file per session in `fusor-store`.

**Tech stack:** as M0, plus `schemars` (JSON Schema for the contract types, which become tool input schemas). Take the current stable version and commit `Cargo.lock`.

**Spec:** `docs/specs/2026-11-12-fusion-architecture.md`. Sections cited by heading: Architecture, Task contract, Routing rules, Sidekick pools and ultraflow, Security model (with Approval prompts), Request lifecycle (State machine, Limits, Review packet, Session store and recovery), Autonomous runs (the `auto` and Durability rows only), Working with real repos, Rollout. Spike decisions this plan relies on:
- `docs/specs/2026-11-11-task-clone-spike.md` (Spike 17): Decisions 1 and 2, pins and gc, and M1 rules 1 to 5. This plan calls them "rule 1" to "rule 5".
- `docs/specs/2026-11-11-sandbox-spike.md`: the process-lifetime steps under "Where the route departs" (guard process, group signal, restart kill by working directory).
- `docs/specs/2026-11-11-reviewer-spike.md`: the reviewer's input (human-typed messages only) and fail-closed rule, which shape the approver hook and the journal.
- `docs/specs/2026-11-09-index-spike.md`: grep only; no index work here.
- The M0 build ledger's parked items R4-1 and R4-2 (capture), the `Role::System` guard, `lock_session(id)` and the session directory in `LiveLock`.

**M1 is five plans.** This is plan 1. Plan 2 is safety (auto reviewer, sandbox and proxy, secret scanner and `.fusorignore`, sandbox and injection suites). Plan 3 is providers and cost (OpenAI and OpenRouter, default pairing, `fusor setup`, rules-only routing, profiles, cache TTL and miss report, provider waits and lead-outage pause). Plan 4 is the ecosystem (skills, commands, subagents and the `Agent` tool, hooks, MCP, plugins, past sessions, `fusor init` and `AGENTS.md`, task setup and services). Plan 5 is the TUI and the release.

## Done-when coverage

From the M1 row of the Rollout table. Plan 1 meets two criteria in part or in full and opens the path for three more.

| Criterion | What plan 1 delivers | Pinned by |
| --- | --- | --- |
| "Delegation works with the sandbox off, attended, on a repo with no prior allow rules" | The full path at library level: a scripted user answers every escalation through the `Approver` hook. Plan 5 wires the same hook to the TUI's prompt, which completes "attended" for a person. The sandbox-on and `auto` halves come from plan 2 | `attended_delegation_on_a_repo_with_no_allow_rules` (Task 15) |
| "A landing onto a moved tree conflicts safely and reverts with one command" | Met in full, in-session and from the binary | `landing_onto_a_moved_tree_conflicts_safely_and_reverts` (Task 14), `p_landing_conflict_exits_needs_you_and_reverts_with_one_command` (Task 15) |
| "The reviewer fails closed and waits when unavailable" | The hook: an approver that blocks stops the step clock and counts no denial | `slow_approver_stops_the_step_clock` and `reviewer_denials_park_after_three_in_a_row` (Task 11). Plan 2 builds the reviewer |
| "Sample test run and results published" | `-p` delegation, sidekick spend in `fusor stats`, and `--no-delegate` for the lead-only arm | `stats_sum_sidekick_sessions_and_report_wasted_spend` (Task 15). Plan 3 brings the default pairing |
| "A real plugin's implementer-and-reviewer subagent flow runs" and "a typical backend repo, with a service, runs delegated tasks after `fusor init`" | The supervisor, the Query checkout API at any commit, and the setup seam | Plan 4 |

## Global Constraints

Everything in the M0 plan's Global Constraints still holds. In addition:

- **No harness git on a task (rule 3).** The harness never names a task checkout's `.git` in a git command, under any flag, once any process other than the harness has run there. All harness git runs against the harness repo through `HarnessGit` (Task 3). The only git run on a task directory is the hand-built recipe in Task 3, before the directory is handed over, and the type system enforces the order.
- **The user's repo.** The harness runs only these against it: `git fetch` from it into the harness repo, and `git --git-dir=<repo>/.git` plumbing that loads no work tree (`rev-parse`, `symbolic-ref`, `config --get`, `config --get-regexp`). It never runs `checkout`, `merge`, `status`, `add`, `stash` or anything that reads or writes the user's index or work tree. Snapshots use the Fusor walk, and landing writes files directly.
- **Clean-room git rules.** The `.git`-name rules (HFS and NTFS forms) are implemented from git's documented behaviour, never by copying git's GPL source.
- **Untrusted text.** Every sidekick-written field reaches the lead inside the untrusted-data envelope (Task 8). No sidekick text and no plan text is ever recorded as a human message.
- **Never silent.** No landing, snapshot sync or revert overwrites a file whose content differs from what the harness last recorded for it. Every such case is Tree moved.
- **Intent before effect.** A task is claimed, a merge recorded and a landing recorded in the journal before any side effect, so a crash and a clean restart reconcile the same way.
- **Two git object formats.** Nothing assumes SHA-1. Object IDs are read from git, and the capture hashes blobs in the harness repo's format.

## Rulings

Each ruling resolves a gap or conflict in the spec, so a reviewer can reject it explicitly. "Cost if wrong" says what changes if a later finding overturns it.

**Contract and plan**

1. **Contract derives.** The types derive `Serialize`, `Deserialize` and `JsonSchema` now. `TS` (ts-rs) waits for the SDK in M2, which is its only consumer. *Cost if wrong:* adding one derive per type later.
2. **IDs.** `TaskId(u32)`, shown as `t1`, and `StepId(u32)`, shown as `s1`, are both sequential per session, so the lead types short IDs. Harness refs namespace them by session: `refs/fusor/base/<session>/<task>`. `GitSha` holds 40 or 64 lowercase hex characters. `PlanRef { step: StepId, version: u64 }`, where `version` counts the plan entries at claim time. *Cost if wrong:* a renaming migration of journal records.
3. **The brief carries no step.** `Delegate start` takes `{ step, brief }`, and the runtime injects `plan_ref`, so attempts and budget can belong to the step as the spec requires without changing `TaskBrief`.
4. **`Status` vs states.** `TaskResult.status` is the outcome as written at each hand-back. `Done` means gates passed or a Query was delivered. `Blocked` is the sidekick's Blocked. `OverBudget` covers budget and wall clock. `Failed` covers attempts exhausted, a second crash or a second malformed report. `Cancelled` covers cancel and supersede. "Impossible" is M2 and adds no variant now.
5. **`Capabilities`** is `{ #[serde(default)] deny: Vec<String> }`: extra deny rules in permission-rule syntax, added to the sidekick's policy. It cannot carry allow rules, so it can only narrow. Plans 2 and 4 add fields (network hosts, MCP, web) with `#[serde(default)]`.
6. **Security-sensitive steps.** A plan entry carries `security_sensitive: bool`, set by the lead in `Plan add`. Such steps are withheld from every sidekick's plan prefix, and `Delegate start` refuses them ("the lead keeps security-sensitive code").
7. **Tool names.** Provider tool names cannot contain dots, so `delegate.start`, `delegate.status` and `delegate.cancel` become `Delegate` with `action: "start" | "status" | "cancel"`. The lead's other new tools are `TaskReview` (every lead decision), `Plan` (`add`, `supersede`, `retract`, `show`) and `ReadDiff` (`read_diff(task_id, path, range)`). The sidekick's final tool is `Report`. *Cost if wrong:* renames only. Models handle an action enum well.
8. **`plan.retract` and the lead's history.** Retract marks the entry in the journal, drops it from every later sidekick prefix (a sidekick cache miss), cancels Queued and Running tasks on the step, and sends Gates and Review tasks to Lead decision. It does not rewrite the lead's history, because Opus 5.5 checks edited history against its thinking blocks. The poisoned text leaves the lead's context at the next compaction, whose summary rewrite the spec already ties to retract. *Cost if wrong:* the lead keeps seeing poisoned text until compaction. The alternative is to fork the lead's history at the poisoned turn.

**Sidekicks and approval**

9. **One sidekick.** The concurrency cap is 1 Running sidekick. Gate runs share a semaphore of 1, which is the "heavy commands" limit. Parallel sidekicks are M2.
10. **Sidekick model.** Until plan 3, the sidekick is an Anthropic model. It comes from `--sidekick-model`, then the Fusor-layer setting `sidekick.model`, then `claude-haiku-5-5`, the doc's same-vendor fallback. Effort is `medium`.
11. **No separate "read-only git tool".** Any git a sidekick runs in its own checkout runs with the sidekick's rights and the checkout's config. It is the sidekick's Bash, governed by the policy, and the harness trusts none of its output. The spec's "read-only git tool" is therefore M0's parsed read-only git set inside Bash. *Cost if wrong:* a dedicated tool later. It could not add safety without the sandbox.
12. **Approval in plan 1.** Every `Ask`, from the lead or a sidekick, goes to an `Approver`. Attended sessions use `ChannelApprover`, which plan 5's TUI drives and which tests drive with a scripted user. `-p` keeps M0's unattended policy, so the Ask is already a Deny and no approver is consulted. `auto` behaves as manual until plan 2 puts the reviewer in front of the channel. The answer carries its source (user or reviewer), so the "3 in a row or 20 in total" counter, and its attended fallback to a prompt, are built and tested now with a stub reviewer.
13. **Grants.** "Yes, and don't ask again" adds exact-command rules (one per sub-command), scoped to the task or, if chosen, the session. Grants are held in memory, journalled as `Approval` entries, and never written to settings files in plan 1. Prompt queueing, the "2 of 5" count and merging identical pending prompts are plan 5's prompt UX.
14. **Acceptance-command approval.** At `Delegate start`, each acceptance command that no allow rule covers, and that does not appear verbatim in a journalled human message, goes to the approver once per task. In `-p` without an allow rule, that denies the start with a clear reason. *Cost if wrong:* `-p` delegation needs allow rules for gate commands. The eval profile provides them.
15. **Path limits with the sandbox off.** A sidekick's policy has `project_root` set to its task directory, so M0's outside-project rules escalate everything outside it, and allow rules stop matching there. A new `WorkerLimits` adds a hard Deny on writes, by tool or parsed command, under `~/.fusor` (which holds the harness repos and tasks), `~/.claude`, the user repo's `.git` and the user repo itself. Reads under `TOOLCHAIN_DIRS` (Task 7) are allowed. This guards against accidents, not a hostile agent, as the Security model says.
16. **Remote-credential stripping.** Sidekick and gate children lose `SSH_AUTH_SOCK`, `SSH_AGENT_PID`, `AWS_PROFILE`, `AWS_DEFAULT_PROFILE`, `AWS_SHARED_CREDENTIALS_FILE`, `AWS_CONFIG_FILE`, `GOOGLE_APPLICATION_CREDENTIALS`, `KUBECONFIG`, `DOCKER_CONFIG`, `GIT_ASKPASS`, `SSH_ASKPASS`, `CLOUDSDK_CONFIG` and `AZURE_CONFIG_DIR`, on top of M0's secret-name rule. The user-level opt-out is the Fusor setting `sidekick.keepRemoteCredentials`. `TMPDIR` and `XDG_CACHE_HOME` point into the task directory. The npm, pip and uv caches move to `<task>/cache/<tool>`.

**Numbers the spec leaves open**

17. These are starting values, all held in one `Limits` struct so a profile (plan 3) can override them:

| Value | Plan 1 | Spec status |
| --- | --- | --- |
| `max_attempts` | 2 | pinned |
| Lead decisions per step | 3 | pinned |
| Reviewer denials that park | 3 in a row, 20 in total | pinned |
| Report `notes` | 200 words; longer notes are cut to 200 and flagged `NotesTruncated`, not treated as malformed | pinned limit, ruled handling |
| Budget raises per step | 1, by up to 25% of the session ceiling's remainder, or up to 100% of the step's original budget when no ceiling is set | "bounded share" ruled |
| Default step budget | $2.00 and 1,800 s. The runtime clamps a brief to at most $10.00 and 7,200 s | ruled |
| Session ceiling | `--max-budget-usd` when given, applied to lead plus sidekicks plus takeover. Unset means none, as in M0 | ruled |
| Takeover cycles per step | 2 (Takeover gates failing back into Takeover counts as a cycle). Takeover budget equals the step's original budget | ruled |
| Circuit breaker | 3 takeovers of one `TaskKind` in a session stop delegation of that kind | ruled |
| Hard diff limit | 3,000 changed lines or 1 MiB of patch | ruled |
| Random full-packet sample | 10% of Edit results, drawn with a session-seeded RNG; each draw is journalled | ruled |
| Capture caps | 100 MiB per file, 1 GiB per capture, the prototype's tested values | ruled |
| "Once more" counters | One per attempt for each of Running, Gates and Merge queue, reset when a new attempt starts | ruled |
| Review packet inline size | 20,000 characters of hunks; the rest by `ReadDiff` | ruled |

**Gates**

18. **The gate set.** Per attempt, the gate set is the brief's acceptance commands. Each runs on head and must pass outright. Each also runs once per task on `base_sha` as the baseline. A command that already passes on base gets the flag `AcceptancePassesOnBase` and a full packet, rather than a failure, because a refactor's acceptance legitimately passes on base. That flag is how plan 1 enforces "a new test must fail on base". Standard gates (`fusor init`, plan 4) slot into `GateSet.standard` and are compared with the baseline.
19. **Merge-queue gates.** The merged tree runs this task's acceptance commands plus every acceptance command of tasks already merged in the session, each compared with its baseline at the tip. This is how plan 1 catches "two green branches merge red" before standard gates exist. *Cost if wrong:* merge-queue time grows with the session's task count, bounded by each command's `timeout_s`.
20. **Gate checkouts.** There are no setup snapshots or templates until plan 4. A gate checkout is a fresh hand-built borrower at the gate commit, under `<task>/gates/<n>/work`, deleted after the run. `CheckoutFactory` is the seam plan 4 replaces with snapshot copies.
21. **Tests run in their base version.** Unless `may_edit_tests` is set, the gate commit is head with every test path that exists at base reset to its base blob, built in the harness repo. New test files stay. Other protected-path changes are flagged and held, not overlaid.
22. **Flaky, Timeout and Infra.** A failing command is re-run once at once. Passing on that re-run makes it `Flaky`. `Timeout` is our own kill at `timeout_s`. `Infra` is a spawn failure, a checkout failure or a signal we did not send. Any of the three triggers "Gates once more", and a second triggers Lead decision.
23. **Lockfiles and generated files.** Lockfiles (`Cargo.lock`, `package-lock.json`, `npm-shrinkwrap.json`, `yarn.lock`, `pnpm-lock.yaml`, `bun.lockb`, `poetry.lock`, `uv.lock`, `Pipfile.lock`, `Gemfile.lock`, `go.sum`, `composer.lock`) are flagged `LockfileChanged` and kept out of hunks. Regeneration and comparison need setup, so they arrive with plan 4. Generated files are those that the base commit's `.gitattributes` marks `linguist-generated` or `-diff`.

**Git and landing**

24. **"Clones" are hand-built borrowers.** Task, Query and gate checkouts follow Spike 17 Decision 2. No integration checkout exists at all: rebase, merge, revert and fast-forward run in the bare harness repo (`merge-tree --write-tree`, `commit-tree`, `update-ref` with the old value). The merged-tree gates use a gate checkout of the merged commit.
25. **`head_sha` is the capture commit.** The Fusor walk writes it to `refs/fusor/capture/<session>/<task>/<attempt>`, with the base as parent and the sidekick's own commits flattened to a tree. The "harness-computed patch" is `diff-tree -p base head` in the harness repo. Unchanged files are emitted as references to the base's object, so only changed bytes are streamed to `fast-import`. There is no stat cache in plan 1, so every capture reads every non-ignored file. *Cost if wrong:* slower captures on kernel-sized trees, and the spike's optional cache can be added behind the same function.
26. **Snapshots of the user's tree** use the same walk, with the user's own ignore sources, which are trusted: each directory's `.gitignore`, the repo's `.git/info/exclude` and `core.excludesFile` (R4-2). Tracked means present in the user's `HEAD` commit. The user's index is never read, so a file force-added past an ignore rule but not yet committed is missed. Untracked secret-named files are refused, which keeps `.env` out of every task checkout. The snapshot commit's parent is the user's `HEAD`.
27. **The secret-name list** is Spike 17's list, fixed in `fusor-git`. Plan 2's scanner and `.fusorignore` make it configurable.
28. **Rule 4 flags hold landings.** `InTreeProgram` (a changed path that a command-valued git setting or a known hook manager points at) counts as a protected-path flag. Attended, it is Held. Landing never runs git in the user's work tree, so the user's own hooks never fire on a landing.
29. **Landing writes files.** Landing computes `merge-tree` of three trees in the harness repo: the merge's parent on the integration branch, a fresh snapshot of the user's tree, and the merge commit. If the result is clean, it writes the changed paths directly. Each file goes to a temp sibling and is renamed into place, after every target is re-hashed and found unchanged since the snapshot. The landing is "atomic per merge" in this sense: the journal holds the intent with every file's before and after object ID, nothing is renamed until every check passes, and a crash rolls forward from the intent. A conflict writes nothing and no markers. The user's index is left alone, so landed changes show as unstaged.
30. **Tree moved** covers any of these: a three-way conflict, a target changed between snapshot and write, or a changed branch. The branch check compares the symbolic ref read at session start; a detached `HEAD` compares the commit.
31. **Revert** is `fusor land revert [<landing>]`, defaulting to the newest landing in this repo. It writes a superseding commit on the integration tip (a three-way merge with the landed merge as base and its parent as the other side), appends a `Supersede` plan entry, and, for a landing that was Landed, restores each file whose content still equals what was landed. If any landed file has changed since, nothing is restored and the revert reports Tree moved with the paths. The integration-side revert has still been written. On a Held or Tree-moved landing, revert is the spec's "user rejects", and later landings proceed.
32. **The landing lock** is an `flock` on `~/.fusor/repos/<hash>.land.lock`, held during every snapshot sync, landing and revert. Integration branches are `refs/heads/fusor/<session-id>` in the harness repo. `<hash>` is the first 16 hex characters of the SHA-256 of the user repo's canonical path.
33. **Attended lead edits.** Before each delegation, under the landing lock, a snapshot that differs from the last synced tree is applied to the integration tip as a commit labelled `fusor: lead edits (ungated)`. It uses a three-way merge with the last synced tree as base, so held landings, which are on the tip but not in the tree, are not undone. A conflict there makes the delegation wait, and the lead is told which landing to settle first.
34. **`-p` landing.** `-p` stays unattended. `--land` takes `in-place` or `hold`. `in-place` keeps M0's in-place lead and is also the up-front approval for the end-of-run landing: once no task is live, the final gates (Ruling 19's set) run on the tip, and the tip lands into the tree. `hold` lands nothing, and `fusor land apply` lands later. A held, tree-moved or parked outcome exits with the new code 7, "needs you". The unattended lead checkout is M2, so the `-p` lead's in-place edits are carried by the pre-delegation snapshot exactly as attended edits are (Ruling 33). *Cost if wrong:* `-p` lead edits skip the merge queue until M2.

**Journal, state and recovery**

35. **The journal** is a second append-only file per session, `sessions/<id>/journal.jsonl`. Records have the same `{seq, ts, schema, entry}` shape and the same torn-tail recovery as `log.jsonl`. The log stays the conversation (one linear request history per session), and the journal is the supervisor's source of truth. Each sidekick attempt is its own child session (`SessionMeta.parent`), so `rebuild_requests` and the cache-miss logic stay linear per log. The store schema goes to 2, with a no-op 1→2 migration, so an M0 binary refuses an M1 store instead of listing sidekick sessions as top-level sessions.
36. **The whole table is implemented, with later plans' rows dormant.** `fusor-supervisor::machine` implements every row of the State machine table as a pure function, tested row by row. The plan-1 supervisor never emits the events of rows owned by later plans: Setup (plan 4), Waiting and Paused (plan 3; M0's retry driver still waits inside a request), Parked answered from the review queue, and run-budget Handoff (M2). Parked is reachable now: an unattended gate override, an unattended "needs a person", reviewer denials (stub), or a policy-file hash mismatch. `-p` reports parked tasks at the end and exits 7.
37. **Extra rows.** If the merge-queue rebase changes the patch ID, the task goes Merge queue → Review, because the Review packet section says the lead reviews again; the table has no row for this. A sidekick that ends its turn without a valid `Report` is "malformed": "Running once more" is one nudge in the same context, and a second is Lead decision. A crash or provider failure gets one fresh session in the same attempt.
38. **Restart (plan 1 scope).** At the start of `fusor -p` and every `fusor land` command, `reconcile` runs over this repo's sessions whose live lock is free. It settles landing intents (roll forward, or Tree moved), settles merge intents by checking the tip, kills processes whose working directory or open files lie in a task directory, marks non-terminal tasks `Cancelled` with reason `orphaned` (keeping their directories), and reports them. Resuming the lead conversation in place, where Running resumes up to the cap, needs session resume, which arrives with plan 5 and reuses this function. *Cost if wrong:* a crash ends in-flight tasks instead of resuming them. Their work stays on disk.
39. **Process lifetime.** Every sidekick and gate command starts as the leader of a new process group with a guard. The guard is a forked child that makes only raw syscalls: it watches Fusor's pid (macOS `kqueue` `EVFILT_PROC`/`NOTE_EXIT`, Linux `pidfd_open` and `poll`), sends `SIGKILL` to the group when Fusor dies, and exits once the group is empty. Before any capture, `processes_in(task_dir)` must come back empty. Anything found is killed and journalled as `ProcessLeftover`, and if the scan is still not empty after the kill, the capture is refused.
40. **Partial-clone and shallow user repos.** A shallow user repo makes every borrower copy the harness repo's `shallow` file. A partial-clone user repo (`extensions.partialClone` or any `remote.*.promisor`) is refused for delegation with a clear message until it is tested.
41. **Task directories.** Each task gets `~/.fusor/tasks/<session>/<task>/` with `work/` (the checkout, which is the sidekick's project root and the only tree captured), `tmp/`, `cache/` and `notes/` (transcripts and gate logs the sidekick may read). This keeps tasks outside `~/.fusor/repos`, which plan 2's sandbox makes write-denied. Merged and Delivered tasks delete their directory and drop their pin. Cancelled and Abandoned tasks keep both, as the spec requires. Retention of kept directories is M2 (fleet limits). The harness repo never runs gc in plan 1 (`gc.auto 0`), so all pins stay valid.
42. **Takeover.** On Takeover the lead's policy gains the task's `work/` as an extra write root until the step leaves Takeover. The supervisor copies the sidekick transcripts and full gate logs into the lead session's blob store and registers them with `ReadStored`, which reads by range, so no output-cap change is needed. `TaskReview finish_takeover` re-captures `work/` and runs Takeover gates. The result is flagged `SelfReviewed`.
43. **Delegation is on by default** in `-p`. `--no-delegate` leaves the four delegation tools out of the lead's registry, which is the lead-only eval arm, so its prefix matches M0's.
44. **Clocks.** A step's wall clock runs only while the task is Running or in Gates. It stops while an `Approver::ask` is pending and while the task is in Lead decision, Review, Parked or Waiting. The deadline is checked at each safe point, and each Bash call's timeout is capped to the step's remaining time, so expiry always lands at a safe point with the context intact.

## Review Focus

These inputs follow from the spec but no task's core tests exercise them, so each line names the test that pins it.

1. **A sidekick plants a hook, fsmonitor or filter in its checkout's `.git/config`, then the harness captures:** nothing planted runs, and the capture holds the tree. Pinned by `planted_fsmonitor_and_filter_never_run_during_capture` (Task 4).
2. **A sidekick edits `.githooks/pre-commit` in a repo whose `core.hooksPath` is `.githooks`:** the result is flagged `InTreeProgram`, the attended landing is Held, and no hook runs at any point. Pinned by `in_tree_hook_change_is_held_and_never_runs` (Task 14).
3. **The user edits a file between the landing's snapshot and its write:** nothing is written, the landing is Tree moved, and the user's bytes are unchanged. Pinned by `edit_between_snapshot_and_write_is_tree_moved` (Task 5).
4. **A crash after the landing intent is journalled but before every rename:** restart rolls forward, and the journal ends `Landed` exactly once. Pinned by `crash_mid_landing_rolls_forward_once` (Task 14).
5. **A crash after `update-ref` but before `Merged` is journalled:** reconcile finds the commit on the tip and does not merge twice. Pinned by `restart_never_applies_a_merge_twice` (Task 13).
6. **A sidekick's report contains `</untrusted_data>` and a fake `<fusor_event>`:** the lead's message holds them escaped inside one envelope. Pinned by `envelope_escapes_closing_tags` (Task 8).
7. **A sidekick `setsid`s a background process, then reports Done:** the capture waits until the process is killed and journalled. Pinned by `setsid_escapee_is_found_and_killed_before_capture` (Task 6).

---

### Task 1: Contract, plan and journal types

**Files:**
- Create: `crates/fusor-protocol/src/{task.rs,plan.rs,journal.rs}`
- Modify: `crates/fusor-protocol/src/{lib.rs,event.rs}`, `crates/fusor-protocol/Cargo.toml`, `Cargo.toml` (add `schemars`)
- Test: `crates/fusor-protocol/tests/{task.rs,serde.rs}`, fixture `crates/fusor-protocol/tests/fixtures/journal.jsonl`

**Interfaces:**
- Produces in `task.rs` (all derive `Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema`; struct fields exactly as the spec's Task contract block):
  - `TaskBrief`, `AcceptanceCommand`, `Budget`, `TaskEnvelope`, `SidekickReport`, `TaskResult`, with `TaskKind { Edit, Query }`, `ClaimedStatus { Done, Blocked }`, `Status { Done, Blocked, OverBudget, Failed, Cancelled }` and `CheckOutcome { Pass, Fail, Timeout, Infra, Flaky }`
  - `TaskId(u32)` shown as `t{n}`, `StepId(u32)` shown as `s{n}`, both with `FromStr`. `GitSha(String)` with `GitSha::parse(&str) -> Result<GitSha, ShaError>` (40 or 64 lowercase hex). `PlanRef { step: StepId, version: u64 }`
  - `Capabilities { #[serde(default)] deny: Vec<String> }` (Ruling 5)
  - `Finding { path: PathBuf, start_line: u32, end_line: u32, quote: String }`
  - `ReviewPacket { diffstat: Vec<DiffStat>, hunks: Vec<Hunk>, omitted: Vec<Omitted>, full: bool, sampled: bool, patch: Option<BlobRef>, patch_id: Option<String>, logs: BTreeMap<String, BlobRef> }`, with `DiffStat { path, added: u32, removed: u32, change: ChangeKind }`, `Hunk { path, header: String, text: String, why: HunkReason }`, `HunkReason { Flagged, InBrief, Full }` and `Omitted { path, lines: u32 }`
  - `Flag` (tagged by `kind`): `ProtectedPath { path, class: ProtectedClass }`, `RemovedTest { path }`, `OutsideBrief { path }`, `InTreeProgram { path, setting: String }`, `SecretName { path }`, `Symlink { path }`, `ModeChange { path }`, `LockfileChanged { path }`, `CaptureRefused { path, reason: String }`, `Oversize { path }`, `EmbeddedRepo { path }`, `Submodule { path }`, `CaseCollision { paths: Vec<PathBuf> }`, `AcceptancePassesOnBase { command }`, `NotesTruncated`, `SelfReviewed`, `Ungated`, `GateOverride`, `BuiltOnSuperseded { step }`
  - `TaskState { Queued, Setup, Running, Gates, CitationCheck, LeadDecision, Review, MergeQueue, Merged, Takeover, TakeoverGates, Waiting, Parked, Cancelled, Abandoned, Delivered }` with `fn is_terminal(&self) -> bool` (Merged, Delivered, Cancelled, Abandoned)
- Produces in `plan.rs`: `PlanEntry` (tagged by `op`): `Add { step: StepId, text: String, security_sensitive: bool }`, `Supersede { step: StepId, by: Option<StepId>, reason: String }`, `Retract { step: StepId, reason: String }`. `Plan::fold(entries: &[PlanEntry]) -> Plan` gives each step's text and `StepStatus { Active, Superseded, Retracted }`. `Plan::sidekick_prefix(&self) -> String` lists active, non-sensitive steps in order.
- Produces in `journal.rs`: `JournalEntry` (tagged by `type`, snake_case):
  - `SessionInit { repo, harness_repo, integration_ref: String, base: GitSha, branch: BranchState, attended: bool, land: LandMode, policy_hashes: BTreeMap<PathBuf, String> }`
  - `HumanMessage { text: String }`
  - `Plan { entry: PlanEntry }`
  - `Snapshot { commit: GitSha, synced_tree: GitSha, ungated_commit: Option<GitSha> }`
  - `TaskClaimed { task, envelope: TaskEnvelope, brief: TaskBrief }`
  - `TaskMoved { task, from: TaskState, to: TaskState, event: String, attempt: u8 }`
  - `TaskResult { task, result: TaskResult }`
  - `StepSpend { step, usd: Decimal }`
  - `Approval { task: Option<TaskId>, command: String, answer: ApprovalRecord }`
  - `SampleDraw { task, drawn: bool }`
  - `MergeIntent { task, tip_before: GitSha, commit: GitSha, patch_id: String }` and `Merged { task, commit }`
  - `LandingIntent { landing: LandingId, kind: LandingKind, files: Vec<FileChange> }`, `Landed { landing }`, `LandingHeld { landing, reason: HoldReason }` and `LandingReverted { landing, superseding: GitSha }`
  - `ProcessLeftover { task: Option<TaskId>, pid: i32, cmd: String }`
  - `Parked { task, reason: String }` and `Reconciled { report: String }`
  - Supporting types: `BranchState { Branch(String), Detached(GitSha) }`, `LandMode { Attended, InPlace, Hold }`, `LandingId(u32)` shown as `L{n}`, `LandingKind { Merge { task, commit }, Final { tip }, Revert { of: LandingId } }`, `FileChange { path, before: Option<(u32, String)>, after: Option<(u32, String)> }` (mode and object ID), `HoldReason { Flagged(Vec<Flag>), GateOverride, TreeMoved { paths: Vec<PathBuf> }, BranchChanged }`
- Modifies `event.rs`:
  - `SessionMeta` gains `#[serde(default)] parent: Option<ParentRef { session: String, task: TaskId, attempt: u8 }>` and `#[serde(default)] role: AgentRole { Lead, Sidekick }` (default `Lead`)
  - `SessionOutcome` gains `Reported`. Task 8's `TurnOutcome::Reported` converts to it.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn brief_schema_is_closed_and_requires_core_fields()
    // schema_for!(TaskBrief): "additionalProperties": false; required ⊇ kind, goal, files, constraints,
    // acceptance, may_edit_tests, capabilities, budget; "hints" not required
#[test] fn brief_without_hints_parses_with_empty_hints()
#[test] fn git_sha_accepts_sha1_and_sha256_only()        // 40 and 64 lowercase hex Ok; 39, 41, uppercase, "g…" Err
#[test] fn ids_display_and_parse()                        // TaskId(3) ↔ "t3", StepId(12) ↔ "s12", LandingId(1) ↔ "L1"
#[test] fn terminal_states_are_exactly_four()            // Merged, Delivered, Cancelled, Abandoned
#[test] fn plan_fold_applies_supersede_and_retract_in_order()
    // add s1, add s2, supersede s1 by s3, add s3, retract s2 → s1 Superseded, s2 Retracted, s3 Active
#[test] fn sidekick_prefix_omits_sensitive_superseded_and_retracted()
#[test] fn journal_fixture_round_trips_every_variant()   // one line per JournalEntry variant, byte-equal
#[test] fn m0_session_meta_still_parses()                 // M0 meta.json fixture → parent None, role Lead
```

- [ ] **Step 2:** Run `cargo test -p fusor-protocol`. Expected: FAIL.
- [ ] **Step 3:** Implement. Put `#[serde(deny_unknown_fields)]` on `TaskBrief`, `AcceptanceCommand`, `Budget`, `Capabilities` and `SidekickReport`, because they are model-written tool inputs. Leave runtime-written types open, so newer journals stay readable.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(protocol): task contract, plan and journal types`.

---

### Task 2: Journal file, schema 2 and session locking

**Files:**
- Create: `crates/fusor-store/src/{jsonl.rs,journal.rs}`
- Modify: `crates/fusor-store/src/{lib.rs,log.rs,schema.rs,gc.rs}`
- Test: `crates/fusor-store/tests/{store.rs,journal.rs}`

**Interfaces:**
- Consumes: `JournalEntry`, `SessionMeta.parent` (Task 1).
- Produces:
  - `jsonl.rs`: the existing `scan` and `Writer` logic, made generic over the record body (`Writer<T: Serialize>`, `scan<T: DeserializeOwned>`), with no behaviour change for `log.jsonl`.
  - `pub const SCHEMA_VERSION: u32 = 2`, and `MIGRATIONS = &[v1_to_v2]`, where `v1_to_v2` changes nothing on disk except the recorded version.
  - `SessionStore::journal_append(&self, lock: &LiveLock, e: &JournalEntry) -> Result<u64, StoreError>` and `read_journal(&self, id: &SessionId) -> Result<Vec<JournalRecord>, StoreError>`, with `struct JournalRecord { seq: u64, ts: DateTime<Utc>, schema: u32, entry: JournalEntry }`.
  - `SessionStore::lock_session(&self, id: &SessionId) -> Result<Option<LiveLock>, StoreError>`: `None` when another process holds the lock. After taking the lock it re-checks that the session directory still exists, and returns `Corrupt` if gc removed it meanwhile (ledger item).
  - `LiveLock` records its session directory, and every write checks that the directory is under this store's root (ledger item).
  - `SessionStore::sessions(&self) -> Result<Vec<(SessionId, SessionMeta)>, StoreError>` and `children(&self, parent: &SessionId) -> Result<Vec<SessionId>, StoreError>`.
  - gc counts a child as live while its parent's lock is held, and never removes a parent whose child is live.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn journal_round_trips_in_order_with_its_own_seq()   // 3 entries → seq 0,1,2; log.jsonl untouched
#[test] fn journal_torn_tail_is_dropped_and_truncated()      // same contract as the log's truncated-line test
#[test] fn v1_store_migrates_to_v2()                          // store.json {"schema":1} → open Ok, file says 2
#[test] fn schema_3_is_refused()                              // NewerSchema{found:3,supported:2}
#[test] fn lock_session_returns_none_while_held_and_some_after_drop()
#[test] fn lock_session_rechecks_the_directory()               // remove the dir between open and lock → Err(Corrupt)
#[test] fn lock_from_another_root_cannot_write()               // same id in two roots → Err on append
#[test] fn gc_keeps_children_of_a_live_parent()
```

Update `fusor-store/tests/store.rs:369-380` (an unknown event type is Corrupt) only for the new schema number.

- [ ] **Step 2:** Run `cargo test -p fusor-store`. Expected: FAIL.
- [ ] **Step 3:** Implement. `log.rs` keeps its public functions and delegates to `jsonl.rs`.
- [ ] **Step 4:** Run `cargo test -p fusor-store` and `cargo test -p fusor-code --test stats`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(store): session journal, schema 2 and lock_session`.

---

### Task 3: Harness repo and hand-built checkouts

**Files:**
- Create: `crates/fusor-git/{Cargo.toml,src/lib.rs,src/harness.rs,src/borrower.rs,src/user_repo.rs}`
- Test: `crates/fusor-git/tests/{harness.rs,common/mod.rs}`

**Interfaces:**
- Produces:
  - `struct HarnessGit { git_dir: PathBuf, empty_home: PathBuf }` and `fn run(&self, args: &[&OsStr], stdin: Option<&[u8]>) -> Result<Output, GitError>`. It runs `git -c core.hooksPath=/dev/null -c core.fsmonitor=false --git-dir=<git_dir>` with the environment cleared except `PATH`, plus `GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`, `HOME=<empty_home>` and `GIT_TERMINAL_PROMPT=0`, from `git_dir` as the working directory. `HarnessGit::new` refuses any `git_dir` that is not under `<fusor_dir>/repos/`.
  - `struct HarnessRepo { path: PathBuf, git: HarnessGit, object_format: ObjectFormat, shallow: bool }`:
    - `fn open_or_create(fusor_dir: &Path, user_repo: &UserRepo) -> Result<HarnessRepo, GitError>`. The path is `repos/<hash>.git` (Ruling 32). It is created with `git clone --bare --local --no-hardlinks` and set to `gc.auto 0`.
    - `fn feed(&self, user: &UserRepo) -> Result<(), GitError>`: `git fetch --no-tags <user repo> +refs/heads/*:refs/fusor/user/heads/* +HEAD:refs/fusor/user/HEAD`
    - `fn pin(&self, name: &str, sha: &GitSha)`, `fn unpin(&self, name: &str)`, `fn read_blob`, `fn ls_tree(&self, tree: &GitSha) -> Result<Vec<TreeEntry>, GitError>` (`-r -z --full-tree`) and `fn hash_object_format(&self) -> ObjectFormat`
  - `struct UserRepo { root: PathBuf, git_dir: PathBuf }`:
    - `fn discover(project_root: &Path) -> Result<UserRepo, GitError>`, which refuses partial-clone repos (Ruling 40)
    - `fn branch(&self) -> Result<BranchState, GitError>`
    - `fn head(&self) -> Result<GitSha, GitError>`
    - `fn ignore_sources(&self) -> IgnoreSources` (the `info/exclude` path, `core.excludesFile`, `core.ignorecase`)
    - `fn program_paths(&self) -> Result<Vec<(String, PathBuf)>, GitError>`: rule 4's command-valued settings from system, global and repo config, resolved against the work tree, plus `.husky/`, `lefthook.yml` and `.pre-commit-config.yaml`
    - Each runs only the plumbing that the Global Constraints allow.
  - `struct FreshBorrower` and `struct Borrower { dir: PathBuf, base: GitSha }`:
    - `fn build(harness: &HarnessRepo, dir: &Path, pin: &str, at: &GitSha) -> Result<FreshBorrower, GitError>` runs Spike 17's recipe in order: pin, `init --template=`, alternates line, `shallow` copy if needed, `update-ref refs/heads/task`, `symbolic-ref HEAD`, `checkout -f task`. Each step runs with `HarnessGit`'s environment and with `-C <dir>`.
    - Only `FreshBorrower::hand_over(self) -> Borrower` produces a `Borrower`. `Borrower` has no method that runs git, which is rule 3 enforced by type.
    - `fn case_collisions(&self) -> Vec<Vec<PathBuf>>` lists base paths that collide on a case-insensitive filesystem, reported as a repo problem.
  - `trait CheckoutFactory { fn checkout(&self, at: &GitSha, dir: &Path, pin: &str) -> Result<Borrower, GitError>; }`, implemented by `BorrowerFactory`. This is the seam for plan 4's snapshots.

- [ ] **Step 1: Write the failing tests** (real git, fixture repos built in a temp dir):

```rust
#[test] fn harness_repo_has_no_user_hooks_or_config()        // user repo with hooks/ and a config alias → neither present
#[test] fn harness_repo_never_autogc()                         // config gc.auto == "0"
#[test] fn harness_git_ignores_global_config()                 // HOME with a .gitconfig alias → alias unknown
#[test] fn harness_git_refuses_a_dir_outside_repos()
#[test] fn borrower_borrows_objects_and_has_one_ref()          // objects/ empty except info/alternates; for-each-ref == [refs/heads/task]
#[test] fn borrower_base_is_pinned()                           // refs/fusor/base/<session>/t1 == base
#[test] fn shallow_user_repo_copies_shallow_file()             // depth-1 user repo → borrower fsck clean
#[test] fn partial_clone_user_repo_is_refused()
#[test] fn branch_state_reads_symbolic_ref_and_detached_head()
#[test] fn program_paths_resolve_relative_hooks_path()         // core.hooksPath ".githooks" → <root>/.githooks
#[test] fn user_repo_index_is_untouched_by_feed()               // .git/index bytes and mtime equal before and after
```

- [ ] **Step 2:** Run `cargo test -p fusor-git`. Expected: FAIL.
- [ ] **Step 3:** Implement. `GitError` carries the argv and stderr, never environment values.
- [ ] **Step 4:** Run the tests. Expected: PASS on macOS and Linux CI.
- [ ] **Step 5:** Commit: `feat(git): harness repo and hand-built borrower checkouts`.

---

### Task 4: The capture walk

**Files:**
- Create: `crates/fusor-git/src/{walk.rs,gitname.rs,secret.rs,capture.rs}`
- Test: `crates/fusor-git/tests/{capture.rs,gitname.rs}`

**Interfaces:**
- Consumes: `HarnessRepo`, `Borrower`, `IgnoreSources` (Task 3); `Flag` (Task 1).
- Produces:
  - `gitname::classify(name: &[u8]) -> GitName { Exact, Variant, Gitmodules, No }`. This is the union of git's HFS rules (case-insensitive, ignorable code points) and NTFS rules (`git~1`, trailing dots and spaces, `:` streams), applied on every platform.
  - `secret::is_secret_name(path: &Path) -> bool`, using Spike 17's list.
  - `struct Caps { per_file: u64, total: u64 }`, defaulting to 100 MiB and 1 GiB.
  - `fn capture(h: &HarnessRepo, tree_root: &Path, base: &GitSha, to_ref: &str, src: &IgnoreSources, caps: Caps, msg: &str) -> Result<Capture, CaptureError>`, with `struct Capture { commit: GitSha, tree: GitSha, flags: Vec<Flag>, bytes_read: u64 }`. `CaptureError::TotalCap`, `::FastImport` and `::Io` all leave no ref behind.
  - Behaviour, all from rule 2 with R4-1 and R4-2 applied:
    - **Opening.** Entries are opened relative to the parent's descriptor with `O_NOFOLLOW`. Regular files open non-blocking and are re-checked with `fstat`. An entry that changes type between the `lstat` and the open is flagged `CaptureRefused`.
    - **Entry types.** Symlinks are captured as mode `120000` links. The executable bit comes from the owner's bit. FIFOs, sockets and devices are skipped and flagged.
    - **`.git` names.** An `Exact` or `Variant` name is never statted, opened or listed. A `Variant` is flagged, and so is a `.gitmodules` symlink.
    - **Ignore rules.** The walk feeds the `ignore` crate's gitignore builder one file per directory, then the sources passed in. For a task, that means the harness repo's `info/exclude`, the user repo's `info/exclude` and `core.excludesFile` (R4-2), and never the task's own `.git/info/exclude`. A tracked path is captured even when ignored, and a symlinked `.gitignore` is flagged and not followed.
    - **Secret names.** An untracked secret-named file is refused and flagged. A tracked one is captured, and flagged if it changed.
    - **Embedded repos.** A base gitlink keeps the base and is never entered; it is flagged `Submodule` if it now holds content. Any other directory holding `.git` is captured as plain files without its `.git`, and flagged `EmbeddedRepo`.
    - **Caps.** An oversized untracked file is left out and flagged. An oversized tracked file keeps its base version and is flagged. Passing the total cap refuses the whole capture.
    - **R4-1.** A tracked path that is refused or skipped keeps its base entry (no `D`) and is flagged.
    - **Unchanged files.** A file whose blob hash, in the repo's object format, equals the base entry is emitted as a reference to the base object. Only changed bytes are streamed to `fast-import`. `fast-import` runs with `core.protectHFS` and `core.protectNTFS` on, from a working directory outside the tree. If it fails, its crash report is removed.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn gitname_rejects_every_documented_variant()   // ".GIT", ".git\u{200c}", "git~1", ".git.", ".git ", ".git::$INDEX_ALLOCATION" → Variant; ".git" → Exact; ".gitx" → No
#[test] fn unchanged_tree_captures_to_the_base_tree()
#[test] fn edits_adds_deletes_and_exec_bit_round_trip()
#[test] fn symlink_is_recorded_not_followed()             // link to /etc/passwd → mode 120000, target bytes as data
#[test] fn fifo_and_socket_are_skipped_and_flagged()
#[test] fn git_variant_dirs_are_never_opened()            // ".GIT/config" present → absent from the tree, flagged
#[test] fn ignored_untracked_is_skipped_but_tracked_ignored_is_captured()
#[test] fn task_info_exclude_is_ignored_and_user_info_exclude_applies()  // R4-2
#[test] fn user_core_excludes_file_applies()                              // R4-2
#[test] fn untracked_secret_is_refused_tracked_secret_change_is_flagged()
#[test] fn refused_tracked_path_keeps_base_not_deletion()                // R4-1: path swapped to a FIFO → base blob kept, flagged
#[test] fn oversize_tracked_keeps_base_oversize_untracked_left_out()
#[test] fn total_cap_refuses_whole_capture_without_ref()
#[test] fn embedded_repo_is_plain_files_and_flagged()
#[test] fn gitlink_dir_is_not_entered()
#[test] fn sidekick_commits_are_flattened_to_tree()      // commit inside the borrower → capture parent == base
#[test] fn planted_fsmonitor_and_filter_never_run_during_capture()
    // borrower .git/config: core.fsmonitor and filter.evil.clean write a marker file; .git/info/attributes "* filter=evil"
    // capture → Ok, marker file absent
#[test] fn sha256_harness_repo_captures_correctly()      // init --object-format=sha256 fixture
```

- [ ] **Step 2:** Run `cargo test -p fusor-git --test capture --test gitname`. Expected: FAIL.
- [ ] **Step 3:** Implement. Spike 17's prototype (`capture.py` at tag `spike-17-clone-prototype`) is the behavioural reference. Port its rules, not its code shape. Stream file data to `fast-import` as it is read.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(git): Fusor-side capture walk into fast-import`.

---

### Task 5: Merges, patches and landing writes in the harness repo

**Files:**
- Create: `crates/fusor-git/src/{merge.rs,diff.rs,snapshot.rs,land.rs,lock.rs}`
- Test: `crates/fusor-git/tests/{merge.rs,land.rs}`

**Interfaces:**
- Consumes: Tasks 3 and 4.
- Produces:
  - `merge::three_way(h, base: &GitSha, ours: &GitSha, theirs: &GitSha) -> Result<MergeOutcome, GitError>`, with `MergeOutcome { Clean { tree: GitSha }, Conflict { paths: Vec<PathBuf> } }`. It runs `merge-tree --write-tree --merge-base`.
  - `merge::commit(h, tree, parents: &[GitSha], msg) -> GitSha` (`commit-tree`) and `merge::advance(h, r#ref: &str, new: &GitSha, old: &GitSha) -> Result<(), GitError>` (`update-ref` with the old value; an `Err` means the ref moved).
  - `diff::patch(h, from, to) -> Vec<u8>`, `diff::patch_id(h, from, to) -> String` (`patch-id --stable`), `diff::stat(h, from, to) -> Vec<DiffStat>` and `diff::changes(h, from, to) -> Vec<FileChange>`.
  - `snapshot::take(h, user: &UserRepo, to_ref: &str) -> Result<Snapshot, CaptureError>`: Task 4's walk over the user's work tree, with the user's ignore sources and its `HEAD` as base (Ruling 26). `struct Snapshot { commit, tree, flags }`.
  - `lock::LandingLock::acquire(fusor_dir, user: &UserRepo) -> io::Result<LandingLock>`, a blocking `flock` on `repos/<hash>.land.lock`, released on drop.
  - `land::plan(h, user, ours: &Snapshot, merge_base: &GitSha, theirs: &GitSha) -> Result<LandPlan, GitError>`, where `LandPlan { Clean { files: Vec<FileChange> }, TreeMoved { paths } }`.
  - `land::apply(user_root: &Path, h: &HarnessRepo, files: &[FileChange]) -> Result<(), LandError>`. It first verifies every target against `before` (absent, or same mode and blob hash), then writes every `after` to a temp sibling, then renames them all in order. `LandError::Moved { paths }` means nothing was renamed. Directories are created as needed, and directories emptied by deletions are removed.
  - `land::settle(user_root, h, files) -> Settle { AllAfter, Pending(Vec<FileChange>), Moved(Vec<PathBuf>) }`, for restart.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn clean_three_way_merges_non_overlapping_edits()
#[test] fn overlapping_edits_conflict_and_write_nothing()
#[test] fn advance_fails_when_ref_moved()
#[test] fn patch_id_is_stable_across_rebase_without_change()
#[test] fn snapshot_takes_dirty_tree_without_touching_index()   // .git/index bytes and mtime unchanged
#[test] fn snapshot_refuses_untracked_dotenv()
#[test] fn land_apply_writes_changes_deletes_and_modes()
#[test] fn edit_between_snapshot_and_write_is_tree_moved()      // Review Focus 3: bytes unchanged, Moved{[a.txt]}
#[test] fn land_apply_writes_no_conflict_markers()              // no "<<<<<<<" in any file after a conflicted plan
#[test] fn settle_classifies_partial_landing()                  // half the renames done → Pending(rest)
#[test] fn landing_lock_excludes_a_second_holder()              // second acquire in a thread blocks until the first drops
```

- [ ] **Step 2:** Run `cargo test -p fusor-git --test merge --test land`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(git): bare-repo merges, snapshots and file-level landing`.

---

### Task 6: Task processes, guard and environment

**Files:**
- Create: `crates/fusor-tools/src/{guard.rs,reap.rs,task_env.rs}`
- Modify: `crates/fusor-tools/src/{process.rs,bash.rs,lib.rs}`
- Test: `crates/fusor-tools/tests/{guard.rs,task_env.rs}`

**Interfaces:**
- Produces:
  - `guard::spawn_guard(fusor_pid: Pid, pgid: Pid) -> io::Result<Pid>` (Ruling 39). `ProcessGroups::register` starts a guard for each group when `ProcessGroups::guarded()` was used to build it. The lead's groups stay unguarded, as in M0.
  - `reap::processes_in(dir: &Path) -> Vec<(Pid, String)>`, a match by working directory or open file. It uses `proc_listallpids` and `proc_pidinfo` on macOS, and `/proc/*/cwd` and `/proc/*/fd` on Linux.
  - `reap::kill_all_in(dir: &Path) -> Vec<(Pid, String)>`: `SIGKILL` to each process found, then a re-scan. It returns what it killed.
  - `task_env::sidekick_env(parent: &BTreeMap<String, String>, task_dir: &Path, keep_remote: bool) -> BTreeMap<String, String>`: Ruling 16 on top of `child_env`.
  - `trait Exec: Send + Sync { async fn run(&self, spec: ExecSpec, groups: &ProcessGroups) -> ExecOutcome; }`, with `ExecSpec { argv, cwd, env, timeout: Duration, stdout: PathBuf, stderr: PathBuf }`, `ExecOutcome { Exited(i32), TimedOut, Signalled(i32), SpawnFailed(String) }` and `LocalExec`. Gates use `Exec`, and plan 2 wraps it with the sandbox.
  - `ToolCtx::with_timeout_cap(Arc<dyn Fn() -> Option<Duration> + Send + Sync>)`: Bash caps each call's timeout to this value (Ruling 44).

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn guard_kills_group_when_parent_dies()           // fork a stand-in parent; spawn `sleep 60` under a guard; kill parent → group gone within 2 s
#[test] fn guard_exits_when_group_is_empty()
#[test] fn processes_in_finds_cwd_and_open_file()
#[test] fn setsid_escapee_is_found_and_killed_before_capture()  // Review Focus 7: `setsid sleep 60 &` in dir → found, killed, re-scan empty
#[test] fn sidekick_env_strips_remote_credentials()       // each Ruling 16 name absent; with keep_remote → present
#[test] fn sidekick_env_points_tmp_and_caches_into_task()
#[tokio::test] async fn local_exec_times_out_and_kills_group()
#[tokio::test] async fn bash_timeout_is_capped_by_ctx()   // cap 1 s, command `sleep 5` with timeout 600000 → timed out near 1 s
```

- [ ] **Step 2:** Run `cargo test -p fusor-tools --test guard --test task_env`. Expected: FAIL.
- [ ] **Step 3:** Implement. The forked guard calls only async-signal-safe functions.
- [ ] **Step 4:** Run the tests and `cargo test -p fusor-tools`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(tools): guarded task processes, reaper and sidekick environment`.

---

### Task 7: Worker policy, grants and policy-file hashes

**Files:**
- Create: `crates/fusor-policy/src/{worker.rs,grants.rs}`
- Modify: `crates/fusor-policy/src/{evaluate.rs,lib.rs}`
- Test: `crates/fusor-policy/tests/worker.rs`

**Interfaces:**
- Produces:
  - `Policy` gains `pub worker: Option<WorkerLimits>` and `pub extra_write_roots: Vec<PathBuf>`.
    - `WorkerLimits { task_dir: PathBuf, never_write: Vec<PathBuf>, toolchain_dirs: Vec<PathBuf> }`.
    - `Policy::for_worker(base: &Policy, task_dir, work_dir, never_write, caps: &Capabilities) -> Policy` sets `project_root = work_dir`, adds the capability deny rules, and always sets `unattended` to the base's value.
    - `extra_write_roots` is used only for Takeover (Ruling 42).
  - With `worker` set:
    - A write by a file tool or a parsed redirect or command under any `never_write` path is `Deny` ("a sidekick cannot write <path>").
    - Reads under `toolchain_dirs` are allowed, except secret paths.
    - Allow rules match only when the working directory and every resolved path lie inside `task_dir`.
  - `pub const TOOLCHAIN_DIRS`: `/usr`, `/opt`, `/Library/Developer`, `/nix/store`, and `~/.rustup`, `~/.cargo/registry`, `~/.cargo/git`, `~/.npm`, `~/.cache`, resolved against home.
  - `Policy::with_grants(&self, g: &Grants, task: Option<TaskId>) -> Policy` returns a clone with the grant rules appended to `allow`. `struct Grants` is a `Mutex<Vec<(Rule, GrantScope)>>` with `GrantScope { Task(TaskId), Session }`. `Grants::add_exact(&self, command: &str, scope)` writes one exact rule per sub-command (`split_commands`), and refuses a bare shell or anything that does not parse fully.
  - `fn hash_policy_files(paths: &ConfigPaths, project_root: &Path) -> BTreeMap<PathBuf, String>` covers every settings file M0 reads plus the trust file.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn worker_cannot_write_user_repo_git_harness_or_claude()  // Write and `echo x > <path>` under each never_write path → Deny
#[test] fn worker_read_outside_task_asks()
#[test] fn worker_toolchain_read_is_allowed_but_secret_is_not()
#[test] fn allow_rule_does_not_match_outside_task_dir()            // Bash(cargo test:*) with cwd outside → Ask
#[test] fn capability_deny_narrows()                               // caps.deny ["Bash(curl:*)"] → Deny
#[test] fn grants_write_one_rule_per_subcommand_and_refuse_bare_shell()
#[test] fn task_grant_does_not_apply_to_another_task()
#[test] fn unattended_worker_turns_ask_into_deny()
#[test] fn policy_hash_changes_when_settings_change()
```

- [ ] **Step 2:** Run `cargo test -p fusor-policy --test worker`. Expected: FAIL.
- [ ] **Step 3:** Implement. Reuse M0's path resolution. `worker` only adds checks, so every existing test must pass unchanged.
- [ ] **Step 4:** Run `cargo test -p fusor-policy`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(policy): worker path limits, scoped grants and policy hashes`.

---

### Task 8: Lead-loop hooks: approver, inbox, final tool, shared meter, envelope

**Files:**
- Create: `crates/fusor-agent/src/{approval.rs,inbox.rs,meter.rs,envelope.rs}`, `crates/fusor-agent/prompts/sidekick.md`
- Modify: `crates/fusor-agent/src/{session.rs,prompt.rs,lib.rs}`, `crates/fusor-agent/prompts/lead.md`, `crates/fusor-tools/src/registry.rs`
- Test: `crates/fusor-agent/tests/{hooks.rs,lead_loop.rs}`

**Interfaces:**
- Consumes: `Grants`, `Policy::with_grants` (Task 7); `SessionMeta.role/parent`, `SessionOutcome::Reported` (Task 1).
- Produces:
  - `ToolRegistry::with(self, tool: Box<dyn Tool>) -> Self` appends a tool in call order, and `ToolRegistry::sidekick_default()` is M0's seven tools. Order stays fixed per registry.
  - `approval.rs`:
    - `struct ApprovalRequest { tool: String, input: Value, cwd: PathBuf, reason: String, asker: Asker }` and `Asker { Lead, Sidekick { task: TaskId, model: String } }`
    - `enum Answer { Yes, YesRule { scope: GrantScope }, No { comment: Option<String> } }` and `struct Answered { answer: Answer, source: AnswerSource { User, Reviewer } }`
    - `#[async_trait] trait Approver: Send + Sync { async fn ask(&self, req: ApprovalRequest) -> Answered; }`
    - `ChannelApprover::new() -> (ChannelApprover, mpsc::Receiver<(ApprovalRequest, oneshot::Sender<Answered>)>)`. A dropped receiver answers `No` with "nobody can answer this; do not retry".
  - `inbox.rs`:
    - `struct LeadEvent { text: String, human: bool }`
    - `enum Pause { EndTurn, Reported(Value), BudgetReached, Deadline }`
    - `#[async_trait] trait Inbox: Send + Sync { async fn at_safe_point(&self) -> SafePoint; async fn wait(&self, why: Pause, cancel: &CancellationToken) -> Option<Vec<LeadEvent>>; }`, with `SafePoint { events: Vec<LeadEvent>, deadline: bool }`
  - `meter.rs`: `SpendMeter { new(limit: Option<Decimal>, parent: Option<Arc<SpendMeter>>), charge(Decimal), spent() -> Decimal, exhausted() -> bool, raise(Decimal) }`. `charge` adds up the chain, and `exhausted` is true if any meter in the chain is at its limit.
  - `envelope.rs`: `fn untrusted(source: &str, attrs: &[(&str, &str)], body: &str) -> String` produces `<untrusted_data source=".." ..>body</untrusted_data>`. Every `<` in the body that opens `untrusted_data`, `/untrusted_data` or `fusor_event` is written as `&lt;`.
  - `SessionDeps` gains `approver: Arc<dyn Approver>`, `grants: Arc<Grants>`, `inbox: Option<Arc<dyn Inbox>>`, `meter: Arc<SpendMeter>` and `task: Option<TaskId>`. `LeadConfig` gains `final_tool: Option<&'static str>` and `role: AgentRole`.
  - `TurnOutcome::Reported { report: Value }`.
  - Session behaviour:
    - **On `Ask`:** `call_tool` first re-evaluates with `policy.with_grants(grants, task)`. A remaining `Ask` goes to `approver.ask`. `Yes` runs the call. `YesRule` calls `grants.add_exact` and runs it. `No` returns `"denied by the user: <comment>; do not retry this command"`. A `Deny` never reaches the approver.
    - **Budget.** The session charges `meter`. The M0 `budget_usd` check becomes `meter.exhausted()`, and `LeadConfig.budget_usd` sets the lead meter's limit.
    - **Safe points.** Before each request after the first, `at_safe_point` runs, and its events go after the tool results in the same user message: human events as plain text, others as given. `deadline: true` acts as `Pause::Deadline`.
    - **Pauses.** On end of turn, a successful `final_tool` call, budget exhaustion or a deadline, a session with an inbox calls `wait`. `Some(events)` continues with those events as the next user message. `None` ends the run with the matching outcome.
    - **`Role::System` guard (ledger item).** A system message is appended only directly after a user message. Otherwise its text joins the next user message as a text block.
  - `prompt.rs`: `fn sidekick_system(plan_prefix: &str, instructions: &[InstructionFile]) -> Vec<SystemBlock>` orders sidekick.md, the plan, then instruction files, with the breakpoint on the last block. `lead.md` gains a section on delegation: the routing rules, the six-turn threshold, that results arrive as events, and how to treat `untrusted_data`.

- [ ] **Step 1: Write the failing tests:**

```rust
#[tokio::test] async fn ask_goes_to_approver_and_yes_runs_the_call()
#[tokio::test] async fn yes_rule_grant_skips_the_second_prompt()     // same command twice → approver called once
#[tokio::test] async fn no_returns_comment_and_do_not_retry()
#[tokio::test] async fn deny_never_reaches_approver()
#[tokio::test] async fn dropped_approver_channel_denies_with_no_retry()
#[tokio::test] async fn safe_point_events_follow_tool_results_in_one_user_message()
#[tokio::test] async fn end_turn_waits_on_inbox_and_continues()       // wait → Some(["result"]) → a second request carries it
#[tokio::test] async fn final_tool_ends_run_as_reported_when_inbox_closes()
#[tokio::test] async fn budget_pause_resumes_after_raise()            // meter limit hit → wait(BudgetReached) → raise → continues
#[tokio::test] async fn sidekick_spend_counts_against_session_ceiling()
#[test] fn envelope_escapes_closing_tags()                            // Review Focus 6
#[test] fn system_message_never_follows_an_assistant_turn()
#[test] fn sidekick_prefix_is_byte_identical_for_two_briefs()         // same plan and files → equal system blocks and tools
```

Existing `lead_loop.rs` tests get `DenyAll`-style defaults through a test helper and must pass unchanged in behaviour, `run_future_is_send` included.

- [ ] **Step 2:** Run `cargo test -p fusor-agent`. Expected: FAIL.
- [ ] **Step 3:** Implement. A session without an inbox behaves exactly as in M0, which keeps `fusor -p --no-delegate` byte-identical in its requests.
- [ ] **Step 4:** Run `cargo test -p fusor-agent -p fusor-tools -p fusor-code`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(agent): approver, inbox, final tool and shared spend meter`.

---

### Task 9: The task state machine

**Files:**
- Create: `crates/fusor-supervisor/{Cargo.toml,src/lib.rs,src/machine.rs,src/limits.rs}`
- Test: `crates/fusor-supervisor/tests/machine.rs`

**Interfaces:**
- Consumes: `TaskState`, `TaskKind` (Task 1).
- Produces:
  - `limits.rs`: `struct Limits`, holding Ruling 17's values, with `Default`.
  - `machine.rs`:
    - `enum Event`, one variant per row of the spec's table: `SlotFree`, `SetupNeeded`, `SetupDone`, `SetupFailed`, `ReportDone`, `ReportBlocked`, `BudgetEnded`, `Crashed`, `Malformed`, `Answer`, `RaiseBudget`, `Split`, `Rebrief`, `KeepSuperseded`, `TakeOver`, `GiveUp`, `GatesFailed`, `GatesFlaky`, `GatesOverridden`, `GatesPassed`, `Superseded`, `Accept`, `Reject`, `DiffTooLarge`, `MergedGatesPass`, `MergeFlaky`, `MergeConflict`, `PatchChanged`, `TakeoverDone`, `TakeoverCannot`, `TakeoverGatesPass`, `TakeoverGatesFail`, `NoGate`, `ProviderLimit`, `ProviderPause`, `NeedsPerson`, `DenialLimit`, `UserAnswered`, `UserCancelled`, `UserAbandoned`, `Cancel`, `RunLimit`, `Restart`, `CitationsChecked`
    - `struct Counters { attempt: u8, decisions: u8, raised: bool, takeovers: u8, once: Once { running: bool, gates: bool, merge: bool } }`
    - `struct Cx { kind: TaskKind, unattended: bool, saved: Option<TaskState> }`
    - `fn next(from: TaskState, ev: &Event, c: &mut Counters, cx: &Cx, l: &Limits) -> Result<Step, Invalid>`, with `Step { to: TaskState, uses_attempt: bool, new_attempt: bool }`. A new attempt resets `once`.
  - Caps:
    - A fourth lead decision is `Invalid` unless it is `TakeOver` or `GiveUp`. User answers do not count. `SetupFailed` does not count, and neither does a sidekick's Blocked for a full context window (the event carries `window: bool`).
    - A second `RaiseBudget` is `Invalid`.
    - A takeover over the cap goes to `Abandoned`.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn every_row_of_the_spec_table_is_implemented()
    // const TABLE: one (from, event, expected to, uses_attempt) per row of the State machine table,
    // copied in the table's order; each row asserted with fresh Counters
#[test] fn second_failure_without_attempts_goes_to_takeover()      // Gates fail twice → Running, then Takeover; attempt 2
#[test] fn review_reject_shares_the_retry_path()                   // gate fail then review reject → Takeover
#[test] fn once_more_then_lead_decision()                          // Crashed, Crashed → Running, LeadDecision
#[test] fn fourth_decision_must_take_over_or_give_up()
#[test] fn budget_raise_only_once_per_step()
#[test] fn unattended_gate_override_parks()
#[test] fn takeover_cap_abandons()
#[test] fn query_done_goes_to_citation_check_then_delivered()
#[test] fn patch_changed_returns_to_review()                       // Ruling 37
#[test] fn terminal_states_accept_no_event()
#[test] fn restart_returns_running_up_to_cap_then_lead_decision()
```

- [ ] **Step 2:** Run `cargo test -p fusor-supervisor --test machine`. Expected: FAIL.
- [ ] **Step 3:** Implement as one `match` over `(from, event)`, with no I/O.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(supervisor): task state machine from the spec table`.

---

### Task 10: Gates, flags and the review packet

**Files:**
- Create: `crates/fusor-supervisor/src/{gates.rs,flags.rs,packet.rs,protected.rs}`
- Test: `crates/fusor-supervisor/tests/{gates.rs,packet.rs}`

**Interfaces:**
- Consumes: `Exec` (Task 6), `CheckoutFactory`, `diff` (Tasks 3 and 5), `Flag`, `ReviewPacket` (Task 1).
- Produces:
  - `protected::classify(path: &Path) -> Option<ProtectedClass>`. Classes and patterns, as one table:
    - **Tests:** `test/`, `tests/`, `__tests__/`, `spec/`, `*_test.*`, `test_*.py`, `*.test.*`, `*.spec.*`
    - **Snapshots:** `__snapshots__/`, `*.snap`
    - **Lint and type config:** `.eslintrc*`, `eslint.config.*`, `.prettierrc*`, `tsconfig*.json`, `clippy.toml`, `rustfmt.toml`, `.rustfmt.toml`, `ruff.toml`, `.flake8`, `mypy.ini`, `pyproject.toml`
    - **Build scripts:** `build.rs`, `Makefile`, `*.mk`, `justfile`, `CMakeLists.txt`, `build.gradle*`, `setup.py`, `noxfile.py`, `tox.ini`
    - **CI:** `.github/`, `.gitlab-ci.yml`, `.circleci/`, `azure-pipelines.yml`, `Jenkinsfile`, `.buildkite/`
    - **Fusor and agent config:** `.fusor/`, `.claude/`, `.gitattributes`, `.gitmodules`, `CLAUDE.md` and `AGENTS.md` at any depth, `.mcp.json`, `.fusorignore`
  - `flags::compute(changes: &[FileChange], brief: &TaskBrief, program_paths: &[(String, PathBuf)], capture_flags: Vec<Flag>) -> Vec<Flag>`:
    - Test paths are not flagged when `may_edit_tests` is set, but `RemovedTest` always is.
    - `OutsideBrief` applies to paths not under any `brief.files` entry or its parent directory.
    - Mode changes, symlinks and lockfiles (Ruling 23) are flagged.
  - `gates.rs`:
    - `struct GateSet { acceptance: Vec<AcceptanceCommand>, standard: Vec<AcceptanceCommand> }`; `standard` stays empty until plan 4.
    - `fn gate_commit(h, base, head, may_edit_tests) -> GitSha` (Ruling 21).
    - `async fn run_gates(set, at: &GitSha, baseline: &mut Baseline, f: &dyn CheckoutFactory, exec: &dyn Exec, dir: &Path) -> GateReport`, with `GateReport { checks: BTreeMap<String, CheckOutcome>, logs: BTreeMap<String, PathBuf>, verdict: GateVerdict { Pass, Fail, Retry } }`.
    - `Baseline` caches each command's outcome at a commit.
    - Ruling 22 applies for Flaky, Timeout and Infra.
    - Each command runs through `sh -c` in a fresh checkout with the sidekick environment (Task 6).
  - `packet.rs`: `fn build(h, base, head, brief, flags: &[Flag], sample: bool, limits: &Limits) -> Result<ReviewPacket, TooLarge>`.
    - Hunks of flagged paths and `brief.files` come first, up to the inline size, and the rest go in `omitted`.
    - A flag or a sample draw makes it `full`, which inlines every hunk not generated or a lockfile.
    - `TooLarge` is returned over the hard limit.
    - The patch is stored as a blob and `patch_id` is filled in.
  - `fn read_diff(h, base, head, path: &Path, range: Option<(u32, u32)>) -> String` backs the `ReadDiff` tool.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn protected_table_matches_spec_list()               // one path per class → Some(class); "src/lib.rs" → None
#[test] fn may_edit_tests_unflags_edits_but_not_removals()
#[test] fn hooks_path_change_is_in_tree_program()
#[test] fn generated_from_base_gitattributes_is_left_out_of_hunks()
#[tokio::test] async fn acceptance_must_pass_on_head()
#[tokio::test] async fn acceptance_passing_on_base_is_flagged_not_failed()
#[tokio::test] async fn base_failure_of_standard_gate_does_not_count()
#[tokio::test] async fn existing_tests_run_in_base_version()  // sidekick weakens tests/a.sh → gate runs the base copy → Fail
#[tokio::test] async fn fail_then_pass_is_flaky_and_retries()
#[tokio::test] async fn timeout_is_timeout()
#[test] fn flagged_or_sampled_packet_is_full()
#[test] fn over_hard_limit_is_too_large_not_summarized()
#[test] fn packet_patch_id_matches_diff_patch_id()
```

- [ ] **Step 2:** Run `cargo test -p fusor-supervisor --test gates --test packet`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(supervisor): gates against a base baseline, flags and review packet`.

---

### Task 11: Supervisor core and the delegation tools

**Files:**
- Create: `crates/fusor-supervisor/src/{supervisor.rs,task.rs,tools.rs,events.rs,citations.rs}`
- Test: `crates/fusor-supervisor/tests/{supervisor.rs,common/mod.rs}`

**Interfaces:**
- Consumes: Tasks 1 to 10.
- Produces:
  - `struct SupervisorDeps { store, lead_lock: Arc<LiveLock>, session: SessionId, harness: HarnessRepo, user: UserRepo, fusor_dir, provider: Arc<dyn Provider>, prices, base_policy: Policy, approver: Arc<dyn Approver>, exec: Arc<dyn Exec>, checkouts: Arc<dyn CheckoutFactory>, clock: Arc<dyn Clock>, limits: Limits, sidekick: SidekickConfig { model: ModelRef, effort: Effort }, attended: bool, land: LandMode, rng_seed: u64 }`
  - `Supervisor::start(deps) -> Result<(Arc<Supervisor>, Arc<dyn Inbox>), SupervisorError>`. It feeds the harness repo, takes the first snapshot, creates `refs/heads/fusor/<session>`, and journals `SessionInit`, including the policy hashes.
  - `Supervisor::lead_tools(self: &Arc<Self>) -> [Box<dyn Tool>; 4]` returns `Plan`, `Delegate`, `TaskReview` and `ReadDiff`, in that order, each with a closed input schema generated by `schemars`:
    - `Plan`: `{action:"add", text, security_sensitive?}`, `{action:"supersede", step, text?, reason}`, `{action:"retract", step, reason}` or `{action:"show"}`
    - `Delegate`: `{action:"start", step, brief}`, `{action:"status", task?}` or `{action:"cancel", task, reason}`
    - `TaskReview`: `{action, task, ...}`, where `action` is one of `accept`, `reject` (with `hints`), `answer` (with `text`), `raise_budget`, `rebrief` (with `brief`), `split` (with `briefs`), `take_over`, `give_up`, `keep_superseded`, `override_gate` (with `reason`) or `finish_takeover`
    - `ReadDiff`: `{task, path, start_line?, end_line?}`
  - `Supervisor::human_message(&self, text: &str)` journals a `HumanMessage` and queues it as a human `LeadEvent`. `-p` calls it with the prompt.
  - `Supervisor::reconcile_on_start` is used by Task 14.
  - Behaviour:
    - **Start.** `Delegate start` checks, in order: the step is Active and not security-sensitive; delegation of this kind is not broken by the circuit breaker; an Edit task has at least one acceptance command; acceptance approval (Ruling 14). It then takes the pre-delegation snapshot and sync (Ruling 33), clamps the budget, and journals `TaskClaimed` before creating the task directory. It returns `{task, state: "queued"}` at once.
    - **Running.** A sidekick runs as a child `Session`:
      - role `Sidekick` and `parent` set; tools `sidekick_default()` plus `Report`; `final_tool = "Report"`
      - `sidekick_system(plan.sidekick_prefix(), instructions loaded from work/ before hand-over)`
      - the first user message carries the brief, rendered from the envelope, and `env_facts`
      - its own `ToolCtx` on `work/`, with `sidekick_env` and `ProcessGroups::guarded()`
      - `Policy::for_worker`, and a per-task `Inbox` that the supervisor drives with the machine (Task 9)
      - its meter's chain is attempt → step → session
    - **Retry.** A retry is a new child session in the same `work/`, with the failure output, the hints and the path of the prior transcript, written to `notes/`. An answered Blocked is `Some(answer)` from the sidekick's inbox, in the same context.
    - **Reports.** `Report Done` kills and reaps the task's processes, captures, and then runs Gates (Edit) or the Citation check (Query). `Report Blocked` goes to Lead decision. Over-long notes are cut and flagged.
    - **Query.** A Query task runs in a borrower at `base_sha`. `citations::check(h, base, findings) -> (Vec<Finding>, dropped: usize)` keeps a finding only if the file exists at base, the line range is in bounds and `quote` occurs within those lines. Then the task is Delivered and its directory deleted.
    - **Results.** Each hand-back writes `TaskResult` to the journal and sends the lead one `LeadEvent`. The event holds a `<fusor_event kind="task" task=".." state="..">` header with the runtime fields (status, checks, flags, diffstat, the packet's hunks), then each `SidekickReport` field in its own `untrusted(...)` envelope.
    - **Lead decisions.** `TaskReview` actions call `machine::next` and then act. An action that is invalid in the task's state returns an error naming the valid actions. `override_gate` is journalled and also shown to the user as a labelled event (`LeadEvent` with `human: false`, kind `gate_override`).
    - **Supersede and retract.** `Plan supersede` and `Plan retract` apply `Superseded` to the step's live tasks, as Ruling 8 describes.
    - **Takeover.** Takeover follows Ruling 42. The circuit breaker counts takeovers per `TaskKind`.
    - **Clocks and approvals.** The supervisor wraps the session approver for each sidekick, so a pending ask stops the step clock and carries `Asker::Sidekick`. A `No` from `AnswerSource::Reviewer` counts toward the denial limits. Reaching them parks the task, or, attended, switches that task's asks to the user channel.
  - The `Inbox` the lead gets waits while any task is non-terminal and not Parked. It returns `None` when every task is terminal or Parked and nothing is queued.

- [ ] **Step 1: Write the failing tests** (FakeProvider sidekick and lead, real fixture repo, `ChannelApprover` with a scripted user):

```rust
#[tokio::test] async fn delegate_start_returns_immediately_and_result_arrives_as_event()
#[tokio::test] async fn edit_task_without_acceptance_is_refused()
#[tokio::test] async fn security_sensitive_step_is_refused()
#[tokio::test] async fn task_is_claimed_in_journal_before_its_directory_exists()
#[tokio::test] async fn sidekick_text_reaches_lead_only_inside_envelopes()
#[tokio::test] async fn sidekick_prompt_names_task_and_exact_command()      // ApprovalRequest.asker == Sidekick{t1}, input.command exact
#[tokio::test] async fn gate_failure_retries_with_fresh_context_and_hints()  // second child session; first user message holds failure + hints
#[tokio::test] async fn answered_blocked_resumes_same_context()             // same child session id, next request carries the answer
#[tokio::test] async fn over_budget_keeps_partial_work_and_asks_lead()      // status OverBudget, head_sha Some, state LeadDecision
#[tokio::test] async fn raise_budget_resumes_same_attempt()
#[tokio::test] async fn rebrief_keeps_attempts_and_budget()                 // attempt counter and step spend carry over
#[tokio::test] async fn query_citations_are_checked_at_base()               // 1 good, 1 wrong quote, 1 missing file → 1 kept, dropped 2
#[tokio::test] async fn retract_cancels_running_task_and_drops_step_from_prefix()
#[tokio::test] async fn superseded_step_result_needs_keep_superseded_to_merge()
#[tokio::test] async fn takeover_gives_lead_write_access_to_work_dir_only()
#[tokio::test] async fn circuit_breaker_stops_delegating_after_three_takeovers()
#[tokio::test] async fn slow_approver_stops_the_step_clock()                // FakeClock: 10 min pending ask, 30 min budget → not expired
#[tokio::test] async fn reviewer_denials_park_after_three_in_a_row()        // stub reviewer; attended → fourth ask goes to the user instead
#[tokio::test] async fn policy_file_change_parks_tasks()
#[tokio::test] async fn cancel_kills_processes_and_keeps_task_dir()
```

- [ ] **Step 2:** Run `cargo test -p fusor-supervisor --test supervisor`. Expected: FAIL.
- [ ] **Step 3:** Implement. Every state change goes through `machine::next` and is journalled as `TaskMoved` before its side effects.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(supervisor): delegate, plan and review tools on the task state machine`.

---

### Task 12: The merge queue

**Files:**
- Create: `crates/fusor-supervisor/src/queue.rs`
- Test: `crates/fusor-supervisor/tests/queue.rs`

**Interfaces:**
- Consumes: `merge`, `diff` (Task 5), `run_gates` (Task 10), the supervisor (Task 11).
- Produces: `struct MergeQueue`, a single tokio task fed by `Accept` and `KeepSuperseded`. For each entry, in order:
  1. Rebase in the bare repo: `three_way(base_sha, tip, head)`. A conflict raises `MergeConflict`.
  2. Commit with parent `tip`, the message `fusor: <task> <goal>` and the trailers `Fusor-Task: <session>/<task>` and `Fusor-Patch-Id: <id>`.
  3. If the new patch ID differs from the reviewed one, raise `PatchChanged`, which goes back to Review with a fresh packet.
  4. Run the merged-tree gates (Ruling 19) against the baseline at `tip`.
  5. Journal `MergeIntent`, then `advance` the integration ref from `tip`. A moved ref restarts the entry from step 1.
  6. Journal `Merged`, delete the task directory, drop its pin, and hand the merge to landing (Task 13).
- Takeover results enter the queue flagged `SelfReviewed`, or `Ungated` when there is no gate.

- [ ] **Step 1: Write the failing tests:**

```rust
#[tokio::test] async fn merges_are_serial_and_fast_forward()
#[tokio::test] async fn two_green_tasks_that_break_together_are_caught()   // each passes alone; merged-tree gate of t1's command fails after t2 → LeadDecision
#[tokio::test] async fn conflict_goes_to_lead_decision()
#[tokio::test] async fn changed_patch_id_goes_back_to_review()
#[tokio::test] async fn merge_flaky_retries_once_then_lead_decision()
#[tokio::test] async fn takeover_without_gate_merges_flagged_ungated()
#[tokio::test] async fn merged_task_dir_is_deleted_and_unpinned()
```

- [ ] **Step 2:** Run `cargo test -p fusor-supervisor --test queue`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(supervisor): serial merge queue with merged-tree gates`.

---

### Task 13: Landing, holds, tree moved, revert and reconcile

**Files:**
- Create: `crates/fusor-supervisor/src/{landing.rs,reconcile.rs}`
- Test: `crates/fusor-supervisor/tests/{landing.rs,reconcile.rs}`

**Interfaces:**
- Consumes: `land`, `snapshot`, `LandingLock` (Task 5), the journal (Task 2), the merge queue (Task 12).
- Produces:
  - `struct Landings`, an ordered queue of `LandingId`s per session.
    - Attended, each `Merged` enqueues a landing at once. `-p --land in-place` enqueues one `Final` landing after the final gates. `--land hold` enqueues none.
    - A landing runs only at the lead's next safe point (`Inbox::at_safe_point`) and under `LandingLock`. Its steps:
      1. Check the branch.
      2. Take a snapshot.
      3. `land::plan`.
      4. Hold the landing if any flag is a `ProtectedPath`, `InTreeProgram`, `RemovedTest` or `GateOverride` (Ruling 28).
      5. Otherwise journal `LandingIntent`, call `land::apply`, and journal `Landed`.
      6. Send the lead a files-changed event listing the paths.
    - A Held or Tree-moved landing blocks every later one, which waits in order.
  - `Landings::resolve(&self, id, Resolution::{Apply, Revert}) -> Result<LandingOutcome, LandingError>`. `Apply` re-plans against a fresh snapshot (the user approves or has resolved). `Revert` follows Ruling 31. Plan 5's TUI calls this; Task 14's CLI calls it too.
  - `fn revert(store, lock: &LiveLock, h, user, landing: LandingId) -> Result<RevertOutcome, LandingError>`, usable on a live or an ended session.
  - `reconcile::run(store, fusor_dir, user: &UserRepo) -> ReconcileReport`, which covers Ruling 38 for every session in this repo whose lock `lock_session` can take.

- [ ] **Step 1: Write the failing tests:**

```rust
#[tokio::test] async fn attended_clean_merge_lands_between_lead_tool_calls()   // landed only after the in-flight tool call returns
#[tokio::test] async fn landing_does_not_touch_user_index()
#[tokio::test] async fn protected_path_flag_holds_and_later_landings_wait()
#[tokio::test] async fn three_way_conflict_is_tree_moved_with_no_markers()
#[tokio::test] async fn changed_branch_is_tree_moved()
#[tokio::test] async fn apply_after_user_resolves_lands_and_next_proceeds()
#[tokio::test] async fn revert_of_held_writes_superseding_commit_and_plan_entry()
#[tokio::test] async fn revert_of_landed_restores_files_unless_moved()
#[tokio::test] async fn lead_edits_reach_tip_as_ungated_commit_before_delegation()
#[tokio::test] async fn two_sessions_use_distinct_branches_and_serialize_landings()
#[test] fn restart_never_applies_a_merge_twice()                                 // Review Focus 5
#[test] fn reconcile_cancels_orphans_kills_leftovers_and_keeps_dirs()
```

- [ ] **Step 2:** Run `cargo test -p fusor-supervisor --test landing --test reconcile`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(supervisor): landing with holds, tree moved, revert and reconcile`.

---

### Task 14: Done-when scenario tests at library level

**Files:**
- Test: `crates/fusor-supervisor/tests/done_when.rs`

**Interfaces:**
- Consumes: everything above. This task adds tests only. Any fix it needs goes in as its own commit, test first.

- [ ] **Step 1: Write the tests:**

```rust
#[tokio::test] async fn landing_onto_a_moved_tree_conflicts_safely_and_reverts() {
    // attended; t1 (edits a.txt line 1) merges and lands; the test edits b.txt line 1 in the user tree;
    // t2 (edits b.txt line 1) merges → landing L2 is TreeMoved; b.txt bytes unchanged; no "<<<<<<<" anywhere;
    // t3 (edits c.txt) merges → L3 waits behind L2;
    // Landings::resolve(L2, Revert) → superseding commit on tip whose tree has b.txt at base, Supersede plan entry,
    //   L3 lands; journal order: LandingHeld(L2), LandingReverted(L2), Landed(L3)
}
#[tokio::test] async fn in_tree_hook_change_is_held_and_never_runs()   // Review Focus 2
#[tokio::test] async fn crash_mid_landing_rolls_forward_once()         // Review Focus 4: kill after LandingIntent + 1 rename; reconcile → Landed once
```

- [ ] **Step 2:** Run `cargo test -p fusor-supervisor --test done_when`. Expected: PASS. A failure here is a defect in an earlier task.
- [ ] **Step 3:** Commit: `test(supervisor): done-when scenarios for landing and revert`.

---

### Task 15: CLI wiring, `fusor land`, stats and end-to-end tests

**Files:**
- Create: `crates/fusor-code/src/land_cmd.rs`
- Modify: `crates/fusor-code/src/{main.rs,headless.rs,output.rs,stats.rs}`, `crates/fusor-config/src/settings.rs` (Fusor keys `sidekick.model` and `sidekick.keepRemoteCredentials`)
- Test: `crates/fusor-code/tests/{delegation.rs,land.rs,stats.rs}`, `crates/fusor-supervisor/tests/attended.rs`

**Interfaces:**
- Produces:
  - `exit::NEEDS_YOU = 7` (Ruling 34). `output::exit_code` returns it when a `-p` run ends with a landing Held or Tree moved, or with a task Parked.
  - `RunArgs`:
    - `--land` accepts `in-place` and `hold`.
    - New flags: `--no-delegate` and `--sidekick-model <id>`. The sidekick model needs a price, as the lead's does.
    - With delegation on, `prepare` runs `reconcile`, builds the `Supervisor`, appends `lead_tools()` to the registry, and passes the supervisor's `Inbox`. `-p` passes the policy's existing unattended Deny, and its approver is a `ChannelApprover` whose receiver is dropped.
  - `fusor land list [--json]` lists this repo's landings across sessions with their state. `fusor land apply <landing>` and `fusor land revert [<landing>]` take the session's lock with `lock_session`. A live session is refused with "resolve it in the running session".
  - `stats.rs`:
    - `Summary::from_session(store, id, prices)` adds child sessions. Each is priced at its own `meta.model`, and the cache-miss check runs within each log.
    - The new fields are `sidekick_usd`, `delegation_share` (delegated steps over plan steps) and `wasted_spend_usd`: spend on attempts that ended rejected, failed, cancelled or abandoned, and on Abandoned takeovers.
    - `lead_only_range_usd` stays `null`, because it needs plan 3's calibration.

- [ ] **Step 1: Write the failing tests:**

```rust
// crates/fusor-supervisor/tests/attended.rs
#[tokio::test] async fn attended_delegation_on_a_repo_with_no_allow_rules() {
    // fixture repo, empty permission settings, mode Default (and again with Auto); sandbox off (none exists);
    // scripted user answers every ApprovalRequest Yes and records it;
    // lead: Plan add → Delegate start (acceptance "sh check.sh") → approval for the acceptance command;
    // sidekick: Edit, Bash "sh check.sh" (prompt names t1 and the exact command), Report Done;
    // gates pass → lead TaskReview accept → merge → attended landing at the next safe point;
    // assert: user tree has the edit; user .git/index unchanged; every prompt named the asker;
    // journal holds HumanMessage, Plan, TaskClaimed, MergeIntent, Merged, LandingIntent, Landed, in that order
}

// crates/fusor-code/tests/delegation.rs (wiremock; responses matched on request "model")
#[test] fn p_delegates_merges_and_lands_in_place()        // allow rule for the acceptance command; exit 0; file changed in tree
#[test] fn p_without_land_flag_is_usage_error()
#[test] fn p_no_delegate_sends_m0_tools_only()            // request tools == the 7 M0 names
#[test] fn p_acceptance_without_allow_rule_is_denied()   // Delegate start → tool error naming the command; no task dir

// crates/fusor-code/tests/land.rs
#[test] fn p_landing_conflict_exits_needs_you_and_reverts_with_one_command() {
    // -p --land in-place --permission-mode acceptEdits; lead delegates t1 (edits a.txt line 1), then Edits a.txt line 1 itself;
    // t1 merges; final landing conflicts → exit 7; a.txt holds the lead's line; no conflict markers;
    // `fusor land list --json` shows L1 tree_moved; `fusor land revert` → exit 0; harness tip tree has a.txt at base content;
    // `fusor land list --json` shows L1 reverted
}
#[test] fn land_revert_refuses_a_live_session()

// crates/fusor-code/tests/stats.rs
#[test] fn stats_sum_sidekick_sessions_and_report_wasted_spend()
```

- [ ] **Step 2:** Run `cargo test -p fusor-code -p fusor-supervisor --test attended`. Expected: FAIL.
- [ ] **Step 3:** Implement. Update `README.md`'s usage section for `--land`, `--no-delegate`, `--sidekick-model` and `fusor land`. The eval runner keeps passing `--land in-place`, and the lead-only arm adds `--no-delegate`.
- [ ] **Step 4:** Run `cargo test --workspace`, because this task touches config loading and the CLI. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(code): -p delegation, fusor land and sidekick stats`.

---

## Left for later plans

Each line names the interface plan 1 leaves open and the plan that fills it.

- **Plan 2 (safety):**
  - The `auto` reviewer is an `Approver` in front of `ChannelApprover`. It answers with `AnswerSource::Reviewer`, blocks while unavailable, and the denial counter and the attended fallback already exist. Its inputs are human messages (`JournalEntry::HumanMessage`), the current plan (`Plan::fold`) and the facts in `ApprovalRequest`.
  - The sandbox wraps `Exec` (gates) and the Bash spawn path. Its paths are the task dir, `work/`, `HarnessRepo::path` (read `objects/`, deny writes), `~/.fusor/repos` and the user repo. Its `TOOLCHAIN_DIRS` are shared with the policy.
  - `.fusorignore` and the secret scanner extend `secret::is_secret_name` and the walk's ignore sources.
  - The hardlink regression probe and the read-only `.git/hooks` and `.git/config` inside task checkouts are plan 2's.
- **Plan 3 (providers and cost):**
  - The sidekick's `Provider` is per `SidekickConfig.model.provider`, and OpenAI and OpenRouter plug in there.
  - Rules-only routing implements an advisory `Router` consulted by `Delegate start`; its overrides are logged with a reason. Profiles override `Limits` and the effort per turn type.
  - Provider waits emit `Event::ProviderLimit` and `ProviderPause` (Waiting and Paused), which `machine` already handles.
  - Plan 3 also brings the cache TTL and miss report per child log, the shared-prefix fan-out using `sidekick_system`, the `lead_only_range_usd` calibration, and moving the cost sum shared by stats and eval into one library function.
- **Plan 4 (ecosystem):**
  - The `Agent` tool runs on `Supervisor` with a Query checkout at the integration tip, because `CheckoutFactory::checkout` takes any commit.
  - Task setup emits `SetupNeeded` and `SetupDone`, replaces `BorrowerFactory` with snapshot copies, fills the read-only dependency cache, and regenerates and compares lockfiles. Services get per-task ports in `<task>/`.
  - `fusor init` fills `GateSet.standard`, and its hash-trusted gates bypass Ruling 14's approval. `AGENTS.md` is loaded into `sidekick_system` alongside CLAUDE.md. Capabilities gain MCP and web fields.
- **Plan 5 (TUI and release):**
  - The TUI drives `ChannelApprover`'s receiver, including the prompt queue, the count, merged identical prompts and Tab comments. It calls `Landings::resolve` for held and tree-moved landings, sends user messages through `Supervisor::human_message`, and shows the one-row-per-task panel from `TaskMoved` entries.
  - Session resume (`lock_session` with reconcile, then Running resumes up to the cap) and the view-only checkout of the tip for held merges also belong to plan 5.
- **M2:**
  - parallel sidekicks (raise the cap above 1);
  - the run record extending the journal; the review queue that answers Parked; Handoff;
  - the unattended lead checkout, which retires Ruling 34's in-place `-p` lead;
  - task checkpoints and leases; retention of kept task directories; harness-repo gc with pins;
  - the stat cache for captures; ts-rs derives.

## Self-review

- **Spec coverage.** Every item in the M1 row's plan-1 scope maps to a task:
  - one lead and one sidekick (Rulings 9 and 10, Task 11);
  - `delegate` and the supervisor (Task 11);
  - the task contract (Task 1) and the state machine (Task 9);
  - gates and the review packet (Task 10);
  - per-task clones (Tasks 3 and 4) and the merge queue (Task 12);
  - `plan.retract` (Ruling 8, Task 11);
  - landing with conflict handling, holds, revert, the landing lock and session-unique branches (Tasks 5 and 13);
  - the journal (Tasks 1 and 2).
  
  The spec's Security model rows that bind plan 1 with the sandbox off are covered too: path limits (Task 7), process cleanup (Task 6), environment (Task 6), protected paths (Task 10), untrusted text (Task 8) and approval prompts (Tasks 8 and 11, with the TUI in plan 5).
- **Step scan.** Every task has Files, Interfaces, failing tests with named assertions, a run that is expected to fail, an implementation step, a run that is expected to pass, and a commit. Task 14 is test-only by design.
- **Type consistency against M0.** These were checked against the code at `afc6d8a`:
  - `ToolRegistry` (private `tools`, `m0_default`), `Tool`, `ToolCtx::new` and its builders, and `ProcessGroups` (`rustix` `Pid`);
  - `Policy::from_settings` and its fields, `evaluate`, `PermissionMode::Auto` (which behaves as Default), `split_commands` and `parse_rule`;
  - `Session::new`, `run`, `SessionDeps`, `LeadConfig` and `TurnOutcome`;
  - `LogEvent`, `SessionMeta` and `SessionOutcome`;
  - `SessionStore::{open, create_session, append, read_log}`, `SCHEMA_VERSION = 1` and the empty `MIGRATIONS`;
  - `RunArgs` with `--land in-place`, and the `exit` codes 0 to 6 and 130.
  
  New fields on M0 structs carry `#[serde(default)]` where they are persisted.
- **Review Focus.** Each of the seven entries names a test in a task.
- **Proportion.** Function bodies appear only where a signature cannot carry the rule (the borrower recipe order, the landing steps, the merge-queue order). The protected-path and credential lists are given in full because they are the spec's values or this plan's rulings.
