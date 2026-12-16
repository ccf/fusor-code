# ChatGPT sign-in, step 4: cost, and the prompts

**Spec:** `docs/specs/2026-12-15-chatgpt-sign-in.md` as amended on 2026-12-16: build order step 4, section 7 in full, and sections 1 ("The promise"), 5 ("Left out"), 6 ("Prices") and 10 ("Words used here", "Keys").
**Earlier plans:** `docs/plans/2026-12-15-chatgpt-sign-in-step-1.md`, `-step-2.md` and `2026-12-16-chatgpt-sign-in-step-3.md`. Steps 1 to 3 are merged. Where the merged code differs from those plans, the code wins.
**Base commit:** `6c4c58f` on `main`. Every file and line reference below was read at that commit.
**Shape:** seven pull requests, 4a to 4g, built in that order. Each builds and passes alone. Each has its own base, files, tasks, tests, commands, out-of-scope list and reviewer list below, so each can be handed to a builder alone.

| Part | What it adds | Tasks | Base | Code | Tests | Total | With the usual overrun |
|---|---|---|---|---|---|---|---|
| 4a | The billing mark and the nullable `max_tokens` in the log's types. A provider reports its access. The wrapper forwards it. Reading a log skips marked attempts. The meter's plan flag. | 4a.1 to 4a.5 | `6c4c58f` | about 170 | about 380 | about 550 | about 750 |
| 4b | Sums and displays: `fusor stats`, the cost line, the `-p` JSON, the spend text, the session picker. | 4b.1 to 4b.4 | `main` after 4a | about 260 | about 430 | about 690 | about 950 |
| 4c | The supervisor: the stop, closed delegation, the reopen, the move to the key, the report, the journal entries, the task row. | 4c.1 to 4c.4 | `main` after 4b | about 260 | about 560 | about 820 | about 1,100 |
| 4d | Unattended runs: the one stderr line, the JSON field, the hints, `docs/headless.md`. | 4d.1 and 4d.2 | `main` after 4c | about 155 | about 230 | about 385 | about 520 |
| 4e | The session loop: marking each request, a lead that waits in a chat, the access switch. | 4e.1 to 4e.3 | `main` after 4d | about 130 | about 470 | about 600 | about 820 |
| 4f | The chat's row for both prompts, its keys, `not now`, `try again`, and the lead's wait. | 4f.1 to 4f.4 | `main` after 4e | about 420 | about 600 | about 1,020 | up to the 1,300 stop |
| 4g | The key choice: the hooks, the key provider, the second confirmation, the guard. | 4g.1 to 4g.3 | `main` after 4f | about 190 | about 420 | about 610 | about 850 |

**Where the sizes come from.** Step 4 is about 4,700 changed lines by this count, tests included. That is over three times the 1,300 limit, so it is split.

- **How tests are counted.** A test that runs a scripted session takes 30 to 50 lines in this repository. A test that starts a supervisor takes 40 to 70. A test of a pure function takes 10 to 25. The test columns use those sizes and the test lists below.
- **The last column** adds about a third. Earlier parts of this work came in 30 to 50 per cent over.
- **The stop.** No pull request should pass about 1,300 changed lines. A builder whose part passes 1,300 stops and reports; the builder does not trim tests to fit. Only 4f is near it. Its cut would be between Tasks 4f.2 and 4f.3. The cut is not made in advance; the lead decides when a builder reports.
- **Why this order.** The parts that touch the session loop (4e) and the chat's key handling (4f, 4g) come last and are the smallest the design allows. A separate track is changing the same files. See "Merge order with the model picker's track".

**The seams.** 4a changes types and readers; nothing writes a mark. 4b changes what is summed and shown; a log with no mark gives the bytes it gave before. 4c gives the supervisor its stop; only a provider that reports plan access can cause one. 4d prints what 4c reports. 4e makes the session write the mark and lets a lead wait. 4f shows the prompts. 4g adds the one answer that changes who pays.

**Where each spec test lives.** The spec names twenty tests for step 4. One is not built (correction 14). Some must be two tests of one name, because no single crate can see both halves.

| Spec test | Part | File |
|---|---|---|
| `a_metered_record_is_unchanged` | 4a | `crates/fusor-protocol/tests/serde.rs` |
| `a_resumed_session_prices_no_plan_attempt` | 4a | `crates/fusor-agent/tests/rebuild.rs` |
| `a_plan_turn_or_failed_plan_attempt_adds_nothing_to_any_dollar_sum` | 4b and 4e | `crates/fusor-code/src/stats.rs`; `crates/fusor-agent/tests/lead_loop.rs` |
| `a_plan_model_without_a_price_row_leaves_the_total_a_number` | 4b | `crates/fusor-code/src/stats.rs` |
| `no_output_shows_a_dollar_figure_for_a_plan_model` | 4b | `crates/fusor-code/src/stats.rs` |
| `a_plan_pause_pauses_the_task_and_the_lead_carries_on` | 4c | `crates/fusor-supervisor/tests/plan_access.rs` |
| `delegation_to_a_plan_sidekick_is_refused_after_a_plan_pause_and_the_lead_may_do_the_work` | 4c | the same file |
| `after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again` | 4c and 4f | the same file; `crates/fusor-tui/src/plan_prompt/tests.rs` |
| `the_key_choice_ends_with_the_session_and_is_not_replayed_on_resume_or_clear` | 4c and 4g | the same two files |
| `a_session_running_at_the_answer_keeps_its_marking_and_a_plan_lead_moved_to_the_key_is_priced` | 4c and 4e | `tests/plan_access.rs`; `crates/fusor-agent/tests/lead_loop.rs` |
| `an_unattended_run_asks_nothing_says_it_once_and_exits_7_with_a_paused_task` | 4c and 4d | `tests/plan_access.rs`; `crates/fusor-code/src/output.rs` |
| `a_cancelled_paused_task_still_shows_in_plan_access_and_the_exit_is_the_leads` | 4c and 4d | the same two files |
| `a_lead_on_the_plan_exits_4_at_a_plan_limit_with_no_task_left` | 4d and 4e | `crates/fusor-code/src/output.rs`; `crates/fusor-agent/tests/lead_loop.rs` |
| `the_lead_keeps_working_while_a_prompt_is_pending` | 4f | `crates/fusor-tui/src/plan_prompt/tests.rs` |
| `the_sign_in_ended_prompt_offers_not_now_and_names_fusor_login_until_the_chat_can_sign_in` | 4f | the same file |
| `without_live_pairing_the_prompt_names_the_setting_and_the_flag_and_writes_nothing` | 4f | the same file |
| `no_default_enter_esc_or_stray_key_selects_the_api_key` | 4g | the same file |
| `the_key_is_used_only_after_the_person_chooses_it_and_its_cost_is_metered` | 4g | the same file |
| `the_key_choice_needs_a_key_and_a_price_row_for_every_openai_model_in_use` | 4g | the same file |
| `a_sidekick_chosen_at_the_prompt_applies_to_new_delegation_and_is_not_saved` | not built | correction 14 |

> **Execution.** The builder has this plan, the spec and the repository. The builder has no network, cannot commit, and cannot run a test that starts a child process or needs `git`. Every part says which tests the builder runs and which are left to the integrator. A test that talks only to a server it starts itself, in its own process, on `127.0.0.1`, is one the builder runs. If the sandbox refuses even a loopback socket, the builder says so and names the tests.

## Spec corrections needed

Each was checked against the code at the base commit. Items marked **for the owner** change words a person reads; each has a default the builder uses until the owner rules.

1. **Step 4 needs more files than the spec lists.** The spec lists `fusor-agent/src/{session,meter,rebuild}.rs`, `fusor-supervisor/src/{supervisor,end_run,tools,resume}.rs`, `fusor-code/src/{output,stats,tui_cmd}.rs`, `fusor-tui/src/{app,render,lib,commands,panel,chat_inbox}.rs` and `docs/headless.md`. This plan also changes:
   - `fusor-protocol/src/{event,journal,lib}.rs`: the mark, the nullable field and the journal entries are types of that crate;
   - `fusor-provider/src/{provider,lib}.rs` and `openai/mod.rs`: the access signal is a method of the `Provider` trait;
   - `fusor-agent/src/{scanning,fake,inbox,lib}.rs`: the wrapper forwards the signal, the scripted provider can report plan access, and a lead's wait needs a pause reason;
   - `fusor-supervisor/src/review.rs` (one match arm, line 637), `task.rs` and `lib.rs`, and a new `fusor-supervisor/src/plan_access.rs`;
   - `fusor-code/src/headless.rs` (the unattended line is printed there, lines 1042 to 1055) and `launch.rs` (one field and about twelve lines);
   - `fusor-tui/src/status.rs` (the spend text, lines 76 to 80), `fusor-tui/src/resume.rs` (the session picker's spend, lines 383 and 516 to 518) and a new `fusor-tui/src/plan_prompt.rs`;
   - `fusor-eval/src/runner.rs` (its own sum of a log, lines 584 to 606);
   - `fusor-code/src/chatgpt/source.rs` (the guard test's list, lines 1573 to 1581) and `chatgpt/fake.rs`;
   - about 27 test literals that build a `ModelTurn` or a `ProviderError` log event, and 11 that build a `RequestMeta`. A trial build at the base commit with the two fields added counted them.
   - It does not change `fusor-supervisor/src/tools.rs`: the refusal is made in `delegate_start` (`supervisor.rs:1227`), and `tools.rs:400` to `410` already turns its text into the tool's error.
2. **The supervisor has no live channel to the chat.** The spec asks for "a live event `PlanAccessStopped { cause, tasks }` from the supervisor to the chat". A sidekick session has no live channel (`supervisor.rs:1977`). The chat learns what the supervisor does by polling it every 100 ms (`Watcher::poll`, `fusor-tui/src/panel.rs:239`; `POLL`, line 26). So the stop is a value the chat reads at each poll, `Supervisor::plan_stops()`, with a counter so each stop is seen once. A lead's own stop does come as a live event, from its session.
3. **"The lead is carrying on without the sidekick" is false for a lead on the plan.** Section 7 says a chat "shows the same prompt" when the lead itself is on the plan and has paused. This plan then writes `The lead is paused.` in place of that sentence, in the chat and on stderr. **For the owner.**
4. **The row for another account cannot be built in step 4.** Section 7 sends that case to section 10's other-account row, whose `relaunch` is step 6's. Until then the sign-in-ended row says, for that cause only: `ChatGPT is now signed in to another account. Start a new session to use it.` It names no `fusor login`, which would sign in the wrong account again. **For the owner.**
5. **Plan usage withdrawn needs consent, not a plain sign-in.** For that cause the row's line is `Run fusor login --reconsent in another terminal.` The flag is section 1's. **For the owner.**
6. **`PlanSource::cause()` is empty after a stop that did not come from the source.** It is cleared whenever a token is handed out (`chatgpt/source.rs:308`). A second 401, or a 403, is such a stop. The chat reads the cause once, when the stop arrives, and treats "none" as a sign-in that ended for a reason Fusor does not know: the plain `Run fusor login in another terminal.`
7. **`fusor stats --json` cannot hold two rows for one model.** Section 7 says "a model used both ways has two rows", with `"billing": "plan"` on one. The `models` object is keyed by model (`stats.rs:450` to `466`). Plan rows go in a second object, `plan_models`, with the same keys. It is absent when the session has no plan record.
8. **A subtotal or a total that mixed the two would mislead.** `fusor stats` prints a subtotal per provider and a total (`stats.rs:839` to `863`). They sum metered rows only, tokens and dollars alike. Plan rows are listed between the last subtotal and the total, and one line under the table says they are not in it.
9. **`rebuild_requests` cannot give back a number the log does not hold.** A plan turn logs `max_tokens: null`. The rebuilt request carries `0` for it (`rebuild.rs:94`). The plan request never sends the field, and nothing outside tests calls `rebuild_requests`.
10. **"Then pauses with today's class" (section 2) stays as step 3 left it.** A transient error that runs out of retries fails the turn (`session.rs:2326` to `2332`), for a key and under plan access alike. Step 3 left the choice to this step (its correction 6). This plan does not change it: a failed sidekick turn already goes back to the lead through `Event::Crashed` (`supervisor.rs:2004`), and a pause with no prompt would leave a task that nothing restarts.
11. **Four other classes can still arrive under plan access.** The plan error table's last row hands an unknown body to the key table (`errors.rs:157` to `188`), which can answer `SpendCap`, `CreditsExhausted`, `RetiredModel` or a rate limit. Three of today's hints name the provider's console, credits or `fusor setup` (`output.rs:81` to `88`). 4d adds a second hint table for a pause that came from a plan provider. None of its texts names a key, a console or `fusor setup`.
12. **The per-task pause line would say the stop twice.** Today every paused task gets a stderr line (`output.rs:159` to `164`). The spec's one line already names the tasks. In `-p`, a task paused by one of the two plan causes gets no line of its own. The JSON keeps its `left.paused` entry.
13. **The unattended line needs words for two cases the spec's example does not have.** A task that paused and was then cancelled is not "paused" any more: it reads `task t3 paused (since cancelled)`. A lead on the plan with no task reads `the lead is paused`, with `To continue:` in place of `To use the sidekick again:`, and without `or set sidekick.model`. **For the owner.**
14. **Choice 3 is not built.** `a_sidekick_chosen_at_the_prompt_applies_to_new_delegation_and_is_not_saved` needs the live-pairing design's Select sidekick, which is not built. The prompt names the flag and the setting instead, as section 7 says.
15. **`/sidekick` and `/login` do not exist yet.** Section 7 says they bring a dismissed prompt back. The spec adds the names in steps 5 and 6. Step 4 builds the function that brings the prompt back and routes `/sidekick` to it only in a session that has plan hooks. No release build has them, so `/sidekick` stays an unknown command until step 5.
16. **`docs/headless.md` would describe what nobody can reach yet.** The spec puts the file in step 4. 4d adds one paragraph and says in it that it applies to a ChatGPT sign-in. The spec says steps 5 and 6 go out in one release; it does not say so of step 4. A release cut between 4d and step 5 would carry the paragraph without the command. **For the owner:** by default 4d writes it, as the spec lists.
17. **A plan model still needs a price row to start a session.** `Session::open` requires one (`session.rs:587`). Section 6 lets a plan model without a row be chosen; that is step 5's change. Step 4's readers and sums already cope with a plan record that has no row.
18. **The status line's two words are step 5's.** Section 7 says "the status line says `API key`" after choice 2. Section 1's `Using ChatGPT plan` is in step 5's file list (`status.rs`). Step 4 changes only the spend text there, and keeps the session's access in the prompt's state for step 5 to show.
19. **`--resume` does not restart every paused task.** Section 7 says a paused task stays paused "and `--resume` restarts it", and the unattended line ends "then fusor --resume <session>". Today a resume restarts a task only when it was parked as `orphaned` (after a crash) or as `user_quit` (a chat the person quit with Park) (`resume.rs:484` to `491`). The end of an unattended run parks what is still live as `run_ended` or `run_limit` (`end_run.rs:248` to `265`), and a resume leaves such a task parked; the chat notes that it remains parked (`fusor-tui/src/resume.rs:249` to `253`). The lead of the resumed session can cancel it and delegate again, and plan delegation is open again, so the line's remedy still works. This plan changes nothing here. **For the owner:** whether a task paused by a plan cause should be restarted by a resume after an unattended run.

## Needs the integrator first

1. **No crate needs fetching.** No manifest and no lock file changes in any part.
2. **The other track.** Before each of 4e, 4f and 4g starts, the integrator reads "Merge order with the model picker's track" against what has merged, and tells the builder which of the named lines have moved.
3. **Tests the builder cannot run.** Every test in `crates/fusor-supervisor/tests/` builds a repository with `git` (`tests/common/mod.rs:135`). So do the delegating tests of `crates/fusor-tui/src/panel/tests.rs` (line 304) and the unit tests of `launch.rs` and `headless.rs`. Each part lists them.

## The central design

### 1. Marking a turn as paid by the plan

**The signal.** `fusor-provider/src/provider.rs` gains:

```rust
/// Who pays for a request this provider serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// An API key, billed per token: priced, charged to the meters, counted by budgets.
    Metered,
    /// The person's ChatGPT plan: no dollar figure.
    Plan,
}
```

and one method on the `Provider` trait (lines 77 to 93), with a default: `fn access(&self) -> Access { Access::Metered }`. `OpenAiProvider` answers `Plan` when it holds `Auth::Plan` (`openai/mod.rs:51` to `58`). `ScanningProvider` forwards it (`fusor-agent/src/scanning.rs:26` to `48`). Nothing else answers `Plan` but the scripted test provider when a test asks.

**The mark.** `fusor-protocol/src/event.rs` gains `pub enum Billing { Plan }`, written `"plan"`. `LogEvent::ModelTurn` (lines 269 to 277) and `LogEvent::ProviderError` (lines 298 to 308) each gain a last field:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
billing: Option<Billing>,
```

A record served by a key has `None`, and the field is not written. So a metered record has the bytes it has today.

**Where it is set.** In the session, per request, from the provider that is about to serve it. The session reads `self.provider.access()` once before it sends (beside `session.rs:1196`, and in `compact` beside line 1567) and uses that value for every record of that request: each failed attempt and the completed turn. It is never read from the session's configuration, from the model's name or from a value fixed at launch. After the session's provider is replaced (the access switch, below), the next request reads the new provider. A session moved to the key thus logs plan records, then metered ones.

**What a plan turn's dollar cost is.** It has none.

- The record says `cost_usd: 0` and `billing: "plan"`. The zero is a placeholder: every reader looks at the mark first and never adds or shows that zero.
- No meter is charged, even when a failed attempt carries usage. So no dollar budget counts it: not `--max-budget-usd`, not a step's dollar budget, not a task's share, not a takeover's.
- The session's own spend (`Session::spend_usd`, `session.rs:950`) does not move.
- The token counts are kept in the record, by kind, as today, and are shown.

**What is logged, replayed and summed.**

| Reader | Today | With a marked record |
|---|---|---|
| `billed_attempts` (`rebuild.rs:32` to `62`) | Yields every `ModelTurn` at its logged cost and every failed attempt with usage at its model's price | Skips it. So `billed_costs`, a resumed session's spend (`rebuild.rs:147`), a restored task's share (`resume.rs:428` to `433`), a restored takeover's spend (`resume.rs:467` to `471`) and the session picker's figure all leave it out |
| `Summary::from_log` (`stats.rs:154` to `293`) | Adds every record to `models`, `total` and `known_usd` | Adds it to a plan tally per model instead: turns, failed attempts, tokens. `turns` still counts it. `compaction_usd` leaves it out. It is never looked up in the price table, so a plan model with no price row cannot make a total unknown |
| `wasted` (`stats.rs:617` to `645`) | Adds the lead's requests inside an abandoned takeover | Skips it |
| `log_spend` in `fusor-eval` (`runner.rs:584` to `606`) | Adds every record | Skips it |
| `Replay::step` (`rebuild.rs:256` to `295`) | Rebuilds the history | Unchanged: a plan turn's message is history like any other |

**What every display does with a plan turn.** "Has a plan record" below means the summary's plan tally is not empty. A session with none prints what it prints today, byte for byte.

| Display | Metered part | Plan part |
|---|---|---|
| The log record | `cost_usd`, no `billing` key | `cost_usd: 0`, `billing: "plan"`, `request.max_tokens: null`, `request.cache_tier: "auto"` |
| The meters and every budget check (`meter.rs:57` to `63`) | Charged as today | Never charged. The meter only remembers that a plan turn happened (a flag, below) |
| `-p` JSON: `total_cost_usd`, `usage`, `fusor.total_cost_usd`, `fusor.cost_by_model`, `fusor.model_usage`, `fusor.sidekick_usd` | Metered records only | Not there |
| `-p` JSON: `fusor.plan_usage` | Absent | Per `provider:model`: `turns`, `failed_attempts`, `input`, `cache_read`, `output`, `cache_writes`, `edit_calls`, `edit_failures`. No dollar key |
| `-p` JSON: `num_turns` | Counts both | Counts both |
| The cost line (`output.rs:369` to `391`), which `/cost` also prints | `fusor: cost $0.42: lead … $0.42; prices as of …` when there is no plan record. With one: `fusor: cost $0.42 metered: lead … $0.42` | then ` · 37 turns on your ChatGPT plan (no dollar figure)` before `; prices as of …`. `1 turn` in the singular. A role's list names only models with metered records |
| `fusor stats` and `/stats`, text | Rows, subtotals and total as today | One row per plan model after the last subtotal: its tokens, and `plan` in the cost column. Then, under `Prices …`: `ChatGPT plan: 37 turns, 1 failed attempt. No dollar figure. These rows are in no subtotal and not in the total.` |
| `fusor stats --json` | `models`, `providers`, `total` as today | `plan_models`: per model, `"billing": "plan"`, the tally, no `cost_usd` key |
| `Sidekick spend`, `Wasted spend`, `Compactions … cost` in `fusor stats` | Metered records only | Not there |
| `spend so far:` in `/cost` and `/status`, and the status line (`status.rs:76` to `80`) | `$0.42` when the meter has seen no plan turn. Otherwise `$0.42 metered` | The count is on the cost line, which `/cost` prints under it |
| The task panel's row (`panel.rs:138` to `146`) | `$0.1200` | `plan` when the step spent nothing and ran on the plan; `$0.1200 + plan` when it did both |
| `Delegate status` to the lead (`supervisor.rs:3207` to `3233`) | `step_spend_usd` | Also `"on_plan": true`, only when the step ran a plan turn |
| The session picker (`fusor-tui/src/resume.rs:516` to `519`) | `$0.42` | `$0.42 metered` when the log has a marked record |
| The end-of-run notes (`headless.rs:1074` to `1154`) | No dollar figure today | None |
| The model picker's estimate and the blended rate | List rates, as today | Not changed by this step. They are the two places the spec lets a plan request count at list rates |

No display prints a dollar figure for a plan model, and none prints `free`, `$0` beside a plan model's name, or `included`.

**The meter's flag.** `SpendMeter` (`meter.rs:11` to `75`) gains `mark_plan()` and `has_plan()`. `mark_plan` sets a flag on the meter and on every meter above it, as `charge` walks the chain (lines 34 to 39). `exhausted`, `spent`, `limit` and `raise` never read it. It is a flag and not a count, so setting it twice changes nothing, and a resume can set it from a log without counting anything twice. It is what lets the status line say `metered` without reading the log on every frame.

### 2. The nullable `max_tokens`

`RequestMeta.max_tokens` (`event.rs:112`) becomes `Option<u32>`. The session writes `None` for a request served under plan access, because that request sends no limit (spec section 5; `request.rs`, `Wire::Plan`), and `Some(req.max_tokens)` for every other. `Some(n)` writes the number, as today. `None` writes `null`.

- **Reading.** The field must still be present: a record without it is refused, as today. A `null` reads as `None`. The reader of `RequestMeta` (`event.rs:117` to `140`) takes it through a small function that requires the key.
- **The tier.** The same request's `cache_tier` is written as `auto` (`CacheTier::Auto`), which the reader already accepts with any intent (`event.rs:90` to `95`). This is the log's half of step 3's correction 10.
- **Who sets it.** `Session::request_meta` (`session.rs:2147` to `2156`), from the access read for that request. Nothing else builds a `RequestMeta` outside tests.
- **`fusor stats`** does not call a marked turn's `auto` an unexpected tier (`stats.rs:408` to `416`).

### 3. The two stops, end to end

**What a stop is.** A request that ends with class `SignInEnded` or `PlanLimit`. Both are `Pause` in `retry_action` and are never retried (step 3). Only a provider under plan access produces them.

**A sidekick's stop.**

1. The sidekick's session ends with `TurnOutcome::Paused { class }` (`session.rs:1307`, `2326` to `2332`). Nothing in the session changes for a sidekick.
2. `after_run` takes it as `Event::ProviderPause` (`supervisor.rs:2003`, `2018` to `2035`), as for any provider pause today: the task keeps its state, `paused` holds the class, and the lead gets the event text.
3. New, in the same branch, when the class is one of the two: the supervisor records the stop, under the state lock.
   - It adds `(task, cause)` to the run's list of plan stops. The list is never shortened, whatever becomes of the task.
   - It raises a counter, so the chat sees a new stop.
   - It closes plan delegation, by keeping the cause, unless the person has already moved the session to the key.
   - It journals `PlanAccessStopped { cause, tasks: [task] }`.
   - The event text for the lead gains one sentence: `New Delegate start calls are refused until the person acts. You may cancel this task and do the work yourself.`
4. **What carries on.** The run does not stop. The lead is under no new rule: it goes on with its turn, on its own access, bounded by `--max-budget-usd` as today.
5. **What is refused.** While delegation is closed and the sidekick's provider reports plan access, `delegate_start` (`supervisor.rs:1227`) returns an error before it admits or snapshots anything: `ChatGPT plan limit reached: the person's plan allowance, or the limit they set for Fusor. The sidekick cannot run until the person acts. Do the work yourself.` (for the other cause: `ChatGPT sign-in ended. The sidekick …`). The lead frees the step with `Delegate cancel`, as today (`step_free`, `supervisor.rs:1499`), and does the work.
6. **A paused task stays paused.** No answer restarts it. The lead may cancel it.
7. **Tasks claimed before the stop** and not yet running still start. Each fails its first request the same way, pauses, and joins the list. Nothing is spent on them.

**A lead's stop.** A lead on the plan cannot carry on.

- **Unattended,** nothing changes in the session: the run ends with `Paused { class }` and exits 4, or 7 when a task is also left for the person, as today (`output.rs:26` to `45`).
- **In a chat,** the session waits instead of ending. One new arm in the session loop, before the last one (`session.rs:1307`): for a lead, in an attended session, on one of the two classes, it calls `pause` with a new reason, `Pause::PlanStopped(class)`. When the wait returns events, the same request is sent again, with what the person typed since. When it returns nothing, the run ends as today.
- The chat's inbox answers that wait (`chat_inbox.rs:247`): it returns when an answer at the prompt says to go on, or when the person sends a message, or it ends the session on a quit.
- **The session knows it is attended** from `Policy.unattended`, which it already holds (`session.rs:468`, `602`).

**What is journalled.** Two new entries in `fusor-protocol/src/journal.rs`, with closed values:

```rust
/// A task, or with no task the lead, stopped because plan access stopped.
/// A record only: nothing replays it.
PlanAccessStopped { cause: PlanCause, #[serde(default)] tasks: Vec<TaskId> },
/// The person's answer at the chat's prompt. A record only: nothing replays it.
PlanAccessAnswer { cause: PlanCause, answer: PlanAnswer },
```

`PlanCause` is `SignInEnded` or `PlanLimit`, written `sign_in_ended` and `plan_limit`. `PlanAnswer` is `NotNow`, `TryAgain` or `UseKey`. Step 6 adds its own. The supervisor writes the stop of a task. The chat writes the stop of a lead and every answer, through the supervisor when there is one (so the entry is ordered with the rest and a failed write stops the supervisor, `supervisor.rs:984`), else straight to the session's journal, as a mode change is written today (`commands.rs:330` to `339`).

**How a resume restores it.** It does not restore it; it starts again.

- A resume is a launch. Section 1 chooses the access afresh. Plan delegation is open. No prompt is pending.
- The two entries are skipped by the fold (`resume.rs:411`, the catch-all arm). No code reads them back.
- What a resume does with a paused task is today's rule, unchanged (correction 19). After a chat the person quit with Park, and after a crash, the task is restarted (`resume.rs:484` to `491`, `531` to `540`); if the cause still holds, its first request stops again and the stop is recorded again. After an unattended run the task stays parked, and the lead may cancel it and delegate again.
- Marked records in the logs stay marked, so every sum leaves them out after a resume too. The meter's flag is set again from the logs (4b, 4c).

### 4. The prompts in the chat

**One row, like a held landing.** A new module, `fusor-tui/src/plan_prompt.rs`, holds the state. Its row is drawn where a held landing's is (`render.rs:150` to `153`, `254` to `259`), above it when both are up.

**When a prompt is raised.**

- From a task: the chat's poll reads `Supervisor::plan_stops()` and sees its counter rise.
- From the lead: the live event `Paused(Pause::PlanStopped(class))`.
- **Once per cause.** A stop raises the prompt for its cause unless one is already up or was dismissed. After `I have, try again`, the next stop of that cause raises it again. After the key was chosen, no stop raises a prompt: a task that was still running on the plan and stops gets one note in the transcript.
- **It never holds the lead.** Raising, showing and answering the prompt touch only the chat's state. The lead's turns and tool calls go on. Only a lead that is itself on the plan is stopped, and by its own request, not by the prompt.
- When it is raised, the full wording goes once into the transcript as a note, and the bell rings if the person has been away, as for a landing (`app.rs:466` to `472`).

**The words.** The transcript note is section 7's text. The row is its first sentence and the keys.

(a) `sign_in_ended`. Note: `ChatGPT sign-in ended. The lead is carrying on without the sidekick. Run fusor login in another terminal.` Row out of front: `ChatGPT sign-in ended. Run fusor login in another terminal.  Tab: [n]ot now`. Row in front: the same with `[n]ot now [Esc]`. The second sentence follows corrections 3 to 6 by cause:

| Cause read from the hook | The line |
|---|---|
| none, not signed in, refused, client dropped, record unreadable | `Run fusor login in another terminal.` |
| plan usage withdrawn | `Run fusor login --reconsent in another terminal.` |
| another account | `ChatGPT is now signed in to another account. Start a new session to use it.` |

There is no `sign in` choice: step 6 builds it on this row. Plan delegation stays closed for the session.

(b) `plan_limit`. Note: `ChatGPT plan limit reached: your plan's allowance, or the limit you set for Fusor. The lead is carrying on without the sidekick.` and, on its own line, `For another sidekick from the next launch, pass --sidekick-model or set sidekick.model. The setting in ~/.fusor/settings.json covers every project, and the flag overrides it.` Row out of front: `ChatGPT plan limit reached.  Tab: [b]uy more usage [k] use my API key [n]ot now`. The `[k]` choice is listed only when it is offered (5, below).

**Every answer.**

| State | Key | What it does |
|---|---|---|
| Either prompt, out of front | Tab | Puts the row in front. Nothing else |
| Either prompt, in front | `n`, Enter, Esc | `not now`: the row goes away and is marked dismissed. Journals `NotNow`. Nothing else changes. `/sidekick` (step 5) or `/login` (step 6) brings it back |
| (b), in front | `b` | Shows `https://chatgpt.com/settings/usage` in the row: `Buy usage or raise the limit at https://chatgpt.com/settings/usage  [t] I have, try again [n]ot now`. Journals nothing: it is not an answer |
| (b), after `b` | `t` | `I have, try again`: journals `TryAgain`; plan delegation reopens; a lead paused on the plan sends its request again. The row goes away. If the limit still holds, the next stop raises the prompt again |
| (b), in front | `k` | Only when offered. Opens the second confirmation (5, below) |
| Any, in front | any other key | The row leaves the front and the key goes to the draft, as for a held landing (`landings.rs:219` to `223`). It is not dismissed |

**The keys' rules.** They are section 10's, which the spec applies to section 7's row.

- Out of front the row takes no key but Tab. Everything typed goes to the draft.
- Tab completes a command name instead, while the editor holds one (`app.rs:326`).
- **A second with no key.** A Tab, and then each letter, counts only when no key at all was pressed in the second before it (`PAUSE`, `approvals.rs:142`; the chat already computes this for the model picker's warning, `app.rs:265`). A Tab or a letter pressed sooner is swallowed: it answers nothing and does not reach the draft. Enter, Esc and `n` need no quiet second: they only decline.
- Each step needs its own quiet second: `b` then `t`, or `k` then `y`, typed as a word answer nothing after the first letter.
- An approval prompt, the model picker, its warning and the quit dialog have the keys first, as today (`app.rs:285` to `318`). The row waits under them.
- The plan row has the Tab before a held landing's row. When it is dismissed or answered, Tab reaches the landing again.
- There is no timeout. A closed terminal or a quit selects nothing: no code runs an answer when the chat ends.

**What `/status` adds,** only in a session with plan hooks: one line for a stop (`ChatGPT plan: limit reached, not answered`), or for the answer (`ChatGPT plan: limit reached; you chose your API key for the rest of this session`).

### 5. The one place the session changes who pays

Choice 2 of prompt (b) moves this session's OpenAI requests to the API key for the rest of the session. It is the only code path that does.

**When it is offered.** All of these, checked when the row is drawn and again at the answer:

- the session has plan hooks, and they hold a key provider (a key exists);
- every OpenAI model in use has a price row: the lead's model when its provider is OpenAI (`Controls.model`), and the sidekicks' model when its provider is OpenAI (`Controls.sidekick`), looked up in the session's price table (`ModelSwitch::prices`, `session.rs:447`).

When it is not offered, `k` is a stray key.

**The second confirmation.** After `k`, the row reads: `Use your OpenAI API key for the rest of this session? It is metered: OpenAI bills the key per token, and dollar budgets count it. For a lasting change set providers.openai.auth to "apiKey" in ~/.fusor/settings.json.  [y]es, use the key [n]o`. Only `y`, after its own quiet second, confirms. `n`, Enter and Esc go back to `not now`. Any other key drops the confirmation and goes to the draft.

**What `y` does,** in this order. A failure at any step changes nothing and writes a notice.

1. Builds the key provider, by the hook that launch made. It is an `OpenAiProvider` on the key, inside the scanning wrapper with the launch's scanner.
2. Records the choice. With a supervisor: `Supervisor::use_openai_key(cause, provider)`, which journals `PlanAccessAnswer { answer: UseKey }` first and stops if the write fails. Without one: the same entry, straight to the journal; a failed write stops here.
3. The supervisor then replaces the OpenAI entry of its provider map (`supervisor.rs:288`, which becomes a map behind a mutex) and reopens delegation. Every sidekick session started from now on takes the key provider (`supervisor.rs:1937` to `1940`). A sidekick already running keeps the provider it started with, and its records keep their mark.
4. When the lead's model is at OpenAI, the chat hands the same provider to the lead's session through a new handle, `AccessSwitch`, beside `ModelSwitch`. The session takes it before its next request (`session.rs:1076`), and only if the provider's id is the lead's. A lead paused on the plan is told to go on, and its request goes to the key.
5. The chat notes: `OpenAI requests now use your API key for the rest of this session. They are metered.`

**After it.** The key provider reports `Metered`. So the session prices each request from the price table, charges the meters, and writes no mark. Every cost display and every dollar budget counts those turns again, with no other change: marking is per request (1, above).

**It lasts until the session ends and is not saved.** No setting is written. The journal entry is never read back. A resume, a `/clear` or a `/resume` is a launch and follows section 1.

**Nothing else can cause it.** Two functions move requests to the key: `Supervisor::use_openai_key` and `AccessSwitch::to_key`. Each is called from one place, the handler of the confirmed `y` in `plan_prompt.rs`. A guard test walks the sources of the four crates and pins that (Task 4g.3). No timer, no default, no event from the session or the supervisor, and nothing the lead can call reaches that handler: commands and row keys come only from the person's keyboard (`app.rs:259`).

### 6. Unattended runs

- **Nothing is asked.** `-p` has no chat, so no code raises a prompt.
- **No access changes.** `-p` builds no plan hooks and no `AccessSwitch` is ever given a provider. `use_openai_key` has no caller there.
- **A task's stop** is recorded by the supervisor as in a chat. The lead carries on.
- **A lead's stop** ends the run, as today.
- **The one stderr line,** printed once by `drive` after the cost line (`headless.rs:1043`), when the run had any plan stop:
  `fusor: ChatGPT plan limit reached; task t3 is paused and the lead is carrying on without the sidekick. To use the sidekick again: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key, or set sidekick.model; then fusor --resume <session>.`
  - `, or pass --openai-auth api-key` only when an OpenAI key exists.
  - For `sign_in_ended` the remedy is `run fusor login`.
  - `<session>` is the session's id.
  - Several tasks: `tasks t3 and t5 are paused`. The other forms are correction 13's.
- **The JSON result** gains `fusor.plan_access`: `{"stopped": "plan_limit", "tasks": ["t3"]}`, with every task that paused with a plan cause, cancelled or not. It is absent when there was no stop. It carries no answer.
- **The exit code** does not read the plan stop. A task left paused exits 7 as today (`RunReport::needs_you`, `end_run.rs:96` to `106`). A paused task the lead cancelled is terminal and leaves the report (`end_run.rs:115` to `117`), so the exit is the lead's own, and the line and the JSON field still show the stop.

### 7. The schema

**The bump is step 5's.** The owner decided it (spec, "Decided by the owner, 2026-12-15", item 8), and the build order says "nothing a person can reach changes until step 5, the schema bump included". Step 4 leaves `SCHEMA_VERSION` at 2 (`fusor-store/src/schema.rs:15`) and changes nothing in `fusor-store`.

**What step 4 may write without it.**

- In a release build: nothing new. No provider under plan access can be built (the guard test), so no record gets a mark, a `null` or the `auto` tier from this step, and no stop is journalled. A key session's log and journal have the bytes they have today. Tests pin that (below).
- In tests: marked records and the two journal entries, in stores at schema 2. The code that reads them is the code that wrote them.

**What an older binary says about a newer log.** Today, of a store or a record with a higher schema: `session store schema 3 is newer than the supported schema 2` (`fusor-store/src/lib.rs:98` to `100`), from `schema::check` before anything on disk changes (`schema.rs:54` to `74`) and from each record (`jsonl.rs:181` to `187`, `204` to `208`). Without a bump, a 0.1.0 binary would read a `null` `max_tokens`, a journal entry of an unknown type, or a class it does not know, as a damaged line, and report a corrupt log. It would skip an unknown `billing` key and price that turn. That is why step 5 bumps the schema in the same pull request that first lets plan access be selected, and why step 4 must not make plan access reachable.

### 8. How this is tested while nothing selects plan access

**The test-only ways to get a plan provider.**

- **`FakeProvider::on_plan()`** (`fusor-agent/src/fake.rs:27` to `52`). The scripted provider gains a builder method that makes `access()` answer `Plan`. It is how the session, the supervisor and the chat are tested. The scripted provider is already compiled into the library and already used by other crates' tests; the `fusor` binary builds one only under the terminal rig's gate (`launch.rs:475`).
- **`plan_at_loopback` with the fake Responses endpoint** (`fusor-provider/src/openai/mod.rs`, behind `test-util`; `chatgpt/fake.rs:342`). One test in `chatgpt/source.rs` shows that the real plan provider, built as `plan_openai` builds it, reports `Plan` through the wrapper and forwards the model list.
- **Hand-written logs.** The sums and displays of 4b are tested on stores whose records the test writes, marked and unmarked.

**What keeps plan access unreachable.**

- The guard test `nothing_at_launch_builds_plan_access_yet` (`chatgpt/source.rs:1570` to `1646`) still passes in every part. `launch.rs` still holds `plan: None` once and no `plan: Some`. No file of `fusor-code` outside `chatgpt/` names `plan_openai`, `OpenAiProvider::plan` or `PlanSource::new`.
- That test lists every line outside the sign-in module that names the module or reads the launch's `plan` field. 4g adds lines to `tui_cmd.rs` that read the field, and adds them to the list on purpose. The test's own comment asks for that.
- **A naming rule for `fusor-code`.** That test treats any `.plan` followed by a character that is not a letter, a digit or `_` as a read of the launch field. So no new field or variable in `fusor-code/src` outside `chatgpt/` is named `plan`. Use `plan_usage`, `plan_access`, `plan_stop`.
- The plan hooks are `None` whenever `Launch.plan` is `None`, which is always, until step 5.
- `/sidekick` is routed only with hooks.
- `cargo build --release -p fusor-code` and the feature check of step 3 (`cargo tree … -e no-dev`) are run in every part.

### Unchanged behaviour

A person on an API key sees no change in cost figures, budgets, logs, stats, prompts or output. These tests prove it. Each is written before the code it guards, and passes at the base commit.

| Test | Part | What it pins |
|---|---|---|
| `a_metered_record_is_unchanged` | 4a | The bytes of a `ModelTurn` and a `ProviderError` with no mark equal strings captured at the base commit; a line with no `billing` key and a number for `max_tokens` reads back equal |
| `a_key_session_logs_the_same_fields_and_charges_as_before` | 4a | A scripted key session: the keys of its `model_turn`, `request` and `provider_error` objects, in order; `max_tokens` is the number sent; the meter's spend and `spend_usd` equal the sum of `turn_cost` |
| `a_key_session_prints_what_it_printed_before` | 4b | For one hand-written key log with a sidekick session: the whole text of `stats_text`, `stats_json`, `cost_line` and `result_json`, equal to fixtures captured at the base commit |
| `a_key_sessions_spend_text_is_unchanged` | 4b | `Status::spend` and the picker's line for a meter and a log with no plan turn |
| `a_key_pause_closes_nothing_and_its_event_text_is_unchanged` | 4c | A sidekick paused on `CreditsExhausted`: the lead's event text is today's exact string; another `Delegate start` is accepted; the report has no plan stop; the journal has no new entry |
| `a_key_run_has_no_plan_line_and_no_plan_fields` | 4d | The JSON has neither `plan_usage` nor `plan_access`; no plan line; the paused-task line and `fix` are today's |
| `a_key_lead_never_waits_on_a_pause_class` | 4e | An attended lead paused on `CreditsExhausted` ends the run at once, as today; its inbox's `wait` is never called with the new reason |
| `a_key_session_never_shows_the_row` | 4f | With no stop: no row; Tab completes a command and reaches a held landing as today; `/sidekick` is an unknown command |

The existing pins stay green with no assertion changed (some gain a field in a literal): `api_key_request_bytes_are_unchanged` (`fusor-provider/tests/openai_key_pin.rs`), `request_bytes_are_unchanged_for_each_provider` (`tests/cache.rs`), `golden_price_dates_in_stats_and_print_json` (`stats.rs:1063`) and `cost_and_stats_text_name_each_provider_model` (`tui_cmd.rs`).

## Merge order with the model picker's track

A separate track (`docs/plans/2026-12-16-fusion-picker-step-2.md`, parts 2b to 2e) changes the session loop, the chat's commands and the model picker at the same time. Its 2a is merged. This step never edits `fusor-tui/src/models.rs`.

| File | What this step touches | What that track touches | Rule |
|---|---|---|---|
| `fusor-agent/src/session.rs` | 4a: five mechanical lines (`billing: None` in the four log literals, `Some(..)` in `request_meta`). 4e: one field and one handle; the four places a cost is charged (lines 1142 to 1146, 1247, 1312 to 1313, 1578 to 1580, 1598 to 1599); `request_meta` (2147 to 2156); one new arm before line 1307; three lines after line 1076 | 2b: inside `switch_before_request` (839 to 842). 2c: the two request literals (1095 to 1104, 1548 to 1557) and `push_history`. 2d: `SwitchRequest`, `Undo`, `switch_model`, and the guard of the arm at 1269 to 1272 | Different statements. Whichever merges second rebases. Keep both sets of lines |
| The access switch and 2d's trial | Replaces `self.provider` | 2d keeps the old client in `Undo` for a resend | If 2d has merged: applying an access switch also replaces a client held in a pending `Undo` when it has the same provider id. Otherwise a resend after a refused model change would go back to the plan. If 4e merges first, 2d's builder is told the same |
| `fusor-agent/src/rebuild.rs` | 4a: the two arms of `billed_attempts` (46 to 57); line 94; one new function | 2c: `Replay.origins`, `Turn.origins`, `replace_history` | Different hunks |
| `fusor-tui/src/commands.rs` | 4f: two fields of `Controls` (24 to 44); one arm in `run` (125 to 149); one line at the end of `status` (before 423) | 2b: `Controls::crosses`, the notes, `status` at 402 to 404. 2e: `Controls.providers`, `change_model`, `request_change`, the help text | Adjacent lines in the struct: keep both. This step adds nothing to `cost`, `model`, `change_model` or `request_change` |
| `fusor-tui/src/app.rs` | 4f: one field; about six lines before line 327; one arm before line 805; one line in `status_hint` | 2b: `status_parts` (1009 to 1019). 2d and 2e: the notes at 822 to 866 | Different hunks |
| `fusor-tui/src/status.rs` | 4b: `spend` (76 to 80) | 2b: `facts` (43 to 47) | Different hunks |
| `fusor-tui/src/lib.rs` | 4f and 4g: one field of `TuiLaunch` (84 to 118); the pattern at 547 to 565; the `Controls` literal at 688 to 703; four lines in `poll_tasks_with` (755 to 768) | 2d: `TuiLaunch.providers`. 2e: `Chat::start` | Adjacent lines: keep both |
| `fusor-code/src/launch.rs` | 4b: two lines in `reopen` (879). 4d: one field of `Launch` (137 to 178), its line in the literal (814 to 844), about twelve lines after 528 to 539 | 2d: `scanned_provider`, the closure, `Launch.providers` | If 2d has merged, 4d builds its key provider with 2d's `scanned_provider` and adds no second builder |
| `fusor-code/src/headless.rs`, `tui_cmd.rs` | One line in `drive`'s pattern (928 to 951); the `TuiLaunch` literal (238 to 269) | 2d: one line in each | Keep both |
| The three `TuiLaunch` literals in tests | `plan: None` | `providers` | Keep both |

**Order of merging.** 4a to 4d touch none of the contested statements and can merge at any time: 4a's five lines in `session.rs` are inside log literals that track does not edit, and 4d's lines in `launch.rs` sit after the loop 2d edits. 4e should merge after 2c and, if 2d is open, after 2d. 4f and 4g should merge after 2e. If that track is slower, this step does not wait: the rules above say what the second one does.

## Decisions the spec leaves open

- **D1. The access is a method of the `Provider` trait with a default of `Metered`.** Reason: "from the provider that served it" is then literal, and a provider written later is metered unless it says otherwise.
- **D2. The mark is an optional field that a metered record omits.** Reason: a key session's log keeps its bytes, and an old log reads as metered.
- **D3. A marked record still writes `cost_usd: 0`.** Reason: the spec says so, and the field is not optional in the record. Readers never use that zero.
- **D4. The meter keeps a flag, not a count of plan turns.** Reason: a resume can set it from the logs with no risk of counting twice, and the count is shown from the log, where it is exact.
- **D5. Token sums in subtotals and totals leave plan rows out.** Reason: correction 8.
- **D6. The words `metered` and the plan clause appear only when there is a plan record.** Reason: a key session's output must not change by a byte.
- **D7. A rebuilt plan request carries `max_tokens: 0`.** Reason: correction 9.
- **D8. A session's start record keeps its tier.** `SessionMeta.cache_tier` (`event.rs:151`) is not changed for a plan lead. Reason: the mark and the `auto` tier are per request; a session can change access.
- **D9. The first plan stop closes delegation; a later stop of the other cause does not replace the cause.** Reason: the report and the prompt name the stop that closed it.
- **D10. The supervisor journals a task's stop; the chat journals a lead's stop and every answer.** Reason: each is written by the code that knows it, and a `-p` lead's stop is already in its own log as the run's end.
- **D11. A failed journal write refuses the move to the key.** Reason: the only change of who pays must leave a record. A mode change already follows this rule (`approvals.rs:513` to `529`).
- **D12. A lead paused on the plan leaves the chat ready, not busy.** A message the person sends goes to the lead and the request is tried again. Reason: the person may have fixed it in another terminal, and step 4 has no `sign in`. Esc then interrupts nothing.
- **D13. A quit while the lead is paused on the plan ends the session as paused, exit 4.** Reason: its turn did not finish; this is what a pause class does today.
- **D14. The row is one line; the full wording is a transcript note.** Reason: the live region is ten rows (`render.rs:19`), and the prompt can stay up for a long time.
- **D15. A stray key in front goes to the draft and takes the row out of front.** Reason: this is the held landing's rule, and it makes a typed word harmless.
- **D16. Enter, Esc and `n` need no quiet second.** Reason: they only decline, as in the picker's warning (`app.rs:213` to `219`).
- **D17. After the key was chosen, a late plan stop raises no prompt.** Reason: new delegation already runs on the key; there is nothing left to answer.
- **D18. In `-p`, a task paused by a plan cause gets no line of its own.** Reason: correction 12.
- **D19. A transient error that runs out of retries still fails the turn.** Reason: correction 10.
- **D20. No changelog entry.** Reason: the spec puts the changelog in step 5, with the bump.
- **D21. The status line's `metered` word is step 4's; its access words are step 5's.** Reason: correction 18.
- **D22. The key provider is built at launch as a closure, for every session with an OpenAI key.** Reason: launch is the one place that has the key, the base URL setting and the scanner together (`launch.rs:528` to `539`). Nothing calls it without plan hooks.

## What steps 5 and 6 need from this step

**Step 5.**

- Set `Launch.plan`, and with it the hooks: `tui_cmd.rs` builds them only when the field is set (4g).
- Bump the schema in the same pull request, before plan access can be selected (7, above).
- Relax `Session::open`'s price check for a plan model (correction 17). Step 4's sums already cope.
- Add `/sidekick` to `COMMANDS`; its routing exists (4f).
- Show the access: the status line's `Using ChatGPT plan` and `API key`, the destinations line, and `Manage usage`. `PlanPrompt::key_chosen()` says whether the person chose the key.
- Print the launch line about dollar budgets and the notice of section 7.
- Whole-program tests of the unattended line and exit codes, under the rig's gate. Step 4 tests them in process.
- Remove the guard test and the dead-code allowance.
- If a lead can change provider in a chat by then, the provider it changes to must be the plan's or the key's as the session's access says. `PlanPrompt::key_chosen()` is the value to read.

**Step 6.**

- The row's `sign in`: a new key in the sign-in-ended state of `plan_prompt.rs`, and a new `PlanAnswer`.
- Reopening after a sign-in: `Supervisor::reopen_plan_delegation`, unless `PlanPrompt::key_chosen()`.
- The other-account row in place of correction 4's line, and `prompt=consent` in place of correction 5's.
- Withdrawing a stale prompt: `PlanPrompt::withdraw(cause)`.
- `/login` brings a dismissed prompt back: `plan_prompt::bring_back`.
- More hooks on `PlanHooks`.

---

# Part 4a: the mark, the nullable field, the access signal and the readers

**Base:** `6c4c58f`. **Branch:** one, from `main`. **Estimate:** about 550 changed lines (about 170 of code, about 380 of tests), up to 750. **Needs from the integrator:** nothing.

## 4a files

| File | Change |
|---|---|
| `crates/fusor-protocol/src/event.rs` | `Billing`. The `billing` field on `ModelTurn` (269 to 277) and `ProviderError` (298 to 308). `RequestMeta.max_tokens` (112) becomes `Option<u32>`, and its reader (117 to 140) requires the key. |
| `crates/fusor-protocol/src/lib.rs` | Re-export `Billing` (line 18). |
| `crates/fusor-protocol/tests/serde.rs` | Three tests. Its literals. |
| `crates/fusor-provider/src/provider.rs` | `Access`; `Provider::access` with a default (77 to 93). |
| `crates/fusor-provider/src/lib.rs` | Re-export `Access`. |
| `crates/fusor-provider/src/openai/mod.rs` | `access` in the `Provider` implementation (line 159). Nothing else. |
| `crates/fusor-provider/tests/openai_plan.rs` | One test. |
| `crates/fusor-agent/src/scanning.rs` | The wrapper forwards `access` and `check` (26 to 48). A new tests module at the end; the file has none today. |
| `crates/fusor-agent/src/fake.rs` | `FakeProvider::on_plan` (beside `with_id`, line 49) and its `access`. |
| `crates/fusor-agent/src/meter.rs` | `mark_plan`, `has_plan`. One test. |
| `crates/fusor-agent/src/rebuild.rs` | `billed_attempts` skips marked records (46 to 57). `has_plan_records`. Line 94 reads the nullable field. |
| `crates/fusor-agent/src/lib.rs` | Re-export `has_plan_records` (line 25). |
| `crates/fusor-agent/src/session.rs` | Five mechanical lines and no behaviour: `billing: None` in the four log literals (1147 to 1160, 1323 to 1331, 1581 to 1594, 1600 to 1608) and `Some(req.max_tokens)` at line 2152. |
| `crates/fusor-agent/tests/{lead_loop,rebuild,resume}.rs` | The pin, two tests, and the literals. |
| `crates/fusor-code/src/chatgpt/source.rs`, `chatgpt/fake.rs` | One test; `FakeResponses::models`. |
| Every other literal that builds a `ModelTurn`, a `ProviderError` log event or a `RequestMeta` | `billing: None`, or `Some(n)` for `max_tokens`. The trial build found them in `fusor-code/src/{launch,stats,tui_cmd}.rs`, `fusor-code/tests/stats.rs`, `fusor-eval/tests/runner.rs` and `fusor-tui/src/resume/tests.rs`. The build finds the rest. No assertion in those tests changes. |

No manifest or lock change. Nothing under `fusor-store`, `fusor-supervisor` or `fusor-policy` changes.

## 4a tasks

Each task, in every part: write the tests first and see them fail, then the code, then run the task's command. "Fails first" means the test does not compile or does not pass before the code is written. A pin passes from the start; its task says so.

### Task 4a.1: pin a key session's log before touching anything

**Do this task before any other edit.** Both tests are pins: they pass at the base commit and must pass, with only the mechanical edits named below, at every later point of step 4.

**Tests.**

- `a_metered_record_is_unchanged` (spec), in `fusor-protocol/tests/serde.rs`. Build one `ModelTurn` (model `gpt-6-luna`, a `RequestMeta` with `max_tokens` 4096, a usage with every kind of token, cost `0.0123`) and one `ProviderError` (class `Overloaded`, attempt 2, a model, a usage, a message). `serde_json::to_string` of each equals a string written in the test, captured at the base commit. Each string read back gives the same value. Task 4a.2 adds `billing: None` and `Some(4096)` to the two literals; the strings do not change.
- `a_key_session_logs_the_same_fields_and_charges_as_before`, in `fusor-agent/tests/lead_loop.rs`, with `session` and `err` (lines 169 and 245). Script: one `Overloaded` error with usage, then a completed turn. After the run, read `log.jsonl` as raw JSON lines.
  - The `model_turn` event's keys, in order, are `type`, `model`, `request`, `message`, `usage`, `cost_usd`, `stop`, `duration_ms`. Its `request` keys, in order, are `effort`, `cache_intent`, `cache_tier`, `max_tokens`, `prefix`, `message_count`. `max_tokens` is the number the request carried.
  - The `provider_error` event's keys, in order, are `type`, `class`, `attempt`, `model`, `usage`, `message`.
  - Neither holds a `billing` key.
  - `cost_usd` is `turn_cost` of the turn's usage. The meter's `spent` and `spend_usd` both equal the two costs added.
  - The key lists are captured at the base commit. They do not depend on the prompt's text.

**Run:** `cargo test --locked -p fusor-protocol --test serde a_metered_record_is_unchanged`, `cargo test --locked -p fusor-agent --test lead_loop a_key_session_logs`.

### Task 4a.2: the mark and the nullable field

**Files:** `event.rs`, `fusor-protocol/src/lib.rs`, every literal the build names.

**Change.**

- `Billing`, with `Debug`, `Clone`, `Copy`, `PartialEq`, `Eq`, `Hash`, `Serialize`, `Deserialize` and `rename_all = "snake_case"`. One variant, `Plan`.
- The `billing` field, last in both variants, as in "The central design", part 1. `LogEvent`'s own comment (lines 251 to 252) already asks for `serde(default)` on a new field.
- `RequestMeta.max_tokens: Option<u32>`. In its reader, `LoggedRequest.max_tokens` is read through a function that takes a present `null` or a number and refuses a missing key. With `deserialize_with` and no `default`, a missing key is an error, which is what is wanted.
- `rebuild.rs:94`: `turn.request.max_tokens.unwrap_or(0)`, with a comment that a plan request sends no limit (correction 9).
- `session.rs`: the five mechanical lines of the file table. The session still never writes a mark.

**Tests,** in `fusor-protocol/tests/serde.rs`:

- `a_plan_record_writes_its_mark_and_a_null_limit`: a `ModelTurn` with `billing: Some(Billing::Plan)`, `max_tokens: None`, intent `Long` and tier `Auto` writes `"billing":"plan"` as its last key, `"max_tokens":null` and `"cache_tier":"auto"`, and reads back equal. A marked `ProviderError` does the same.
- `a_record_with_no_limit_key_is_refused`: a `model_turn` line whose `request` has no `max_tokens` key does not parse. One with `"max_tokens":null` does.

**Run:** `cargo build --locked --workspace --tests`, then `cargo test --locked -p fusor-protocol`.

### Task 4a.3: a provider reports its access

**Files:** `provider.rs`, `fusor-provider/src/lib.rs`, `openai/mod.rs`.

**Change.** `Access` and the trait method, as in the central design. `OpenAiProvider::access` matches on its private `Auth` (`openai/mod.rs:51` to `58`): `Plan` for `Auth::Plan`, `Metered` for `Auth::Key`. `AnthropicProvider` and `OpenRouterProvider` are not edited: they take the default.

**Test,** in `tests/openai_plan.rs`:

- `only_a_plan_provider_reports_plan_access`: a provider from `plan_at_loopback` with the file's scripted source answers `Plan`. `OpenAiProvider::new`, an Anthropic provider and an OpenRouter provider answer `Metered`. No request is made.

**Run:** `cargo test --locked -p fusor-provider --test openai_plan --test openai_key_pin`.

### Task 4a.4: the wrapper and the scripted provider

**Files:** `scanning.rs`, `fake.rs`, `chatgpt/source.rs`, `chatgpt/fake.rs`.

**Change.**

- `ScanningProvider`: `fn access(&self) -> Access { self.inner.access() }` and `async fn check(&self)` that returns `self.inner.check().await`. The second is the seam step 3 left ("For step 4" in its plan): without it the plan's model list cannot be reached through what `plan_openai` returns.
- `FakeProvider` gains a private `plan: bool`, `pub fn on_plan(mut self) -> Self`, and `access`. `HeldProvider` is not edited.
- `FakeResponses::models(body)` in `chatgpt/fake.rs`: a `GET /v1/models` answer on the same mock server.

**Tests.**

- `the_wrapper_reports_its_inner_providers_access_and_forwards_the_check`, in `scanning.rs`: around `FakeProvider::new(vec![]).on_plan()` the wrapper answers `Plan`; around a plain one, `Metered`. Around a small provider written in the test whose `check` returns `Ok(Some(vec!["m"]))`, the wrapper's `check` returns the same.
- `the_real_plan_provider_reports_plan_access_through_the_wrapper`, in `chatgpt/source.rs`'s tests, with `wrap`, `plan_at_loopback`, a `FakeIssuer` and a `FakeResponses`: the provider `wrap` returns answers `Plan`; its `check` sends one `GET /v1/models` with the source's token and returns the listed slugs. A provider built with `OpenAiProvider::new` and wrapped the same way answers `Metered`.

**Run:** `cargo test --locked -p fusor-agent --lib scanning::`, `cargo test --locked -p fusor-code --bin fusor -- chatgpt::source`.

### Task 4a.5: the readers and the meter's flag

**Files:** `rebuild.rs`, `fusor-agent/src/lib.rs`, `meter.rs`.

**Change.**

- `billed_attempts`: a `ModelTurn` or a `ProviderError` whose `billing` is set yields nothing. The arms that track the model in use (`rebuild.rs:39` to `45`) are unchanged.
- `pub fn has_plan_records(log: &[LogRecord]) -> bool`: whether any `ModelTurn` or `ProviderError` is marked.
- `SpendMeter::mark_plan(&self)` sets a flag in the meter's state and calls the parent's, as `charge` does. `has_plan(&self) -> bool` reads this meter's own flag.

**Tests.**

- `a_resumed_session_prices_no_plan_attempt` (spec), in `tests/rebuild.rs`, written like the test at its line 17. A hand-built log: a metered turn at `0.50`; a marked turn with `cost_usd` 0; a marked failed attempt with usage, at a model the price table does not hold; a metered failed attempt with usage. `billed_costs` gives exactly two items, both `Some`, and their sum is the two metered costs. With the marks removed, the same log gives four items, one of them `None`. `has_plan_records` is true for the first log and false for a log with no mark.
- `a_resumed_session_starts_with_metered_spend_only`, in `tests/resume.rs`, with its `deps` and `events` helpers: a session whose log holds the records above is resumed; `spend_usd` equals the metered sum; the resume does not fail for the model with no price row.
- `the_plan_flag_goes_up_the_chain_and_never_exhausts_a_meter`, in `meter.rs`: with the three meters of the test at line 86, `mark_plan` on the lowest sets `has_plan` on all three; `spent` stays zero on all; a meter with a limit of zero dollars is exhausted as before and no more so for the flag; a meter with a limit of one cent is not exhausted. Calling `mark_plan` twice changes nothing.

**Run:** `cargo test --locked -p fusor-agent --lib meter::`, `cargo test --locked -p fusor-agent --test rebuild`, `cargo test --locked -p fusor-agent --test resume a_resumed_session_starts`.

## 4a verification

**The builder runs,** from the repository root. Add `--offline` to each if the sandbox needs it.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-protocol
cargo test --locked -p fusor-provider
cargo test --locked -p fusor-agent --lib
cargo test --locked -p fusor-agent --test rebuild
cargo test --locked -p fusor-agent --test lead_loop a_key_session_logs
cargo test --locked -p fusor-agent --test resume a_resumed_session_starts
cargo test --locked -p fusor-code --bin fusor -- chatgpt:: output::
cargo tree --locked -p fusor-code -e no-dev -f '{p} {f}' | grep fusor-provider
git status --short -- Cargo.toml Cargo.lock crates/fusor-policy crates/fusor-store crates/fusor-supervisor crates/fusor-provider/tests/fixtures
```

The `cargo tree` line shows `fusor-provider` with no feature after it. The last command prints nothing; `git status` also sees a new file that is not yet tracked.

**Left to the integrator:** the commit hook (`.githooks/pre-commit`); the full suites of `fusor-agent`, `fusor-code`, `fusor-tui`, `fusor-supervisor` and `fusor-eval`, whose other tests start `git` or child processes and whose literals this part edits.

## 4a: out of scope

- Everything in "Out of scope for all of step 4" at the end of this plan.
- Any line of `session.rs` beyond the five named. The session does not read `access` in this part.
- Any change to what `fusor stats`, the cost line or the JSON print (4b).
- A count of plan turns in the meter.
- `access` on `HeldProvider`, or any provider but `OpenAiProvider` answering `Plan`.

## 4a: how the reviewer checks it

1. No manifest, lock, store, policy or supervisor change. On the committed branch, `git diff --stat 6c4c58f -- <the paths of the last verification command>` prints nothing.
2. **The pins hold against the base commit.** In a scratch copy at `6c4c58f`, add only the two pin tests, without `billing: None` and with a bare `4096`: both pass.
3. `git diff 6c4c58f -- crates/fusor-agent/src/session.rs` shows five changed lines: four added `billing: None,` and one `Some(req.max_tokens)`.
4. In `event.rs`, both `billing` fields are last in their variants and carry `default` and `skip_serializing_if`. Remove `skip_serializing_if` for a moment: `a_metered_record_is_unchanged` fails. Restore it.
5. `Provider::access` has a default of `Metered`. `git grep -n "Access::Plan" crates` shows it in `provider.rs`, in `openai/mod.rs` once, in `fake.rs` once, and in tests.
6. Make the wrapper's `access` return `Metered` for a moment: two tests fail. Restore it.
7. In `billed_attempts`, the marked check comes before the price lookup. Move it after for a moment: `a_resumed_session_prices_no_plan_attempt` fails on the model with no row. Restore it.
8. `nothing_at_launch_builds_plan_access_yet` passes unedited. `fusor --help` prints what it printed at the base commit.
9. Nothing under "4a: out of scope" appears in the diff.

---

# Part 4b: sums and displays

**Base:** `main` after 4a merges. **Estimate:** about 690 changed lines (about 260 of code, about 430 of tests), up to 950. **Needs from the integrator:** nothing.

## 4b files

| File | Change |
|---|---|
| `crates/fusor-code/src/stats.rs` | `PlanTally`; `Summary.plan_usage`; `from_log`, `absorb`, `wasted`; the table and the JSON. Tests. |
| `crates/fusor-code/src/output.rs` | `cost_line`; `fusor.plan_usage` in `result_json`. Tests. |
| `crates/fusor-code/src/launch.rs` | Two lines in `reopen` (after line 879). One test. |
| `crates/fusor-tui/src/status.rs` | `spend` says `metered` when the meter has the flag. |
| `crates/fusor-tui/src/resume.rs` | The picker's spend says `metered` for a log with a marked record (383, 516 to 518). |
| `crates/fusor-tui/src/commands/tests.rs`, `src/resume/tests.rs` | Tests. |
| `crates/fusor-eval/src/runner.rs`, `tests/runner.rs` | `log_spend` skips marked records (593 to 601). One test. |
| `crates/fusor-code/src/testdata/key_session_*.txt` (new) | The four fixtures of Task 4b.1. |

**Naming.** In `fusor-code`, no field or variable is named `plan` ("The central design", part 8). The summary's field is `plan_usage`.

## 4b tasks

### Task 4b.1: pin a key session's output before touching it

**Do this task before any other edit of this part.** Both tests pass at the base of this part.

**Tests.**

- `a_key_session_prints_what_it_printed_before`, in `stats.rs`'s tests. A store in a temporary directory, written by the test as `cost_and_stats_text_name_each_provider_model` writes one (`tui_cmd.rs:409`): a lead session with a start record, one metered turn with cache writes, and one metered failed attempt with usage; one sidekick session with its `parent` set and one metered turn. A price table written in the test, with an `as_of` date in 2099 so it is never stale. Then `Summary::from_session`, and:
  - `stats_text`, `stats_json` printed with `{:#}`, `cost_line`, and `result_json` printed with `{}` for `OutputFormat::Json` and a completed outcome, each equal to a fixture file, after the two session ids are replaced by `LEAD` and `CHILD`.
  - The fixtures are captured from this part's base, before any other edit. They are read with `include_str!`.
- `a_key_sessions_spend_text_is_unchanged`, in `fusor-tui/src/commands/tests.rs`: `Status::spend` for a meter charged `0.25` is `$0.25`, and for a fresh one `$0.00`. In `resume/tests.rs`, under the same name: the picker's line for a key log is the line it is today.

**Run:** `cargo test --locked -p fusor-code --bin fusor a_key_session_prints`, `cargo test --locked -p fusor-tui --lib a_key_sessions_spend_text`.

### Task 4b.2: the sums

**File:** `stats.rs`.

**Builds on:** `Tally` (29 to 70), `Summary` (99 to 148), `from_log` (154 to 293), `absorb` (365 to 392), `logged_tier` (408 to 416), `wasted` (554 to 647).

**Change.**

- `pub struct PlanTally { pub turns: u32, pub failed: u32, pub usage: Usage }`, with `Default`.
- `Summary.plan_usage: BTreeMap<String, PlanTally>`, keyed as `models` is. `pub fn has_plan(&self) -> bool` (the map is not empty) and `pub fn plan_turns(&self) -> u32`.
- `from_log`, the `ModelTurn` arm (220 to 269), for a marked turn:
  - the compaction bookkeeping still runs (`compacting.take()`), but `compaction_usd` is not touched;
  - `s.turns` still rises;
  - the tally for the model gains one turn and the usage; `s.add` is not called, so `models`, `total` and `known_usd` do not move;
  - the tier is taken as logged, without `logged_tier`, so `auto` is not an unexpected tier;
  - `caller` is set and the miss analysis runs, as for any turn.
- `from_log`, the `ProviderError` arm (270 to 287), for a marked attempt: `compacting.take()` as today; then the tally gains one failed attempt and, when there is usage, its tokens. No price lookup. No `cost_issue`.
- `absorb`: a sidekick's `plan_usage` is added to the lead's, model by model.
- `wasted`, the lead's loop (617 to 645): a marked record is skipped. The sidekick part needs no change: it sums each session's `total.cost_usd`, which already leaves marks out.
- `unread` (395 to 404) is unchanged.

**Tests,** in `stats.rs`'s tests, on hand-written stores:

- `a_plan_turn_or_failed_plan_attempt_adds_nothing_to_any_dollar_sum` (spec). Every session is at `openai:gpt-6-luna`. The lead has one marked turn, one marked failed attempt with usage, and then one metered turn at `0.25`, as a session moved to the key has. One sidekick session has one marked turn. A second has one metered turn at `0.10`, and the journal says its task ended cancelled. The journal also holds a takeover the lead abandoned, around the lead's marked turn. Then: `total.cost_usd` is `0.35`; `known_usd` is `0.35`; `sidekick_usd` is `0.10`; `models["openai:gpt-6-luna"]` has cost `0.35` and the two metered turns' tokens only; `wasted_usd` is `0.10`, so the takeover's marked turn added nothing; `turns` is 4; `plan_usage["openai:gpt-6-luna"]` has 2 turns, 1 failed attempt and the three marked records' tokens. A second log whose marked turn is a compaction's summary: `compaction_usd` is zero and `compactions` is 1.
- `a_plan_model_without_a_price_row_leaves_the_total_a_number` (spec): the marked turn and the marked failed attempt are at `openai:no-such-model`. `total.cost_usd` is `Some`, `cost_issue` is `None`, `wasted_usd` is not made unknown by it. The same log without the marks gives `None` and a `cost_issue`, which shows the test bites.
- `a_model_used_both_ways_is_tallied_twice`: one model with a metered turn and a marked turn has an entry in `models` with the metered usage only and an entry in `plan_usage` with the marked usage only.
- `a_marked_turn_is_not_an_unexpected_tier`: a marked turn at `openai:gpt-6-luna` with tier `auto` leaves `unexpected_tiers` empty; an unmarked one with the same tier does not.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- stats::`.

### Task 4b.3: the displays

**Files:** `stats.rs` (`stats_text` 795 to 955, `stats_json` 763 to 793), `output.rs` (`result_json` 283 to 365, `cost_line` 369 to 391).

**Change.** As the display table in "The central design", part 1, and:

- `stats_text`: the model column's width and the write-tier columns also take the plan rows into account (`model_width`, 803 to 808; `columns`, 810 to 817). With no plan row both are computed from what they are computed from today.
- The plan line under `Prices …` uses `1 turn` and `1 failed attempt` in the singular, and leaves out the failed part when it is zero.
- `stats_json` and `result_json` add their plan key only when `has_plan()`.
- `cost_line`: `metered` follows the total, and the plan clause follows the roles, only when `has_plan()`. An unread log (`!s.logged`) prints what it prints today.

**Test,** in `stats.rs`'s tests:

- `no_output_shows_a_dollar_figure_for_a_plan_model` (spec). The store of the first test of Task 4b.2, in which one model is used both ways. Then:
  - `stats_text`: two rows start `openai:gpt-6-luna`. One is the metered row, with cost `0.35`. The other ends with `plan`, holds the marked tokens, and has no digit in its cost column. The `subtotal openai` and `total` rows have cost `0.35` and the metered tokens only. The plan row comes after the subtotal and before `total`. The plan line is present and says `2 turns, 1 failed attempt`.
  - `stats_json`: `plan_models["openai:gpt-6-luna"]` has `"billing": "plan"`, `turns`, `failed_attempts` and the token keys, and no key that ends in `usd`; `models["openai:gpt-6-luna"].cost_usd` is `"0.35"`.
  - `cost_line` is exactly `fusor: cost $0.35 metered: lead openai:gpt-6-luna $0.25, sidekick openai:gpt-6-luna $0.10 · 2 turns on your ChatGPT plan (no dollar figure); prices as of 2099-01-01`.
  - `result_json`: `total_cost_usd` is `0.35`; `usage.input_tokens` is the metered input only; `fusor.cost_by_model` is `{"openai:gpt-6-luna": "0.35"}`; `fusor.plan_usage` holds the tally and no key that ends in `usd`; `num_turns` is 4.
  - In none of the four texts does the word `free` or `included` appear.
  - A session with only marked records prints `fusor: cost $0 metered · 1 turn on your ChatGPT plan (no dollar figure); prices as of 2099-01-01`.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- stats:: output::`. `a_key_session_prints_what_it_printed_before` and `golden_price_dates_in_stats_and_print_json` pass unedited.

### Task 4b.4: the spend text, the picker, the eval sum and the resume

**Files:** `status.rs`, `fusor-tui/src/resume.rs`, `fusor-eval/src/runner.rs`, `launch.rs`.

**Change.**

- `Status::spend` (`status.rs:77`): `usd(spent)`, then ` metered` when the meter's `has_plan()` is true. With no meter, or no flag, the text is today's. `/cost` and `/status` print this text already (`commands.rs:371`, `408`), and the status line too (`status.rs:52`); none of them is edited.
- `choices` (`fusor-tui/src/resume.rs:383`): `Choice` gains `metered: bool`, set from `fusor_agent::has_plan_records`. The line (516 to 518) adds ` metered` after the figure when it is set.
- `log_spend` (`runner.rs:593` to `601`): both arms skip a marked record.
- `reopen` (`launch.rs:849` to `881`): after `meter.charge(summary.known_usd)`, call `meter.mark_plan()` when `summary.has_plan()`.

**Tests.**

- `the_spend_text_says_metered_once_a_plan_turn_was_seen`, in `commands/tests.rs`: a meter charged `0.42` and marked gives `$0.42 metered`; `/cost`'s first line and `/status`'s spend line hold it; the status line holds it. A marked meter with no spend gives `$0.00 metered`, never `$0.00` alone.
- `the_picker_marks_a_session_with_plan_turns`, in `resume/tests.rs`: a log with a marked turn gives a line with `$0.25 metered`.
- `the_eval_sum_leaves_marked_records_out`, in `fusor-eval/tests/runner.rs`, beside the existing tests of `logged_spend`: a marked turn and a marked failed attempt at a model with no price row leave the sum a number, equal to the metered records' sum.
- `a_resumed_plan_session_sets_the_meters_flag`, in `launch.rs`'s tests, modelled on `resumed_session_counts_earlier_spend_against_the_budget` (line 1424): after a resume of a session whose log has a marked turn, `launch.meter.has_plan()` is true and `spent` is the metered sum. The builder cannot run this one: it needs `git`.

**Run:** `cargo test --locked -p fusor-tui --lib -- the_spend_text the_picker_marks a_key_sessions_spend_text`, `cargo test --locked -p fusor-eval --test runner the_eval_sum`.

## 4b verification

**The builder runs:**

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-code --bin fusor -- stats:: output:: tui_cmd:: chatgpt::
cargo test --locked -p fusor-tui --lib -- the_spend_text the_picker_marks a_key_sessions_spend_text
cargo test --locked -p fusor-eval --test runner the_eval_sum
git status --short -- Cargo.toml Cargo.lock crates/fusor-policy crates/fusor-store crates/fusor-supervisor crates/fusor-agent crates/fusor-provider crates/fusor-protocol
```

The last command prints nothing.

**Left to the integrator:** the commit hook; `cargo test --locked -p fusor-code` in full, which runs `a_resumed_plan_session_sets_the_meters_flag` and the `fusor stats` tests that start the binary (`crates/fusor-code/tests/stats.rs`); the full suites of `fusor-tui` and `fusor-eval`.

## 4b: out of scope

- Everything in "Out of scope for all of step 4".
- The status line's `Using ChatGPT plan` and `API key`, the destinations line and `Manage usage` (step 5).
- The blended rate, and any estimate in the model picker.
- A count of plan turns anywhere but in the summary read from the log.
- The task panel's row and `Delegate status` (4c). The unattended line and `fusor.plan_access` (4d).

## 4b: how the reviewer checks it

1. Nothing outside the files of this part changed; the last verification command prints nothing on the committed branch against this part's base.
2. **The pin holds against the base.** Check out this part's base, add only `a_key_session_prints_what_it_printed_before` and its four fixtures: it passes.
3. In `from_log`, a marked record never reaches `s.add`, `prices.lookup_ref` or `compaction_usd`. Let a marked failed attempt fall through to the price lookup for a moment: `a_plan_model_without_a_price_row_leaves_the_total_a_number` fails. Restore it.
4. Read the four texts of `no_output_shows_a_dollar_figure_for_a_plan_model` by eye against the display table.
5. `git grep -n "has_plan()" crates/fusor-code/src crates/fusor-tui/src` shows every place a plan word is printed sitting behind that check.
6. `Status::spend` is the only edit in `status.rs`. `commands.rs` is not in the diff.
7. `git grep -n "[^_a-z]plan\b" -- crates/fusor-code/src ':!crates/fusor-code/src/chatgpt'` shows no new field or variable named `plan`. `nothing_at_launch_builds_plan_access_yet` passes unedited.
8. Nothing under "4b: out of scope" appears in the diff.

---

# Part 4c: the supervisor

**Base:** `main` after 4b merges. **Estimate:** about 820 changed lines (about 260 of code, about 560 of tests), up to 1,100. **Needs from the integrator:** every test of `tests/plan_access.rs`, which needs `git`.

## 4c files

| File | Change |
|---|---|
| `crates/fusor-protocol/src/journal.rs` | `PlanCause`, `PlanAnswer`; the two entries, after `ModeChanged` (491 to 493). |
| `crates/fusor-protocol/tests/serde.rs` | One test, and one arm in its exhaustive match on `JournalEntry`. A trial build found no other exhaustive match on the entries. |
| `crates/fusor-supervisor/src/plan_access.rs` (new) | `PlanState`; `PlanStops`; `PlanStopReport`; the supervisor's five methods; unit tests. |
| `crates/fusor-supervisor/src/lib.rs` | Declare the module; re-export `PlanStops` and `PlanStopReport`. |
| `crates/fusor-supervisor/src/supervisor.rs` | `providers` behind a mutex (288, 597 to 605, 1937 to 1940). `State.plan_access` (220 to 257). The stop in `after_run` (2018 to 2035). The refusal in `delegate_start` (after 1235). `TaskRow.on_plan` (260 to 274, 3237 to 3254). `"on_plan"` in `status` (3207 to 3233). |
| `crates/fusor-supervisor/src/task.rs` | `Task.on_plan: bool`. |
| `crates/fusor-supervisor/src/end_run.rs` | `RunReport.plan_access` and `RunReport.plan_paused` (68 to 90); `run_report` fills them (720 to 734). |
| `crates/fusor-supervisor/src/resume.rs` | The fold sets a share's plan flag from its sessions' logs (428 to 433). |
| `crates/fusor-supervisor/tests/plan_access.rs` (new), `tests/common/mod.rs` | The tests; the test router can report plan access. |
| `crates/fusor-tui/src/panel.rs`, `src/panel/tests.rs` | The row's spend text (138 to 146). One test. The `TaskRow` literals in `panel/tests.rs`, `quit/tests.rs`, `models/tests.rs` and `render.rs` gain the field. |

`tools.rs`, `review.rs`, `machine.rs` and `fusor-agent` do not change.

## 4c tasks

### Task 4c.1: the journal entries

**Change.** In `journal.rs`: `PlanCause { SignInEnded, PlanLimit }` and `PlanAnswer { NotNow, TryAgain, UseKey }`, both `snake_case`, `Copy`, `PartialEq`, `Eq`; the two entries of "The central design", part 3. `PlanCause::of(&ErrorClass) -> Option<PlanCause>` gives the cause for the two classes and `None` for every other.

**Test,** in `serde.rs`:

- `the_plan_access_entries_have_stable_names`: `PlanAccessStopped { cause: PlanLimit, tasks: [t3] }` writes `{"type":"plan_access_stopped","cause":"plan_limit","tasks":["t3"]}`; an entry with no `tasks` key reads as an empty list; `PlanAccessAnswer { cause: PlanLimit, answer: UseKey }` writes `"answer":"use_key"`. Both read back. `PlanCause::of` is `None` for `RateLimited`, `CreditsExhausted` and `Auth`.

**Run:** `cargo test --locked -p fusor-protocol`.

### Task 4c.2: the state, and what it decides

**File:** `plan_access.rs`. Pure code first, so the builder can test it.

```rust
/// Where plan access stands in this run. Kept in the supervisor's state.
#[derive(Debug, Default)]
pub(crate) struct PlanState {
    /// The cause that closed plan delegation; `None` while it is open.
    closed: Option<PlanCause>,
    /// Every task that paused with a plan cause, in order. Never shortened.
    stops: Vec<(TaskId, PlanCause)>,
    /// Raised at every stop, so the chat sees each once.
    seq: u64,
    /// The person moved OpenAI to the key for the rest of the session.
    on_key: bool,
}
```

- `stop(&mut self, task, cause) -> bool`: adds to `stops`, raises `seq`, and closes with `cause` when it is open and `on_key` is false. Returns whether delegation is closed after it.
- `refuses(&self, sidekick: Access) -> Option<PlanCause>`: the cause, when closed and the sidekick's provider is on the plan.
- `reopen(&mut self)`: opens. `key_chosen(&mut self)`: opens and sets `on_key`.
- `report(&self) -> Option<PlanStopReport>`: `None` with no stop; else the cause of the first stop and every task, in order, each once.
- `view(&self) -> PlanStops`: `seq`, `closed`, `stops`, `on_key`, for the chat.

**Tests,** in `plan_access.rs`:

- `the_first_stop_closes_and_a_later_cause_does_not_replace_it`: two stops with different causes: `refuses(Plan)` is the first cause; `report()` names the first cause and both tasks; `seq` is 2.
- `a_metered_sidekick_is_never_refused`: closed, `refuses(Metered)` is `None`.
- `a_reopen_opens_and_keeps_the_list`: after `reopen`, `refuses(Plan)` is `None` and `report()` still names the task. A new stop closes again and raises `seq`.
- `after_the_key_a_stop_is_listed_and_closes_nothing`: after `key_chosen`, a stop is in `report()` and `refuses(Plan)` is `None`.

**Run:** `cargo test --locked -p fusor-supervisor --lib plan_access::`.

### Task 4c.3: the supervisor's methods and the two call sites

**Files:** `plan_access.rs`, `supervisor.rs`, `task.rs`.

**Builds on:** `append` (`supervisor.rs:984`), `queue` (1062), `after_run` (1990 to 2060), `delegate_start` (1227 to 1268), `class_name` (384 to 391).

**Change.**

- `Supervisor.providers` becomes `Mutex<Providers>`. `open` builds it as today (597 to 605). The one reader (1937 to 1940) locks it, takes the entry and releases the lock before anything is awaited.
- Where a sidekick session takes its provider (1937 to 1940), `Task.on_plan` is set from that provider's `access()`.
- `after_run`, in the `ProviderPause` branch, when `PlanCause::of(class)` is a cause: under the state lock, `plan_access.stop(id, cause)`, then `append` of `PlanAccessStopped { cause, tasks: vec![id] }`. When the stop left delegation closed, the event text gains the sentence of the central design, part 3, before its closing tag. For every other class the text is today's, character for character.
- `delegate_start`: after the `stopped` check (1233 to 1235) and before `step_free`, when `plan_access.refuses(sidekick's access)` is a cause, return the refusal text of the central design. Nothing is admitted, snapshotted or journalled.
- In `plan_access.rs`, on `Supervisor`:
  - `pub fn plan_stops(&self) -> PlanStops`.
  - `pub fn reopen_plan_delegation(&self, cause: PlanCause, answer: PlanAnswer) -> Result<(), String>`: journals `PlanAccessAnswer { cause, answer }` (step 4 passes `TryAgain`; step 6 passes its own); on a failed write returns the stop's message and changes nothing; else opens, and queues one event for the lead: `<fusor_event kind="delegation" status="open">\nthe person acted: Delegate start is accepted again\n</fusor_event>`.
  - `pub fn use_openai_key(&self, cause: PlanCause, provider: Arc<dyn Provider>) -> Result<(), String>`: refuses a provider whose id is not OpenAI or whose access is not `Metered`, and refuses when the sidekicks' model is at OpenAI and has no price row. Then journals `UseKey`; on a failed write returns the message and changes nothing. Then wraps the provider in a `ScanningProvider` with the supervisor's scanner, as `open` does, puts it in the map with `Providers::with` (`providers.rs:45`), calls `key_chosen`, and queues the same event for the lead.
  - `pub fn record_plan_answer(&self, cause, answer) -> Result<(), String>`: journals the entry. For `NotNow`.
  - `pub fn record_lead_plan_stop(&self, cause) -> Result<(), String>`: journals `PlanAccessStopped { cause, tasks: vec![] }`.

**Tests,** in the new `tests/plan_access.rs`, on the harness of `tests/common/mod.rs` (`H`, line 732; `Router`, line 236). The router gains `on_plan()`, after which its `access` answers `Plan`; a second scripted provider with `with_id(ProviderId::OpenAi)` stands for the key. A sidekick "stops" when its script's first item is an error of class `PlanLimit` or `SignInEnded`.

- `a_plan_pause_pauses_the_task_and_the_lead_carries_on` (spec): the task's state is unchanged and its row's `paused` is `PlanLimit`. The lead's next request holds the event text with the added sentence. The lead's script then runs two more tool calls and ends its turn: all three requests reach the lead's provider. The journal holds one `PlanAccessStopped` with the task. `plan_stops()` has `seq` 1 and the cause. The same for `SignInEnded`.
- `delegation_to_a_plan_sidekick_is_refused_after_a_plan_pause_and_the_lead_may_do_the_work` (spec): after the stop, `Delegate start` on another step returns an error that holds `ChatGPT plan limit reached` and `Do the work yourself`; no `TaskClaimed` and no `Snapshot` entry was written for it. `Delegate cancel` of the paused task succeeds. The lead then writes the file itself with `Write`, and the write is in the tree.
- `after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again` (spec), the supervisor's half: `reopen_plan_delegation(PlanLimit, TryAgain)` journals `TryAgain`; the lead's next request holds the `delegation` event; a new `Delegate start` is accepted; that task stops too; `seq` is 2 and delegation is closed again. The first task is still paused.
- `the_key_choice_ends_with_the_session_and_is_not_replayed_on_resume_or_clear` (spec), the supervisor's half: after `use_openai_key`, the journal holds `UseKey`. The run is then ended as a quit that parks (`RunEnd::Quit`), and the supervisor is resumed from the same journal with a fresh router on the plan, as `tests/resume.rs` does (line 75): its `plan_stops()` is empty, `on_key` is false, the restarted task's first request goes to the plan router and not to the key provider, and no settings file was written.
- `a_session_running_at_the_answer_keeps_its_marking_and_a_plan_lead_moved_to_the_key_is_priced` (spec), the supervisor's half: one task is held mid-request on the plan router (`before`, `common/mod.rs:286`); `use_openai_key` is called; the held task's later requests still reach the plan router; a task started after the answer sends its requests to the key provider.
- `use_openai_key_refuses_what_is_not_a_metered_openai_provider`: a provider with another id, and one that answers `Plan`, are refused; the journal has no `UseKey`; the map is unchanged.
- `an_unattended_run_asks_nothing_says_it_once_and_exits_7_with_a_paused_task` (spec), the supervisor's half: an unattended harness; a task stops; the lead ends its turn; `end_run(RunEnd::Done)` gives a report whose `paused` holds `(t1, PlanLimit)`, whose `plan_access` is `{PlanLimit, [t1]}`, whose `plan_paused` holds `t1`, and for which `needs_you()` is true. Nothing asked the approver.
- `a_cancelled_paused_task_still_shows_in_plan_access_and_the_exit_is_the_leads` (spec), the supervisor's half: as above, but the lead cancels the task and does the work. The report's `paused` and `parked` are empty, `needs_you()` is false, and `plan_access` still holds the task.
- `a_key_pause_closes_nothing_and_its_event_text_is_unchanged` (pin): a sidekick that fails with `CreditsExhausted`: the lead's event text is exactly today's string (`supervisor.rs:2026` to `2031`); another `Delegate start` is accepted; `plan_access` is `None`; the journal has neither new entry.

**Run:** the builder runs `cargo test --locked -p fusor-supervisor --lib` and `cargo build --locked -p fusor-supervisor --tests`. The tests above are the integrator's.

### Task 4c.4: the report, the rows and the resume

**Files:** `end_run.rs`, `supervisor.rs`, `resume.rs`, `panel.rs`.

**Change.**

- `RunReport.plan_access: Option<PlanStopReport>`, from `plan_access.report()`, and `RunReport.plan_paused: Vec<TaskId>`, the tasks in `paused` whose `Task.on_plan` is true. `needs_you` does not read either. `from_journal` (147 to 164) leaves both empty: a session read from its journal alone has no live stop.
- `TaskRow.on_plan: bool`, true when the step's meter `has_plan()`. `status` adds `"on_plan": true` under the same condition, and no key otherwise.
- The fold (`resume.rs:428` to `433`): when a child session's log `has_plan_records`, the task's share is marked with `mark_plan`.
- `panel.rs`, `line`: the spend text is `plan` when `on_plan` and the spend is zero, `$0.1200 + plan` when `on_plan` and it is not, and today's otherwise.

**Tests.**

- `a_plan_task_row_shows_plan_not_dollars`, in `panel/tests.rs`, with its `row` helper (line 52): a row with `on_plan` and no spend holds `plan` and no `$`; with spend `0.12` it holds `$0.1200 + plan`; without `on_plan` it is the text of `a_row_shows_id_title_state_model_spend_and_time` (line 72).
- `a_restored_plan_step_keeps_its_mark`, in `tests/plan_access.rs`: after a restart from the journal, the row of a task whose session log has a marked turn has `on_plan`. The integrator's.

**Run:** `cargo test --locked -p fusor-tui --lib -- a_plan_task_row a_row_shows`.

## 4c verification

**The builder runs:**

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-protocol
cargo test --locked -p fusor-supervisor --lib
cargo test --locked -p fusor-tui --lib -- a_plan_task_row a_row_shows
git status --short -- Cargo.toml Cargo.lock crates/fusor-policy crates/fusor-store crates/fusor-agent crates/fusor-provider crates/fusor-code crates/fusor-supervisor/src/tools.rs crates/fusor-supervisor/src/machine.rs
```

The last command prints nothing.

**Left to the integrator:** the commit hook; `cargo test --locked -p fusor-supervisor` in full, with every test of `tests/plan_access.rs` named above; the full suite of `fusor-tui`.

## 4c: out of scope

- Everything in "Out of scope for all of step 4".
- Any caller of `use_openai_key`, `reopen_plan_delegation`, `record_plan_answer` or `record_lead_plan_stop` outside tests. The chat calls them in 4f and 4g.
- Restarting a paused task on an answer. Cancelling a queued task at a stop.
- A new task state or machine event. `Event::ProviderPause` is used as it is.
- A change to what a rate limit does (`wait_out_limit`, `supervisor.rs:2064`).
- Reading either journal entry back.

## 4c: how the reviewer checks it

1. The last verification command prints nothing against this part's base.
2. `git grep -n "use_openai_key\|reopen_plan_delegation" -- crates ':!crates/fusor-supervisor'` prints nothing.
3. In `after_run`, the stop is recorded and journalled under one hold of the state lock, and only when `PlanCause::of` gives a cause. For any other class the branch runs today's statements.
4. In `delegate_start`, the refusal comes before `step_free`, `admit_brief` and `snapshot_and_sync`.
5. In `use_openai_key`, the journal write comes before the map is changed. Swap them for a moment and make the store refuse the write (as `tests/supervisor.rs` does for its journal-failure test): the map must be unchanged. Restore it.
6. The provider map's lock is never held across an await.
7. `resume.rs` reads neither new entry. `git grep -n "PlanAccess" crates/fusor-supervisor/src/resume.rs` prints nothing.
8. `needs_you` has no new term.
9. Nothing under "4c: out of scope" appears in the diff.

---

# Part 4d: unattended runs

**Base:** `main` after 4c merges. **Estimate:** about 385 changed lines (about 130 of code, 25 of documentation, about 230 of tests), up to 520. **Needs from the integrator:** nothing.

## 4d files

| File | Change |
|---|---|
| `crates/fusor-code/src/output.rs` | `plan_pause_hint`; the key clause; `PlanStopView` and `plan_stop`; `plan_stop_line`; `fusor.plan_access`; `paused_task_lines` and `left_json` use them. Tests. |
| `crates/fusor-code/src/headless.rs` | `drive` (927 to 1056) prints the line and skips the lead's generic pause line for a plan cause. `report_notes` (1074) takes whether a key exists. One line in `drive`'s pattern. |
| `crates/fusor-code/src/launch.rs` | `Launch.openai_key` and the closure that builds it. |
| `crates/fusor-code/src/tui_cmd.rs` | `summary` passes whether a key exists (316). |
| `docs/headless.md` | One paragraph. |

**Naming.** Nothing in these files is named `plan` alone.

## 4d tasks

### Task 4d.1: the key provider at launch, and the texts

**Change, `launch.rs`.**

- `pub(crate) type KeyProvider = Arc<dyn Fn() -> Result<Arc<dyn Provider>, String> + Send + Sync>;`
- `Launch.openai_key: Option<KeyProvider>`, with a comment: builds the OpenAI provider on the API key; present when a key exists; called only when the person chooses the key at the plan-limit prompt.
- In `prepare`, after the loop that builds the providers (528 to 539): when `keys.get(ProviderId::OpenAi)` is a key, a closure that owns the key as a `SecretString`, the `providers.openai.baseUrl` setting and the scanner, and returns `build_provider` (line 944) inside a `ScanningProvider`, with the error as text. Otherwise `None`. If the picker's part 2d has merged, the closure calls its `scanned_provider` instead.
- The closure is not called anywhere in this part.

**Change, `output.rs`.**

- `pub fn plan_pause_hint(c: &ErrorClass) -> &'static str`, the hint for a pause that came from a plan provider:

  | Class | Hint |
  |---|---|
  | `SpendCap` | `raise the limit you set for Fusor at https://chatgpt.com/settings/usage` |
  | `CreditsExhausted` | `buy usage at https://chatgpt.com/settings/usage` |
  | `RetiredModel` | `pick another model with --model or --sidekick-model` |
  | `Auth` (cannot arise) | `run fusor login` |
  | every other class | what `pause_hint` gives |

- `fn hint(c, on_plan: bool, key: bool) -> String`: `plan_pause_hint` or `pause_hint`; then, for `PlanLimit` and only with a key, `, or pass --openai-auth api-key`. This is the caller's key clause step 3 left.
- `paused_task_lines(r, key, print: bool)` and `left_json`'s `fix` use it, with `on_plan` from `r.plan_paused`. In print mode a task whose class is one of the two plan causes gets no line (correction 12). `RunInfo` gains `openai_key: bool`.
- `pub struct PlanStopView { cause, tasks: Vec<(TaskId, bool)>, lead_paused: bool }`, the bool being "still paused", and `pub fn plan_stop(o: &TurnOutcome, lead_on_plan: bool, r: Option<&RunReport>) -> Option<PlanStopView>`:
  - the tasks and the cause come from `r.plan_access`; a task is still paused when `r.paused` names it;
  - `lead_paused` is true when the outcome is `Paused` with a plan cause and the lead's provider was on the plan; the cause is then the lead's if no task set one;
  - `None` when neither.
- `pub fn plan_stop_line(v: &PlanStopView, key: bool, id: &SessionId) -> String`, the line of "The central design", part 6, with correction 13's forms.
- `result_json` adds `fusor.plan_access` when `run.plan_stop` is set. `RunInfo` carries the view.

**Change, `headless.rs`.**

- `drive`: read `deps.provider.access()` before the session takes `deps` (before line 971). After the cost line (1043): when `plan_stop(..)` is a view, print `fusor: ` and `plan_stop_line`. The generic `paused:` line (1044 to 1049) is printed only when the class is not a plan cause; for any other class on a plan provider it uses `plan_pause_hint`.
- `report_notes(mode, r, landings, tag, pending, key)`.

**Tests,** in `output.rs`'s tests, all on values built in the test:

- `an_unattended_run_asks_nothing_says_it_once_and_exits_7_with_a_paused_task` (spec), the output's half. A completed outcome and a report with `paused: [(t3, PlanLimit)]`, `plan_paused: [t3]`, `plan_access: {PlanLimit, [t3]}`. `exit_code` is 7. `plan_stop_line` with a key is exactly the spec's sentence with the session's id; without a key it has no `--openai-auth`. `report_notes` in print mode has no line that starts `task t3 paused`. `result_json` has `fusor.plan_access` equal to `{"stopped": "plan_limit", "tasks": ["t3"]}`, and `left.paused[0].fix` ends with `, or pass --openai-auth api-key` only with a key. For `SignInEnded` the line's remedy is `run fusor login` and holds no `--openai-auth`.
- `a_cancelled_paused_task_still_shows_in_plan_access_and_the_exit_is_the_leads` (spec), the output's half: a completed outcome and a report with nothing paused and `plan_access: {PlanLimit, [t3]}`. `exit_code` is 0. The line reads `task t3 paused (since cancelled)`. The JSON field still names `t3`.
- `a_lead_on_the_plan_exits_4_at_a_plan_limit_with_no_task_left` (spec), the output's half: outcome `Paused { PlanLimit }`, the lead on the plan, no report: `exit_code` is 4; the line is `ChatGPT plan limit reached; the lead is paused. To continue: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key; then fusor --resume <id>.`; the JSON has `{"stopped": "plan_limit", "tasks": []}`. With a report that also leaves a task paused, `exit_code` is 7.
- `no_hint_under_plan_access_names_api_key_billing`: for every `ErrorClass`, `plan_pause_hint` holds none of `key`, `console`, `setup`, `api` or `openai`, in any letter case. `hint(PlanLimit, true, true)` is the only text that names the flag.
- `several_stopped_tasks_are_named_once_each`: two tasks, one still paused: `task t3 is paused and task t5 paused (since cancelled)`.
- `a_key_run_has_no_plan_line_and_no_plan_fields` (pin): a report with `paused: [(t3, CreditsExhausted)]` and no plan field: `plan_stop` is `None`; `paused_task_lines` is `task t3 paused: credits_exhausted; add credits`; the JSON has no `plan_access` key and `fix` is `add credits`.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- output::`.

### Task 4d.2: the document

**File:** `docs/headless.md`. One paragraph before the link at the end, in the file's own style:

- it applies to a run whose OpenAI requests use a ChatGPT sign-in;
- nothing is asked and the access never changes in `-p`;
- the stderr line, quoted once;
- `fusor.plan_access` and `fusor.plan_usage`, with their keys;
- the exit codes are unchanged: 4 when the lead itself is on the plan and stops, 7 when a task is left paused, the lead's own code when the lead cancelled the task.

No other document changes.

## 4d verification

**The builder runs:**

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-code --bin fusor -- output:: stats:: tui_cmd:: chatgpt::
git status --short -- Cargo.toml Cargo.lock crates/fusor-policy crates/fusor-store crates/fusor-agent crates/fusor-provider crates/fusor-protocol crates/fusor-supervisor crates/fusor-tui
```

The last command prints nothing.

**Left to the integrator:** the commit hook; `cargo test --locked -p fusor-code` in full: the unit tests of `launch.rs` and `headless.rs` start `git`, and the integration tests start the `fusor` binary. They show that a key run prints and exits as before.

## 4d: out of scope

- Everything in "Out of scope for all of step 4".
- Any call of the `openai_key` closure. Any hook for the chat (4g).
- `--openai-auth` itself: the line names a flag that step 5 adds.
- A plan line printed while the run is still going.
- README, `SECURITY.md` and the changelog.

## 4d: how the reviewer checks it

1. The last verification command prints nothing against this part's base.
2. The line for one paused task with a key is the spec's sentence, letter for letter.
3. `git grep -n "openai_key" crates/fusor-code/src` shows the field, its one assignment in `prepare`, the pattern in `drive`, and reads that only ask whether it is set. Nothing calls the closure.
4. `nothing_at_launch_builds_plan_access_yet` passes unedited: this part adds no line that names the sign-in module or reads the launch's plan field.
5. `exit_code` (`output.rs:26` to `33`) is not edited.
6. Read `docs/headless.md`: the paragraph is true of the code, and names the sign-in as its condition.
7. Nothing under "4d: out of scope" appears in the diff.

---

# Part 4e: the session loop

**Base:** `main` after 4d merges, and after the picker's parts 2c and 2d if they are open ("Merge order"). **Estimate:** about 600 changed lines (about 130 of code, about 470 of tests), up to 820. **Needs from the integrator:** which of the named lines of `session.rs` have moved.

## 4e files

| File | Change |
|---|---|
| `crates/fusor-agent/src/session.rs` | `bill`; the four charge sites; `request_meta`; the arm for a lead's wait; `AccessSwitch`, its field, its handle and three lines in the loop. |
| `crates/fusor-agent/src/inbox.rs` | `Pause::PlanStopped(ErrorClass)` (38 to 53). |
| `crates/fusor-agent/src/lib.rs` | Re-export `AccessSwitch`. |
| `crates/fusor-supervisor/src/review.rs` | One arm: the new reason ends a sidekick's wait as `EndTurn` and `Interrupted` do (line 637). A trial build found this the only exhaustive match on `Pause`. |
| `crates/fusor-agent/tests/lead_loop.rs` | Tests, and two helpers. |

Nothing else changes. `live.rs` does not change: no live event is added or altered.

## 4e tasks

### Task 4e.1: marking each request

**Builds on:** `charge` (`session.rs:1514` to `1517`); the retry closure (1135 to 1195); the turn's end (1309 to 1335); `compact` (1532 to 1669); `request_meta` (2147 to 2156).

**Change.**

- A private function, free of `self` so the retry closure can call it: `fn billed(access: Access, price: &ModelPrice, usage: &Usage) -> (Decimal, Option<Billing>)`. For `Metered`: `(turn_cost(price, usage), None)`. For `Plan`: `(Decimal::ZERO, Some(Billing::Plan))`.
- In `drive`, `let access = self.provider.access();` once per request, beside line 1196. It is used:
  - in the retry closure (1142 to 1160): a `Metered` attempt with usage is charged as today; a `Plan` attempt charges nothing; the log record carries the mark;
  - at line 1247 (a paid response when the log failed) and at 1312 to 1313: `Plan` charges nothing, and calls `self.meter.mark_plan()` for a completed turn;
  - in the `ModelTurn` record (1323 to 1331): the cost and the mark from `billed`;
  - in `request_meta(&req, access)`: `max_tokens` is `None` and `cache_tier` is `CacheTier::Auto` for `Plan`; today's values otherwise.
- In `compact`, the same, read beside line 1567: the failed attempt (1578 to 1594) and the summary's turn (1598 to 1608).
- `LiveEvent::TurnDone` keeps its fields; its `cost_usd` is zero for a plan turn, and nothing shows it (`app.rs:743`).
- `self.turns`, the prompt size and the history are handled as today for both.

**Tests,** in `lead_loop.rs`. Two helpers: `session_on_plan(e, script, cfg)`, which builds the dependencies as `session` does (line 169) and puts `FakeProvider::new(script).on_plan()` in them; and `meter_with(limit)`.

- `a_plan_turn_or_failed_plan_attempt_adds_nothing_to_any_dollar_sum` (spec), the session's half. A plan session with a budget of one cent. Script: an `Overloaded` error with usage, a turn, a second turn. Then: both turns complete; the outcome is `Completed`, not `BudgetReached`; `spend_usd` is zero; the meter's `spent` is zero, `has_plan` is true and `exhausted` is false. In the log, both `model_turn` events have `cost_usd` `"0"`, `billing` `"plan"`, `request.max_tokens` null and `request.cache_tier` `"auto"`, and each `usage` holds the scripted tokens. The `provider_error` event has `billing` `"plan"` and its usage.
- `a_plan_summary_turn_is_marked_and_free_of_charge`: a plan lead with a low `compact_at`: the summary's turn and a failed summary attempt are marked; the meter is not charged.
- `a_plan_meter_chain_is_never_charged`: the session's meter sits under a step meter and a session meter, as the test at line 1195 of `tests/hooks.rs` builds them: after a plan turn all three have `spent` zero and `has_plan` true.
- `a_key_session_logs_the_same_fields_and_charges_as_before` (4a's pin) passes unedited.

**Run:** `cargo test --locked -p fusor-agent --test lead_loop -- a_plan_ a_key_session_logs`.

### Task 4e.2: a lead that waits in a chat

**Change.**

- `Pause::PlanStopped(ErrorClass)`, with a comment: a lead on the plan stopped for `sign_in_ended` or `plan_limit`; the wait returns events to send the same request again.
- One arm in `drive`, placed after the two overflow arms and before the last arm (line 1307):

  ```rust
  // A lead in a chat waits for the person at a plan stop, then sends the request again.
  (Err(e), None)
      if self.cfg.role == AgentRole::Lead
          && !self.policy.unattended
          && matches!(e.class, ErrorClass::SignInEnded | ErrorClass::PlanLimit) =>
  {
      let why = Pause::PlanStopped(e.class.clone());
      if let Some(o) = self.pause(why, stopped_by(e.class), cancel).await {
          return Ok(o);
      }
      resend = true;
      continue;
  }
  ```

  `pause` (1387 to 1421) is used as it is: with no inbox it returns the stop at once; it queues the events a wait returns, which the next request carries (`flush`, line 1076).
- `review.rs:637`: the new reason joins `Pause::EndTurn | Pause::Interrupted`.
- Nothing else answers the new reason. The chat's inbox passes it to the supervisor's or returns `None` (`chat_inbox.rs:251` to `256`), and the supervisor's wait hands over the events it holds, or else ends on anything but an end of turn (`supervisor.rs:3380` to `3386`). So until 4f a chat still ends on these two classes, as it does today, once the supervisor has no event left for the lead.

**Tests,** in `lead_loop.rs`, with a small inbox written in the test that records each `wait` and answers from a queue:

- `a_lead_on_the_plan_exits_4_at_a_plan_limit_with_no_task_left` (spec), the session's half: an unattended plan lead whose script is a `PlanLimit` error ends with `Paused { PlanLimit }`. With the recording inbox in place, its `wait` was never called. Exactly one request was sent: the class is not retried.
- `an_attended_plan_lead_waits_and_then_sends_the_same_request_again`: an attended plan lead; the script is `PlanLimit`, then a completed turn; the inbox answers the wait with no events. The inbox saw `Pause::PlanStopped(PlanLimit)` once. The second request's messages equal the first's. The outcome is `Completed`. The same with `SignInEnded`.
- `a_message_sent_during_the_wait_goes_with_the_retried_request`: the inbox answers with one human event. The second request's last user message holds it, and the first request's messages are its prefix.
- `a_wait_that_returns_nothing_ends_the_run_as_paused`: the inbox answers `None`: the outcome is `Paused { PlanLimit }`, as without the arm.
- `a_sidekick_on_the_plan_never_waits`: with `role: Sidekick` and an attended policy, the outcome is `Paused` at once and `wait` was not called with the new reason.
- `a_key_lead_never_waits_on_a_pause_class` (pin): an attended key lead with a `CreditsExhausted` error ends with `Paused` and its inbox never saw the new reason. `pause_class_ends_with_paused` (line 592) passes unedited.

**Run:** `cargo test --locked -p fusor-agent --test lead_loop -- a_lead_on_the_plan an_attended_plan_lead a_message_sent_during a_wait_that_returns a_sidekick_on_the_plan a_key_lead_never pause_class`.

### Task 4e.3: the access switch

**Change.**

```rust
/// A handle that moves a running lead's requests to another client of the same provider,
/// from its next request. Only the person's answer at the plan-limit prompt uses it.
#[derive(Clone, Default)]
pub struct AccessSwitch {
    next: Arc<Mutex<Option<Arc<dyn Provider>>>>,
}
```

- `pub fn to_key(&self, provider: Arc<dyn Provider>)` puts it in the slot. A private `take`.
- `Session` gains `access: AccessSwitch` and `pub fn access_switch(&self) -> AccessSwitch`, beside `model_switch` (820 to 822).
- In `drive`, after `self.flush()?` (line 1076) and before `switch_before_request`: take the slot; when the provider's `id()` equals `self.cfg.model.provider`, `self.provider = provider`; otherwise drop it. `compact` needs no change: it reads `self.provider`.
- No log event and no live event. The records that follow show it: they have no mark.
- If the picker's part 2d has merged: when a pending `Undo` holds a client with the same provider id, replace that client too ("Merge order").

**Tests,** in `lead_loop.rs`:

- `a_session_running_at_the_answer_keeps_its_marking_and_a_plan_lead_moved_to_the_key_is_priced` (spec), the session's half. A plan lead with an inbox, and a second scripted provider, not on the plan. First request: a plan turn that calls a tool. Then the test calls `to_key` with the second provider. Then: the next request reaches the second provider and not the first; its `model_turn` has no `billing` key, a number for `max_tokens`, the model's own tier, and `cost_usd` equal to `turn_cost`; the meter's `spent` equals that cost; the first turn's record is still marked. With a budget below that cost, the request after it is not sent and the outcome is `BudgetReached`: the budget counts again.
- `an_access_switch_for_another_provider_is_dropped`: `to_key` with a provider whose id differs: the next request still goes to the first provider and is marked.
- `a_paused_plan_lead_goes_on_under_the_key`: script `PlanLimit` on the plan provider; during the wait the inbox's answer calls `to_key` and returns no events; the retried request reaches the key provider and is priced.
- `a_session_with_no_switch_keeps_its_provider`: a key session in which nothing calls the handle sends every request to its own provider.

**Run:** `cargo test --locked -p fusor-agent --test lead_loop -- a_session_running an_access_switch a_paused_plan_lead a_session_with_no_switch`.

## 4e verification

**The builder runs:**

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-agent --lib
cargo test --locked -p fusor-agent --test rebuild
cargo test --locked -p fusor-agent --test lead_loop -- a_plan_ a_key_ a_lead_on_the_plan an_attended_plan_lead a_message_sent_during a_wait_that_returns a_sidekick_on_the_plan a_session_ an_access_switch a_paused_plan_lead pause_class every_turn_logged failed_attempt_usage budget_
git status --short -- Cargo.toml Cargo.lock crates/fusor-policy crates/fusor-store crates/fusor-provider crates/fusor-protocol crates/fusor-code crates/fusor-tui crates/fusor-agent/src/live.rs crates/fusor-agent/src/rebuild.rs
```

The last command prints nothing.

**Left to the integrator:** the commit hook; the full suites of `fusor-agent` (other tests of `lead_loop.rs`, `hooks.rs`, `compact.rs` and `resume.rs` start child processes), `fusor-supervisor` and `fusor-tui`.

## 4e: out of scope

- Everything in "Out of scope for all of step 4".
- Any caller of `to_key` outside tests (4g).
- A wait for any class but the two, for a sidekick, or in an unattended session.
- A change to `stopped_by`, to the retry driver or to what a transient error does when its retries run out (correction 10).
- A log event or a live event for the switch.
- Any edit inside `switch_before_request` or `switch_model`, or to the two request literals.
- Relaxing the price check in `Session::open` (correction 17).

## 4e: how the reviewer checks it

1. `git diff` against this part's base, for `session.rs`: `billed`; the reads of `access`; the four charge sites; `request_meta`; one arm; the handle, its field and three lines after `flush`. No other statement changed.
2. The access is read from `self.provider` at each request. `git grep -n "\.access()" crates/fusor-agent/src/session.rs` shows two reads, in `drive` and in `compact`, and no value kept in a field.
3. Make `billed` return the priced cost for `Plan` for a moment: the session's half of `a_plan_turn_or_failed_plan_attempt_adds_nothing_to_any_dollar_sum` fails on the budget. Restore it.
4. Remove `!self.policy.unattended` from the arm for a moment: `a_lead_on_the_plan_exits_4_at_a_plan_limit_with_no_task_left` fails. Restore it. Remove the role check: `a_sidekick_on_the_plan_never_waits` fails. Restore it.
5. The switch is applied only when the ids match, and only between requests.
6. `a_key_session_logs_the_same_fields_and_charges_as_before` and `a_metered_record_is_unchanged` pass unedited. So do `every_turn_logged_with_usage_and_cost` (line 1077) and `failed_attempt_usage_counts_toward_spend` (line 1140).
7. `git grep -n "to_key(" -- crates ':!crates/fusor-agent'` prints nothing.
8. Nothing under "4e: out of scope" appears in the diff.

---

# Part 4f: the row, its keys, `not now`, `try again`, and the lead's wait

**Base:** `main` after 4e merges, and after the picker's part 2e if it is open ("Merge order"). **Estimate:** about 1,020 changed lines (about 420 of code, about 600 of tests), up to the 1,300 stop. If it passes 1,300 the builder stops and reports; the cut would be between Tasks 4f.2 and 4f.3. **Needs from the integrator:** which of the named lines of `app.rs`, `commands.rs` and `lib.rs` have moved; the two tests that need a supervisor.

## 4f files

| File | Change |
|---|---|
| `crates/fusor-tui/src/plan_prompt.rs` (new) | `PlanPrompt`, its states, its words, its keys, the handlers of `not now` and `try again`, `bring_back`, `withdraw`, `status_lines`. |
| `crates/fusor-tui/src/plan_prompt/tests.rs` (new) | Its tests. |
| `crates/fusor-tui/src/lib.rs` | `mod plan_prompt;`. `PlanHooks` and `SignInCause`, public. `TuiLaunch.plan` (84 to 118). `Chat::start` passes it to `Controls` and gives the prompt the inbox's go-ahead (541 to 739). `poll_tasks_with` hands the supervisor's stops to the app (755 to 768). |
| `crates/fusor-tui/src/app.rs` | `App.plan`. The row's keys, before a held landing's (before line 327). The arm for a lead's stop (before line 805). One hint in `status_hint` (1022 to 1041). |
| `crates/fusor-tui/src/render.rs` | The row, above a held landing's (150 to 153). |
| `crates/fusor-tui/src/chat_inbox.rs` | The wait for a lead's stop (247 to 256); the go-ahead; two tests. |
| `crates/fusor-tui/src/commands.rs` | `Controls.plan` (24 to 44). `Controls::record`. `/sidekick` routed with hooks only (125 to 149). One line at the end of `status` (before 423). |
| `crates/fusor-tui/src/tests.rs`, `panel/tests.rs` | `plan: None` in the two `TuiLaunch` literals (137, 650). Two tests in `panel/tests.rs`. |
| `crates/fusor-code/src/tui_cmd.rs` | `plan: None` in the `TuiLaunch` literal (238 to 269). 4g replaces it. |

`models.rs`, `landings.rs`, `approvals.rs`, `status.rs` and `quit.rs` do not change. No hook can move access in this part.

## 4f tasks

### Task 4f.1: the prompt's state and words

**File:** `plan_prompt.rs`. No terminal, no session: plain state, so every rule is tested as a function.

**The types.**

- In `lib.rs`: `pub enum SignInCause { NotSignedIn, OtherAccount, Refused, ClientDropped, PlanUsageWithdrawn, Unreadable }` and `pub struct PlanHooks { pub cause: Arc<dyn Fn() -> Option<SignInCause> + Send + Sync> }`. The comment on `PlanHooks`: what the chat needs to ask about plan access, built by `fusor-code`; `None` when the session did not launch on the plan.
- In `plan_prompt.rs`: one slot per cause, each `Never`, `Pending` or `Dismissed`, holding the tasks named, whether the lead is the one paused, and for a sign-in the cause read from the hook. An order of raising, oldest first. Where the keys are: `Out`, `Row`, `Usage` (after `b`). The supervisor's counter last read. Whether the key was chosen (always false in this part).

**The functions.**

- `on_stops(&mut self, view: &PlanStops, sign_in: Option<SignInCause>) -> Vec<Raised>`: for each stop past the counter last read. A stop raises its cause when the slot is `Never`. A `Pending` slot gains the task and raises nothing. A `Dismissed` slot raises nothing. With the key chosen, it raises nothing and returns the task for a note.
- `on_lead_stop(&mut self, cause, sign_in) -> Option<Raised>`: the same rule, and the slot remembers that the lead is paused.
- `note(&Raised) -> String`: the transcript's wording, as "The central design", part 4. For a paused lead, `The lead is paused.` replaces `The lead is carrying on without the sidekick.`
- `row(&self) -> Option<String>`: the oldest pending prompt's row, for the state the keys are in.
- `takes_key(&self, key: &KeyEvent, completing: bool) -> bool`: a prompt is pending, and either the row is in front, or the key is Tab and the editor holds no command name.
- `on_key(&mut self, key: KeyEvent, quiet: bool) -> (bool, Option<Act>)`: the table of "Every answer" and "The keys' rules". `Act` is `NotNow(cause)` or `TryAgain(cause)`. The first value is whether the key was taken; a taken key never reaches the draft.
- `bring_back(&mut self) -> bool`: every `Dismissed` slot becomes `Pending`, out of front.
- `withdraw(&mut self, cause)`: the slot becomes `Never`. Step 6 calls it.
- `answered(&mut self, cause)`: the slot becomes `Never` and the keys go out of front.
- `key_chosen(&self) -> bool`: whether the person moved the session to the key. Always false in this part.

**Tests,** in `plan_prompt/tests.rs`, on the state alone:

- `a_stop_raises_its_prompt_once_per_cause`: a first `PlanLimit` stop raises; a second while pending raises nothing and the row's note is not written again; after `NotNow` a third raises nothing; after `answered` a fourth raises again. A `SignInEnded` stop raises its own prompt beside a pending limit prompt, and the row shows the older one.
- `the_row_takes_no_key_until_tab`: out of front, `takes_key` is false for every letter, Enter and Esc, and true for Tab; false for Tab while `completing`.
- `a_tab_or_a_letter_pressed_too_soon_answers_nothing`: with `quiet` false, Tab is taken and the row stays out of front; in front, `b` with `quiet` false is taken and nothing changes; with `quiet` true it opens the usage state. `b` then `t` with `quiet` false on the second gives no `Act`.
- `enter_esc_and_n_are_not_now_at_every_step`: in `Row` and in `Usage`, each of the three gives `NotNow` with `quiet` false, and the slot is `Dismissed`.
- `a_stray_key_leaves_the_front_and_is_not_taken`: in front, `x` is not taken, the row is out of front, and the slot is still `Pending`.
- `the_sign_in_ended_prompt_offers_not_now_and_names_fusor_login_until_the_chat_can_sign_in` (spec): for each cause of the table in part 4, the note and the row hold that cause's line. Every row's only choice is `[n]ot now`. `s`, `b`, `k` and `t` are stray keys. The words `sign in`, in brackets or not, are in no row. `NotNow` is the only `Act` this prompt can give.
- `without_live_pairing_the_prompt_names_the_setting_and_the_flag_and_writes_nothing` (spec), the words' half: the limit prompt's note holds `--sidekick-model`, `sidekick.model`, `~/.fusor/settings.json`, `covers every project` and `the flag overrides it`. No row lists a third choice. `3` and `s` are stray keys.
- `a_paused_lead_changes_the_second_sentence`: both notes say `The lead is paused.` and neither says `carrying on`.

**Run:** `cargo test --locked -p fusor-tui --lib plan_prompt::`.

### Task 4f.2: the row in the chat

**Files:** `app.rs`, `render.rs`, `lib.rs`, `commands.rs` (the field only), the literals.

**Change.**

- `App.plan: PlanPrompt`, default.
- `App::on_plan_stops(&mut self, view: PlanStops)`: reads the sign-in cause from the hook when the view has a new `SignInEnded` stop, calls `on_stops`, writes each note with `aside_note`, and rings the bell as `on_landings` does (`app.rs:466` to `472`).
- `on_key`, after the popup's lines (320 to 325) and before the landing's (327): when `!ctrl` and `self.plan.takes_key(&key, completing)`, call `on_key(key, quiet)` with the `quiet` already computed at line 265; run the `Act` if there is one (Task 4f.4; in this task a stub that only marks the slot); return when the key was taken. `completing` is line 326's value, moved above.
- `status_hint`: while the row is in front, `ChatGPT plan: choose a letter · Esc: not now`.
- `render.rs`: the lines at 150 to 153 start with the plan row, wrapped, then the landing's. Nothing else in the file changes: the lines are drawn and counted as the landing's are.
- `lib.rs`: `TuiLaunch.plan`; `Controls.plan`; in `poll_tasks_with`, after the watcher's poll, `self.app.on_plan_stops(sup.plan_stops())` when there is a supervisor.

**Tests,** in `plan_prompt/tests.rs`, with the chat helpers of `crate::tests` (`env`, `launch`, `chat`, `key`, line 1287) and `App::pause` (`app.rs:967`):

- `the_lead_keeps_working_while_a_prompt_is_pending` (spec). A key lead whose script is a tool call, then an answer. After the first message, the test hands the app a `PlanStops` with one `PlanLimit` stop. Then: the row is in the live region; the note is in the transcript once; the lead's second request is sent and its answer is shown, with the row still up; text typed meanwhile is in the draft; a message sent meanwhile reaches the lead. No request waited for the row.
- `a_letter_pressed_too_early_does_not_reach_the_draft`: with a row up, Tab and then `b` typed with no pause: the draft is empty and the row is not in the usage state. After `pause()`, Tab; after `pause()`, `b`: the row shows the usage URL.
- `the_row_waits_under_an_approval_prompt`: with an approval prompt on screen, Tab does what it does today for the prompt (`app.rs:616`) and the row is not in front. After the answer, a quiet Tab puts it in front.
- `the_plan_row_has_the_tab_before_a_held_landing`: with both rows up (the landing made as `render.rs:807` makes one), a quiet Tab puts the plan row in front; after `not now`, a quiet Tab reaches the landing.
- `tab_still_completes_a_command_name`: with `/he` in the editor and a row up, Tab completes to `/help ` and the row is out of front.
- `a_key_session_never_shows_the_row` (pin): a chat with no stop and no hooks: no row; Tab on `/he` completes; a held landing takes Tab as in `file_popup_takes_tab_after_approval_and_before_a_held_landing` (`tests.rs:1002`); `/sidekick` gives the unknown-command notice of `commands.rs:144` to `148`.
- In `panel/tests.rs`, for the integrator: `a_task_stopped_on_the_plan_raises_the_row_through_the_poll`: a delegating chat whose sidekick is on the plan and fails with `PlanLimit`: within a few polls the row is up, the panel row reads `paused: ChatGPT plan limit reached`, and the lead's turn goes on.

**Run:** `cargo test --locked -p fusor-tui --lib -- plan_prompt:: file_popup_takes_tab the_approval`.

### Task 4f.3: a lead paused on the plan

**Files:** `chat_inbox.rs`, `app.rs`, `lib.rs`.

**Change.**

- `ChatInbox` gains `plan_go: Arc<Notify>` and `pub fn plan_go(&self) -> Arc<Notify>`, beside `steering` (148 to 151).
- `wait` (247): before the `!turn_over` return, for `Pause::PlanStopped(_)`: wait for the first of the go-ahead, which returns `Some(Vec::new())`, and `next_or_queued(cancel)` (179 to 197), whose texts go through `deliver` (201 to 216) as after an interrupt. A quit, a closed channel or `cancel` returns `None`. The supervisor's own wait is not called for this reason. When the supervisor refuses every text the person sent (`deliver` returns an empty list, line 210), the wait goes on: a refused message is no go-ahead.
- The go-ahead is given with `notify_waiters`, so one given while no lead waits is not kept for a later stop.
- `App::on_live`, a new arm before the catch-all for other pauses (line 805): for `Paused(Pause::PlanStopped(class))`:
  - close the open answer as other pauses do; `interrupting` is false;
  - a send-now that was waiting is sent, as at an end of turn (752 to 756); otherwise the chat is ready unless queued messages will resume the lead (757 to 761);
  - read the hook's cause for a sign-in; `on_lead_stop`; write the note; journal the lead's stop (`Controls::record`, Task 4f.4);
  - the notice: `the lead is paused: ChatGPT plan limit reached. Tab answers. A message tries again.` (or `ChatGPT sign-in ended`).
- `Chat::start` gives the prompt the inbox's `plan_go()` before the inbox goes to the session (near line 574).

**Tests.**

- In `chat_inbox.rs`'s tests, beside the two there:
  - `a_plan_stop_waits_for_the_go_ahead_a_message_or_a_quit`: the wait is pending; `notify_waiters` ends it with an empty list. A message ends it with that message. A quit ends it with `None`. A go-ahead given before the wait starts does not end it.
  - `a_plan_stop_takes_messages_queued_while_the_lead_worked`: a queued message ends the wait at once, with that message.
- In `plan_prompt/tests.rs`:
  - `a_plan_lead_pauses_and_a_message_tries_again`: a lead built with `FakeProvider::on_plan()`, attended; script: a `PlanLimit` error, then an answer. After the first message: the chat is not busy; the row is up; the note says `The lead is paused.`; the notice is the text above. A second message: the lead's second request holds both messages; the answer is shown; the chat is ready.
  - `a_second_stop_of_a_paused_lead_raises_nothing_new`: the script fails twice: after the second message the note is in the transcript once and the row is the same.
  - `esc_does_not_arm_an_interrupt_while_the_lead_is_paused`: Esc while paused and the row out of front; then a message: the retried request is not interrupted.
  - `a_quit_while_the_lead_is_paused_ends_the_session_as_paused`: `/quit` ends the session's task with `Paused { PlanLimit }`.

**Run:** `cargo test --locked -p fusor-tui --lib -- chat_inbox:: plan_prompt::`.

### Task 4f.4: `not now`, `try again`, the journal, `/status` and `/sidekick`

**Files:** `plan_prompt.rs`, `commands.rs`.

**Change.**

- `Controls::record(&self, e: &JournalEntry) -> Result<(), String>`: with no supervisor, `store.journal_append(&self.lock, e)`, as `switch_mode` writes (`commands.rs:334` to `337`). With one, the supervisor's matching method (4c). The methods of 4c journal their own entry, so `record` is for a lead's stop and for `NotNow`.
- `plan_prompt::run(app, act)`:
  - `NotNow(cause)`: `record` the answer; a failed write is a notice and the row is dismissed all the same; note `ChatGPT plan: not now`.
  - `TryAgain(cause)`: with a supervisor, `reopen_plan_delegation(cause, PlanAnswer::TryAgain)`; without, `record` the answer. A failure is a notice, and the prompt stays pending. On success: `answered(cause)`; the go-ahead is given; note `ChatGPT plan: trying again`.
- `plan_prompt::status_lines(app) -> Vec<String>`, added at the end of `status`: nothing without hooks; else one line per cause that stopped: `not answered`, `not now`, or `trying again`.
- `plan_prompt::bring_back(app)`: `bring_back`; with nothing to bring back, the note `No ChatGPT plan prompt is waiting. /model changes the lead's model.`
- `commands::run`: `"/sidekick" if app.ctl.as_ref().is_some_and(|c| c.plan.is_some()) => plan_prompt::bring_back(app)`. The name is not added to `COMMANDS`.

**Tests,** in `plan_prompt/tests.rs`:

- `after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again` (spec), the chat's half, with a lead on the plan and no supervisor. Script: `PlanLimit` twice, then an answer. After the first stop: quiet Tab, quiet `b`: the row holds `https://chatgpt.com/settings/usage`. Quiet `t`: the journal holds `PlanAccessAnswer { PlanLimit, TryAgain }`; the row is gone; the lead's request is sent again with no new message. It stops again: the note is written a second time and the row is back. Quiet Tab, `b`, `t` again: the answer is shown.
- The same name in `panel/tests.rs`, for the integrator, with a supervisor and a sidekick on the plan: `t` calls `reopen_plan_delegation`; `plan_stops().closed` is `None`; a second stopped task brings the row back.
- `each_answer_and_a_leads_stop_are_journalled`: with no supervisor: a lead's stop writes `PlanAccessStopped { cause, tasks: [] }`; `not now` writes `NotNow`. No entry is written for `b`.
- `not_now_changes_nothing_but_the_row`: after `not now`, no request is sent, the lead stays paused, and a message still tries again.
- `status_names_the_stop_and_the_answer`: `/status` has no plan line without hooks; with hooks, `ChatGPT plan: limit reached, not answered`, then after `not now`, `ChatGPT plan: limit reached, not now`.
- `sidekick_brings_back_a_dismissed_prompt_only_with_plan_hooks`: with hooks and a dismissed prompt, `/sidekick` shows the row again, out of front. With hooks and none, it writes the note that names `/model`. Without hooks it is an unknown command. `/help` does not list it.
- `without_live_pairing_the_prompt_names_the_setting_and_the_flag_and_writes_nothing` (spec), the second half: after every answer of this part, the test's `~/.fusor` holds no `settings.json`, and the project holds no settings file.

**Run:** `cargo test --locked -p fusor-tui --lib -- plan_prompt:: chat_inbox:: commands::`.

## 4f verification

**The builder runs:**

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-tui --lib -- plan_prompt:: chat_inbox:: commands:: approvals:: landings::
cargo test --locked -p fusor-code --bin fusor -- chatgpt:: tui_cmd::
git status --short -- Cargo.toml Cargo.lock crates/fusor-policy crates/fusor-store crates/fusor-agent crates/fusor-provider crates/fusor-protocol crates/fusor-supervisor crates/fusor-tui/src/models.rs crates/fusor-tui/src/landings.rs crates/fusor-tui/src/approvals.rs
```

The last command prints nothing.

**Left to the integrator:** the commit hook; `cargo test --locked -p fusor-tui` in full, with the two tests of `panel/tests.rs` named above and the terminal rig (`tests/terminal.rs`); `cargo test --locked -p fusor-code` in full.

## 4f: out of scope

- Everything in "Out of scope for all of step 4".
- The `k` choice, the second confirmation, `AccessSwitch`, `use_openai_key` and any key provider (4g). In this part `k` is a stray key.
- A `sign in` choice, the other-account row, `prompt=consent`, a stale prompt's withdrawal, `/login` (step 6).
- `/sidekick` in `COMMANDS`, in `/help` or in the popup (step 5).
- A timeout on the row. An answer taken when the chat ends.
- Any edit of `models.rs`, or of the picker's warning rule.

## 4f: how the reviewer checks it

1. `git grep -n "use_openai_key\|to_key(" crates/fusor-tui` prints nothing.
2. In `on_key` of `app.rs`, the row's lines come after the approval prompt, the overlay and the popup, and before the landing. They use the `quiet` computed before this key was counted (line 265).
3. In `plan_prompt.rs`, the only keys that act with `quiet` false are Enter, Esc and `n`, and they only dismiss. Let `b` act without `quiet` for a moment: `a_tab_or_a_letter_pressed_too_soon_answers_nothing` fails. Restore it.
4. Nothing in `plan_prompt.rs`, `app.rs` or `chat_inbox.rs` runs an `Act` except from `on_key`. No timer, no `Drop`, no path from a live event or a poll gives one.
5. The prompt's code never cancels, interrupts or waits on the lead. `git grep -n "interrupt\|cancel" crates/fusor-tui/src/plan_prompt.rs` prints nothing outside comments and tests.
6. The inbox's new wait uses `notify_waiters`, and returns `None` on a quit.
7. `/sidekick` is behind the hooks check. `COMMANDS` still has twelve entries.
8. Read the notes and the rows by eye against section 7 and corrections 3 to 6.
9. Nothing under "4f: out of scope" appears in the diff.

---

# Part 4g: the key choice

**Base:** `main` after 4f merges. **Estimate:** about 610 changed lines (about 190 of code, about 420 of tests), up to 850. **Needs from the integrator:** one test with a supervisor.

## 4g files

| File | Change |
|---|---|
| `crates/fusor-tui/src/lib.rs` | `PlanHooks.key`. `Chat::start` puts the session's `access_switch()` in `Controls`. |
| `crates/fusor-tui/src/commands.rs` | `Controls.access`. |
| `crates/fusor-tui/src/plan_prompt.rs`, `plan_prompt/tests.rs` | The offer; `k`; the confirmation; the handler; the note; the `/status` line; the guard test; tests. |
| `crates/fusor-code/src/chatgpt/source.rs` | `plan_hooks`, which builds `fusor_tui::PlanHooks` from a source and a key provider. One test. The guard test's list gains one line. |
| `crates/fusor-code/src/tui_cmd.rs` | The `TuiLaunch` literal's `plan` comes from `plan_hooks` (238 to 269). |

`session.rs`, `fusor-supervisor`, `launch.rs` and `headless.rs` do not change.

## 4g tasks

### Task 4g.1: the hooks, from launch to the chat

**Change.**

- `PlanHooks` gains `pub key: Option<Arc<dyn Fn() -> Result<Arc<dyn Provider>, String> + Send + Sync>>`: builds the OpenAI provider on the API key; `None` when no key exists.
- `chatgpt/source.rs`: `pub(crate) fn plan_hooks(source: &PlanSource, key: Option<KeyProvider>) -> fusor_tui::PlanHooks`. Its `cause` hook calls `source.cause()` and maps each `Cause` (lines 27 to 35) to the `SignInCause` of the same name, by a `match` on the value. The module's rules hold: no printing, no logging, no text of an error.
- `tui_cmd.rs`: before the launch's fields are moved into `TuiLaunch`, `launch.plan.as_ref().map(|s| crate::chatgpt::source::plan_hooks(s, launch.openai_key.clone()))`. With `Launch.plan` always `None`, the hooks are always `None`.
- The guard test's `MENTIONS` (`source.rs:1573` to `1581`) gains that statement of `tui_cmd.rs`: each line the formatter leaves of it that names the module or reads the field, written as the code has it. Nothing else in that test changes: `plan: None` is still once in `launch.rs`.
- `Controls.access: AccessSwitch`, from `session.access_switch()`, beside `switch` (`lib.rs:690`).

**Test,** in `source.rs`'s tests:

- `the_hooks_report_the_sources_cause_as_a_closed_value`: for the records of `the_cause_follows_the_ended_reason_not_its_text`, after a `current()` that stops, the hook gives the matching `SignInCause`. After a token is handed out, it gives `None`. With no key provider, `key` is `None`. With one, calling it returns the provider the test gave, and nothing called it before the test did.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::`.

### Task 4g.2: the choice, the confirmation and the handler

**File:** `plan_prompt.rs`.

**Change.** "The central design", part 5.

- `offers_key(app) -> bool`: the hooks hold a key provider; the lead's model, when at OpenAI, has a price row; the sidekicks' model, when at OpenAI, has one. Read from `Controls.model`, `Controls.sidekick` and `ctl.switch.prices()`.
- The limit prompt's row lists `[k] use my API key` only when `offers_key`. `on_key` takes `offer: bool`: with it false, `k` is a stray key.
- A new state, `Confirm`, entered by a quiet `k`. Its row is the confirmation text of part 5. A quiet `y` gives `Act::UseKey(cause)`. `n`, Enter and Esc give `NotNow`. Any other key leaves the front, drops the confirmation and goes to the draft.
- `run`, for `UseKey(cause)`, in this order:
  1. check `offers_key` again; if it no longer holds, a notice and nothing else;
  2. call the hook; an error is the notice `Could not use the API key: <error>. OpenAI stays on your ChatGPT plan.`;
  3. with a supervisor, `use_openai_key(cause, provider.clone())`; without, `Controls::record` of `PlanAccessAnswer { cause, UseKey }`; an error is the notice `Could not record the choice. OpenAI stays on your ChatGPT plan.`, and nothing else happens;
  4. when `Controls.model.provider` is OpenAI, `Controls.access.to_key(provider)`;
  5. mark the key as chosen; every pending and dismissed prompt becomes `Never`; give the go-ahead to a paused lead;
  6. the note of part 5.
- `on_stops` and `on_lead_stop` already raise nothing once the key is chosen; a late task's stop is the note `Task t3 was still on your ChatGPT plan and has paused (ChatGPT plan limit reached). New tasks use your API key.`
- `status_lines`: `ChatGPT plan: limit reached; you chose your API key for the rest of this session`.

**Tests,** in `plan_prompt/tests.rs`. The lead is `FakeProvider::on_plan().with_id(ProviderId::OpenAi)` at a model with a price row in the test's table. The key provider is a second scripted provider with the same id, not on the plan; the hook counts its calls.

- `no_default_enter_esc_or_stray_key_selects_the_api_key` (spec). With the limit prompt up, each of these leaves the hook uncalled, the key provider with no request, the journal with no `UseKey` and the `/status` line without `API key`:
  - Enter, Esc and `n` with the row out of front (they go where they go today);
  - Tab, then Enter; Tab, then Esc;
  - `k` with the row out of front (it is typed into the draft);
  - Tab and `k` with no pause between;
  - quiet Tab, quiet `k`, then Enter; then again with Esc; then with `n`; then with `x`;
  - quiet Tab, then `ky` typed as a word;
  - quiet Tab, quiet `k`, then `y` with no pause;
  - a paste of `ky\n` at every one of those states (`on_paste`, `app.rs:673`);
  - the chat ending, by `/quit` and by a closed input stream, with the confirmation open.
- `the_key_is_used_only_after_the_person_chooses_it_and_its_cost_is_metered` (spec). Script on the plan provider: a `PlanLimit` error. Then quiet Tab, quiet `k`: the row is the confirmation and holds `metered` and `providers.openai.auth`. Quiet `y`: the hook was called once; the journal holds `PlanAccessAnswer { PlanLimit, UseKey }`; the lead's request goes again, to the key provider; the plan provider gets no further request; the `model_turn` record has no `billing` key and a `cost_usd` above zero; the meter's `spent` equals it; the note of part 5 is in the transcript; `/status` has the key line. With a budget below that cost, the next request is not sent: the budget counts again.
- `the_key_choice_needs_a_key_and_a_price_row_for_every_openai_model_in_use` (spec). The row has no `[k]`, and a quiet `k` is a stray key, in each case: hooks with no key provider; a lead at an OpenAI model with no price row; a sidekick model at OpenAI with no price row (set `Controls.sidekick`). With a lead at Anthropic and a priced OpenAI sidekick, it is offered, and after `y` the lead's access handle was given nothing.
- `the_key_choice_ends_with_the_session_and_is_not_replayed_on_resume_or_clear` (spec), the chat's half. After `y`, the chat ends. A new chat is started on the same store, resuming the same session, with a fresh plan provider and fresh hooks: its first request goes to the plan provider and is marked; `key_chosen()` is false; `/status` has no key line; the hook was not called again. The test's `~/.fusor` holds no `settings.json`.
- `a_failed_build_or_a_failed_record_changes_nothing`: a hook that returns an error: the notice, no journal entry, the lead still paused, the prompt still pending. A journal that cannot be written (the session's `journal.jsonl` made read-only, as `fusor-supervisor/tests/supervisor.rs:1330` does): the second notice, and the lead's access handle was given nothing.
- `after_the_key_a_late_stop_is_a_note_not_a_prompt`: after `y`, a `PlanStops` with a new stop writes the note and shows no row.
- In `panel/tests.rs`, for the integrator: `the_key_choice_moves_new_delegation_and_a_paused_lead`: a delegating chat; a sidekick on the plan stops; quiet Tab, `k`, `y`: `use_openai_key` journalled `UseKey`; the next delegated task's requests reach the key provider.

**Run:** `cargo test --locked -p fusor-tui --lib -- plan_prompt::`.

### Task 4g.3: the guard

**Test,** in `plan_prompt/tests.rs`:

- `only_the_confirmed_answer_moves_openai_to_the_key`. It reads, at run time, every `.rs` file under `src` of `fusor-agent`, `fusor-supervisor`, `fusor-tui` and `fusor-code`, found from `CARGO_MANIFEST_DIR`. It leaves out files named `tests.rs`, directories named `tests`, and in each file the text from its last `#[cfg(test)]` on. It drops comment lines. Then:
  - `use_openai_key(` appears on exactly two lines: its definition in `fusor-supervisor/src/plan_access.rs`, and one call in `fusor-tui/src/plan_prompt.rs`;
  - `.to_key(` appears on exactly one line, in `fusor-tui/src/plan_prompt.rs`; `fn to_key(` appears once, in `fusor-agent/src/session.rs`;
  - in `plan_prompt.rs`, both calls are inside the one function that handles `Act::UseKey`, and `Act::UseKey` is built on exactly one line, in the `Confirm` state's arm for `y`;
  - the key provider's closure is called on exactly one line of `plan_prompt.rs`, in that same function; no file of `fusor-code/src` outside `chatgpt/` calls `openai_key`: it is built once, cloned, and tested for presence;
  - the walk found `session.rs`, `plan_access.rs`, `plan_prompt.rs`, `launch.rs` and `tui_cmd.rs`, so an empty walk cannot pass.

**Run:** `cargo test --locked -p fusor-tui --lib plan_prompt::`.

## 4g verification

**The builder runs:**

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-tui --lib -- plan_prompt:: chat_inbox:: commands::
cargo test --locked -p fusor-code --bin fusor -- chatgpt:: output:: stats:: tui_cmd::
cargo tree --locked -p fusor-code -e no-dev -f '{p} {f}' | grep fusor-provider
git grep -n "plan_openai\|PlanSource::new\|OpenAiProvider::plan" -- crates ':!crates/fusor-code/src/chatgpt' ':!crates/fusor-provider'
git status --short -- Cargo.toml Cargo.lock crates/fusor-policy crates/fusor-store crates/fusor-agent crates/fusor-provider crates/fusor-protocol crates/fusor-supervisor crates/fusor-code/src/launch.rs crates/fusor-code/src/headless.rs
```

The `cargo tree` line shows no feature on `fusor-provider`. The last two commands print nothing.

**Left to the integrator:** the commit hook; the full suites of `fusor-tui` and `fusor-code`; the one test of `panel/tests.rs`.

After 4g merges nothing a person can reach has changed. Every sum, stop and prompt of section 7 is built, behind a `Launch.plan` that is still `None`.

## 4g: out of scope

- Everything in "Out of scope for all of step 4".
- Setting `Launch.plan`, or any command, flag or setting that selects plan access.
- Writing any setting. Replaying the journal entry.
- Moving a sidekick that is already running. Moving the lead to another provider.
- The status line's `API key` (step 5).
- A way back to the plan within the session.

## 4g: how the reviewer checks it

1. `only_the_confirmed_answer_moves_openai_to_the_key` passes. Add a second call of `use_openai_key` anywhere in `fusor-tui/src` for a moment: it fails. Remove it. Build `Act::UseKey` from the `Row` state's `k` for a moment: it fails, and so does `no_default_enter_esc_or_stray_key_selects_the_api_key`. Restore it.
2. In `run`, the order is: offer, build, record, lead, state, note. The record comes before the lead's handle is touched. Swap the two for a moment: the second half of `a_failed_build_or_a_failed_record_changes_nothing` fails. Restore it.
3. `y` acts only with `quiet` true. Remove that check for a moment: the `ky` case of the spec test fails. Restore it.
4. `nothing_at_launch_builds_plan_access_yet` passes with one new statement in its list, the one of `tui_cmd.rs`. `launch.rs` is not in the diff.
5. `cargo build --release -p fusor-code` passes. `fusor --help` prints what it printed at `6c4c58f`. A chat started with an API key has no hooks: `/sidekick` is unknown, `/status` has no plan line, Tab does what it did.
6. Read the confirmation's text: it says `metered`, says who bills, says budgets count it, and names the setting.
7. Nothing under "4g: out of scope" appears in the diff.

---

## Out of scope for all of step 4

Do not start any of this. Each belongs to a later step, or to nobody.

- Any change to `crates/fusor-policy`. It is frozen.
- Any change to `crates/fusor-store`, the schema version or the migrations (step 5).
- `fusor login`, `fusor logout`, `--openai-auth`, `providers.openai.auth`, access selection, the launch stops, the destinations line, the notice, the launch line about dollar budgets (step 5). Any call of `plan_openai` outside tests. Setting `Launch.plan`. Removing the guard test or the dead-code allowance on `mod chatgpt;`.
- `/login`, `/logout`, the row's `sign in`, the relaunch row, the other-account row, the stale rules (step 6).
- Choice 3 of the plan-limit prompt and anything of the live-pairing design. The blended rate.
- A turn limit, an allowance meter, a reset-time estimate or a dollar estimate for plan turns.
- Price rows for plan models, `chatgpt-models.json`, the plan's model check at launch.
- A pause for a transient error that ran out of retries (correction 10).
- Any change to the request a provider sends, to the plan error table or to the token source.
- README, `SECURITY.md` and the changelog.
- Any real request to an OpenAI host, in a test or by hand. Any fetch of OpenAI's pages. Reading any stored login, Fusor's or another program's.
