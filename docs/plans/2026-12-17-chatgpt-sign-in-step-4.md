# ChatGPT sign-in, step 4: cost, and the prompts

**Spec:** `docs/specs/2026-12-15-chatgpt-sign-in.md` as amended on 2026-12-16: build order step 4, section 7 in full, and sections 1 ("The promise"), 5 ("Left out"), 6 ("Prices") and 10 ("Words used here", "Keys").
**Earlier plans:** `docs/plans/2026-12-15-chatgpt-sign-in-step-1.md`, `-step-2.md` and `2026-12-16-chatgpt-sign-in-step-3.md`. Steps 1 to 3 are merged. Where the merged code differs from those plans, the code wins.
**Base commit:** `80c2750` on `main`, which holds the model picker's part 2b. Every file and line reference below was read at that commit. The plan was first written at `6c4c58f` and re-read after the rebase. The picker's part 2c is in review and about to merge; where it moves a line named here, the text says so.
**Reviewed once.** An independent review asked for changes. They are folded in below, and the rulings are under "Decided with this plan, shown to the owner".
**The review bot's first round.** Four findings, all checked against the code and all real. They are folded in below: a go-ahead that is kept (D27), each stop with its own cause (D9, D28), a plan stop during a summary (D29), and a confirmation that takes keys only while it is drawn (D30).
**Shape:** seven pull requests, 4a to 4g, built in that order. Each builds and passes alone. Each has its own base, files, tasks, tests, commands, out-of-scope list and reviewer list below, so each can be handed to a builder alone.

| Part | What it adds | Tasks | Base | Code | Tests | Total | With the usual overrun |
|---|---|---|---|---|---|---|---|
| 4a | The billing mark and the nullable `max_tokens` in the log's types. A provider reports its access. The wrapper forwards it. Reading a log skips marked attempts. The meter's plan flag. | 4a.1 to 4a.5 | `main` (`80c2750` or later) | about 170 | about 405 | about 575 | about 780 |
| 4b | Sums and displays: `fusor stats`, the cost line, the `-p` JSON, the spend text, the session picker. | 4b.1 to 4b.4 | `main` after 4a | about 300 | about 500 | about 800 | about 1,070 |
| 4c | The supervisor: the stop, closed delegation, the reopen, the move to the key, the report, the journal entries, the task row. | 4c.1 to 4c.4 | `main` after 4b | about 315 | about 715 | about 1,030 | up to the 1,300 stop |
| 4d | Unattended runs: the one stderr line, the JSON field, the hints, the key provider for a launch on the plan, `docs/headless.md`. | 4d.1 and 4d.2 | `main` after 4c | about 240 | about 370 | about 610 | about 810 |
| 4e | The session loop: marking each request, a lead that waits in a chat, a plan stop during a summary, the access switch. | 4e.1 to 4e.3 | `main` after 4d | about 195 | about 765 | about 960 | about 1,280 |
| 4f | The chat's row for both prompts, its keys, `not now`, `try again`, and the lead's wait. | 4f.1 to 4f.4 | `main` after 4e | about 470 | about 745 | about 1,215 | up to the 1,300 stop |
| 4g | The key choice: the hooks, the key provider, the second confirmation and its room on the screen, the guard, the note at a later launch. | 4g.1 to 4g.4 | `main` after 4f and after the picker's 2e | about 340 | about 780 | about 1,120 | up to the 1,300 stop |

**Where the sizes come from.** Step 4 is about 6,200 changed lines by this count, tests included. That is over four times the 1,300 limit, so it is split. The review's changes added about 900 lines, and the review bot's first round about 580, most of them tests.

- **How tests are counted.** A test that runs a scripted session takes 30 to 50 lines in this repository. A test that starts a supervisor takes 40 to 70. A test of a pure function takes 10 to 25. The test columns use those sizes and the test lists below.
- **The last column** adds about a third. Earlier parts of this work came in 30 to 50 per cent over.
- **The stop.** No pull request should pass about 1,300 changed lines. A builder whose part passes 1,300 stops and reports; the builder does not trim tests to fit. Four parts are near it once the usual overrun is added: 4c, 4e, 4f and 4g. The cuts would be between Tasks 4c.3 and 4c.4, between 4e.2 and 4e.3, between 4f.2 and 4f.3, and between 4g.3 and 4g.4. 4f and 4g are the nearest: their estimates are over 1,100 before any overrun. No cut is made in advance; the lead decides when a builder reports.
- **Why this order.** The parts that touch the session loop (4e) and the chat's key handling (4f, 4g) come last and are the smallest the design allows. A separate track is changing the same files. See "Merge order with the model picker's track".

**The seams.** 4a changes types and readers; nothing writes a mark. 4b changes what is summed and shown; a log with no mark gives the bytes it gave before. 4c gives the supervisor its stop; only a provider that reports plan access can cause one. 4d prints what 4c reports. 4e makes the session write the mark and lets a lead wait. 4f shows the prompts. 4g adds the one answer that changes who pays, and the note a later launch writes about it.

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

Each was checked against the code at the base commit. Items marked **for the owner** change words a person reads. The lead has ruled on each: the plan's default stands in every case ("Decided with this plan, shown to the owner").

1. **Step 4 needs more files than the spec lists.** The spec lists `fusor-agent/src/{session,meter,rebuild}.rs`, `fusor-supervisor/src/{supervisor,end_run,tools,resume}.rs`, `fusor-code/src/{output,stats,tui_cmd}.rs`, `fusor-tui/src/{app,render,lib,commands,panel,chat_inbox}.rs` and `docs/headless.md`. This plan also changes:
   - `fusor-protocol/src/{event,journal,lib}.rs`: the mark, the nullable field and the journal entries are types of that crate;
   - `fusor-provider/src/{provider,lib}.rs` and `openai/mod.rs`: the access signal is a method of the `Provider` trait;
   - `fusor-agent/src/{scanning,fake,inbox,lib}.rs`: the wrapper forwards the signal, the scripted provider can report plan access, and a lead's wait needs a pause reason;
   - `fusor-supervisor/src/review.rs` (one match arm, line 637), `task.rs`, `lib.rs` and `reconcile.rs`, and a new `fusor-supervisor/src/plan_access.rs`;
   - `fusor-code/src/headless.rs` (the unattended line is printed there, lines 1042 to 1055) and `launch.rs` (one field and about twelve lines);
   - `fusor-tui/src/status.rs` (the spend text, lines 76 to 80), `fusor-tui/src/resume.rs` (the session picker's spend, lines 383 and 516 to 518), `fusor-tui/src/landings.rs` (whether a revert awaits confirmation) and a new `fusor-tui/src/plan_prompt.rs`;
   - `fusor-eval/src/runner.rs` (its own sum of a log, lines 584 to 606);
   - `fusor-code/src/chatgpt/source.rs` (the guard test's list, lines 1573 to 1581) and `chatgpt/fake.rs`;
   - about 27 test literals that build a `ModelTurn` or a `ProviderError` log event, and 11 that build a `RequestMeta`. A trial build at `6c4c58f` with the two fields added counted them; the picker's parts have added tests since, so the build may name a few more.
   - `fusor-tui/src/quit.rs` (one line where the quit dialog opens) and `fusor-code/src/chatgpt/source.rs` again for two small functions (4d, 4g).
   - It does not change `fusor-supervisor/src/tools.rs`: the refusal is made where every new task is claimed (`claim_locked`, `supervisor.rs:1317`) and in its three callers, and `tools.rs:400` to `410` already turns its text into the tool's error.
2. **The supervisor has no live channel to the chat.** The spec asks for "a live event `PlanAccessStopped { cause, tasks }` from the supervisor to the chat". A sidekick session has no live channel (`supervisor.rs:1977`). The chat learns what the supervisor does by polling it every 100 ms (`Watcher::poll`, `fusor-tui/src/panel.rs:239`; `POLL`, line 26). So the stop is a value the chat reads at each poll, `Supervisor::plan_stops()`, with a counter so each stop is seen once. A lead's own stop does come as a live event, from its session.
3. **A paused lead cannot be carrying on without the sidekick.** When the lead itself pauses on the plan, the chat says `The lead is paused.` and the unattended line names the lead under its own cause. **For the owner.**
4. **The row for another account cannot be built in step 4.** Section 7 sends that case to section 10's other-account row, whose `relaunch` is step 6's. Until then the sign-in-ended row says, for that cause only: `ChatGPT is now signed in to another account. Start a new session to use it.` It names no `fusor login`, which would sign in the wrong account again. **For the owner.**
5. **Plan usage withdrawn needs consent, not a plain sign-in.** For that cause the row's line is `Run fusor login --reconsent in another terminal.` The flag is section 1's. **For the owner.**
6. **`PlanSource::cause()` is empty after a stop that did not come from the source.** It is cleared whenever a token is handed out (`chatgpt/source.rs:308`). A second 401, or a 403, is such a stop. The chat reads the cause once, when the stop arrives, and treats "none" as a sign-in that ended for a reason Fusor does not know: the plain `Run fusor login in another terminal.`
7. **`fusor stats --json` cannot hold two rows for one model.** Section 7 says "a model used both ways has two rows", with `"billing": "plan"` on one. The `models` object is keyed by model (`stats.rs:450` to `466`). Plan rows go in a second object, `plan_models`, with the same keys. It is absent when the session has no plan record.
8. **A subtotal or a total that mixed the two would mislead.** `fusor stats` prints a subtotal per provider and a total (`stats.rs:839` to `863`). They sum metered rows only, tokens and dollars alike. Plan rows are listed between the last subtotal and the total, and one line under the table says they are not in it.
9. **`rebuild_requests` cannot give back a number the log does not hold.** A plan turn logs `max_tokens: null`. The rebuilt request carries `0` for it (`rebuild.rs:94`). The plan request never sends the field, and nothing outside tests calls `rebuild_requests`.
10. **"Then pauses with today's class" (section 2) stays as step 3 left it.** A transient error that runs out of retries fails the turn (`stopped_by`, `session.rs:2350` to `2356`), for a key and under plan access alike. Step 3 left the choice to this step (its correction 6). This plan does not change it: a failed sidekick turn already goes back to the lead through `Event::Crashed` (`supervisor.rs:2004`), and a pause with no prompt would leave a task that nothing restarts.
11. **Four other classes can still arrive under plan access.** The plan error table's last row hands an unknown body to the key table (`errors.rs:157` to `188`), which can answer `SpendCap`, `CreditsExhausted`, `RetiredModel` or a rate limit. Three of today's hints name the provider's console, credits or `fusor setup` (`output.rs:81` to `88`). 4d adds a second hint table for a pause that came from a plan provider. None of its texts names a key, a console or `fusor setup`.
12. **The unattended line names each stop once.** In `-p` it replaces the lead's generic pause line only for a plan cause under plan access. It replaces a task's line only when the task paused under plan access and the report names that task and cause together. The JSON keeps its `left.paused` entry.
13. **The unattended line needs words for cases the spec's example does not have.** **For the owner.**
    - A task that paused and was then cancelled is not "paused" any more: it reads `task t3 paused (since cancelled)`.
    - A lead on the plan with no task reads `the lead is paused`, with `To continue:` in place of `To use the sidekick again:`, and without `or set sidekick.model`.
    - A lead on the plan that paused while a task also stopped reads `task t3 is paused and the lead is paused`, with `To continue:` and without `or set sidekick.model`.
    - Two causes in one run: the first cause's sentence, whole, then ` Also: ChatGPT sign-in ended; task t5 is paused. For that: run fusor login.` Each cause names its own tasks and its own remedy.
    - The lead paused for another cause than a task: the lead is named under its own cause, with that cause's remedy. `ChatGPT plan limit reached; task t3 is paused. To use the sidekick again: …; then fusor --resume <session>. Also: ChatGPT sign-in ended; the lead is paused. For that: run fusor login.` The first clause does not say the lead is carrying on, because it is not.
    - The JSON field says which cause stopped the lead: `"lead": true`, beside that cause's `stopped`.
    - The remedy for a sign-in that ended follows corrections 4 and 5: `run fusor login`, `run fusor login --reconsent`, or for another account `start a new session to use the account ChatGPT is signed in to now`.
14. **Choice 3 is not built.** `a_sidekick_chosen_at_the_prompt_applies_to_new_delegation_and_is_not_saved` needs the live-pairing design's Select sidekick, which is not built. The prompt names the flag and the setting instead, as section 7 says.
15. **`/sidekick` and `/login` do not exist yet.** Section 7 says they bring a dismissed prompt back. The spec adds the names in steps 5 and 6. Step 4 builds the function that brings the prompt back and routes `/sidekick` to it only in a session that has plan hooks. No release build has them, so `/sidekick` stays an unknown command until step 5.
16. **`docs/headless.md` would describe what nobody can reach yet.** The spec puts the file in step 4. 4d adds one paragraph and says in it that it applies to a ChatGPT sign-in. The spec says steps 5 and 6 go out in one release; it does not say so of step 4. A release cut between 4d and step 5 would carry the paragraph without the command. **For the owner:** by default 4d writes it, as the spec lists, and its section opens by saying the feature arrives with `fusor login`.
17. **A plan model still needs a price row to start a session.** `Session::open` requires one (`session.rs:595`). Section 6 lets a plan model without a row be chosen; that is step 5's change. Step 4's readers and sums already cope with a plan record that has no row.
18. **The status line's two words are step 5's.** Section 7 says "the status line says `API key`" after choice 2. Section 1's `Using ChatGPT plan` is in step 5's file list (`status.rs`). Step 4 changes only the spend text there, and keeps the session's access in the prompt's state for step 5 to show.
19. **`--resume` does not restart every paused task.** Section 7 says a paused task stays paused "and `--resume` restarts it", and the unattended line ends "then fusor --resume <session>". Today a resume restarts a task only when it was parked as `orphaned` (after a crash) or as `user_quit` (a chat the person quit with Park) (`resume.rs:484` to `491`). The end of an unattended run parks what is still live as `run_ended` or `run_limit` (`end_run.rs:248` to `265`), and a resume leaves such a task parked; the chat notes that it remains parked (`fusor-tui/src/resume.rs:249` to `253`). The lead of the resumed session can cancel it and delegate again, and plan delegation is open again, so the line's remedy still works. This plan changes nothing here. **For the owner:** whether a task paused by a plan cause should be restarted by a resume after an unattended run. Ruled: no change (see "Decided with this plan").
20. **One reader looks at the answer in the journal, and only to say so.** Section 7 says the key choice is not replayed. It is not. But a launch that goes back to the plan after the person chose the key would do so in silence. So a chat that starts on the plan looks for a `use_key` answer in the journal of the session it continues, and writes one note (4g.4). It changes no access.
21. **A budget stop under plan access needs its own words.** Section 7 says dollar budgets do not count plan turns. A dollar budget that metered spend has already used up still stops every request, a plan request too: the check comes before any request and does not know who would pay (`session.rs:1082`). The check is kept. The stop then says `the dollar budget is used up; plan turns are stopped too` (4d, 4g).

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

and one method on the `Provider` trait (lines 77 to 93; five lines lower once the picker's 2c merges), with a default: `fn access(&self) -> Access { Access::Metered }`. `OpenAiProvider` answers `Plan` when it holds `Auth::Plan` (`openai/mod.rs:51` to `58`). `ScanningProvider` forwards it (`fusor-agent/src/scanning.rs:26` to `48`). Nothing else answers `Plan` but the scripted test provider when a test asks.

**The mark.** `fusor-protocol/src/event.rs` gains `pub enum Billing { Plan }`, written `"plan"`. `LogEvent::ModelTurn` (lines 269 to 277) and `LogEvent::ProviderError` (lines 298 to 308) each gain a last field:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
billing: Option<Billing>,
```

A record served by a key has `None`, and the field is not written. So a metered record has the bytes it has today.

**Where it is set.** In the session, per request, from the provider that is about to serve it. The session reads `self.provider.access()` once before it sends (beside `session.rs:1212`, and in `compact` beside line 1583) and uses that value for every record of that request: each failed attempt and the completed turn. It is never read from the session's configuration, from the model's name or from a value fixed at launch. After the session's provider is replaced (the access switch, below), the next request reads the new provider. A session moved to the key thus logs plan records, then metered ones.

**What a plan turn's dollar cost is.** It has none.

- The record says `cost_usd: 0` and `billing: "plan"`. The zero is a placeholder: every reader looks at the mark first and never adds or shows that zero. The reader tests prove it with marked records that carry a cost that is not zero (8, below).
- No meter is charged, even when a failed attempt carries usage. The meter is only told that plan work happened, for every attempt a plan provider served, failed ones included (the flag, below). So no dollar budget counts it: not `--max-budget-usd`, not a step's dollar budget, not a task's share, not a takeover's.
- The session's own spend (`Session::spend_usd`, `session.rs:966`) does not move.
- The token counts are kept in the record, by kind, as today, and are shown.

**What is logged, replayed and summed.**

| Reader | Today | With a marked record |
|---|---|---|
| `billed_attempts` (`rebuild.rs:32` to `62`) | Yields every `ModelTurn` at its logged cost and every failed attempt with usage at its model's price | Skips it. So `billed_costs`, a resumed session's spend (`rebuild.rs:147`), a restored task's share (`resume.rs:428` to `433`), a restored takeover's spend (`resume.rs:467` to `471`) and the session picker's figure all leave it out |
| `Summary::from_log` (`stats.rs:154` to `293`) | Adds every record to `models`, `total` and `known_usd` | Adds it to a plan tally per model instead: turns, failed attempts, tokens. An attempt that is itself the stop (class `sign_in_ended` or `plan_limit`) is not a failed attempt: it is not counted, and any usage it carries is still added. `turns` still counts it. `compaction_usd` leaves it out. It is never looked up in the price table, so a plan model with no price row cannot make a total unknown |
| `wasted` (`stats.rs:617` to `645`) | Adds the lead's requests inside an abandoned takeover | Skips it |
| `log_spend` in `fusor-eval` (`runner.rs:584` to `606`) | Adds every record | Skips it |
| `Replay::step` (`rebuild.rs:256` to `295`) | Rebuilds the history | Unchanged: a plan turn's message is history like any other |

**What every display does with a plan turn.** "Has a plan record" below means the summary's plan tally is not empty, or the log could not be read and the run's meter has the plan flag. A session with none prints what it prints today, byte for byte.

**The rule for every dollar figure a person reads.** A figure that leaves plan work out says `metered` beside it, or sits in a table whose own line names the plan work it leaves out. This holds for a figure of zero too: no output shows plan work as zero dollars.

| Display | Metered part | Plan part |
|---|---|---|
| The log record | `cost_usd`, no `billing` key | `cost_usd: 0`, `billing: "plan"`, `request.max_tokens: null`, `request.cache_tier: "auto"` |
| The meters and every budget check (`meter.rs:57` to `63`) | Charged as today | Never charged. The meter only remembers that a plan turn happened (a flag, below) |
| `-p` JSON: `total_cost_usd`, `usage`, `fusor.total_cost_usd`, `fusor.cost_by_model`, `fusor.model_usage`, `fusor.sidekick_usd` | Metered records only | Not there |
| `-p` JSON: `fusor.plan_usage` | Absent | Per `provider:model`: `turns`, `failed_attempts`, `input`, `cache_read`, `output`, `cache_writes`. No dollar key. `edit_calls` and `edit_failures` are added only for a model with no metered entry (the rule for edits, below). `null`, not absent, when the log could not be read and the meter has the plan flag |
| `-p` JSON: `num_turns` | Counts both | Counts both |
| The cost line (`output.rs:369` to `391`), which `/cost` also prints | `fusor: cost $0.42: lead … $0.42; prices as of …` when there is no plan record. With one: `fusor: cost $0.42 metered: lead … $0.42` | then ` · 37 turns on your ChatGPT plan (no dollar figure)` before `; prices as of …`. `1 turn` in the singular. With no completed plan turn but a plan attempt: ` · ChatGPT plan attempts are not in this figure`. For a log that could not be read, when the meter has the flag: `fusor: cost $0.42 metered · ChatGPT plan turns are not in this figure; prices as of …`. A role's list names only models with metered records |
| `fusor stats` and `/stats`, text | Rows, subtotals and total as today | One row per plan model after the last subtotal: its tokens, and `plan` in the cost column. Then, under `Prices …`: `ChatGPT plan: 37 turns, 1 failed attempt. No dollar figure. These rows are in no subtotal, not in the total, and in no spend line below.` |
| `fusor stats --json` | `models`, `providers`, `total` as today | `plan_models`: per model, `"billing": "plan"`, the tally, no `cost_usd` key |
| `Sidekick spend`, `Wasted spend`, `Compactions … cost` in `fusor stats` (`stats.rs:924`, `936`, `948`) | Metered records only. With a plan record, each figure is followed by ` metered`: `Sidekick spend: 0.10 metered`, `Wasted spend: 0 metered`, `Compactions: 1, 0 failed, cost 0 USD metered`. `unknown` and `n/a (no delegation)` are not followed by it | Not there. The plan line above names these lines |
| `spend so far:` in `/cost` and `/status`, and the status line (`status.rs:76` to `80`) | `$0.42` when the meter has seen no plan attempt. Otherwise `$0.42 metered`, and `$0.00 metered` for a session whose plan attempts all failed | The count is on the cost line, which `/cost` prints under it |
| The task list's spend when space allows | `$0.1200` | `Plan` when the step spent nothing and sent a request on the plan, failed or not. `$0.1200 + Plan` when it did both |
| `Delegate status` to the lead (`supervisor.rs:3207` to `3233`) | `step_spend_usd` | Also `"on_plan": true`, only when the step sent a request on the plan |
| The session picker (`fusor-tui/src/resume.rs:516` to `519`) | `$0.42`. The figure is the lead's own spend: its sidekicks' is not in it, as today | `$0.42 metered` when the run has plan work anywhere: a marked record in the lead's log or in the log of any sidekick session of that lead. So the picker qualifies the figure for the same sessions whose status line and `/cost` say `metered` once resumed. A lead whose costs are too large to add shows `unknown`, as an unpriced one does |
| The end-of-run notes (`headless.rs:1074` to `1154`) | No dollar figure today | None |
| The model picker's estimate and the blended rate | List rates, as today | Not changed by this step. They are the two places the spec lets a plan request count at list rates |

No display prints a dollar figure for a plan model, and none prints `free`, `$0` beside a plan model's name, or `included`.

**The rule for edits.** Edit calls and failures are counted per model, not per way of paying (`Summary.edits`, `stats.rs:115`; `models_json`, `stats.rs:450` to `466`). That stays. A model with a metered entry carries its edit counts there, as today, whichever way each edit was paid. A model with only a plan entry carries them on that entry, in `fusor.plan_usage` and in `plan_models`, so they are never lost. The text table of edits (`stats.rs:872` on) lists every model, as today.

**The meter's flag.** `SpendMeter` (`meter.rs:11` to `75`) gains `mark_plan()` and `has_plan()`. `mark_plan` sets a flag on the meter and on every meter above it, as `charge` walks the chain (lines 34 to 39). `exhausted`, `spent`, `limit` and `raise` never read it. It is a flag and not a count, so setting it twice changes nothing, and a resume can set it from a log without counting anything twice. It is what lets the status line say `metered` without reading the log on every frame.

The session calls `mark_plan` for every attempt a plan provider served: each failed attempt and each completed turn. So a session whose plan requests all failed still says `metered` beside its `$0.00`, live and after a resume.

**A dollar budget that is already used up.** The budget check comes before every request and reads only the meter (`session.rs:1082`; again before each retry, line 1218). It is not changed. So a budget that metered spend has used up stops a plan request too, though no plan request can use a budget up. That is the conservative side, and the stop says why: after `the spend limit was reached`, a run whose lead is on the plan prints `the dollar budget is used up; plan turns are stopped too` (4d for `-p`, 4g for a chat's end).

### 2. The nullable `max_tokens`

`RequestMeta.max_tokens` (`event.rs:112`) becomes `Option<u32>`. The session writes `None` for a request served under plan access, because that request sends no limit (spec section 5; `request.rs`, `Wire::Plan`), and `Some(req.max_tokens)` for every other. `Some(n)` writes the number, as today. `None` writes `null`.

- **Reading.** The field must still be present: a record without it is refused, as today. A `null` reads as `None`. The reader of `RequestMeta` (`event.rs:117` to `140`) takes it through a small function that requires the key.
- **The tier.** The same request's `cache_tier` is written as `auto` (`CacheTier::Auto`), which the reader already accepts with any intent (`event.rs:90` to `95`). This is the log's half of step 3's correction 10.
- **Who sets it.** `Session::request_meta` (`session.rs:2171` to `2180`), from the access read for that request. Nothing else builds a `RequestMeta` outside tests.
- **`fusor stats`** does not call a marked turn's `auto` an unexpected tier (`stats.rs:408` to `416`).

### 3. The two stops, end to end

**What a stop is.** A request that ends with class `SignInEnded` or `PlanLimit`. Both are `Pause` in `retry_action` and are never retried (step 3). Only a provider under plan access produces them.

**A sidekick's stop.**

1. The sidekick's session ends with `TurnOutcome::Paused { class }` (`session.rs:1323`, `2350` to `2356`). Nothing in the session changes for a sidekick.
2. `after_run` takes it as `Event::ProviderPause` (`supervisor.rs:2003`, `2018` to `2035`), as for any provider pause today: the task keeps its state, `paused` holds the class, and the lead gets the event text.
3. New, in the same branch, when the class is one of the two: the supervisor records the stop, under the state lock.
   - It adds `(task, cause)` to the run's list of plan stops. The list is never shortened, whatever becomes of the task.
   - It raises a counter, so the chat sees a new stop.
   - It closes plan delegation for that cause, unless the person has already moved the session to the key. Each cause closes it on its own, and each is opened on its own (D9).
   - It journals `PlanAccessStopped { cause, tasks: [task] }`.
   - The event text for the lead gains one sentence: `New tasks are refused until the person acts: Delegate start, and TaskReview rebrief and split. You may cancel this task and do the work yourself.`
4. **What carries on.** The run does not stop. The lead is under no new rule: it goes on with its turn, on its own access, bounded by `--max-budget-usd` as today.
5. **What is refused: every new task.** While any cause keeps delegation closed and the sidekick's provider reports plan access, no task is claimed. The text names the cause that closed first and is still closed. It is `ChatGPT plan limit reached: the person's plan allowance, or the limit they set for Fusor. The sidekick cannot run until the person acts. Do the work yourself.` (for the other cause: `ChatGPT sign-in ended. The sidekick …`).
   - **Where.** Every new task passes `claim_locked` (`supervisor.rs:1317`): from `delegate_start` (line 1262), from a `TaskReview` rebrief or split (`replace`, `review.rs:440`) and from the restart of a task under a rebuilt policy (`restart`, `review.rs:513`). The check is one function, and `claim_locked` calls it first. So no path, today's or a later one, claims a task past it. A resume does not pass it: it rebuilds claims with `insert_claim` (`supervisor.rs:1344`), and delegation is open at a resume.
   - **Early, too.** A refusal inside `claim_locked` alone would come too late: `delegate_start` has by then admitted the brief and taken a snapshot, and `replace` and `restart` have by then moved the old task (`review.rs:420`, `503`). So each of the three callers also makes the check first, before `admit_brief` (`supervisor.rs:1237`; `review.rs:407`, `488`), and again under the lock that holds the claim, before any task is moved. A refused rebrief, split or restart leaves the old task as it was. Its text is today's prefix and the refusal: `TaskReview rebrief refused: ChatGPT plan limit reached: …`.
   - The lead frees the step with `Delegate cancel`, as today (`step_free`, `supervisor.rs:1499`), and does the work.
6. **A paused task stays paused.** No answer restarts it, not `try again` and not the key choice. The lead may cancel it and, once delegation is open again, delegate the work again. The note and the event that follow the key choice say so.
7. **Tasks claimed before the stop** and not yet running still start. Each fails its first request the same way, pauses, and joins the list. Nothing is spent on them.

**A lead's stop.** A lead on the plan cannot carry on.

- **Unattended,** nothing changes in the session: the run ends with `Paused { class }` and exits 4, or 7 when a task is also left for the person, as today (`output.rs:26` to `45`).
- **In a chat,** the session waits instead of ending. One new arm in the session loop, before the last one (`session.rs:1323`): on one of the two classes it calls one new function, `plan_stop`. For a lead in an attended session that function calls `pause` with a new reason, `Pause::PlanStopped(class)`. When the wait returns events, the session clears any turn interrupt fired during the wait before it sends the request again with what the person typed since. A cancellation still ends the run. When it returns nothing, the run ends as today.
- **A go-ahead cannot be lost.** There are two ways it could be, and each is closed.
  - *The answer comes while the lead's plan request is in flight.* That request then fails with the limit, after the answer. So `plan_stop` first asks whether a key client is waiting for this provider (the access switch, 5 below). If one is, it sends the request again at once, on the key, and does not wait.
  - *The answer comes after that check and before the chat's inbox is waiting.* The session runs on its own task, so the chat can handle a key between the two. A bare wake-up given then would wake nobody. The inbox keeps the go-ahead for one wait and checks its cause after registering for the wake-up (D27, Task 4f.3). A matching go-ahead given in that gap ends the wait at once.
- The chat's inbox answers that wait (`chat_inbox.rs:247`): it returns when an answer at the prompt says to go on, or when the person sends a message, or it ends the session on a quit.
- **A stop during a summary is a stop too.** A long chat can meet the stop while it summarises, not while it answers. `compact` makes its own request (`session.rs:1583`) and today turns every provider error into a rejected compaction (lines 1589 to 1611, 1645 to 1651). After an overflow the loop then ends the run with the overflow's own class, a failure (line 1314), and the new arm never sees the stop. So `compact` reports the two classes as themselves, `Compacted::PlanStopped(class)`, and the overflow branch hands them to the same `plan_stop`: a lead in a chat waits and shows the prompt, and an unattended lead ends as paused with the plan's class, not as failed (D29; Task 4e.2).
- **The session knows it is attended** from `Policy.unattended`, which it already holds (`session.rs:471`, `610`).
- **A message typed while the lead is paused** sends the same request again, to the plan, with the message. This is on purpose: the person may have bought usage or signed in from another terminal. If the stop still holds, the lead pauses again and the row is still there.

**Every place a provider error is turned into something else.** Only two statements send a request: the loop's (`session.rs:1241`) and `compact`'s (line 1583). `Provider::check` is the third call that can fail with a class. Each place between a provider's error and the new arm was read at the base commit.

| Place | What it does with an error today | What a plan stop does there |
|---|---|---|
| The retry closure and `with_retries` (`session.rs:1151` to `1243`) | Logs each failed attempt. Retries only a backoff or a wait class. Stops early for the budget only when the class would be retried (lines 1183 to 1190) | Not retried and not hidden by the budget: the two classes are `Pause`. The error reaches the arms as it is |
| A sidekick's rate-limit arm (1272 to 1282) | Takes a sidekick's rate limit | Its guard is the rate-limit class. A plan stop passes it |
| The undo's arm, after a change of the lead's model | Undoes a trial on overflow and certain refusals at another destination (the picker's D23) | If the change crossed to another destination, either plan cause undoes it, with or without an HTTP status. The lead sends the request on the old model without waiting. Within one destination a plan stop reaches `plan_stop` and leaves the undo in place, so an overflow on the resend can still undo the change |
| An overflow's summary (1299 to 1322, `compact` with `Overflow`) | Any error rejects the compaction, and the run ends with the overflow's class, a failure. It also switches threshold compaction off for the session (line 1647) | **Changed.** `compact` returns `PlanStopped(class)` and does not switch compaction off. The branch clears `overflowed`, as for an interrupted summary, and calls `plan_stop`. After the go-ahead the request is sent again, overflows again, and the summary is tried again |
| A threshold summary (1096 to 1109, `compact` with `Threshold`) | Any error rejects the compaction and the loop goes on to send the request. Compaction is switched off for the session unless the error was transient | **Changed in one way:** compaction is not switched off. The loop checks for a key choice made during the summary. If it stays on the plan the request can meet the stop itself. The request sent again after the wait skips the threshold check (`!resent`, line 1096), and the next ordinary request summarises |
| The summary for a compact-first model change (`switch_before_request`, 875 to 885, `compact` with `Requested`) | Any error rejects the compaction; the change is dropped and the chat notes `The conversation could not be compacted first.` (`app.rs:860`) | The same: `PlanStopped` is read there as `Rejected`. The change is dropped with today's note, the loop goes on to the request on the model the lead still has, and the session checks for a key choice before sending it. The person may ask for the change again once the stop is answered |
| A sidekick's request | A sidekick never summarises: its `compact_at` is `None` (`supervisor.rs:1910`), the overflow branch is the lead's, and only the chat asks a session for a model change. Its error ends its session as `Paused { class }` (`stopped_by`), which `after_run` takes as `ProviderPause` (`supervisor.rs:2003`) | Nothing is swallowed in the session. In `after_run` the stop is recorded inside the branch that moved the task (`if let Ok(state)`, line 2021). The machine allows that move only for a task that is running, in lead decision, in review or taken over (`machine.rs:403`). A stop of a session whose task is in any other state by then is not recorded, on purpose: the list must not say that a task paused when it did not. The next task claimed meets the stop on its first request and is recorded |
| `Provider::check` | Called in one place, `fusor setup` (`setup.rs:172`), on a key provider that `setup` builds itself. Nothing calls it at launch | No caller holds a plan provider in step 4. The plan's model check at launch is out of scope (the last section). Step 5 is told what it must do there ("What steps 5 and 6 need") |
| `stream_turn` (2316 to 2345) | Returns the provider's error unchanged, and `Dropped` for a stream that ends early | Unchanged |

**Every wait in this step that a notification ends.** A wait must check its condition after it has registered for the wake-up, or the wake-up must be kept. Each wait this step adds or leans on:

| Wait | What ends it | Why a wake-up given just before the wait is not lost |
|---|---|---|
| The lead's wait at a plan stop (`ChatInbox::wait`, 4f.3): the go-ahead | `PlanGo::give`, from `try again` and from the key choice | The wait enables its `notified()` future before it takes the go-ahead. Only a go-ahead for this wait and its cause ends it (D27) |
| The same wait: a message | The person's input channel, or the queue of messages sent while the lead worked | A message is kept in the channel or the queue until it is taken. The queue's wake-up is `notify_one`, which keeps one permit, and the queue is read again at the top of each pass (`chat_inbox.rs:180` to `195`) |
| The same wait: a quit, a closed terminal, a cancel | `UserInput::Quit` on the channel; the channel closing; the cancellation token | A quit is kept in the channel. A closed channel and a fired token stay so |
| The same wait, after the supervisor refused every text the person sent | It goes round again | Each pass registers again and checks for a matching go-ahead again |
| The lead learning that delegation is open again (4c: `reopen_plan_delegation`, `use_openai_key`) | `Supervisor::queue`, which pushes the event and calls `notify_waiters` (`supervisor.rs:1062` to `1066`) | The event is kept in the supervisor's list. Its wait enables `notified()` and then reads the list under the state lock (`supervisor.rs:3362` to `3381`), as today |
| The chat learning of a task's stop | Nothing wakes it: it polls `plan_stops()` every 100 ms and compares a counter | No wake-up to lose |
| The session taking the key client | Nothing wakes it: it reads the access switch before each independent send, summaries included, and again in `plan_stop` | No wake-up to lose. The one gap, between that read and the wait, is the first row |
| The key choice waiting for its row to be drawn (4g.2) | Nothing wakes it: the draw sets a flag and `y` and Enter each need it for their own row | No wake-up to lose |

**What is journalled.** Two new entries in `fusor-protocol/src/journal.rs`, with closed values:

```rust
/// A task, or with no task the lead, stopped because plan access stopped.
/// A record only: nothing replays it.
PlanAccessStopped { cause: PlanCause, #[serde(default)] tasks: Vec<TaskId> },
/// The person's answer at the chat's prompt. A record only: nothing replays it.
PlanAccessAnswer { cause: PlanCause, answer: PlanAnswer },
```

`PlanCause` is `SignInEnded` or `PlanLimit`, written `sign_in_ended` and `plan_limit`. `PlanAnswer` is `NotNow`, `TryAgain` or `UseKey`. Step 6 adds its own. The supervisor writes the stop of a task. The chat writes the stop of a lead and every answer, through the supervisor when there is one (so the entry is ordered with the rest and a failed write stops the supervisor, `supervisor.rs:984`), else straight to the session's journal, as a mode change is written today (`commands.rs:347` to `356`).

**How a resume restores it.** It does not restore it; it starts again.

- A resume is a launch. Section 1 chooses the access afresh. Plan delegation is open. No prompt is pending.
- The two entries are skipped by the fold (`resume.rs:411`, the catch-all arm). No code acts on them. One reader looks for a `use_key` answer, only to write a note (correction 20; 4g.4).
- What a resume does with a paused task is today's rule, unchanged (correction 19). After a chat the person quit with Park, and after a crash, the task is restarted (`resume.rs:484` to `491`, `531` to `540`); if the cause still holds, its first request stops again and the stop is recorded again. After an unattended run the task stays parked, and the lead may cancel it and delegate again.
- Marked records in the logs stay marked, so every sum leaves them out after a resume too. The meter's flag is set again from the logs (4b, 4c).

### 4. The prompts in the chat

**One row, like a held landing.** A new module, `fusor-tui/src/plan_prompt.rs`, holds the state. Its row is drawn where a held landing's is (`render.rs:150` to `153`, `254` to `259`), above it when both are up.

**When a prompt is raised.**

- From a task: the chat's poll reads `Supervisor::plan_stops()` and sees its counter rise.
- From the lead: the live event `Paused(Pause::PlanStopped(class))`.
- **Once per cause.** A stop raises the prompt for its cause unless one is already up or was dismissed. The prompt stands for every stop of its cause, and it keeps what differs between them: the tasks it names, whether the lead is among the stopped, and for a sign-in the newest cause the hook gave that is not "none". When a later stop changes the row's second sentence (a plain sign-in that turns out to be another account), the row shows the new sentence and one note says it. After `I have, try again`, the next stop of that cause raises it again. After the key was chosen, no stop raises a prompt: a task that was still running on the plan and stops gets one note in the transcript. If the chat learns of the lead's pause after the key was chosen, it gives that wait the go-ahead for its own cause.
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

**Every answer on the plain and usage rows.** The key confirmation has its own rules (5, below).

| State | Key | What it does |
|---|---|---|
| Either prompt | Tab | Puts the plain row in front |
| Plain or usage row, in front | `n`, Enter, Esc | `not now`: the row goes away and is marked dismissed. Journals `NotNow`. Nothing else changes. `/sidekick` (step 5) or `/login` (step 6) brings it back |
| (b), plain row in front | `b` | Shows `https://chatgpt.com/settings/usage` in the row: `Buy usage or raise the limit at https://chatgpt.com/settings/usage  [t] I have, try again [n]ot now`. Journals nothing: it is not an answer |
| (b), after `b` | `t` | `I have, try again`: journals `TryAgain`; the limit no longer closes plan delegation (a sign-in that ended still does, if one did); the lead sends its request again only if the chat shows it paused for this row's cause. The row goes away. If the limit still holds, the next stop raises the prompt again |
| (b), plain row in front | `k` | Only when offered. Opens the second confirmation (5, below) and writes its full wording into the transcript |
| Any, in front | any other key | The row leaves the front and the key goes to the draft, as for a held landing (`landings.rs:219` to `223`). It is not dismissed. The usage step is dropped |

**The keys' rules.** They are section 10's, which the spec applies to section 7's row.

- Out of front the row takes no key but Tab. Everything typed goes to the draft.
- With the row out of front, Tab goes to command completion when the draft starts with `/`.
- **A second with no key.** Tab needs a quiet second to put the row in front. On the plain row and the usage row every key needs its own quiet second, including Enter, Esc and `n`. A key pressed too soon after Tab answers nothing and does not reach the draft. Even a swallowed key starts the second over (`PAUSE` in `approvals.rs`).
- So `b` then `t` or `k` then `y` typed as a word get no further than the first letter. The only exceptions are declines during the key confirmation (5, below).
- An approval prompt, the model picker, its warning and the quit dialog have the keys first, as today (`app.rs:285` to `318`). The row is not drawn while an approval prompt is up (`render.rs:208`).
- **The row is in front only while every key since its Tab went to the row.** One function, `PlanPrompt::leave_front`, puts the row out of front and drops the usage step and the confirmation, so the row is the plain row again and its next answer needs a new Tab. It is called:
  - wherever a held landing loses its focus today: when an approval prompt appears (`prompt_shown`, `app.rs:527`), on a paste (`on_paste`, `app.rs:674`), and after a key that nothing took (`app.rs:336`);
  - where the model picker opens (`commands.rs:205`), where its cost warning opens (`commands.rs:248`) and where the quit dialog opens (`quit.rs:238`);
  - in `on_key`, for a key press handled before the row's own lines: a key swallowed as a repeat, and a key handed to the quit dialog, to an approval prompt, to the picker or its warning, or to the file popup (`app.rs:269` to `322`).
- An approval that takes the row out of front waits a quiet second too. A `y` already on its way goes to the draft. The approval still needs an answer.
- The plan row has Tab before a held landing's row, except while the landing asks for confirmation of a revert. Then the plan row takes no key, even Tab.
- There is no timeout. A closed terminal or a quit selects nothing: no code runs an answer when the chat ends.

**What `/status` adds,** only in a session with plan hooks: one line for a stop (`ChatGPT plan: limit reached, not answered`), or for the answer (`ChatGPT plan: limit reached; you chose your API key for the rest of this session`).

### 5. The one place the session changes who pays

Choice 2 of prompt (b) moves this session's OpenAI requests to the API key for the rest of the session. It is the only code path that does.

**When it is offered.** All of these, checked when the row is drawn and again at the answer:

- the session has plan hooks, and they hold a key provider. Launch builds one only for a launch on the plan that also found an OpenAI key (D22);
- every OpenAI model in use has a price row: the lead's model when its provider is OpenAI (`Controls.model`), and the sidekicks' model when its provider is OpenAI (`Controls.sidekick`), looked up in the session's price table (`ModelSwitch::prices`, `session.rs:450`).

When it is not offered, `k` is a stray key.

**The second confirmation.** It is in two places, so that no terminal can cut the part that names the billing.

- **The transcript note,** written each time `k` opens the confirmation: `Use your OpenAI API key for the rest of this session? It is metered: OpenAI bills the key per token, and dollar budgets count it. Press y, pause, then press Enter to confirm. For a lasting change set providers.openai.auth to "apiKey" in ~/.fusor/settings.json.` A note wraps and scrolls with the transcript, so it is whole at any width.
- **The row** reads `Use metered API key? [y] then Enter [n]o` and, once marked, `Yes, metered API key. Enter to confirm`. Both fit one line at 40 columns.
- **A short row is not enough.** The live region drops what does not fit from its top (`render_bottom`). The task list below the status rows can leave just one control row above the draft. With the list full and a held landing's row wrapped to two lines, a row placed above the landing's is the first one dropped, whatever its length.
- **So room is reserved, and the keys follow the screen** (D30).
  - While the confirmation is open, its lines are counted before the status, the draft, the panel and the other control rows are sized, and they are drawn in rows of their own, directly above the draft. Nothing can push them out but a window too small to hold them.
  - **Each key needs its own row on the screen.** The chat keeps one flag. The last frame must have drawn the whole row. Opening the confirmation, changing the mark, a resize and the start of a draw clear the flag. A successful draw sets it and starts a fresh quiet second when the row first appears or returns.
  - **A confirmation that cannot be drawn is withdrawn.** When a draw finds no room for it, the confirmation is dropped, the row is the plain row out of front, and one note goes into the transcript: `The API key confirmation does not fit in this window, so it was closed. Nothing changed. Make the window larger, then press Tab and k.`

A plain `y` marks the choice. A plain Enter on the marked row confirms it. Each needs its own quiet second and its own row drawn. An early Enter on the marked row is swallowed and leaves the mark. Any other key clears the mark, even one swallowed during the quiet second. Esc always declines. Enter declines at once on the unmarked row. `n` declines only after a quiet second. Leaving the front drops the confirmation.

**What Enter on the marked row does,** in this order. A failure at any step changes nothing and writes a notice.

1. Builds the key provider, by the hook that launch made. It is an `OpenAiProvider` on the key, inside the scanning wrapper with the launch's scanner.
2. Records the choice. With a supervisor: `Supervisor::use_openai_key(cause, provider)`, which journals `PlanAccessAnswer { answer: UseKey }` first and stops if the write fails. Without one: the same entry, straight to the journal; a failed write stops here.
3. The supervisor then replaces the OpenAI entry of its provider map (`supervisor.rs:288`, which becomes a map behind a mutex) and reopens delegation, for both causes: no sidekick is on the plan from now on. Every sidekick session started from now on takes the key provider (`supervisor.rs:1937` to `1940`). A sidekick already running keeps the provider it started with, and its records keep their mark.
4. The chat hands the same provider to the lead's session through a new handle, `AccessSwitch`, beside `ModelSwitch`. It does so always, whatever the lead's model is now. The session keeps it for the rest of its life. Before each independent send, summaries included, the session takes the key client if the provider ids match. Retries of that send keep the same client.
5. The chat keeps the same provider as its own answer for OpenAI: from now on the one function that gives the chat a lead's client for a provider returns it for OpenAI, and no longer asks launch's builder (`LeadProviders.build`). The chat marks the choice, clears the prompts and gives the go-ahead for the lead's displayed cause, or the row's cause if no pause is displayed (D27).
6. The chat notes: `OpenAI requests now use your API key for the rest of this session. They are metered.` When a task is paused by a plan cause it adds: `Task t3 stays paused. The lead may cancel it and delegate again.` The lead's event says the same (4c).

**After it.** The key provider reports `Metered`. So the session prices each request from the price table, charges the meters, and writes no mark. Every cost display and every dollar budget counts those turns again, with no other change: marking is per request (1, above).

**It lasts until the session ends and is not saved.** No setting is written. The journal entry is never replayed. A resume, a `/clear` or a `/resume` is a launch and follows section 1: it goes back to the plan.

**A launch that goes back says so.** A chat that starts on the plan writes one note when the session it continues holds a `use_key` answer in its journal, or when the chat before it in this process ended with the key chosen: `This session was moved to your OpenAI API key before; this launch uses your ChatGPT plan again.` The note changes nothing. A launch on an API key skips this lookup and writes no such note (4g.4).

**Nothing else can cause it, and nothing can undo it.** This is a requirement on 4g, with a test that pins it (`only_the_confirmed_answer_moves_openai_to_the_key`, Task 4g.3).

*Nothing else moves a request to the key.* Two functions do: `Supervisor::use_openai_key` and `AccessSwitch::to_key`. Each is called from one place, the handler of Enter on the marked row in `plan_prompt.rs`. No timer, no default, no event from the session or the supervisor, and nothing the lead can call reaches that handler: commands and row keys come only from the person's keyboard (`app.rs:259`).

*After the choice, nothing puts an OpenAI request of this session back on the plan.* Three cells decide where a request goes. Each has one writer after the choice.

| Cell | Who could write it | The rule |
|---|---|---|
| The lead session's provider (`Session.provider`, `session.rs:469`) | 4e's access switch. From the picker's 2d: a model change that carries a client, and the undo of one, which gives back the old client | One private function, `Session::set_provider`, holds the only assignment. It passes every client through the access switch: when the switch holds a key client and the given client has its provider id, the key client is used instead. So a change to an OpenAI model made before or after the choice, with whatever client it carries, and an undo back to an OpenAI model, all end on the key |
| The supervisor's provider map (`supervisor.rs:288`) | `open`, once; `use_openai_key` | Nothing else writes it |
| What the chat's lead-provider builder returns for OpenAI (the picker's 2d and 2e: `LeadProviders.build`, called from `change_model` and `request_change`) | Launch's closure, which returns launch's own client: the plan's | The chat calls the builder in one function only, `Controls::lead_provider`. After the choice it returns the key provider for OpenAI and does not call the builder. A change that was already waiting with the plan's client is covered by the first row |

The two failures this closes: a lead at another provider whose person chose the key and then picked an OpenAI model would have gone to the plan, and stopped there with no row; and a lead with a waiting change to OpenAI would have lost the answer, because the first design dropped a key client whose id was not the lead's.

**Before the choice, the builder returns the plan's client** (a requirement on 4g, from the review of the picker's 2e): the picker installs the builder's client with every change of the lead, a change inside the provider too, so on a launch with plan access the builder must return the plan client for OpenAI, or a change from one OpenAI model to another would move billing from the plan to the key with no choice made.

### 6. Unattended runs

- **Nothing is asked.** `-p` has no chat, so no code raises a prompt.
- **No access changes.** `-p` builds no plan hooks and no `AccessSwitch` is ever given a provider. `use_openai_key` has no caller there. `-p` never calls the key provider's closure.
- **A task's stop** is recorded by the supervisor as in a chat. The lead carries on.
- **A lead's stop** ends the run, as today.
- **The one stderr line,** printed once by `print_result` after the cost line, when the lead or a task stopped for a plan cause under plan access (correction 12):
  `fusor: ChatGPT plan limit reached; task t3 is paused and the lead is carrying on without the sidekick. To use the sidekick again: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key, or set sidekick.model; then fusor --resume <session>.`
  - `, or pass --openai-auth api-key` only when an OpenAI key exists.
  - For `sign_in_ended` the remedy follows the cause the plan source holds when the run ends, as the chat's row does (corrections 4 to 6): `run fusor login`; for plan usage withdrawn, `run fusor login --reconsent`; for another account, `start a new session to use the account ChatGPT is signed in to now`, with no `fusor login` and no `then fusor --resume`.
  - `<session>` is the session's id.
  - Several tasks: `tasks t3 and t5 are paused`.
  - The lead paused and a task stopped; two causes in one run; a task since cancelled: the forms of correction 13. With two causes each one names its own tasks and its own remedy, so no remedy is given for the wrong cause.
  - **The lead has its own cause.** A task can stop at the limit and the lead can then stop because the sign-in ended, after a logout in another terminal. The line names the lead under the lead's cause, with that cause's remedy. `run_outcome` builds the view from the lead's original outcome. A late interrupt changes the exit to 130 and keeps the lead's cause. Only a completed run says the lead is carrying on.
- **A budget stop.** When the run ends with the spend limit reached and the lead's provider is on the plan, one more line follows the cost line: `fusor: the dollar budget is used up; plan turns are stopped too` (1, above).
- **The JSON result** gains `fusor.plan_access`: `{"stopped": "plan_limit", "tasks": ["t3"]}`, with every task that paused under plan access with a plan cause, cancelled or not. It is absent when there was no stop. It carries no answer. With two causes, `stopped` is the first and one more key names the second and its tasks: `"also": {"stopped": "sign_in_ended", "tasks": ["t5"]}`; `tasks` still lists every task. When the lead itself stopped, the object of the lead's cause holds `"lead": true`: `{"stopped": "plan_limit", "tasks": ["t3"], "also": {"stopped": "sign_in_ended", "tasks": [], "lead": true}}`.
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
- **Hand-written logs.** The sums and displays of 4b are tested on stores whose records the test writes, marked and unmarked. **In every reader test a marked turn carries a cost that is not zero, `9.99`, and at least one marked failed attempt with usage is at a model that has a price row.** A session never writes such a record; the tests do, so that a reader which ignores the mark adds dollars and fails. A marked record with `cost_usd: 0` would let that reader pass.

**What keeps plan access unreachable.**

- The guard test `nothing_at_launch_builds_plan_access_yet` (`chatgpt/source.rs:1570` to `1646`) still passes in every part. `launch.rs` still holds `plan: None` once and no `plan: Some`. No file of `fusor-code` outside `chatgpt/` names `plan_openai`, `OpenAiProvider::plan` or `PlanSource::new`.
- That test lists every line outside the sign-in module that names the module or reads the launch's `plan` field. `tui_cmd.rs` already reads the field once (`let plan = launch.plan.clone();`, line 221), and the list holds that line. 4g adds one statement there that names the module, and adds it to the list on purpose. The test's own comment asks for that.
- **A naming rule, for every crate.** That test treats any `.plan` followed by a character that is not a letter, a digit or `_` as a read of the launch field. So no new field or variable in `fusor-code/src` outside `chatgpt/` is named `plan`. To keep one rule, this step names nothing `plan` alone in any crate: the hooks are `plan_hooks` on `TuiLaunch` and on `Controls`, the chat's prompt is `App.plan_prompt`, and the rest are `plan_usage`, `plan_access`, `plan_stop`. `Launch.plan` keeps its name: it is step 3's, and it holds the source.
- The key provider's closure is `None` whenever `Launch.plan` is `None` (D22). So is everything built from it.
- The plan hooks are `None` whenever `Launch.plan` is `None`, which is always, until step 5.
- `/sidekick` is routed only with hooks.
- `cargo build --release -p fusor-code` and the feature check of step 3 (`cargo tree … -e no-dev`) are run in every part.

### Unchanged behaviour

A person on an API key sees no change in cost figures, budgets, logs, stats, prompts or output, and none in what the process holds in memory: no second copy of the key, no closure that could build a provider. These tests prove it. Each is written before the code it guards, and passes at its part's base.

| Test | Part | What it pins |
|---|---|---|
| `a_metered_record_is_unchanged` | 4a | The bytes of a `ModelTurn` and a `ProviderError` with no mark equal strings captured at 4a's base; a line with no `billing` key and a number for `max_tokens` reads back equal |
| `a_key_session_logs_the_same_fields_and_charges_as_before` | 4a | A scripted key session: the keys of its `model_turn`, `request` and `provider_error` objects, in order; `max_tokens` is the number sent; the meter's spend and `spend_usd` equal the sum of `turn_cost` |
| `a_key_session_prints_what_it_printed_before` | 4b | For one hand-written key log with a sidekick session: the whole text of `stats_text`, `stats_json`, `cost_line` and `result_json`, equal to fixtures captured at 4b's base |
| `a_key_sessions_spend_text_is_unchanged` | 4b | `Status::spend` and the picker's line for a meter and a log with no plan turn |
| `a_key_pause_closes_nothing_and_its_event_text_is_unchanged` | 4c | A sidekick paused on `CreditsExhausted`: the lead's event text is today's exact string; another `Delegate start` is accepted; the report has no plan stop; the journal has no new entry |
| `a_key_run_has_no_plan_line_and_no_plan_fields` | 4d | The JSON has neither `plan_usage` nor `plan_access`; no plan line; the paused-task line and `fix` are today's |
| `a_key_lead_never_waits_on_a_pause_class` | 4e | An attended lead paused on `CreditsExhausted` ends the run at once, as today; its inbox's `wait` is never called with the new reason |
| `a_key_session_never_shows_the_row` | 4f | With no stop: no row; Tab completes a command and reaches a held landing as today; `/sidekick` is an unknown command |
| `a_key_logs_billed_costs_are_unchanged` | 4a | `billed_costs` of a hand-written key log, with a turn, a failed attempt with usage and an attempt at a model with no price row: the items it gives today, in order |
| `a_key_launch_builds_no_key_provider` | 4d | A launch with an OpenAI key and no plan access has `openai_key` `None`: nothing holds a second copy of the key |
| `a_key_launch_reads_no_journal_and_writes_no_note` | 4g | A chat with no plan hooks writes no note about an earlier key choice, even when the journal holds one, and its budget stop prints today's one line |

The existing pins stay green with no assertion changed (some gain a field in a literal): `api_key_request_bytes_are_unchanged` (`fusor-provider/tests/openai_key_pin.rs`), `request_bytes_are_unchanged_for_each_provider` (`tests/cache.rs`), `golden_price_dates_in_stats_and_print_json` (`stats.rs:1063`) and `cost_and_stats_text_name_each_provider_model` (`tui_cmd.rs`).

## Merge order with the model picker's track

A separate track (`docs/plans/2026-12-16-fusion-picker-step-2.md`, parts 2a to 2e) changes the session loop, the chat's commands and the model picker at the same time. This step never edits `fusor-tui/src/models.rs`.

**Where that track stands, at `80c2750`.**

| Part | State | What it means here |
|---|---|---|
| 2a | Merged | Nothing |
| 2b | Merged. It is in this plan's base | Every line named in this plan was read with it in place. `session.rs` gained `at_turn_start`, the `spoke` flag and two lines in `switch_before_request` (line 848 on). `commands.rs` gained `change_time`. `app.rs` and `status.rs` gained two lines each |
| 2c | In review, about to merge. Treat it as merged before 4a starts | It adds `ModelRequest.origins`, so **every `ModelRequest` literal gains a field**, the ones in this step's new tests too. It adds `Session.origins` and a line beside each push to the history. After it merges, the lines of `session.rs` named in this plan sit lower: by two from line 490, by three from line 708, by five from line 1111, by six from line 1340, by nine from line 1567, by fifteen from line 1690 and by sixteen from line 2150. `provider.rs` moves by five from line 26, `rebuild.rs` by one from its imports and by up to ten further down, and `chatgpt/source.rs` by one from line 1037 |
| 2d | Not started | It adds `SwitchRequest.provider`, `Undo.provider`, a `switch_model` that swaps the client, and launch's `scanned_provider` and `LeadProviders` |
| 2e | Not started | It moves the builder into `Controls.providers` and calls it from `change_model` and `request_change` |

**File by file.**

| File | What this step touches | What that track touches | Rule |
|---|---|---|---|
| `fusor-agent/src/session.rs` | 4a: five mechanical lines (`billing: None` in the four log literals, `Some(..)` in `request_meta`). 4e: one field and one handle; `set_provider`, `apply_pending_key`, the undo of a trial at another destination and the turn interrupt in `pause`; the four places a cost is charged (lines 1158 to 1162, 1263, 1328 to 1329, 1594 to 1596, 1614 to 1615); `request_meta` (2171 to 2180); one new arm before line 1323 and `plan_stop`; one arm in the overflow branch (after line 1314); in `compact`, the two classes (1589 to 1611, 1645 to 1651) and `Compacted` (2298); one pattern in `switch_before_request` (line 880); a few lines after line 1092 | 2c: the two request literals (1111 to 1120, 1564 to 1573), a line beside each push to the history, `replace_history`'s call. 2d: `SwitchRequest`, `Undo` (389 to 396), `switch_model` (line 919), and the guard of the undo's arm (1285 to 1288) | Keep the picker's refusal check. For either plan cause at another destination the undo needs no HTTP status |
| The access switch and 2d's clients | `Session::set_provider` holds the only assignment of `self.provider` | `switch_model` gives `switch_provider` a change's client or the client an `Undo` kept | **A requirement, whichever merges second.** `switch_provider` goes through `set_provider`, so a client given with a change, or given back by an undo, is replaced by the key client when the person has chosen the key and the ids match. 4g's guard test fails on any other assignment. If 4e merges first, 2d's builder is told this and adds the test named in Task 4e.3 |
| The chat's lead-provider builder | 4g: `Controls::lead_provider`, the one caller of the builder, which returns the key provider for OpenAI after the choice | 2d: `LeadProviders` and `TuiLaunch.providers`. 2e: `Controls.providers`, and two calls of the builder | **4g merges after 2e.** It routes 2e's two calls through `lead_provider`. This is the one place this step waits for that track |
| `fusor-agent/src/rebuild.rs` | 4a: the two arms of `billed_attempts` (46 to 57); line 94; one new function | 2c: `Replay.origins`, `Turn.origins`, `replace_history` | Different hunks |
| `fusor-tui/src/commands.rs` | 4f: two fields of `Controls` (25 to 45); one arm in `run` (132 to 166); one line at the end of `status` (before 441); one line where the picker opens (205) and one where the warning opens (248). 4g: `Controls::lead_provider` | 2e: `Controls.providers`, `change_model`, `request_change` (261 on), the help text | Adjacent lines in the struct: keep both. This step adds nothing to `cost` or `model`. In `change_model` and `request_change` 4g changes only the call of the builder |
| `fusor-tui/src/app.rs` | 4f: the prompt, its keys, `leave_front`, the lead's pause and the hint. 4g checks the key offer and guards an approval that takes the row's place | 2d and 2e: the notes at 822 to 866 | Different hunks |
| `fusor-tui/src/status.rs` | 4b: `spend` (76 to 80) | Nothing still to come | None |
| `fusor-tui/src/lib.rs` | 4f and 4g: two fields of `TuiLaunch` (84 to 118); the pattern at 547 to 565; the `Controls` literal at 688 to 703; four lines in `poll_tasks_with` (755 to 768); the line a chat's end prints (375). 4g: the resize arm in `on_event`, `draw` and `draw_inner` | 2d: `TuiLaunch.providers`. 2e: `Chat::start` | Adjacent lines: keep both |
| `fusor-code/src/launch.rs` | 4b: two lines in `reopen` (879). 4d: one field of `Launch` (137 to 178), its line in the literal (814 to 844), and `key_provider` | 2d: `scanned_provider`, the closure, `Launch.providers` | If 2d has merged, `key_provider` builds its client with 2d's `scanned_provider` and adds no second builder |
| `fusor-code/src/headless.rs`, `tui_cmd.rs` | One line in `drive`'s pattern (928 to 951); the `TuiLaunch` literal (238 to 269) | 2d: one line in each | Keep both |
| The two `TuiLaunch` literals in tests | `plan_hooks: None`, `key_before: false` | `providers` | Keep both |

**Order of merging.**

- **4a to 4d** touch none of the contested statements and can merge at any time: 4a's five lines in `session.rs` are inside log literals that track does not edit, and 4d's lines in `launch.rs` sit after the loop 2d edits.
- **4e** merges after 2c. If 2d is open when 4e is ready, 4e goes after 2d; if 2d has not started, 4e does not wait, and the requirement above is 2d's.
- **4f** should merge after 2e. If 2e is slower, 4f does not wait: the rules above say what the second one does.
- **4g** merges after 2e. Without 2e there is no builder in the chat to replace, and the guard could not pin it.

**Each part's reviewer checks are worded against "this part's base":** the commit of `main` the part's branch was cut from. No check names a fixed commit.

## Decisions the spec leaves open

- **D1. The access is a method of the `Provider` trait with a default of `Metered`.** Reason: "from the provider that served it" is then literal, and a provider written later is metered unless it says otherwise.
- **D2. The mark is an optional field that a metered record omits.** Reason: a key session's log keeps its bytes, and an old log reads as metered.
- **D3. A marked record still writes `cost_usd: 0`.** Reason: the spec says so, and the field is not optional in the record. Readers never use that zero.
- **D4. The meter keeps a flag, not a count of plan turns.** Reason: a resume can set it from the logs with no risk of counting twice, and the count is shown from the log, where it is exact.
- **D5. Token sums in subtotals and totals leave plan rows out.** Reason: correction 8.
- **D6. The words `metered` and the plan clause appear only when there is a plan record.** Reason: a key session's output must not change by a byte.
- **D7. A rebuilt plan request carries `max_tokens: 0`.** Reason: correction 9.
- **D8. A session's start record keeps its tier.** `SessionMeta.cache_tier` (`event.rs:151`) is not changed for a plan lead. Reason: the mark and the `auto` tier are per request; a session can change access.
- **D9. Each cause closes delegation on its own, and is opened on its own.** A stop closes delegation for its cause. `try again` at the limit prompt opens the limit only: a sign-in that ended still closes it. The key choice opens both. The refusal names the cause that closed first and is still closed. Reason: with one cause kept for both, buying usage would have opened delegation while the sign-in was still gone. The list of stops keeps each task's own cause, so the report and the unattended line give each cause its own tasks and remedy.
- **D10. The supervisor journals a task's stop; the chat journals a lead's stop and every answer.** Reason: each is written by the code that knows it, and a `-p` lead's stop is already in its own log as the run's end.
- **D11. A failed journal write refuses the move to the key.** Reason: the only change of who pays must leave a record. A mode change already follows this rule (`approvals.rs:513` to `529`).
- **D12. A lead paused on the plan leaves the chat ready, not busy.** A message the person sends goes to the lead and the request is tried again, on the plan. A message queued before the stop does the same with no further action. Reason: the person may have fixed it in another terminal, and step 4 has no `sign in`. Esc then interrupts nothing.
- **D13. A quit while the lead is paused on the plan ends the session as paused, exit 4.** Reason: its turn did not finish; this is what a pause class does today.
- **D14. The row is short; the full wording is a transcript note.** This holds for both prompts and for the second confirmation. Reason: the live region is ten rows (`render.rs:19`) and drops what does not fit from its top, and the prompt can stay up for a long time. The confirmation's row fits one line at 40 columns and holds the word `metered`. Being short does not keep it on the screen; D30 does.
- **D15. A stray key in front goes to the draft and takes the row out of front.** Reason: this is the held landing's rule, and it makes a typed word harmless.
- **D16. Only Esc during confirmation and Enter on the unmarked confirmation decline without a quiet second.** Even `n` needs the pause. It can be part of a word the person is typing.
- **D17. After the key was chosen, a late plan stop raises no prompt.** Reason: new delegation already runs on the key; there is nothing left to answer. This is safe only because no OpenAI request of the lead can go to the plan after the choice, and a go-ahead cannot be lost (central design, 3 and 5).
- **D18. In `-p`, the one line replaces only the pauses it covers under plan access.** See correction 12.
- **D19. A transient error that runs out of retries still fails the turn.** Reason: correction 10.
- **D20. No changelog entry.** Reason: the spec puts the changelog in step 5, with the bump.
- **D21. The status line's `metered` word is step 4's; its access words are step 5's.** Reason: correction 18.
- **D22. The key provider is a closure built at launch, and only for a launch on the plan.** `Launch.openai_key` is `Some` only when `Launch.plan` is `Some` and an OpenAI key was found. For every other launch it is `None`: no closure, no second copy of the key. Reason: launch is the one place that has the key, the base URL setting and the scanner together (`launch.rs:528` to `539`); and a person on an API key must see no change, in what the process holds in memory too. Until step 5 sets `Launch.plan`, the field is always `None`.
- **D23. The access switch is kept, not taken once.** The session holds the key client for the rest of its life and passes every client it is given through it. Reason: a slot that is emptied when read loses the answer when the lead is at another provider at that moment, and cannot cover a model change that arrives later with the plan's client.
- **D24. The edit counts stay per model.** A model with a metered entry carries them there; a model with only a plan entry carries them on its plan entry. Reason: the log ties an edit to a model, not to who paid for the turn that made it.
- **D25. A plan stop is not a failed attempt in the plan tally.** Reason: `1 failed attempt` beside a limit the person already knows about counts the stop twice.
- **D26. The words `metered` follow a figure, never `unknown` or `n/a`.** Reason: the word qualifies a number.
- **D27. A go-ahead belongs to one wait and carries its cause.** The inbox registers for the wake-up before it checks for the answer. `try again` releases the lead only for a displayed pause of the row's cause. The key choice always gives a go-ahead. A late answer to a finished wait is dropped. With no pause displayed the next plan wait takes the answer only if the cause matches (Task 4f.3).
- **D28. The lead's stop keeps the lead's own cause, everywhere.** The unattended line, the JSON field and the chat's prompt each hold the lead's cause apart from the tasks' causes. Reason: a task can stop at the limit and the lead can then stop because the sign-in ended; a view with one cause and a flag for the lead would print the limit's remedy for a lead that needs `fusor login`.
- **D29. A plan stop during a summary is reported as a plan stop.** `compact` returns it as itself and does not switch threshold compaction off for it. Only the overflow's caller acts on it; after a threshold summary or a summary for a model change, the request that follows can meet the stop itself unless the person chose the key meanwhile. Reason: the stop says nothing about whether a summary can be made, and a long chat on the plan must wait for the person, not close as failed.
- **D30. Both `y` and Enter need their own row drawn and their own quiet second. Room is reserved for the confirmation.** A confirmation that cannot be drawn is withdrawn with a note. Reason: the answer changes who pays. A person must never be able to give it to a question the screen does not show.

## Decided with this plan, shown to the owner

Fourteen points went to the lead with this plan: six from the planner, eight from the review. Each is ruled here, with its reason.

**The planner's six. The lead took the plan's default for each.**

1. **A paused lead reads `The lead is paused.`** (correction 3), in the chat and on stderr. Reason: "carrying on without the sidekick" is false when the lead itself is paused.
2. **Another account, until step 6's relaunch row:** `ChatGPT is now signed in to another account. Start a new session to use it.` (correction 4). Reason: `fusor login` would sign the wrong account in again.
3. **Plan usage withdrawn:** `Run fusor login --reconsent in another terminal.` (correction 5). Reason: that cause needs consent, not a plain sign-in.
4. **The unattended line's two extra cases** (correction 13): `task t3 paused (since cancelled)`, and `the lead is paused. To continue: …` without `or set sidekick.model`. Reason: the spec's example has no words for them, and its own words would be false there.
5. **`--resume` does not restart a task parked by the end of an unattended run** (correction 19). It is recorded as a correction to section 7. Reason: that is today's rule for `run_ended` and `run_limit`, the lead of the resumed session can cancel the task and delegate again, and a restart nobody asked for would spend plan usage.
6. **`docs/headless.md` is written in 4d** (correction 16), and its plan-access section opens by saying the feature arrives with `fusor login`. Reason: the spec lists the file in step 4; the opening sentence keeps a release cut before step 5 honest.

**The review's eight.**

7. **A message typed while a plan lead is paused sends the request to the plan again** (D12). Accepted. Reason: the person may have fixed the cause in another terminal, and a message is the one way to try without the row.
8. **A dollar budget already used up by metered spend still stops plan turns.** Kept, and the stop now says why: `the dollar budget is used up; plan turns are stopped too` (correction 21). Reason: stopping is the conservative side, the check is not changed, and the person must not be left to think the plan ran out.
9. **An all-plan run reports `total_cost_usd` 0.0, and plan rows go in `plan_models`.** Accepted, on the condition that every place a person reads a total follows the `metered` rule (central design, 1). Reason: the keys keep their meaning for a program, and the words keep a person from reading zero as free.
10. **After the key choice, a resume, `/clear` or `/resume` goes back to the plan.** Accepted, with one chat note at such a launch, built in 4g.4: `This session was moved to your OpenAI API key before; this launch uses your ChatGPT plan again.` Reason: the choice ends with the session, as the spec says, but a change of who pays must not happen in silence in either direction.
11. **No answer restarts a paused task.** Accepted. The note and the lead's event after the key choice say the lead may cancel the task and delegate again. Reason: a restart discards the task's work, which is the lead's call.
12. **The sign-in-ended prompt offers no key choice, even when a key exists.** Accepted, as the spec has it. Reason: the remedy for an ended sign-in is to sign in; the key choice belongs to the limit.
13. **A key-provider closure in every session with an OpenAI key: not accepted.** The closure is built only when the launch holds plan access (D22). Reason: a person on an API key must see no change, including what is held in memory.
14. **A plan stop counted as a failed attempt in the plan tally: fixed** (D25). Reason: the stop is not a failure of the request; counting it misstates how the plan was used.

## What steps 5 and 6 need from this step

**Step 5.**

- Set `Launch.plan`, and with it the hooks: `tui_cmd.rs` builds them only when the field is set (4g). In the same statement, give `key_provider` the source in place of `None` (4d), so the key choice can be offered.
- Bump the schema in the same pull request, before plan access can be selected (7, above).
- Relax `Session::open`'s price check for a plan model (correction 17). Step 4's sums already cope.
- Add `/sidekick` to `COMMANDS`; its routing exists (4f).
- Show the access: the status line's `Using ChatGPT plan` and `API key`, the destinations line, and `Manage usage`. `PlanPrompt::key_chosen()` says whether the person chose the key, and `AccessSwitch::on_plan()` says whether the lead's provider is on the plan now.
- Print the launch line about dollar budgets and the notice of section 7.
- The plan's model check at launch, if step 5 builds it on `Provider::check`: the two stop classes from it are a stop of plan access, not a refused key. Today only `fusor setup` calls `check` (`setup.rs:172`), and it reports any class as the key's failure.
- Whole-program tests of the unattended line and exit codes, under the rig's gate. Step 4 tests them in process.
- Remove the guard test and the dead-code allowance.
- Nothing more is needed for a lead that changes provider in a chat: 4e and 4g already send every OpenAI request of a session to the key once the person chose it.
- The plan's own client for a lead that moves to OpenAI in a chat is launch's, through the picker's builder. Step 5 checks that the builder returns the plan's client when the launch is on the plan.

**Step 6.**

- The row's `sign in`: a new key in the sign-in-ended state of `plan_prompt.rs`, and a new `PlanAnswer`.
- Reopening after a sign-in: `Supervisor::reopen_plan_delegation(SignInEnded, ..)`, unless `PlanPrompt::key_chosen()`. It opens that cause only (D9), and the go-ahead goes only to a lead paused for that cause, as for `try again` (D27).
- The other-account row in place of correction 4's line, and `prompt=consent` in place of correction 5's.
- Withdrawing a stale prompt: `PlanPrompt::withdraw(cause)`.
- `/login` brings a dismissed prompt back: `plan_prompt::bring_back`.
- More hooks on `PlanHooks`.

---

# Part 4a: the mark, the nullable field, the access signal and the readers

**Base:** `main`, at `80c2750` or later; with the picker's 2c in it if that has merged. "This part's base" below is the commit the branch was cut from. **Branch:** one, from `main`. **Estimate:** about 575 changed lines (about 170 of code, about 405 of tests), up to 780. **Needs from the integrator:** whether 2c has merged. If it has, every `ModelRequest` literal a test of this part writes gains `origins: Vec::new()`, and the lines of `session.rs`, `provider.rs` and `rebuild.rs` named below have moved as the merge-order section says.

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
| `crates/fusor-agent/src/session.rs` | Five mechanical lines and no behaviour: `billing: None` in the four log literals (1163 to 1176, 1339 to 1347, 1597 to 1610, 1616 to 1624) and `Some(req.max_tokens)` at line 2176. |
| `crates/fusor-agent/tests/{lead_loop,rebuild,resume}.rs` | The two pins, two tests, and the literals. |
| `crates/fusor-code/src/chatgpt/source.rs`, `chatgpt/fake.rs` | One test; `FakeResponses::models`. |
| Every other literal that builds a `ModelTurn`, a `ProviderError` log event or a `RequestMeta` | `billing: None`, or `Some(n)` for `max_tokens`. The trial build found them in `fusor-code/src/{launch,stats,tui_cmd}.rs`, `fusor-code/tests/stats.rs`, `fusor-eval/tests/runner.rs` and `fusor-tui/src/resume/tests.rs`. The build finds the rest. No assertion in those tests changes. |

No manifest or lock change. Nothing under `fusor-store`, `fusor-supervisor` or `fusor-policy` changes.

## 4a tasks

Each task, in every part: write the tests first and see them fail, then the code, then run the task's command. "Fails first" means the test does not compile or does not pass before the code is written. A pin passes from the start; its task says so.

### Task 4a.1: pin a key session's log before touching anything

**Do this task before any other edit.** The three tests are pins: they pass at this part's base and must pass, with only the mechanical edits named below, at every later point of step 4.

**Tests.**

- `a_metered_record_is_unchanged` (spec), in `fusor-protocol/tests/serde.rs`. Build one `ModelTurn` (model `gpt-6-luna`, a `RequestMeta` with `max_tokens` 4096, a usage with every kind of token, cost `0.0123`) and one `ProviderError` (class `Overloaded`, attempt 2, a model, a usage, a message). `serde_json::to_string` of each equals a string written in the test. Each string read back gives the same value. The strings are captured at this part's base. Task 4a.2 adds `billing: None` and `Some(4096)` to the two literals; the strings do not change.
- `a_key_session_logs_the_same_fields_and_charges_as_before`, in `fusor-agent/tests/lead_loop.rs`, with `session` and `err` (lines 169 and 245). Script: one `Overloaded` error with usage, then a completed turn. After the run, read `log.jsonl` as raw JSON lines.
  - The `model_turn` event's keys, in order, are `type`, `model`, `request`, `message`, `usage`, `cost_usd`, `stop`, `duration_ms`. Its `request` keys, in order, are `effort`, `cache_intent`, `cache_tier`, `max_tokens`, `prefix`, `message_count`. `max_tokens` is the number the request carried.
  - The `provider_error` event's keys, in order, are `type`, `class`, `attempt`, `model`, `usage`, `message`.
  - Neither holds a `billing` key.
  - `cost_usd` is `turn_cost` of the turn's usage. The meter's `spent` and `spend_usd` both equal the two costs added.
  - The key lists are captured at this part's base. They do not depend on the prompt's text.
- `a_key_logs_billed_costs_are_unchanged`, in `fusor-agent/tests/rebuild.rs`, written like the test at its line 17. A hand-built key log: a turn at `0.50`; a failed attempt with usage at a priced model; a failed attempt with usage at a model the price table does not hold; a failed attempt with no usage. `billed_costs` gives three items, in that order: `Some(0.50)`, `Some` of the priced attempt's cost, and `None`. This is the pin for what the session picker and a resume sum from a key log; Task 4a.5 changes `billed_attempts` under it.

**Run:** `cargo test --locked -p fusor-protocol --test serde a_metered_record_is_unchanged`, `cargo test --locked -p fusor-agent --test lead_loop a_key_session_logs`, `cargo test --locked -p fusor-agent --test rebuild a_key_logs_billed_costs`.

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

- `a_resumed_session_prices_no_plan_attempt` (spec), in `tests/rebuild.rs`, written like the test at its line 17. A hand-built log, whose marked records carry dollars on purpose (central design, 8):
  - a metered turn at `0.50`;
  - a marked turn with `cost_usd` `9.99`;
  - a marked failed attempt with usage, at a model that has a price row;
  - a marked failed attempt with usage, at a model the price table does not hold;
  - a metered failed attempt with usage.

  `billed_costs` gives exactly two items, both `Some`, and their sum is the two metered costs. With the marks removed, the same log gives five items, one of them `None`, and the others sum to `9.99` and the priced attempt's cost more. `has_plan_records` is true for the first log and false for a log with no mark.
- `a_resumed_session_starts_with_metered_spend_only`, in `tests/resume.rs`, with its `deps` and `events` helpers: a session whose log holds the records above is resumed; `spend_usd` equals the metered sum, so the `9.99` and the priced marked attempt are not in it; the resume does not fail for the model with no price row. **It fails first:** before this task's change the resumed spend is higher by both. A test whose marked turn cost zero and whose marked attempt had no price row would pass before the change, because a resume already drops an attempt it cannot price (`rebuild.rs:147`).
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

## 4a: found while building it

Facts the later parts rely on:

- **`FakeProvider::on_plan` exists only in a debug or test build.** It, the field behind it and `FakeProvider::access` are gated by `cfg(any(test, debug_assertions))`, because an integration test links a debug build of the library without `cfg(test)`. A release-mode test run (`cargo test --release`) of a crate whose tests call `on_plan` does not compile. CI runs the tests in debug, so every later part whose tests call it keeps those tests to debug runs.
- **Until 4b merges, the run meter restored at a resume still counts marked records.** 4a changes `billed_attempts` and the session's own resumed spend, but the stats totals, the run meter restored at a resume and the eval sum are changed in 4b, by plan. Nothing can write a mark before 4e, so no figure is wrong today. **Nothing that writes a mark may land before 4b.**
- **For 4c:** its restored-step test (`a_restored_plan_step_keeps_its_mark`) also asserts the restored share's dollars, with a marked record whose cost is not zero. See Task 4c's tests.

## 4a: how the reviewer checks it

1. No manifest, lock, store, policy or supervisor change. On the committed branch, `git diff --stat <this part's base> -- <the paths of the last verification command>` prints nothing.
2. **The pins hold against this part's base.** In a scratch copy at this part's base, add only the three pin tests, without `billing: None` and with a bare `4096`: all pass.
3. `git diff <this part's base> -- crates/fusor-agent/src/session.rs` shows five changed lines: four added `billing: None,` and one `Some(req.max_tokens)`.
4. In `event.rs`, both `billing` fields are last in their variants and carry `default` and `skip_serializing_if`. Remove `skip_serializing_if` for a moment: `a_metered_record_is_unchanged` fails. Restore it.
5. `Provider::access` has a default of `Metered`. `git grep -n "Access::Plan" crates` shows it in `provider.rs`, in `openai/mod.rs` once, in `fake.rs` once, and in tests.
6. Make the wrapper's `access` return `Metered` for a moment: two tests fail. Restore it.
7. In `billed_attempts`, the marked check comes before the price lookup. Move it after for a moment: `a_resumed_session_prices_no_plan_attempt` fails on the model with no row. Restore it. Remove the check from the `ModelTurn` arm only: the same test fails on the `9.99`. Restore it.
8. `nothing_at_launch_builds_plan_access_yet` passes unedited. `fusor --help` prints what it printed at this part's base.
9. Nothing under "4a: out of scope" appears in the diff.

---

# Part 4b: sums and displays

**Base:** `main` after 4a merges. **Estimate:** about 800 changed lines (about 300 of code, about 500 of tests), up to 1,070. **Needs from the integrator:** nothing.

## 4b files

| File | Change |
|---|---|
| `crates/fusor-code/src/stats.rs` | `PlanTally`; `Summary.plan_usage`; `from_log`, `absorb`, `wasted`; the table and the JSON. Tests. |
| `crates/fusor-code/src/output.rs` | `cost_line`; `fusor.plan_usage` in `result_json`. Tests. |
| `crates/fusor-code/src/launch.rs` | Two lines in `reopen` (after line 879). One test. |
| `crates/fusor-code/src/headless.rs` | `summarize` (1159 to 1167) passes the meter's flag to `Summary::unread`. Its test (line 1352) gains the argument and one case. |
| `crates/fusor-tui/src/status.rs` | `spend` says `metered` when the meter has the flag. |
| `crates/fusor-tui/src/resume.rs` | The picker's spend says `metered` for a log with a marked record (383, 516 to 518). |
| `crates/fusor-tui/src/commands/tests.rs`, `src/resume/tests.rs` | Tests. |
| `crates/fusor-eval/src/runner.rs`, `tests/runner.rs` | `log_spend` skips marked records (593 to 601). One test. |
| `crates/fusor-code/src/testdata/key_session_*.txt` (new) | The four fixtures of Task 4b.1. |

**Naming.** No field or variable is named `plan` ("The central design", part 8). The summary's fields are `plan_usage` and `plan_unread`.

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
- `Summary.plan_usage: BTreeMap<String, PlanTally>`, keyed as `models` is. `Summary.plan_unread: bool`: the log could not be read and the run's meter had the plan flag. `pub fn has_plan(&self) -> bool` (the map is not empty, or `plan_unread`) and `pub fn plan_turns(&self) -> u32`.
- `from_log`, the `ModelTurn` arm (220 to 269), for a marked turn:
  - the compaction bookkeeping still runs (`compacting.take()`), but `compaction_usd` is not touched;
  - `s.turns` still rises;
  - the tally for the model gains one turn and the usage; `s.add` is not called, so `models`, `total` and `known_usd` do not move;
  - the tier is taken as logged, without `logged_tier`, so `auto` is not an unexpected tier;
  - `caller` is set and the miss analysis runs, as for any turn.
- `from_log`, the `ProviderError` arm (270 to 287), for a marked attempt: `compacting.take()` as today; then, when there is usage, the tally gains its tokens; and the tally gains one failed attempt unless the class is `SignInEnded` or `PlanLimit` (D25): the stop is not a failure. The tally's entry is made either way, so a session whose only plan record is a stop still has a plan record. No price lookup. No `cost_issue`.
- `absorb`: a sidekick's `plan_usage` is added to the lead's, model by model.
- `wasted`, the lead's loop (617 to 645): a marked record is skipped. The sidekick part needs no change: it sums each session's `total.cost_usd`, which already leaves marks out.
- `unread` (395 to 404) takes a second argument, `on_plan: bool`, and sets `plan_unread` from it. `summarize` (`headless.rs:1159`) passes the run meter's `has_plan()`. With `false` the summary is today's, field for field.
- `models_json` (450 to 466) is unchanged. A new `plan_json` gives each plan entry its tally, and adds `edit_calls` and `edit_failures` only when `models` has no entry for that model (D24).

**Tests,** in `stats.rs`'s tests, on hand-written stores:

- `a_plan_turn_or_failed_plan_attempt_adds_nothing_to_any_dollar_sum` (spec). Every session is at `openai:gpt-6-luna`, which has a price row. **Every marked turn in this test carries `cost_usd` `9.99`** (central design, 8), so a reader that ignores a mark adds dollars and fails. The lead has one marked turn, one marked failed attempt with usage (class `Overloaded`), and then one metered turn at `0.25`, as a session moved to the key has. One sidekick session has one marked turn. A second has one metered turn at `0.10`, and the journal says its task ended cancelled. The journal also holds a takeover the lead abandoned, around the lead's marked turn. Then: `total.cost_usd` is `0.35`; `known_usd` is `0.35`; `sidekick_usd` is `0.10`; `models["openai:gpt-6-luna"]` has cost `0.35` and the two metered turns' tokens only; `wasted_usd` is `0.10`, so the takeover's marked turn added nothing; `turns` is 4; `plan_usage["openai:gpt-6-luna"]` has 2 turns, 1 failed attempt and the three marked records' tokens. A second log whose marked turn, at `9.99`, is a compaction's summary, with a marked failed summary attempt with usage before it: `compaction_usd` is zero and `compactions` is 1.
- `a_plan_stop_is_not_a_failed_attempt` (D25): a log with one marked attempt of class `PlanLimit`, one of class `SignInEnded` and one of class `Overloaded`: the tally's `failed` is 1. A log whose only record is a marked `PlanLimit` attempt: `has_plan()` is true, `failed` is 0, `turns` is 0.
- `an_unread_log_keeps_the_plan_flag`: `Summary::unread(0.42, true)` has `has_plan()` true and an empty `plan_usage`; `Summary::unread(0.42, false)` equals what `unread(0.42)` gave at this part's base.
- `a_plan_only_models_edits_are_on_its_plan_entry` (D24): a model with only marked turns and two edit calls, one failed: `plan_json` gives it `edit_calls` 2 and `edit_failures` 1, and `models_json` has no entry for it. A model used both ways: its edit counts are on its `models_json` entry, as today, and its plan entry has neither key.
- `a_plan_model_without_a_price_row_leaves_the_total_a_number` (spec): the marked turn and the marked failed attempt are at `openai:no-such-model`. `total.cost_usd` is `Some`, `cost_issue` is `None`, `wasted_usd` is not made unknown by it. The same log without the marks gives `None` and a `cost_issue`, which shows the test bites.
- `a_model_used_both_ways_is_tallied_twice`: one model with a metered turn and a marked turn has an entry in `models` with the metered usage only and an entry in `plan_usage` with the marked usage only.
- `a_marked_turn_is_not_an_unexpected_tier`: a marked turn at `openai:gpt-6-luna` with tier `auto` leaves `unexpected_tiers` empty; an unmarked one with the same tier does not.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- stats::`.

### Task 4b.3: the displays

**Files:** `stats.rs` (`stats_text` 795 to 955, `stats_json` 763 to 793), `output.rs` (`result_json` 283 to 365, `cost_line` 369 to 391).

**Change.** As the display table in "The central design", part 1, and:

- `stats_text`: the model column's width and the write-tier columns also take the plan rows into account (`model_width`, 803 to 808; `columns`, 810 to 817). With no plan row both are computed from what they are computed from today.
- The plan line under `Prices …` uses `1 turn` and `1 failed attempt` in the singular, and leaves out the failed part when it is zero.
- **The three spend lines** (`Sidekick spend`, line 924; `Wasted spend`, line 936; `Compactions … cost`, line 948): when `has_plan()`, a figure is followed by ` metered`. `unknown` and `n/a (no delegation)` are not (D26). Without a plan record each line is today's.
- `stats_json` and `result_json` add their plan key only when `has_plan()`. For an unread log with the flag, `fusor.plan_usage` is `null`: unknown, as the other counts of an unread log are.
- `cost_line`: `metered` follows the total, and the plan clause follows the roles, only when `has_plan()`. The clause has three forms, as the display table gives them: the count of turns; `ChatGPT plan attempts are not in this figure` when there is a plan record and no completed plan turn; and, for an unread log with the flag, `ChatGPT plan turns are not in this figure`. An unread log without the flag prints what it prints today.

**Test,** in `stats.rs`'s tests:

- `no_output_shows_a_dollar_figure_for_a_plan_model` (spec). The store of the first test of Task 4b.2, in which one model is used both ways. Then:
  - `stats_text`: two rows start `openai:gpt-6-luna`. One is the metered row, with cost `0.35`. The other ends with `plan`, holds the marked tokens, and has no digit in its cost column. The `subtotal openai` and `total` rows have cost `0.35` and the metered tokens only. The plan row comes after the subtotal and before `total`. The plan line is present and says `2 turns, 1 failed attempt`.
  - `stats_json`: `plan_models["openai:gpt-6-luna"]` has `"billing": "plan"`, `turns`, `failed_attempts` and the token keys, and no key that ends in `usd`; `models["openai:gpt-6-luna"].cost_usd` is `"0.35"`.
  - `cost_line` is exactly `fusor: cost $0.35 metered: lead openai:gpt-6-luna $0.25, sidekick openai:gpt-6-luna $0.10 · 2 turns on your ChatGPT plan (no dollar figure); prices as of 2099-01-01`.
  - `result_json`: `total_cost_usd` is `0.35`; `usage.input_tokens` is the metered input only; `fusor.cost_by_model` is `{"openai:gpt-6-luna": "0.35"}`; `fusor.plan_usage` holds the tally and no key that ends in `usd`; `num_turns` is 4.
  - In none of the four texts does the word `free` or `included` appear.
  - A session with only marked records prints `fusor: cost $0 metered · 1 turn on your ChatGPT plan (no dollar figure); prices as of 2099-01-01`.
  - **No zero stands alone.** A second store: a key lead that delegated; its only sidekick session has marked turns only; one task ended cancelled; the lead's one compaction was summarised by a marked turn. `stats_text` holds exactly these three lines: `Sidekick spend: 0 metered`, `Wasted spend: 0 metered` and `Compactions: 1, 0 failed, cost 0 USD metered`. Its plan line ends `in no subtotal, not in the total, and in no spend line below.` The same store with the marks removed prints the three lines without `metered`, and with figures that are not zero.
  - A store whose only plan record is a failed plan attempt: `cost_line` is `fusor: cost $0 metered · ChatGPT plan attempts are not in this figure; prices as of 2099-01-01`.
  - An unread log: `cost_line` of `Summary::unread(0.42, true)` is `fusor: cost $0.42 metered · ChatGPT plan turns are not in this figure; prices as of 2099-01-01`, and `result_json` has `fusor.plan_usage` `null`. Of `Summary::unread(0.42, false)` it is today's line, with no `metered`.
  - Over every text of this test: each line that holds a `$` or `USD` figure and is not a row of the table holds the word `metered`.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- stats:: output::`. `a_key_session_prints_what_it_printed_before` and `golden_price_dates_in_stats_and_print_json` pass unedited.

### Task 4b.4: the spend text, the picker, the eval sum and the resume

**Files:** `status.rs`, `fusor-tui/src/resume.rs`, `fusor-eval/src/runner.rs`, `launch.rs`.

**Change.**

- `Status::spend` (`status.rs:77`): `usd(spent)`, then ` metered` when the meter's `has_plan()` is true. With no meter, or no flag, the text is today's. `/cost` and `/status` print this text already (`commands.rs:388`, `425`), and the status line too (`status.rs:52`); none of them is edited.
- `choices` (`fusor-tui/src/resume.rs:383`): `Choice` gains `metered: bool`, set from `fusor_agent::has_plan_records` of the lead's log, or of the log of any session in the loaded list whose `parent` names this lead. The figure stays the lead's own spend. The line (516 to 518) adds ` metered` after the figure when it is set.
- `log_spend` (`runner.rs:593` to `601`): both arms skip a marked record.
- `reopen` (`launch.rs:849` to `881`): after `meter.charge(summary.known_usd)`, call `meter.mark_plan()` when `summary.has_plan()`.

**Tests.**

- `the_spend_text_says_metered_once_a_plan_turn_was_seen`, in `commands/tests.rs`: a meter charged `0.42` and marked gives `$0.42 metered`; `/cost`'s first line and `/status`'s spend line hold it; the status line holds it. A marked meter with no spend gives `$0.00 metered`, never `$0.00` alone.
- `the_picker_marks_a_session_with_plan_turns`, in `resume/tests.rs`: a log with a metered turn at `0.25` and a marked turn at `9.99` gives a line with `$0.25 metered`. A lead log with no marked record and one sidekick log with a marked turn gives the same line; with a key sidekick the line is `$0.25`, as today.
- `the_eval_sum_leaves_marked_records_out`, in `fusor-eval/tests/runner.rs`, beside the existing tests of `logged_spend`: a marked turn at `9.99`, a marked failed attempt with usage at a priced model, and a marked failed attempt at a model with no price row leave the sum a number, equal to the metered records' sum.
- `a_resumed_plan_session_sets_the_meters_flag`, in `launch.rs`'s tests, modelled on `resumed_session_counts_earlier_spend_against_the_budget` (line 1424): after a resume of a session whose log has a metered turn and a marked turn at `9.99`, `launch.meter.has_plan()` is true and `spent` is the metered sum. A second session whose only plan record is a marked failed attempt: the flag is set too. The builder cannot run this one: it needs `git`.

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

**Left to the integrator:** the commit hook; `cargo test --locked -p fusor-code` in full, which runs `a_resumed_plan_session_sets_the_meters_flag`, the test of `summarize` in `headless.rs` and the `fusor stats` tests that start the binary (`crates/fusor-code/tests/stats.rs`); the full suites of `fusor-tui` and `fusor-eval`.

## 4b: out of scope

- Everything in "Out of scope for all of step 4".
- The status line's `Using ChatGPT plan` and `API key`, the destinations line and `Manage usage` (step 5).
- The blended rate, and any estimate in the model picker.
- A count of plan turns anywhere but in the summary read from the log.
- The task panel's row and `Delegate status` (4c). The unattended line and `fusor.plan_access` (4d).

## 4b: how the reviewer checks it

1. Nothing outside the files of this part changed; the last verification command prints nothing on the committed branch against this part's base.
2. **The pin holds against the base.** Check out this part's base, add only `a_key_session_prints_what_it_printed_before` and its four fixtures: it passes.
3. In `from_log`, a marked record never reaches `s.add`, `prices.lookup_ref` or `compaction_usd`. Let a marked failed attempt fall through to the price lookup for a moment: `a_plan_model_without_a_price_row_leaves_the_total_a_number` fails. Restore it. Let a marked turn reach `s.add` for a moment: the first test of Task 4b.2 fails by `9.99`. Restore it. Do the same in `wasted` and for `compaction_usd`: the same test fails each time.
4. Read the four texts of `no_output_shows_a_dollar_figure_for_a_plan_model` by eye against the display table.
5. `git grep -n "has_plan()" crates/fusor-code/src crates/fusor-tui/src` shows every place a plan word is printed sitting behind that check.
6. `Status::spend` is the only edit in `status.rs`. `commands.rs` is not in the diff.
7. `git grep -n "[^_a-z]plan\b" -- crates/fusor-code/src ':!crates/fusor-code/src/chatgpt'` shows no new field or variable named `plan`. `nothing_at_launch_builds_plan_access_yet` passes unedited.
8. Every figure of the three spend lines and of the cost line is followed by `metered` when `has_plan()`, a zero too. Take ` metered` off `Wasted spend` for a moment: `no_output_shows_a_dollar_figure_for_a_plan_model` fails. Restore it.
9. `Summary::unread` with `false` builds what it built at this part's base.
10. Nothing under "4b: out of scope" appears in the diff.

---

# Part 4c: the supervisor

**Base:** `main` after 4b merges. **Estimate:** about 1,030 changed lines (about 315 of code, about 715 of tests), up to the 1,300 stop. If it passes 1,300 the builder stops and reports; the cut would be between Tasks 4c.3 and 4c.4. **Needs from the integrator:** every test of `tests/plan_access.rs`, which needs `git`.

## 4c files

| File | Change |
|---|---|
| `crates/fusor-protocol/src/journal.rs` | `PlanCause`, `PlanAnswer`; the two entries, after `ModeChanged` (491 to 493). |
| `crates/fusor-protocol/tests/serde.rs` | One test, and one arm in its exhaustive match on `JournalEntry`. A trial build found no other exhaustive match on the entries. |
| `crates/fusor-supervisor/src/plan_access.rs` (new) | `PlanState`; `PlanStops`; `PlanStopReport`; the supervisor's methods, `plan_refusal` among them; unit tests. |
| `crates/fusor-supervisor/src/lib.rs` | Declare the module; re-export `PlanStops` and `PlanStopReport`. |
| `crates/fusor-supervisor/src/supervisor.rs` | `providers` behind a mutex (288, 597 to 605, 1937 to 1940). `State.plan_access` (220 to 257). The stop in `after_run` (2018 to 2035). The refusal: first in `claim_locked` (1317), and early in `delegate_start` (after 1235, and again before 1262). `TaskRow.on_plan` (260 to 274, 3237 to 3254). `"on_plan"` in `status` (3207 to 3233). |
| `crates/fusor-supervisor/src/review.rs` | The refusal, early, in `replace` (before line 407, and under the lock before line 420) and in `restart` (before line 488, and in the closure before line 503). |
| `crates/fusor-supervisor/src/task.rs` | `Task.on_plan: bool`. |
| `crates/fusor-supervisor/src/end_run.rs` | `RunReport.plan_access` and `RunReport.plan_paused` (68 to 90); `run_report` fills them (720 to 734). |
| `crates/fusor-supervisor/src/resume.rs` | The fold sets a share's plan flag from its sessions' logs (428 to 433). |
| `crates/fusor-supervisor/tests/plan_access.rs` (new), `tests/common/mod.rs` | The tests; the test router can report plan access. |
| `crates/fusor-tui/src/panel.rs`, `src/panel/tests.rs` | The row's spend text (138 to 146). One test. The `TaskRow` literals in `panel/tests.rs`, `quit/tests.rs`, `models/tests.rs` and `render.rs` gain the field. |

`tools.rs`, `machine.rs` and `fusor-agent` do not change. In `review.rs` only the four calls of the refusal are added.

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
    /// The causes that keep plan delegation closed, in the order they closed it. Empty
    /// while it is open. Each cause is opened on its own.
    closed: Vec<PlanCause>,
    /// Every task that paused with a plan cause, in order, each with its own cause.
    /// Never shortened.
    stops: Vec<(TaskId, PlanCause)>,
    /// Raised at every stop, so the chat sees each once.
    seq: u64,
    /// The person moved OpenAI to the key for the rest of the session.
    on_key: bool,
}
```

- `stop(&mut self, task, cause) -> bool`: adds to `stops`, raises `seq`, and adds `cause` to `closed` when it is not there and `on_key` is false. Returns whether delegation is closed after it.
- `refuses(&self, sidekick: Access) -> Option<PlanCause>`: the first cause in `closed`, when there is one and the sidekick's provider is on the plan.
- `reopen(&mut self, cause) -> bool`: takes `cause` out of `closed`, and no other. Says whether delegation is open now and was closed before the call. `key_chosen(&mut self) -> bool`: empties `closed` and sets `on_key`, and says whether it was closed.
- `report(&self) -> Option<PlanStopReport>`: `None` with no stop; else `PlanStopReport { cause, tasks: Vec<(TaskId, PlanCause)> }`: the cause of the first stop, and every task in order, each once, with its own cause. The unattended line needs each task's cause to give each cause its own remedy (correction 13).
- `view(&self) -> PlanStops`: `seq`, `closed` (the list), `stops`, `on_key`, for the chat.

**Tests,** in `plan_access.rs`:

- `each_cause_closes_delegation_and_the_refusal_names_the_first`: two stops with different causes: `refuses(Plan)` is the first cause; `report()` names the first cause and both tasks, each with its own cause; `seq` is 2. A second stop of a cause already closed adds nothing to `closed`.
- `a_metered_sidekick_is_never_refused`: closed, `refuses(Metered)` is `None`.
- `a_reopen_opens_and_keeps_the_list`: one stop at the limit; after `reopen(PlanLimit)`, which returns true, `refuses(Plan)` is `None` and `report()` still names the task. A second `reopen(PlanLimit)` returns false. A new stop closes again and raises `seq`.
- `a_reopen_of_one_cause_leaves_the_other_closed` (D9): a stop for `SignInEnded`, then one for `PlanLimit`. `reopen(PlanLimit)` returns false and `refuses(Plan)` is still `SignInEnded`. Then `reopen(SignInEnded)` returns true and `refuses(Plan)` is `None`. With the stops in the other order: after `reopen(PlanLimit)`, `refuses(Plan)` is `SignInEnded`, not `None`. **It fails first** against a state that keeps one cause: there the first `reopen` opens delegation.
- `after_the_key_a_stop_is_listed_and_closes_nothing`: after `key_chosen`, a stop is in `report()` and `refuses(Plan)` is `None`.

**Run:** `cargo test --locked -p fusor-supervisor --lib plan_access::`.

### Task 4c.3: the supervisor's methods and the two call sites

**Files:** `plan_access.rs`, `supervisor.rs`, `task.rs`.

**Builds on:** `append` (`supervisor.rs:984`), `queue` (1062), `after_run` (1990 to 2060), `delegate_start` (1227 to 1268), `claim_locked` (1317 to 1341), `class_name` (384 to 391); `replace` (`review.rs:398` to 450) and `restart` (`review.rs:482` to 530).

**Change.**

- `Supervisor.providers` becomes `Mutex<Providers>`. `open` builds it as today (597 to 605). The one reader (1937 to 1940) locks it, takes the entry and releases the lock before anything is awaited. **Lock order:** the map's lock may be taken while the state lock is held, never the other way round, and it is never held across an await.
- Where a sidekick session takes its provider (1937 to 1940), `Task.on_plan` is set from that provider's `access()`.
- `after_run`, in the `ProviderPause` branch, when `PlanCause::of(class)` is a cause **and the task was on the plan** (`Task.on_plan`): under the state lock, `plan_access.stop(id, cause)`, then `append` of `PlanAccessStopped { cause, tasks: vec![id] }`. When the stop left delegation closed, the event text gains the sentence of the central design, part 3, before its closing tag. For every other class, and for a metered task whatever its class, nothing is recorded and the text is today's, character for character (`a_metered_sidekick_failing_with_the_plan_limit_class_records_nothing`).
- **The refusal, at the point every new task passes.** One function on `Supervisor`, `plan_refusal(&self, st: &State) -> Result<(), String>`: it reads the access of the sidekicks' provider from the map and returns the refusal text of the central design when `st.plan_access.refuses(..)` is a cause. It is called:
  - **in `claim_locked`, first,** before the claim is journalled (line 1339). Every new task passes here, so none can be claimed while delegation is closed, from any caller.
  - **in `delegate_start`,** after the `stopped` check (1233 to 1235) and before `step_free`, so nothing is admitted or snapshotted; and again under the claim's lock, beside the second `step_free` (line 1253), before the `RouterOverride` entry is written.
  - **in `replace`** (a `TaskReview` rebrief or split), before the briefs are admitted (line 407), and again under the lock before the old task is moved (line 420). The error is `TaskReview rebrief refused: ` or `TaskReview split refused: ` and the refusal text.
  - **in `restart`,** before the brief is admitted (line 488), and again inside the closure before the old task is cancelled (line 503). The error is `TaskReview rebrief refused: ` and the refusal text, as its other refusals read.
  - With the early calls made under the same lock that then claims, the call inside `claim_locked` never fires after a task was moved. It is the last line of defence for a caller written later.
- In `plan_access.rs`, on `Supervisor`:
  - `pub fn plan_stops(&self) -> PlanStops`.
  - `pub fn reopen_plan_delegation(&self, cause: PlanCause, answer: PlanAnswer) -> Result<(), String>`: journals `PlanAccessAnswer { cause, answer }` (step 4 passes `TryAgain`; step 6 passes its own); on a failed write returns the stop's message and changes nothing; else opens that cause, and no other. **Only when delegation is open after it and was closed before** (`reopen(cause)` returned true) it queues one event for the lead: `<fusor_event kind="delegation" status="open">\nthe person acted: new tasks are accepted again\n</fusor_event>`. After a stop of the lead alone nothing was closed, and while the other cause still closes delegation nothing is open: in both cases the lead is told nothing that is not so.
  - `pub fn use_openai_key(&self, cause: PlanCause, provider: Arc<dyn Provider>) -> Result<(), String>`: refuses a provider whose id is not OpenAI or whose access is not `Metered`, and refuses when the sidekicks' model is at OpenAI and has no price row. Then journals `UseKey`; on a failed write returns the message and changes nothing. Then wraps the provider in a `ScanningProvider` with the supervisor's scanner, as `open` does, puts it in the map with `Providers::with` (`fusor-provider/src/providers.rs:44`), calls `key_chosen`, and, only when delegation was closed, queues the event for the lead with one more sentence when a task is paused by a plan cause: `the person acted: new tasks are accepted again, on the person's API key. A paused task stays paused; cancel it and delegate again to redo its work.`
  - `pub fn record_plan_answer(&self, cause, answer) -> Result<(), String>`: journals the entry. For `NotNow`.
  - `pub fn record_lead_plan_stop(&self, cause) -> Result<(), String>`: journals `PlanAccessStopped { cause, tasks: vec![] }`.

**Tests,** in the new `tests/plan_access.rs`, on the harness of `tests/common/mod.rs` (`H`, line 732; `Router`, line 236). The router gains `on_plan()`, after which its `access` answers `Plan`; a second scripted provider with `with_id(ProviderId::OpenAi)` stands for the key. A sidekick "stops" when its script's first item is an error of class `PlanLimit` or `SignInEnded`.

- `a_plan_pause_pauses_the_task_and_the_lead_carries_on` (spec): the task's state is unchanged and its row's `paused` is `PlanLimit`. The lead's next request holds the event text with the added sentence. The lead's script then runs two more tool calls and ends its turn: all three requests reach the lead's provider. The journal holds one `PlanAccessStopped` with the task. `plan_stops()` has `seq` 1 and the cause. The same for `SignInEnded`.
- `delegation_to_a_plan_sidekick_is_refused_after_a_plan_pause_and_the_lead_may_do_the_work` (spec): after the stop, `Delegate start` on another step returns an error that holds `ChatGPT plan limit reached` and `Do the work yourself`; no `TaskClaimed` and no `Snapshot` entry was written for it. `Delegate cancel` of the paused task succeeds. The lead then writes the file itself with `Write`, and the write is in the tree.
- `a_rebrief_a_split_and_a_restart_are_refused_while_delegation_is_closed`. Two steps. The task of step 1 finishes and waits in Lead decision. The task of step 2 stops on `PlanLimit`, which closes delegation. Then:
  - `TaskReview` rebrief of the first task returns an error that starts `TaskReview rebrief refused: ChatGPT plan limit reached`;
  - `TaskReview` split of it returns one that starts `TaskReview split refused: ChatGPT plan limit reached`;
  - after each, the first task is still in Lead decision, the journal holds no new `TaskClaimed`, no `Snapshot` and no state change for it, and the plan router received no further request;
  - the attended restart of a task under a rebuilt policy, driven as `tests/approvals.rs` drives it, is refused the same way and the old task is not cancelled;
  - after `reopen_plan_delegation`, the same rebrief is accepted.
- `after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again` (spec), the supervisor's half: `reopen_plan_delegation(PlanLimit, TryAgain)` journals `TryAgain`; the lead's next request holds the `delegation` event; a new `Delegate start` is accepted; that task stops too; `seq` is 2 and delegation is closed again. The first task is still paused.
- `a_limit_answer_does_not_open_delegation_that_an_ended_sign_in_closed` (D9): two tasks are claimed. The first stops on `SignInEnded`, the second on `PlanLimit`. `reopen_plan_delegation(PlanLimit, TryAgain)` journals the answer and queues no `delegation` event. A `Delegate start` is still refused, and its text starts `ChatGPT sign-in ended`. `plan_stops().closed` holds `SignInEnded` only.
- `a_reopen_of_delegation_that_was_never_closed_tells_the_lead_nothing`: with no task stopped, `reopen_plan_delegation` journals the answer and queues no event: the lead's next request holds no `delegation` event. The same for `use_openai_key`.
- `the_key_choice_ends_with_the_session_and_is_not_replayed_on_resume_or_clear` (spec), the supervisor's half: after `use_openai_key`, the journal holds `UseKey`, and the lead's event holds `A paused task stays paused`. The run is then ended as a quit that parks (`RunEnd::Quit`), and the supervisor is resumed from the same journal with a fresh router on the plan, as `tests/resume.rs` does (line 75): its `plan_stops()` is empty, `on_key` is false, the restarted task's first request goes to the plan router and not to the key provider, and no settings file was written.
- `a_session_running_at_the_answer_keeps_its_marking_and_a_plan_lead_moved_to_the_key_is_priced` (spec), the supervisor's half: one task is held mid-request on the plan router (`before`, `common/mod.rs:286`); `use_openai_key` is called; the held task's later requests still reach the plan router; a task started after the answer sends its requests to the key provider.
- `use_openai_key_refuses_what_is_not_a_metered_openai_provider`: a provider with another id, and one that answers `Plan`, are refused; the journal has no `UseKey`; the map is unchanged.
- `an_unattended_run_asks_nothing_says_it_once_and_exits_7_with_a_paused_task` (spec), the supervisor's half: an unattended harness; a task stops; the lead ends its turn; `end_run(RunEnd::Done)` gives a report whose `paused` holds `(t1, PlanLimit)`, whose `plan_access` is `{PlanLimit, [(t1, PlanLimit)]}`, whose `plan_paused` holds `t1`, and for which `needs_you()` is true. Nothing asked the approver.
- `a_cancelled_paused_task_still_shows_in_plan_access_and_the_exit_is_the_leads` (spec), the supervisor's half: as above, but the lead cancels the task and does the work. The report's `paused` and `parked` are empty, `needs_you()` is false, and `plan_access` still holds the task.
- `a_key_pause_closes_nothing_and_its_event_text_is_unchanged` (pin): a sidekick that fails with `CreditsExhausted`: the lead's event text is exactly today's string (`supervisor.rs:2026` to `2031`); another `Delegate start` is accepted; `plan_access` is `None`; the journal has neither new entry.

**Run:** the builder runs `cargo test --locked -p fusor-supervisor --lib` and `cargo build --locked -p fusor-supervisor --tests`. The tests above are the integrator's.

### Task 4c.4: the report, the rows and the resume

**Files:** `end_run.rs`, `supervisor.rs`, `resume.rs`, `panel.rs`.

**Change.**

- `RunReport.plan_access: Option<PlanStopReport>`, from `plan_access.report()`, and `RunReport.plan_paused: Vec<TaskId>`, the tasks in `paused` whose `Task.on_plan` is true. `needs_you` does not read either. `from_journal` (147 to 164) leaves both empty: a session read from its journal alone has no live stop.
- `TaskRow.on_plan: bool`, true when the step's meter `has_plan()`. `status` adds `"on_plan": true` under the same condition, and no key otherwise. The flag is set by 4e for every plan attempt, failed ones too; until 4e it is set only by the fold below and by tests.
- The fold (`resume.rs:428` to `433`): when a child session's log `has_plan_records`, the task's share is marked with `mark_plan`.
- In `panel.rs` the spend text is `Plan` for a step covered entirely by the plan, `$0.1200 + Plan` for a mix, and just the dollar amount for metered work. A narrow row drops the spend.

**Tests.**

- `a_plan_task_row_shows_plan_not_dollars` in `panel/tests.rs` checks that a row with `on_plan` and no spend holds `Plan` and no `$`. With spend `0.12` it holds `$0.1200 + Plan`. Without `on_plan` it shows only the dollar amount for spend.
- `a_restored_plan_step_keeps_its_mark`, in `tests/plan_access.rs`: after a restart from the journal, the row of a task whose session log has a marked turn has `on_plan`. The integrator's. **Found while building 4a:** the test also asserts the restored share's dollars, and the marked turn in that log carries a cost that is not zero (`9.99`, central design, 8), so a fold that counts the marked record shows in the share.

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
- Any edit of `review.rs` beyond the four calls of the refusal.
- A new task state or machine event. `Event::ProviderPause` is used as it is.
- A change to what a rate limit does (`wait_out_limit`, `supervisor.rs:2064`).
- Reading either journal entry back.

## 4c: notes from 4b's review

Two points 4b's review found in the eval sum (`log_spend`, `fusor-eval/src/runner.rs:584` to `611`). Neither is changed in 4b. Nothing in a release build can write a mark yet, so no figure is wrong today.

- **An eval row for a plan run shows cost 0 with no plan marker.** `log_spend` leaves marked records out, as every sum does, but the row has no word for the plan work it leaves out: a run served wholly by the plan reads as a run that cost nothing. This breaks the rule for every dollar figure a person reads (central design, 1). **Decide before plan access is reachable** (step 5 at the latest): a marker on the row, or a refusal to evaluate on the plan.
- **The eval sum prices a failed attempt that logs no model at the session's start model; `fusor stats` follows later switches.** `log_spend` sets its fallback model only from `SessionStarted`. `Summary::from_log` also follows `SessionResumed` and a lead's `ModelSwitch`. Only a log from before failed attempts logged their model can differ. Not a plan matter; recorded here because the review read the two sums side by side.

## 4c: found in its review

Facts the later parts rely on, from the independent review of 4c and its fix round:

- **The pause branch of `after_run` was restructured, and is equivalent.** It now takes the state lock once and, under it, moves the task, clears `busy` and queues the event. It is not literally "today's statements": the review compared journals, events, status and reports of 218 supervisor tests between the parent and 4c and found nothing attributable to it.
- **The stop is recorded only for a task on the plan.** The gate on `Task.on_plan` is what keeps a metered run unchanged whatever the classifier says. `a_metered_sidekick_failing_with_the_plan_limit_class_records_nothing` pins it: nothing recorded, nothing closed, today's event text.
- **The released 0.2.0 reads the new journal entries as a corrupt journal.** Its reader does not know `plan_access_stopped` or `plan_access_answer` and fails the whole journal on either. So the schema bump must land with step 5 before anything can write them in a release build. Until then nothing in a release build can cause a plan stop, and the answers have no caller.
- **`use_openai_key` is behind the crate's `test-util` feature until 4g.** Neither `fusor-tui` nor `fusor-code` enables that feature in a normal build, so a call from either fails to compile, in debug and in release. `PlanState::key_chosen` and the imports only it uses carry the same gate. 4g removes the gate (see Task 4g.3).
- **`use_openai_key` requires a plan to leave.** It refuses, before it journals, when the map's OpenAI entry already answers `Metered` (`OpenAI requests already use an API key`). An absent entry passes: a plan lead whose sidekicks are elsewhere.
- **`reopen_plan_delegation` refuses `NotNow` and `UseKey`.** Those answers belong to `record_plan_answer` and `use_openai_key`. It returns an error and journals nothing.
- **The journal fixture covers both entries.** `tests/fixtures/journal.jsonl` has one line for each, and the list of names in `journal_fixture_round_trips_every_variant` holds both.

## 4c: how the reviewer checks it

1. The last verification command prints nothing against this part's base.
2. `git grep -n "use_openai_key\|reopen_plan_delegation" -- crates ':!crates/fusor-supervisor'` prints nothing.
3. In `after_run`, the stop is recorded and journalled under one hold of the state lock, and only when `PlanCause::of` gives a cause and the task was on the plan. For any other class, and for a metered task, the branch does what it did before (see "4c: found in its review" for the restructured lock).
4. The refusal is the first statement of `claim_locked`. In `delegate_start` it also comes before `step_free`, `admit_brief` and `snapshot_and_sync`; in `replace` and `restart`, before `admit_brief` and, under the lock, before `move_locked`. `git grep -n "claim_locked(" crates/fusor-supervisor/src` shows three callers and the definition, as at this part's base. Remove the early call from `replace` for a moment: `a_rebrief_a_split_and_a_restart_are_refused_while_delegation_is_closed` fails because the old task was moved. Restore it. `claim_locked` is private to the crate, so no test calls it alone. To see that its own call holds: remove both calls from `delegate_start` for a moment. `Delegate start` is still refused with the same text, and `delegation_to_a_plan_sidekick_is_refused_after_a_plan_pause_and_the_lead_may_do_the_work` fails only on the `Snapshot` entry. Restore them.
5. In `use_openai_key`, the journal write comes before the map is changed. Swap them for a moment and make the store refuse the write (as `tests/supervisor.rs` does for its journal-failure test): the map must be unchanged. Restore it.
6. The provider map's lock is never held across an await, and the state lock is never taken while it is held.
7. `resume.rs` reads neither new entry. `git grep -n "PlanAccess" crates/fusor-supervisor/src/resume.rs` prints nothing.
8. `needs_you` has no new term.
9. Nothing under "4c: out of scope" appears in the diff.

---

# Part 4d: unattended runs

**Base:** `main` after 4c merges. **Estimate:** about 610 changed lines (about 205 of code, 35 of documentation, about 370 of tests), up to 810. **Needs from the integrator:** nothing.

## 4d files

| File | Change |
|---|---|
| `crates/fusor-code/src/output.rs` | `plan_pause_hint`; the key clause; `SignInFix`; `PlanStopView`, `plan_stop` and `run_outcome`; `plan_stop_line`; `budget_note`; `fusor.plan_access`; `paused_task_lines` and `left_json` use them. Tests. |
| `crates/fusor-code/src/headless.rs` | `drive` keeps the lead's cause through a late interrupt. `print_result` prints the plan line and the budget note. Only a plan cause under plan access replaces the lead's generic pause line. `report_notes` takes whether a key exists. |
| `crates/fusor-code/src/stats.rs` | Two `RunInfo` literals in tests gain `plan_stop: None` and `openai_key: false`. |
| `crates/fusor-code/src/launch.rs` | `Launch.openai_key`, and `key_provider`, which builds it only for a launch on the plan. One test. |
| `crates/fusor-code/src/chatgpt/source.rs` | `PlanSource::sign_in_fix`. Two tests. The guard test is not edited. |
| `crates/fusor-code/src/tui_cmd.rs` | `summary` passes whether a key exists (316). |
| `docs/headless.md` | One section. |

**Naming.** Nothing in these files is named `plan` alone.

## 4d tasks

### Task 4d.1: the key provider at launch, and the texts

**Change, `launch.rs`.** The key provider exists only for a launch on the plan (D22). A launch on an API key builds nothing and holds no second copy of the key.

- `pub(crate) type KeyProvider = Arc<dyn Fn() -> Result<Arc<dyn Provider>, String> + Send + Sync>;`
- `Launch.openai_key: Option<KeyProvider>`, with a comment: builds the OpenAI provider on the API key; present only when the launch holds plan access and an OpenAI key was found; called only when the person chooses the key at the plan-limit prompt.
- `pub(crate) fn key_provider(source: Option<&PlanSource>, keys: &ProviderKeys, settings: &MergedSettings, scanner: &Arc<Scanner>) -> Option<KeyProvider>`:
  - `None` when `source` is `None`. This is its first statement, before it looks at the keys;
  - `None` when `keys.get(ProviderId::OpenAi)` is not a key;
  - else a closure that owns the key as a `SecretString`, the `providers.openai.baseUrl` setting and the scanner, and returns `build_provider` (line 944) inside a `ScanningProvider`, with the error as text. If the picker's part 2d has merged, the closure calls its `scanned_provider` instead.
- In `prepare`, the `Launch` literal (line 814 on) gains `openai_key: key_provider(None, &keys, &settings, &scanner),` on the line under `plan: None,`. The first argument is the value the `plan` field is given. Step 5 changes both in one statement. Until then the field is `None` for every launch.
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

- `hint(c, on_plan, key)` gives `pause_hint` for metered access. Under plan access it gives `plan_pause_hint` and adds `, or pass --openai-auth api-key` only for `PlanLimit` with a key.
- `pub enum SignInFix { Login, Reconsent, OtherAccount }`, and its words for the unattended line: `run fusor login`; `run fusor login --reconsent`; `start a new session to use the account ChatGPT is signed in to now`. The enum lives here, not in the sign-in module, so `output.rs` names nothing of that module.
- `paused_task_lines(r, key, print)` and `left_json`'s `fix` take `on_plan` from `r.plan_paused`. For `SignInEnded` under plan access `left_json` takes the remedy from the plan stop when present. In print mode a task gets no line of its own only if `on_plan` is true and `r.plan_access` holds that task with the same plan cause (correction 12). `RunInfo` gains `openai_key: bool`.
- `pub struct PlanStopView { cause, tasks: Vec<(TaskId, PlanCause, bool)>, lead: Option<PlanCause>, completed: bool, sign_in: SignInFix }`, the bool in each task being "still paused", and `pub fn plan_stop(o: &TurnOutcome, lead_on_plan: bool, r: Option<&RunReport>, sign_in: SignInFix) -> Option<PlanStopView>`:
  - the tasks, each with its own cause, come from `r.plan_access`; a task is still paused when `r.paused` names it;
  - **`lead` is the lead's own cause** (D28): `Some` when the lead's original outcome is `Paused` with a plan cause and the lead's provider was on the plan. It is kept whatever the tasks' causes are. A flag would not do: a task can stop at the limit and the lead can then stop because the sign-in ended, and the line must give the lead the sign-in's remedy;
  - `cause`, the first cause, is the first task's when a task stopped, and the lead's otherwise. A lead's stop ends the run, so it is never before a task's;
  - `None` when neither. `completed` says whether the lead completed the run.
- **The line is built cause by cause.** There are at most two causes. A cause has a clause when a task or the lead stopped with it. Each clause names the tasks that stopped with its cause and, when `lead` is that cause, `the lead is paused`. It gives that cause's remedy and no other. `the lead is carrying on without the sidekick` is said only in the first clause and only when `completed` is true. The first clause reads `To continue:` and leaves out `or set sidekick.model` when it holds the lead.
- `pub fn plan_stop_line(v: &PlanStopView, key: bool, id: &SessionId) -> String`, the line of "The central design", part 6. Its forms, each tested:

  | Case | The line, after `fusor: ` |
  |---|---|
  | One cause, tasks only, lead completed | The spec's sentence: `ChatGPT plan limit reached; task t3 is paused and the lead is carrying on without the sidekick. To use the sidekick again: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key, or set sidekick.model; then fusor --resume <session>.` |
  | A task since cancelled | `task t3 paused (since cancelled)` in place of `task t3 is paused` |
  | The lead paused, no task | `ChatGPT plan limit reached; the lead is paused. To continue: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key; then fusor --resume <session>.` |
  | The lead paused and a task stopped | `ChatGPT plan limit reached; task t3 is paused and the lead is paused. To continue: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key; then fusor --resume <session>.` No `or set sidekick.model`: another sidekick would not start the lead |
  | Sign-in ended, lead completed | `ChatGPT sign-in ended; task t3 is paused and the lead is carrying on without the sidekick. To use the sidekick again: run fusor login; then fusor --resume <session>.` The spec gives `fusor login` as the whole remedy for this cause. With `SignInFix::Reconsent`, `run fusor login --reconsent`. With `SignInFix::OtherAccount`: `To use the sidekick again: start a new session to use the account ChatGPT is signed in to now.`, and no `then fusor --resume` |
  | Two causes | The first cause's line, whole, for its own tasks; then ` Also: ChatGPT sign-in ended; task t5 is paused. For that: run fusor login.` The second clause names only the second cause's tasks and gives only that cause's remedy, by the same rules |
  | The lead paused for another cause than the tasks | `ChatGPT plan limit reached; task t3 is paused. To use the sidekick again: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key, or set sidekick.model; then fusor --resume <session>. Also: ChatGPT sign-in ended; the lead is paused. For that: run fusor login.` With the causes the other way round: `ChatGPT sign-in ended; task t3 is paused. To use the sidekick again: run fusor login; then fusor --resume <session>. Also: ChatGPT plan limit reached; the lead is paused. For that: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key.` |
  | The lead paused for one cause, tasks stopped for both | The lead joins the clause of its own cause: ` Also: ChatGPT sign-in ended; task t5 is paused and the lead is paused. For that: run fusor login.` |

- `pub fn budget_note(o: &TurnOutcome, lead_on_plan: bool) -> Option<&'static str>`: `the dollar budget is used up; plan turns are stopped too` when the outcome is `BudgetReached` and the lead's provider is on the plan; `None` for every other pair (correction 21).
- `result_json` adds `fusor.plan_access` when `run.plan_stop` is set, with `also` when there are two causes, the lead's cause counted. The object of the lead's cause holds `"lead": true`; no object holds `"lead": false`. `RunInfo` carries the view.

**Change, `headless.rs`.**

- `drive` reads `deps.provider.access()` before the session takes `deps`. After the run it reads `plan_access_source.as_ref().map_or(SignInFix::Login, PlanSource::sign_in_fix)`. `output::run_outcome` builds `plan_stop` from the lead's original outcome. A late interrupt then sets `completed` to false and changes the outcome to `Interrupted` without losing the lead's cause on stderr or in JSON.
- After the cost line `print_result` prints `budget_note` and `plan_stop_line` when present. It skips the lead's generic `paused:` line only when the lead was on the plan and stopped for a plan cause. For another class on the plan it uses `plan_pause_hint`.

**Change, `chatgpt/source.rs`.** `impl PlanSource { pub(crate) fn sign_in_fix(&self) -> crate::output::SignInFix }`: from `self.cause()`, by a `match`: `PlanUsageWithdrawn` gives `Reconsent`, `OtherAccount` gives `OtherAccount`, every other cause and no cause give `Login` (corrections 4 to 6). `headless.rs` already imports `PlanSource`, and the guard test already lists that import, so the guard's list does not change.
- `report_notes(mode, r, landings, tag, pending, key)`.

**Tests,** in `output.rs`'s tests, all on values built in the test:

- `an_unattended_run_asks_nothing_says_it_once_and_exits_7_with_a_paused_task` (spec), the output's half. A completed outcome and a report with `paused: [(t3, PlanLimit)]`, `plan_paused: [t3]`, `plan_access: {PlanLimit, [t3]}`. `exit_code` is 7. `plan_stop_line` with a key is exactly the spec's sentence with the session's id; without a key it has no `--openai-auth`. `report_notes` in print mode has no line that starts `task t3 paused`. `result_json` has `fusor.plan_access` equal to `{"stopped": "plan_limit", "tasks": ["t3"]}`, and `left.paused[0].fix` ends with `, or pass --openai-auth api-key` only with a key. For `SignInEnded` the line holds no `--openai-auth` and its remedy is `run fusor login` with `SignInFix::Login`, `run fusor login --reconsent` with `Reconsent`, and with `OtherAccount` it holds neither `fusor login` nor `fusor --resume`.
- `a_cancelled_paused_task_still_shows_in_plan_access_and_the_exit_is_the_leads` (spec), the output's half: a completed outcome and a report with nothing paused and `plan_access: {PlanLimit, [t3]}`. `exit_code` is 0. The line reads `task t3 paused (since cancelled)`. The JSON field still names `t3`.
- `a_lead_on_the_plan_exits_4_at_a_plan_limit_with_no_task_left` (spec), the output's half: outcome `Paused { PlanLimit }`, the lead on the plan, no report: `exit_code` is 4; the line is `ChatGPT plan limit reached; the lead is paused. To continue: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key; then fusor --resume <id>.`; the JSON has `{"stopped": "plan_limit", "tasks": [], "lead": true}`. With a report that also leaves a task paused, `exit_code` is 7.
- `no_hint_under_plan_access_names_api_key_billing`: for every `ErrorClass`, `plan_pause_hint` holds none of `key`, `console`, `setup`, `api` or `openai`, in any letter case. `hint(PlanLimit, true, true)` is the only text that names the flag.
- `several_stopped_tasks_are_named_once_each`: two tasks, one still paused: `task t3 is paused and task t5 paused (since cancelled)`.
- `a_paused_lead_with_a_stopped_task_gets_the_leads_remedy`: outcome `Paused { PlanLimit }`, the lead on the plan, and a report with `t3` paused on `PlanLimit`: the line is the fourth row of the table, with `To continue:` and without `sidekick.model`. `exit_code` is 7. The JSON is `{"stopped": "plan_limit", "tasks": ["t3"], "lead": true}`.
- `a_lead_and_a_task_stopped_for_different_causes_each_get_their_own_remedy` (D28): a report with `t3` paused on `PlanLimit`, outcome `Paused { SignInEnded }`, the lead on the plan, a key, `SignInFix::Login`. Then:
  - the view's `lead` is `SignInEnded` and its `cause` is `PlanLimit`;
  - the line is exactly the first line of the table's row for this case, with the session's id. It holds `buy usage` once, before `Also:`, and `run fusor login` once, after it. It does not hold `carrying on`;
  - with `SignInFix::Reconsent` the second clause ends `For that: run fusor login --reconsent.`; with `OtherAccount`, `For that: start a new session to use the account ChatGPT is signed in to now.`;
  - the JSON is `{"stopped": "plan_limit", "tasks": ["t3"], "also": {"stopped": "sign_in_ended", "tasks": [], "lead": true}}`;
  - `exit_code` is 7;
  - with the causes the other way round (the task on `SignInEnded`, the lead on `PlanLimit`) the line is the row's second line, and `lead` is in the `also` object for `plan_limit`;
  - with `t3` on `PlanLimit`, `t5` on `SignInEnded` and the lead on `SignInEnded`: the second clause is ` Also: ChatGPT sign-in ended; task t5 is paused and the lead is paused. For that: run fusor login.`
  - **It fails first** against a view with one cause and a flag: there the line gives the limit's remedy under `To continue:` and never names `fusor login`.
- `two_causes_each_get_their_own_tasks_and_remedy`: `t3` stopped on `PlanLimit`, then `t5` on `SignInEnded`: the line is the first cause's sentence naming `t3` only, then ` Also: ChatGPT sign-in ended; task t5 is paused. For that: run fusor login.` `buy usage` appears once, before `Also:`. The JSON is `{"stopped": "plan_limit", "tasks": ["t3", "t5"], "also": {"stopped": "sign_in_ended", "tasks": ["t5"]}}`. With the causes in the other order the clauses swap.
- `a_used_up_dollar_budget_says_plan_turns_stop_too` (correction 21): `budget_note(BudgetReached, true)` is `the dollar budget is used up; plan turns are stopped too`. It is `None` for `(BudgetReached, false)`, and for every other outcome with `true`.
- `a_key_run_has_no_plan_line_and_no_plan_fields` (pin): a report with `paused: [(t3, CreditsExhausted)]` and no plan field: `plan_stop` is `None`; `paused_task_lines` is `task t3 paused: credits_exhausted; add credits`; the JSON has no `plan_access` key and `fix` is `add credits`; `budget_note` is `None` for a key lead whose budget was reached.

**Tests,** in `chatgpt/source.rs`'s tests, where a source can be built:

- `the_key_provider_is_built_only_for_a_launch_on_the_plan` (D22). With a set of keys that holds an OpenAI key: `key_provider(None, ..)` is `None`. With a source and the same keys it is `Some`, and calling it returns a provider whose `id()` is OpenAI and whose `access()` is `Metered`; nothing called it before the test did. With a source and no OpenAI key it is `None`.
- `the_sign_in_fix_follows_the_sources_cause`: for the records of `the_cause_follows_the_ended_reason_not_its_text`, `sign_in_fix` gives `Reconsent` for plan usage withdrawn, `OtherAccount` for another account and `Login` for the rest, and `Login` after a token was handed out.

**Test,** in `launch.rs`'s tests, for the integrator (it needs `git`):

- `a_key_launch_builds_no_key_provider` (pin, D22): `prepare` with an OpenAI key in the environment, for a lead at OpenAI and for a lead at Anthropic with an OpenAI sidekick: `launch.openai_key` is `None` and `launch.plan` is `None`.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- output:: chatgpt::`.

### Task 4d.2: the document

**File:** `docs/headless.md`. One short section before the link at the end, in the file's own style.

- **Its first sentence says the feature is not here yet:** what follows applies to a run whose OpenAI requests use a ChatGPT sign-in, which arrives with `fusor login`; until a release has that command, no run is affected.
- Nothing is asked and the access never changes in `-p`.
- The stderr line, quoted once, with its other forms named: the lead paused, a task since cancelled, two causes, the lead paused for another cause than a task.
- `fusor.plan_access`, with `stopped`, `tasks`, `lead` and `also`; and `fusor.plan_usage`, with its keys.
- **The totals:** `total_cost_usd`, `usage`, `fusor.cost_by_model` and `fusor.model_usage` count metered requests only. A run paid wholly by the plan reports `total_cost_usd` 0.0; that zero means no metered spend, and the stderr cost line says `metered` beside it.
- **`stream-json`:** the line for a turn paid by the plan carries `"billing": "plan"`, a `cost_usd` of `0` that is a placeholder and not a price, and `"max_tokens": null` in its `request`.
- **Budgets:** `--max-budget-usd` does not count plan turns. A budget that metered spend has already used up still stops the run, and stderr then says `the dollar budget is used up; plan turns are stopped too`.
- The exit codes are unchanged: 4 when the lead itself is on the plan and stops, 7 when a task is left paused, the lead's own code when the lead cancelled the task.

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

**Left to the integrator:** the commit hook; `cargo test --locked -p fusor-code` in full: the unit tests of `launch.rs` (with `a_key_launch_builds_no_key_provider`) and `headless.rs` start `git`, and the integration tests start the `fusor` binary. They show that a key run prints and exits as before.

## 4d: out of scope

- Everything in "Out of scope for all of step 4".
- Any call of the `openai_key` closure outside its test. Any hook for the chat (4g). A key provider for a launch that is not on the plan.
- `--openai-auth` itself: the line names a flag that step 5 adds.
- A plan line printed while the run is still going.
- README, `SECURITY.md` and the changelog.

## 4d: how the reviewer checks it

1. The last verification command prints nothing against this part's base.
2. The line for one paused task with a key is the spec's sentence, letter for letter.
3. `git grep -n "openai_key" crates/fusor-code/src` shows the field, its one assignment in `prepare`, the pattern in `drive`, and reads that only ask whether it is set. Nothing calls the closure. `key_provider(` is called on one line outside tests, and its first argument there is `None`, the value given to `plan` on the line above it. The first statement of `key_provider` returns `None` for no source. Make it ignore the source for a moment: `the_key_provider_is_built_only_for_a_launch_on_the_plan` and `a_key_launch_builds_no_key_provider` fail. Restore it.
4. `nothing_at_launch_builds_plan_access_yet` passes unedited: this part adds no line outside the sign-in module that names the module or reads the launch's plan field. `drive` binds the field in its pattern; it does not read it with a dot.
5. `exit_code` (`output.rs:26` to `33`) is not edited.
6. Read `docs/headless.md`: the section is true of the code, and its first sentence says the feature arrives with `fusor login`.
7. Nothing under "4d: out of scope" appears in the diff.

---

# Part 4e: the session loop

**Base:** `main` after 4d merges and after the picker's part 2c; after 2d too if 2d is open when this part is ready ("Merge order"). **Estimate:** about 960 changed lines (about 195 of code, about 765 of tests), up to 1,280. If it passes 1,300 the builder stops and reports; the cut would be between Tasks 4e.2 and 4e.3. **Needs from the integrator:** which of the named lines of `session.rs` have moved (the merge-order section gives 2c's shifts), and whether 2d has merged.

## 4e files

| File | Change |
|---|---|
| `crates/fusor-agent/src/session.rs` | `billed`; the four charge sites; `request_meta`; the trial undo, the arm for a lead's wait, `plan_stop` and the turn interrupt in `pause`; `Compacted::PlanStopped`, the two classes in `compact`, one arm in the overflow branch and one pattern in `switch_before_request`; `AccessSwitch`, its field, its handle, `set_provider` and `apply_pending_key` before each send. |
| `crates/fusor-agent/src/inbox.rs` | `Pause::PlanStopped(ErrorClass)` (38 to 53). |
| `crates/fusor-agent/src/lib.rs` | Re-export `AccessSwitch`. |
| `crates/fusor-supervisor/src/review.rs` | One arm: the new reason ends a sidekick's wait as `EndTurn` and `Interrupted` do (line 637). A trial build found this the only exhaustive match on `Pause`. |
| `crates/fusor-agent/tests/lead_loop.rs` | Tests, and two helpers. |

Nothing else changes. `live.rs` does not change: no live event is added or altered.

## 4e tasks

### Task 4e.1: marking each request

**Builds on:** `charge` (`session.rs:1530` to `1533`); the retry closure (1151 to 1211); the turn's end (1325 to 1351); `compact` (1548 to 1690); `request_meta` (2171 to 2180).

**Change.**

- A private function, free of `self` so the retry closure can call it: `fn billed(access: Access, price: &ModelPrice, usage: &Usage) -> (Decimal, Option<Billing>)`. For `Metered`: `(turn_cost(price, usage), None)`. For `Plan`: `(Decimal::ZERO, Some(Billing::Plan))`.
- In `drive`, `let access = self.provider.access();` once per request, beside line 1212. It is used:
  - in the retry closure (1158 to 1176): a `Metered` attempt with usage is charged as today; a `Plan` attempt charges nothing and calls `meter.mark_plan()`, with or without usage; the log record carries the mark;
  - at line 1263 (a paid response when the log failed) and at 1328 to 1329: `Plan` charges nothing and calls `self.meter.mark_plan()`;
  - in the `ModelTurn` record (1339 to 1347): the cost and the mark from `billed`;
  - in `request_meta(&req, access)`: `max_tokens` is `None` and `cache_tier` is `CacheTier::Auto` for `Plan`; today's values otherwise.
- In `compact`, the same, read beside line 1583: the failed attempt (1594 to 1610) and the summary's turn (1614 to 1624). Both call `mark_plan` for `Plan`.
- **`mark_plan` is called for every attempt a plan provider served,** failed or completed. A session whose only plan request stopped at the limit has the flag, so its spend reads `$0.00 metered`.
- The budget check before each request (line 1082) and before each retry (line 1218) is not edited (correction 21).
- `LiveEvent::TurnDone` keeps its fields; its `cost_usd` is zero for a plan turn, and nothing shows it (`app.rs:743`).
- `self.turns`, the prompt size and the history are handled as today for both.

**Tests,** in `lead_loop.rs`. Two helpers: `session_on_plan(e, script, cfg)`, which builds the dependencies as `session` does (line 169) and puts `FakeProvider::new(script).on_plan()` in them; and `meter_with(limit)`.

- `a_plan_turn_or_failed_plan_attempt_adds_nothing_to_any_dollar_sum` (spec), the session's half. A plan session with a budget of one cent. Script: an `Overloaded` error with usage, a turn, a second turn. Then: both turns complete; the outcome is `Completed`, not `BudgetReached`; `spend_usd` is zero; the meter's `spent` is zero, `has_plan` is true and `exhausted` is false. In the log, both `model_turn` events have `cost_usd` `"0"`, `billing` `"plan"`, `request.max_tokens` null and `request.cache_tier` `"auto"`, and each `usage` holds the scripted tokens. The `provider_error` event has `billing` `"plan"` and its usage.
- `a_plan_summary_turn_is_marked_and_free_of_charge`: a plan lead with a low `compact_at`: the summary's turn and a failed summary attempt are marked; the meter is not charged.
- `a_plan_meter_chain_is_never_charged`: the session's meter sits under a step meter and a session meter, as `sidekick_spend_counts_against_session_ceiling` in `tests/hooks.rs` builds them (line 1178): after a plan turn all three have `spent` zero and `has_plan` true.
- `a_session_with_only_failed_plan_attempts_still_has_the_plan_flag`: an unattended plan lead whose script is one `PlanLimit` error with no usage: the outcome is `Paused`, `spent` is zero and `has_plan` is true. The same for a script of one `Overloaded` error with usage and then a `PlanLimit` error.
- `a_dollar_budget_used_up_by_metered_spend_stops_a_plan_turn` (correction 21): a plan lead whose meter has a limit of one cent and was charged one cent before the run: the outcome is `BudgetReached`, no request reached the provider, and the log holds no `model_turn`. This pins the check as it is; the words for it are 4d's and 4g's.
- `a_key_session_logs_the_same_fields_and_charges_as_before` (4a's pin) passes unedited.

**Run:** `cargo test --locked -p fusor-agent --test lead_loop -- a_plan_ a_key_session_logs`.

### Task 4e.2: a lead that waits in a chat

**Change.**

- `Pause::PlanStopped(ErrorClass)`, with a comment: a lead on the plan stopped for `sign_in_ended` or `plan_limit`; the wait returns events to send the same request again.
- In `drive` the undo comes first. A trial at another destination that meets `PlanLimit` or `SignInEnded` goes back to the old model, even without an HTTP status (the picker's D23). A trial inside the same destination keeps its undo through the wait.
- The arm after the undo and overflow arms calls `plan_stop`. The overflow branch calls the same function (below), so the two cannot drift.

  ```rust
  // A plan stop of the lead's own request.
  (Err(e), None) if matches!(e.class, ErrorClass::SignInEnded | ErrorClass::PlanLimit) => {
      if let Some(o) = self.plan_stop(e.class, cancel).await {
          return Ok(o);
      }
      resend = true;
      continue;
  }
  ```

  ```rust
  /// What a plan stop does, of the request itself or of an overflow's summary. `None`
  /// when the same request is to be sent again; otherwise the outcome to end with.
  /// Only a lead in a chat waits for the person.
  async fn plan_stop(
      &mut self,
      class: ErrorClass,
      cancel: &CancellationToken,
  ) -> Option<TurnOutcome> {
      let stop = stopped_by(class.clone());
      if self.cfg.role != AgentRole::Lead || self.policy.unattended {
          return Some(stop);
      }
      self.pause(Pause::PlanStopped(class), stop, cancel).await
  }
  ```

  With no inbox `pause` returns the stop at once. Otherwise it queues the events a wait returns. Before it arms the next turn after a plan wait, it clears any turn interrupt fired during that wait. Cancellation still ends the run. For a sidekick and for an unattended lead the outcome is `Paused { class }`.
- **The answer that came first.** Task 4e.3 adds three lines to `plan_stop`, before `pause` is called: when the access switch holds a key client that this session's provider is due to take (`self.access.due(&self.provider)` is `Some`), return `None`, with no wait. The next pass takes the key client after `flush` and sends the same request there. It cannot loop: once the client is taken, `due` is `None`.
- **An answer just after that check** can reach the chat before the inbox starts waiting. Task 4f.3 keeps the go-ahead for one wait, which checks its cause after registering for the wake-up (D27).
- **A plan stop during a summary** (D29; central design, 3, the table of places). Four small changes, all in `session.rs`:
  - `Compacted` (line 2298) gains `PlanStopped(ErrorClass)`. It can no longer be `Copy`; nothing copies it. Its uses match on it or compare it with `==` (line 1105).
  - In `compact`, the `Err(e)` arm (1589 to 1611): for the two classes the attempt is logged as any failed attempt is (and marked, Task 4e.1). The function then returns `Compacted::PlanStopped(class)`, after the same `CompactionDone { accepted: false }` it shows for a rejection, and **without** setting `compact_failed` (line 1647). It does so for every reason and every role; the caller decides.
  - The overflow branch (1306 to 1321) gains one arm:

    ```rust
    // The summary never ran, so the next overflow gets its own attempt.
    Compacted::PlanStopped(class) => {
        self.overflowed = false;
        if let Some(o) = self.plan_stop(class, cancel).await {
            return Ok(o);
        }
        resend = true;
        continue;
    }
    ```

    The request sent again overflows again and the summary is tried again: on the plan if the person bought usage or signed in, on the key if they chose it.
  - In `switch_before_request` (line 880) the pattern becomes `Compacted::Rejected | Compacted::PlanStopped(_)`. The threshold check (1096 to 1109) is not edited: it compares with `Interrupted` only. In both places the loop goes on to the request, checking for a key choice before it sends. If still on the plan the request can meet the stop itself and reach the arm above.
- `review.rs:637`: the new reason joins `Pause::EndTurn | Pause::Interrupted`.
- In `pause` an empty answer waits again only for `EndTurn` and `Interrupted`. The new reason is not added there: an empty answer to it is the go-ahead.
- Nothing else answers the new reason. The chat's inbox passes it to the supervisor's or returns `None` (`chat_inbox.rs:251` to `256`), and the supervisor's wait hands over the events it holds, or else ends on anything but an end of turn (`supervisor.rs:3380` to `3386`). So until 4f a chat still ends on these two classes, as it does today, once the supervisor has no event left for the lead.

**Tests,** in `lead_loop.rs`, with a small inbox written in the test that records each `wait` and answers from a queue:

- `a_lead_on_the_plan_exits_4_at_a_plan_limit_with_no_task_left` (spec), the session's half: an unattended plan lead whose script is a `PlanLimit` error ends with `Paused { PlanLimit }`. With the recording inbox in place, its `wait` was never called. Exactly one request was sent: the class is not retried.
- `an_attended_plan_lead_waits_and_then_sends_the_same_request_again`: an attended plan lead; the script is `PlanLimit`, then a completed turn; the inbox answers the wait with no events. The inbox saw `Pause::PlanStopped(PlanLimit)` once. The second request's messages equal the first's. The outcome is `Completed`. The same with `SignInEnded`.
- `a_message_sent_during_the_wait_goes_with_the_retried_request`: the inbox answers with one human event. The second request's last user message holds it, and the first request's messages are its prefix.
- `a_wait_that_returns_nothing_ends_the_run_as_paused`: the inbox answers `None`: the outcome is `Paused { PlanLimit }`, as without the arm.
- `a_sidekick_on_the_plan_never_waits`: with `role: Sidekick` and an attended policy, the outcome is `Paused` at once and `wait` was not called with the new reason.
- `a_key_lead_never_waits_on_a_pause_class` (pin): an attended key lead with a `CreditsExhausted` error ends with `Paused` and its inbox never saw the new reason. `pause_class_ends_with_paused` (line 592) passes unedited.
- `a_plan_limit_during_an_overflow_summary_waits_and_does_not_fail_the_run` (D29). An attended plan lead with the recording inbox. Script: a turn that calls a tool, so one request has succeeded; then a `ContextOverflow` error; then, for the summary's request, a `PlanLimit` error. The inbox answers the wait with no events. Then: `ContextOverflow` again for the request sent again, a short summary, and a completed turn. Then:
  - the inbox saw `Pause::PlanStopped(PlanLimit)` once;
  - the outcome is `Completed`;
  - the log holds two `compaction_started` records with reason `overflow`; the first is followed by a marked `provider_error` of class `plan_limit`, the second by the summary's turn and a `history_replaced`;
  - the same with `SignInEnded`;
  - the same script for an unattended plan lead, cut after the `PlanLimit`: the outcome is `Paused { PlanLimit }` and `wait` was never called.
  - **It fails first:** before the change both outcomes are `Failed { ContextOverflow }` and the inbox never sees the reason.
- `a_plan_stop_during_a_threshold_summary_does_not_switch_compaction_off`: an attended plan lead with a low `compact_at`. Script: a turn that calls a tool; `PlanLimit` for the threshold summary; `PlanLimit` for the request; the inbox answers with no events; a turn that calls a tool, for the request sent again; then a short summary and a completed turn. Then: the inbox saw the reason once; the log holds a second `compaction_started` with reason `threshold`, and it was accepted. **It fails first:** before the change there is no second one, because the first switched compaction off.
- `a_plan_stop_during_a_summary_for_a_model_change_drops_the_change_and_the_lead_still_waits`: an attended plan lead. A change to another model is asked for through the session's `model_switch()` with `compact_always`. Script: `PlanLimit` for the summary; `PlanLimit` for the request; the inbox answers with no events; a completed turn. Then: the live channel carried `ModelSwitchDropped` with `SwitchDrop::CompactionFailed`; the lead's model is the old one; the inbox saw the reason once; the outcome is `Completed`.
- `a_plan_stop_on_a_trial_request_keeps_the_undo`: an attended plan lead whose model was changed within one destination, so an undo is kept. Script: `PlanLimit` for the first request on the new model; the inbox answers with no events; `ContextOverflow` for the request sent again; a completed turn. Then: the inbox saw the reason once; after the overflow the lead is back on the old model, and the last request was sent on it.

**Run:** `cargo test --locked -p fusor-agent --test lead_loop -- a_lead_on_the_plan an_attended_plan_lead a_message_sent_during a_wait_that_returns a_sidekick_on_the_plan a_key_lead_never a_plan_limit_during a_plan_stop_ pause_class`.

### Task 4e.3: the access switch

**Change.**

```rust
/// A handle that moves a running lead's requests at one provider to the key's client, for
/// the rest of the session. Only the person's answer at the plan-limit prompt uses it.
#[derive(Clone, Default)]
pub struct AccessSwitch {
    /// The key client the person chose. Set once and kept: never taken out, never cleared.
    key: Arc<Mutex<Option<Arc<dyn Provider>>>>,
    /// Whether the session's provider reports plan access now.
    on_plan: Arc<AtomicBool>,
}
```

- `pub fn to_key(&self, provider: Arc<dyn Provider>)` puts the client in `key`.
- `pub fn on_plan(&self) -> bool` reads the flag. The chat uses it for the budget stop's words (4g), and step 5 for the status line.
- Private, for the session:
  - `fn over(&self, given: Arc<dyn Provider>) -> Arc<dyn Provider>`: the key client when one is held and `given.id()` is its id; else `given`.
  - `fn due(&self, current: &Arc<dyn Provider>) -> Option<Arc<dyn Provider>>`: the key client when one is held, `current.id()` is its id, and `current` is not that same client (`Arc::ptr_eq`).
- `Session` gains `access: AccessSwitch` and `pub fn access_switch(&self) -> AccessSwitch`, beside `model_switch` (829 to 831). `Session::open` stores the provider's access in the flag.
- **One private function holds the only assignment of the session's provider:**

  ```rust
  /// Every change of the session's client passes here, so a client for the provider the
  /// person moved to the key can never replace the key's.
  fn set_provider(&mut self, given: Arc<dyn Provider>) {
      self.provider = self.access.over(given);
      self.access.on_plan.store(self.provider.access() == Access::Plan, Ordering::Relaxed);
  }
  ```

  `switch_model` passes the client given with a change or given back by an undo to `switch_provider`. That function calls `set_provider`. The guard in 4g allows no other assignment.
- `apply_pending_key` calls `set_provider` when `self.access.due(&self.provider)` gives a client. Call it after `flush` before `switch_before_request`, again before the ordinary send in `drive`, and before the summary send in `compact`. A choice made during one send applies to the next, even in the same pass through the loop. Retries of a single send keep its client.
- The key client is kept when the lead is at another provider. It is never applied to that provider. It applies later if the lead moves to the key client's provider, through `set_provider`.
- The three lines of `plan_stop` (Task 4e.2) that send again without a wait when `due` is `Some`.
- No log event and no live event. The records that follow show it: they have no mark.

**Tests,** in `lead_loop.rs`:

- `a_session_running_at_the_answer_keeps_its_marking_and_a_plan_lead_moved_to_the_key_is_priced` (spec), the session's half. A plan lead with an inbox, and a second scripted provider with the same id, not on the plan. First request: a plan turn that calls a tool. Then the test calls `to_key` with the second provider. Then: the next request reaches the second provider and not the first; its `model_turn` has no `billing` key, a number for `max_tokens`, the model's own tier, and `cost_usd` equal to `turn_cost`; the meter's `spent` equals that cost; the first turn's record is still marked; `on_plan()` was true before and is false after. With a budget below that cost, the request after it is not sent and the outcome is `BudgetReached`: the budget counts again.
- `a_key_client_for_another_provider_is_kept_and_never_applied_to_this_one`: `to_key` with a provider whose id differs from the lead's: every later request still goes to the first provider and is marked, and `on_plan()` stays true.
- `a_paused_plan_lead_goes_on_under_the_key`: script `PlanLimit` on the plan provider; during the wait the inbox's answer calls `to_key` and returns no events; the retried request reaches the key provider and is priced.
- `an_answer_given_while_the_request_was_in_flight_is_not_lost`: an attended plan lead with the recording inbox. The plan provider is a small one written in the test: it reports `Plan`, holds its first request until the test releases it, as `HeldProvider` does (`fake.rs:126`), and then fails it with `PlanLimit`. While the request is held the test calls `to_key`. The request is then released. Then: the inbox's `wait` was never called with `Pause::PlanStopped`; the next request reaches the key provider, with the same messages, and is priced; the outcome is `Completed`. Without the three lines the test hangs in the wait; it runs under a timeout so that it fails instead. This test covers an answer given during the request. An answer given after the check and before the wait is the inbox's, and its test is in Task 4f.3.
- `a_session_with_no_switch_keeps_its_provider`: a key session in which nothing calls the handle sends every request to its own provider, and `on_plan()` is false throughout.
- **Only when the picker's part 2d is in this part's base** (else 2d's builder writes it, named here so that it is not lost): `after_the_key_a_change_to_that_provider_takes_the_key_client_whatever_client_it_carried`. A lead on an Anthropic fake. `to_key` with an OpenAI fake that is not on the plan. Then a change to `openai:gpt-6-luna` whose `SwitchRequest.provider` is a second OpenAI fake that is on the plan. At the next turn the request reaches the key fake and not the plan fake, and its record has no mark. The same when the change was asked for before `to_key`. And an undo: a plan lead at OpenAI changes to an Anthropic model, the person's key is given with `to_key`, the first Anthropic request is refused for size, and the resend goes to the key fake, not to the plan client the `Undo` kept.

**Run:** `cargo test --locked -p fusor-agent --test lead_loop -- a_session_running a_key_client_for_another an_answer_given a_paused_plan_lead a_session_with_no_switch`.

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
cargo test --locked -p fusor-agent --test lead_loop -- a_plan_ a_key_ a_lead_on_the_plan an_attended_plan_lead a_message_sent_during a_wait_that_returns a_sidekick_on_the_plan a_session_ an_answer_given a_dollar_budget a_paused_plan_lead a_plan_limit_during a_plan_stop_ pause_class every_turn_logged failed_attempt_usage budget_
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
- Any edit inside `switch_before_request` beyond the one pattern at line 880, or to the two request literals. Any edit of the threshold check.
- Keeping a model change that waits when its summary met a plan stop. It is dropped, as for any failed summary.
- A summary by a sidekick. Any change to how `switch_model` chooses the client to pass to `switch_provider`.
- Any change to the budget check.
- Relaxing the price check in `Session::open` (correction 17).

## 4e: how the reviewer checks it

1. `git diff` against this part's base, for `session.rs`: `billed`; the reads of `access`; the four charge sites; `request_meta`; the undo at another destination, the arm for `plan_stop`, the turn interrupt in `pause`; `Compacted::PlanStopped`, its return from `compact`, one arm in the overflow branch and one pattern in `switch_before_request`; the handle, its field, `set_provider` and the checks for a pending key after `flush` and before both sends. The budget checks at the top of the loop and before each retry are not in the diff.
2. `drive` and `compact` each check for a pending key before reading `self.provider.access()` for the send. `open` and `set_provider` also keep the handle's `on_plan` up to date.
3. Make `billed` return the priced cost for `Plan` for a moment: the session's half of `a_plan_turn_or_failed_plan_attempt_adds_nothing_to_any_dollar_sum` fails on the budget. Restore it.
4. Remove the `unattended` check from `plan_stop` for a moment: `a_lead_on_the_plan_exits_4_at_a_plan_limit_with_no_task_left` fails. Restore it. Remove the role check: `a_sidekick_on_the_plan_never_waits` fails. Restore it. The arm and the overflow branch both call `plan_stop`; neither calls `pause` with the new reason itself.
5. The key client is applied only when the ids match, and only between requests. It is never taken out of the handle. `git grep -n "self.provider = " crates/fusor-agent/src/session.rs` shows one line, inside `set_provider`.
6. Remove the three lines that send again without a wait for a moment: `an_answer_given_while_the_request_was_in_flight_is_not_lost` fails on its timeout. Restore them.
7. **A stop during a summary.** Make `compact` return `Rejected` for the two classes for a moment: `a_plan_limit_during_an_overflow_summary_waits_and_does_not_fail_the_run` fails with `Failed { ContextOverflow }`. Restore it. Let the two classes set `compact_failed` for a moment: `a_plan_stop_during_a_threshold_summary_does_not_switch_compaction_off` fails. Restore it. In the overflow branch, `overflowed` is cleared before `plan_stop` is called.
8. `mark_plan` is called at every site where a `Plan` attempt is logged: the retry closure, the turn's end, and both branches of `compact`. Remove the call from the retry closure for a moment: `a_session_with_only_failed_plan_attempts_still_has_the_plan_flag` fails. Restore it.
9. `a_key_session_logs_the_same_fields_and_charges_as_before` and `a_metered_record_is_unchanged` pass unedited. So do `every_turn_logged_with_usage_and_cost` (line 1077) and `failed_attempt_usage_counts_toward_spend` (line 1140).
10. `git grep -n "to_key(" -- crates ':!crates/fusor-agent'` prints nothing.
11. Nothing under "4e: out of scope" appears in the diff.

---

# Part 4f: the row, its keys, `not now`, `try again`, and the lead's wait

**Base:** `main` after 4e merges, and after the picker's part 2e if it is open ("Merge order"). **Estimate:** about 1,215 changed lines (about 470 of code, about 745 of tests), up to the 1,300 stop. If it passes 1,300 the builder stops and reports; the cut would be between Tasks 4f.2 and 4f.3. **Needs from the integrator:** which of the named lines of `app.rs`, `commands.rs` and `lib.rs` have moved; the two tests that need a supervisor.

## 4f files

| File | Change |
|---|---|
| `crates/fusor-tui/src/plan_prompt.rs` (new) | `PlanPrompt`, its states, its words, its keys, `leave_front`, the handlers of `not now` and `try again`, `bring_back`, `withdraw`, `status_lines`. |
| `crates/fusor-tui/src/plan_prompt/tests.rs` (new) | Its tests. |
| `crates/fusor-tui/src/lib.rs` | `mod plan_prompt;`. `PlanHooks` and `SignInCause`, public. `TuiLaunch.plan_hooks` (84 to 118). `Chat::start` passes it to `Controls` and gives the prompt the inbox's go-ahead (541 to 739). `poll_tasks_with` hands the supervisor's stops to the app (755 to 768). |
| `crates/fusor-tui/src/app.rs` | `App.plan_prompt`. The row's keys, before a held landing's unless a revert awaits confirmation. The calls of `leave_front` (in `on_key`, lines 269 to 336; `prompt_shown`, 527; `on_paste`, 674). The arm for a lead's stop (before line 805). One hint in `status_hint` (1024 to 1043). |
| `crates/fusor-tui/src/landings.rs` | `confirming_revert` tells the chat when the landing has the keys. |
| `crates/fusor-tui/src/quit.rs` | One line: `leave_front` where the quit dialog opens (238). |
| `crates/fusor-tui/src/render.rs` | The row, above a held landing's (150 to 153). |
| `crates/fusor-tui/src/chat_inbox.rs` | `PlanGo`, the kept go-ahead. The wait for a lead's stop and its tests. |
| `crates/fusor-tui/src/commands.rs` | `Controls.plan_hooks` (25 to 45). `Controls::record`. `/sidekick` routed with hooks only (132 to 166). One line at the end of `status` (before 441). `leave_front` where the picker opens (205) and where its warning opens (248). |
| `crates/fusor-tui/src/tests.rs`, `panel/tests.rs` | `plan_hooks: None` in the two `TuiLaunch` literals (137, 650). Two tests in `panel/tests.rs`. |
| `crates/fusor-code/src/tui_cmd.rs` | `plan_hooks: None` in the `TuiLaunch` literal (238 to 269). 4g replaces it. |
| `crates/fusor-supervisor/src/reconcile.rs`, `tests/reconcile.rs` | A plan answer or a stop with no task does not count as a supervisor record. |

`models.rs`, `approvals.rs` and `status.rs` do not change. No hook can move access in this part.

**Naming.** Nothing is named `plan` alone ("The central design", part 8): `TuiLaunch.plan_hooks`, `Controls.plan_hooks`, `App.plan_prompt`.

## 4f tasks

### Task 4f.1: the prompt's state and words

**File:** `plan_prompt.rs`. No terminal, no session: plain state, so every rule is tested as a function.

**The types.**

- In `lib.rs`: `pub enum SignInCause { NotSignedIn, OtherAccount, Refused, ClientDropped, PlanUsageWithdrawn, Unreadable }` and `pub struct PlanHooks { pub cause: Arc<dyn Fn() -> Option<SignInCause> + Send + Sync> }`. The comment on `PlanHooks`: what the chat needs to ask about plan access, built by `fusor-code`; `None` when the session did not launch on the plan.
- In `plan_prompt.rs`: one slot per cause, each `Never`, `Pending` or `Dismissed`, holding the tasks named, whether the lead stopped with this cause, and for a sign-in the newest cause read from the hook that is not "none". An order of raising, oldest first. Where the keys are: `Out`, `Row`, `Usage` (after `b`). The supervisor's counter last read. Whether the lead is paused on the plan now, and with which cause: set by the lead's stop, cleared when the lead resumes. Whether the key was chosen (always false in this part).

**The functions.**

- `on_stops(&mut self, view: &PlanStops, sign_in: Option<SignInCause>) -> Vec<Raised>`: for each stop past the counter last read. A stop raises its cause when the slot is `Never`. A `Pending` slot gains the task and raises nothing. A `Dismissed` slot raises nothing. With the key chosen, it raises nothing and returns the task for a note. **A slot stands for every stop of its cause, so it takes what a later stop changes:** when `sign_in` is not "none" and gives another line than the one the slot holds (the table in "The central design", part 4), the slot takes it. For a `Pending` slot the function returns that as a change, and the chat writes one note with the new line. A `Dismissed` slot takes it in silence and shows it when it is brought back.
- `on_lead_stop(&mut self, cause, sign_in) -> Option<Raised>`: the same rule; the slot remembers that the lead stopped with this cause, and the state remembers that the lead is paused now. `on_lead_resumed(&mut self)` clears the second. `lead_paused(&self) -> Option<PlanCause>` reads it.
- `note(&Raised) -> String`: the transcript's wording, as "The central design", part 4. For a paused lead, `The lead is paused.` replaces `The lead is carrying on without the sidekick.`
- `row(&self) -> Option<String>`: the oldest pending prompt's row, for the state the keys are in.
- `takes_key(&self, key: &KeyEvent, completing: bool) -> bool`: a prompt is pending, and either the row is in front, or the key is Tab and the editor holds no command name.
- `on_key(&mut self, key: KeyEvent, quiet: bool) -> (bool, Option<Act>)`: the table of "Every answer" and "The keys' rules". `Act` is `NotNow(cause)` or `TryAgain(cause)`. The first value is whether the key was taken; a taken key never reaches the draft.
- `bring_back(&mut self) -> bool`: every `Dismissed` slot becomes `Pending`, out of front.
- `withdraw(&mut self, cause)`: the slot becomes `Never`. Step 6 calls it.
- `answered(&mut self, cause)`: the slot becomes `Never` and the keys go out of front.
- `leave_front(&mut self)`: the keys go `Out`, and `Usage` is dropped, so the row is the plain row and the next answer needs a new Tab. Slots are not touched: nothing is dismissed or answered. It is safe to call at any time, with or without a prompt. 4g makes it drop the confirmation too.
- `in_front(&self) -> bool`.
- `key_chosen(&self) -> bool`: whether the person moved the session to the key. Always false in this part.

**Tests,** in `plan_prompt/tests.rs`, on the state alone:

- `a_stop_raises_its_prompt_once_per_cause`: a first `PlanLimit` stop raises; a second while pending raises nothing and the row's note is not written again; after `NotNow` a third raises nothing; after `answered` a fourth raises again. A `SignInEnded` stop raises its own prompt beside a pending limit prompt, and the row shows the older one. A second `SignInEnded` stop whose cause from the hook is another account, while the first's was "none": nothing is raised, the row's second sentence is now the other-account line, and one change is returned. A third with "none" changes nothing.
- `the_row_takes_no_key_until_tab`: out of front, `takes_key` is false for every letter, Enter and Esc, and true for Tab; false for Tab while `completing`.
- `a_tab_or_a_letter_pressed_too_soon_answers_nothing`: with `quiet` false, Tab is taken and the row stays out of front; in front, `b` with `quiet` false is taken and nothing changes; with `quiet` true it opens the usage state. `b` then `t` with `quiet` false on the second gives no `Act`.
- `enter_esc_and_n_are_not_now_at_every_step`: in `Row` and in `Usage`, each of the three is swallowed with `quiet` false. After a quiet second each gives `NotNow` and the slot is `Dismissed`.
- `a_stray_key_leaves_the_front_and_is_not_taken`: in front, `x` is not taken, the row is out of front, and the slot is still `Pending`.
- `leaving_the_front_drops_the_usage_step`: quiet Tab, quiet `b`, then `leave_front`: the row is the plain limit row, out of front; a quiet `t` is not taken; after a quiet Tab, a quiet `t` is a stray key, because the usage step must be opened again with `b`. The slot is still `Pending` throughout.
- `the_sign_in_ended_prompt_offers_not_now_and_names_fusor_login_until_the_chat_can_sign_in` (spec): for each cause of the table in part 4, the note and the row hold that cause's line. Every row's only choice is `[n]ot now`. `s`, `b`, `k` and `t` are stray keys. The words `sign in`, in brackets or not, are in no row. `NotNow` is the only `Act` this prompt can give.
- `without_live_pairing_the_prompt_names_the_setting_and_the_flag_and_writes_nothing` (spec), the words' half: the limit prompt's note holds `--sidekick-model`, `sidekick.model`, `~/.fusor/settings.json`, `covers every project` and `the flag overrides it`. No row lists a third choice. `3` and `s` are stray keys.
- `a_paused_lead_changes_the_second_sentence`: both notes say `The lead is paused.` and neither says `carrying on`.

**Run:** `cargo test --locked -p fusor-tui --lib plan_prompt::`.

### Task 4f.2: the row in the chat

**Files:** `app.rs`, `landings.rs`, `render.rs`, `lib.rs`, `commands.rs` (the field only), the literals.

**Change.**

- `App.plan_prompt: PlanPrompt`, default.
- `App::on_plan_stops(&mut self, view: PlanStops)`: reads the sign-in cause from the hook when the view has a new `SignInEnded` stop, calls `on_stops`, writes each note with `aside_note`, and rings the bell as `on_landings` does (`app.rs:466` to `472`).
- In `on_key`, after the popup and before the landing, give the row the key only when `!ctrl`, `!self.landings.confirming_revert()` and `self.plan_prompt.takes_key(&key, completing)`. Use `quiet` as computed before this key counted. Run the `Act` if there is one (Task 4f.4). Return when the key was taken.
- **`leave_front`, for each key press handled before those lines** (central design, 4). In `on_key`: the repeat that `closed_by` swallows (269 to 275); the second Ctrl+C after Park (280 to 283); the quit dialog (285 to 288); the two Ctrl+C branches (289 to 296); the guarded approval (297 to 310); the approval prompt (311 to 314); the picker and its warning (315 to 318); the file popup when it takes the key (320 to 322); and beside `landings.clear_focus()` at line 336, for a key the row did not take. The simplest form is one call at the top of `on_key`'s body for every path but the row's own: the builder may write it so, as long as each path above is covered and a key the row takes does not call it. Outside `on_key`: in `prompt_shown` (line 527) and `on_paste` (line 674), beside `landings.clear_focus()`; where the picker opens (`commands.rs:205`), where its warning opens (`commands.rs:248`), and where the quit dialog opens (`quit.rs:238`).
- `status_hint`: while the row is in front, `ChatGPT plan: choose a letter · Esc: not now`.
- `render.rs`: the lines at 150 to 153 start with the plan row, wrapped, then the landing's. Nothing else in the file changes: the lines are drawn and counted as the landing's are. So the row is not drawn while an approval prompt is up (the `else` at line 254), and by then it has left the front. Drawn this way the row can be pushed out by a full task panel, as a held landing's row can today (central design, 5). Nothing this part's row can answer changes who pays, so this part leaves it so. 4g reserves room for the confirmation and ties both `y` and Enter to the screen (Task 4g.2).
- `lib.rs`: `TuiLaunch.plan_hooks`; `Controls.plan_hooks`; in `poll_tasks_with`, after the watcher's poll, `self.app.on_plan_stops(sup.plan_stops())` when there is a supervisor.

**Tests,** in `plan_prompt/tests.rs`, with the chat helpers of `crate::tests` (`env`, `launch`, `chat`, `key`, line 1287) and `App::pause` (`app.rs:967`):

- `the_lead_keeps_working_while_a_prompt_is_pending` (spec). A key lead whose script is a tool call, then an answer. After the first message, the test hands the app a `PlanStops` with one `PlanLimit` stop. Then: the row is in the live region; the note is in the transcript once; the lead's second request is sent and its answer is shown, with the row still up; text typed meanwhile is in the draft; a message sent meanwhile reaches the lead. No request waited for the row.
- `a_letter_pressed_too_early_does_not_reach_the_draft`: with a row up, Tab and then `b` typed with no pause: the draft is empty and the row is not in the usage state. After `pause()`, Tab; after `pause()`, `b`: the row shows the usage URL.
- `an_approval_takes_the_row_out_of_front`: quiet Tab, quiet `b`, so the row shows the usage URL. Then an approval prompt appears. The row is not drawn. Tab does what it does today for the prompt (`app.rs:616`). The approval is answered with a quiet `y`. Then: the row is drawn again, out of front, as the plain limit row; after `pause()`, `t` is typed into the draft and no `Act` ran; after `pause()`, Tab puts the row in front.
- `a_paste_the_picker_and_the_quit_dialog_take_the_row_out_of_front`: from the usage step each time: a paste of `t`; `/model` run so the picker opens, then Esc; a change that opens the cost warning, then Esc; Ctrl+D so the quit dialog opens, then Esc. After each, the row is the plain row, out of front, and a quiet `t` answers nothing.
- `the_plan_row_has_the_tab_before_a_held_landing`: with both rows up (the landing made as `render.rs:807` makes one), a quiet Tab puts the plan row in front; after a quiet Esc, a quiet Tab reaches the landing.
- `an_open_revert_confirmation_keeps_tab_and_n_when_a_plan_stop_arrives` gives the landing both keys. The plan row is still pending.
- `a_quick_n_after_tab_restarts_the_pause_before_not_now` checks that even a swallowed `n` starts the quiet second over.
- `tab_still_completes_a_command_name`: with `/he` in the editor and a row up, Tab completes to `/help ` and the row is out of front.
- `a_key_session_never_shows_the_row` (pin): a chat with no stop and no hooks: no row; Tab on `/he` completes; a held landing takes Tab as in `file_popup_takes_tab_after_approval_and_before_a_held_landing` (`tests.rs:1002`); `/sidekick` gives the unknown-command notice of `commands.rs:161` to `165`.
- In `panel/tests.rs`, for the integrator: `a_task_stopped_on_the_plan_raises_the_row_through_the_poll`: a delegating chat whose sidekick is on the plan and fails with `PlanLimit`: within a few polls the row is up, the panel row reads `paused: ChatGPT plan limit reached`, and the lead's turn goes on.

**Run:** `cargo test --locked -p fusor-tui --lib -- plan_prompt:: file_popup_takes_tab the_approval`.

### Task 4f.3: a lead paused on the plan

**Files:** `chat_inbox.rs`, `app.rs`, `lib.rs`.

**Change.**

- **One go-ahead for one wait** (D27). `PlanGo` keeps the cause and a `Notify`. Under one lock it counts the lead pauses shown and the waits finished, and remembers the cause of the pause on screen. `give(cause)` stores the cause before calling `notify_waiters`. `ChatInbox::plan_go()` gives the chat the same `Arc<PlanGo>`.
- For `Pause::PlanStopped(class)`, `wait` calls `wait_for_plan` with that cause. **Each pass registers first and checks second.**
  1. It makes the `notified()` future of `wake`, pins it and enables it (`Notified::enable`), as the supervisor's own wait does (`supervisor.rs:3362` to `3364`).
  2. It takes any go-ahead and returns `Some(Vec::new())` only if the cause matches. A different cause is discarded.
  3. It waits for the wake-up or `next_or_queued(cancel)`. A wake-up only starts the next pass. Texts go through `deliver` as after an interrupt. A quit, a closed channel or `cancel` returns `None`.

  The supervisor's own wait is not called for this reason. When the supervisor refuses every text the person sent (`deliver` returns an empty list, line 210), the loop goes round: a refused message is no go-ahead, and the next pass registers and checks again. `finish_wait` clears the go-ahead and counts the wait as finished on every return.
- **Why the order.** The session decides to wait (`plan_stop`, 4e) and only then calls the inbox, and the chat handles keys on another task. An answer can land between the two. Given before step 1, it is found by step 2. Given between steps 1 and 2, step 2 finds it. Given after step 2, the enabled future is woken. No point is left where it wakes nobody.
- **Who gives it.**
  - `try again` gives it only when `lead_paused()` is `Some(cause)` for the cause of that row. A task's limit cannot release a lead paused because sign-in ended. If the chat has yet to see the lead stop, that stop can raise the prompt again.
  - The key choice (4g) gives it for the lead's displayed cause, or for the row's cause if no pause is displayed. If the lead's pause reaches the chat after the choice, `on_lead_stop` gives that wait its own cause. `plan_stop` itself covers a choice made while the request was in flight (4e).
- **Which wait.** A go-ahead for a displayed pause belongs to that wait alone. If the wait has already ended, `give` drops the answer even if the lead is waiting again for the same cause. With no pause displayed the answer is kept for the next plan wait. Only a matching cause can take it, and it never carries over to a second wait.
- `App::on_live`, a new arm before the catch-all for other pauses (line 805): for `Paused(Pause::PlanStopped(class))`:
  - close the open answer as other pauses do; `interrupting` is false;
  - a send-now that was waiting is sent, as at an end of turn (752 to 756); otherwise the chat is ready unless queued messages will resume the lead (757 to 761);
  - read the hook's cause for a sign-in; `on_lead_stop`, which also marks the lead as paused now; write the note; journal the lead's stop (`Controls::record`, Task 4f.4);
  - the notice: `the lead is paused: ChatGPT plan limit reached. Tab answers. A message tries again.` (or `ChatGPT sign-in ended`). The notice is written whether or not a prompt was raised, so a paused lead is never silent. When no row is up for the cause (it was dismissed, or the key was chosen), `Tab answers.` is left out.
- `App::on_live`, in the arm for `LiveEvent::Resumed` (line 807): `on_lead_resumed`.
- `Chat::start` gives the prompt the inbox's `plan_go()` before the inbox goes to the session (near line 574).

**Tests.**

- In `chat_inbox.rs`'s tests, beside the two there:
  - `a_plan_stop_waits_for_the_go_ahead_a_message_or_a_quit`: the wait is pending; `give(PlanCause::PlanLimit)` ends it with an empty list. A message ends it with that message. A quit ends it with `None`.
  - `a_plan_stop_takes_messages_queued_while_the_lead_worked`: a queued message ends the wait at once, with that message.
  - `a_go_ahead_given_just_before_the_wait_is_not_lost` (D27): `give(PlanCause::PlanLimit)` is called, and only then `wait(Pause::PlanStopped(PlanLimit))`. The wait returns `Some` of an empty list, under a timeout. A second wait is pending: the go-ahead was taken, so one go-ahead ends one wait. **It fails first** against a wait that only awaits `notified()` after a `notify_waiters`: that one hangs until the timeout.
  - `the_lead_does_not_hang_when_the_answer_lands_between_its_stop_and_its_wait`. This is the gap itself, with a real session. The session is built from the dependencies `launch` builds (`tests.rs:77`), with a plan provider scripted `PlanLimit` and then an answer. Its inbox is a small wrapper written in the test around a real `ChatInbox`: the wrapper's `wait`, the first time it is called with `Pause::PlanStopped`, calls `plan_go().give(PlanCause::PlanLimit)` and only then calls the real `wait`. So the go-ahead lands after the session decided to wait and before the inbox is waiting. Then, under a timeout: the second request is sent, with the first's messages, and the outcome is `Completed`. No message was sent to restart the lead.
- In `plan_prompt/tests.rs`:
  - `a_plan_lead_pauses_and_a_message_tries_again`: a lead built with `FakeProvider::on_plan()`, attended; script: a `PlanLimit` error, then an answer. After the first message: the chat is not busy; the row is up; the note says `The lead is paused.`; the notice is the text above. A second message: the lead's second request holds both messages; the answer is shown; the chat is ready.
  - `a_second_stop_of_a_paused_lead_raises_nothing_new`: the script fails twice: after the second message the note is in the transcript once and the row is the same.
  - `esc_does_not_arm_an_interrupt_while_the_lead_is_paused`: Esc while paused and the row out of front; then a message: the retried request is not interrupted.
  - `a_quit_while_the_lead_is_paused_ends_the_session_as_paused`: `/quit` ends the session's task with `Paused { PlanLimit }`.

**Run:** `cargo test --locked -p fusor-tui --lib -- chat_inbox:: plan_prompt::`.

### Task 4f.4: `not now`, `try again`, the journal, `/status` and `/sidekick`

**Files:** `plan_prompt.rs`, `commands.rs`, `fusor-supervisor/src/reconcile.rs`, `fusor-supervisor/tests/reconcile.rs`.

**Change.**

- `Controls::record(&self, e: &JournalEntry) -> Result<(), String>`: with no supervisor, `store.journal_append(&self.lock, e)`, as `switch_mode` writes (`commands.rs:351` to `354`). With one, the supervisor's matching method (4c). The methods of 4c journal their own entry, so `record` is for a lead's stop and for `NotNow`.
- `plan_prompt::run(app, act)`:
  - `NotNow(cause)`: `record` the answer; a failed write is a notice and the row is dismissed all the same; note `ChatGPT plan: not now`.
  - `TryAgain(cause)` calls `reopen_plan_delegation(cause, PlanAnswer::TryAgain)` with a supervisor and `record` without one. A failure is a notice and the prompt stays pending. On success call `answered(cause)`. Give the go-ahead only if `lead_paused()` was `Some(cause)`. Keep the notice for any other pause. The note reads `ChatGPT plan: trying again`.
- `plan_prompt::status_lines(app) -> Vec<String>`, added at the end of `status`: nothing without hooks; else one line per cause that stopped: `not answered`, `not now`, or `trying again`.
- `plan_prompt::bring_back(app)`: `bring_back`; with nothing to bring back, the note `No ChatGPT plan prompt is waiting. /model changes the lead's model.`
- `commands::run`: `"/sidekick" if app.ctl.as_ref().is_some_and(|c| c.plan_hooks.is_some()) => plan_prompt::bring_back(app)`. The name is not added to `COMMANDS`.

**A lead-only journal must stay a lead-only journal.** `has_supervisor_records` in `reconcile.rs` leaves out `PlanAccessAnswer` and `PlanAccessStopped` with no tasks, as it does mode changes and folder trust. A stop naming a task still counts. `tests/reconcile.rs` checks both cases.

**Tests,** in `plan_prompt/tests.rs`:

- `after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again` (spec), the chat's half, with a lead on the plan and no supervisor. Script: `PlanLimit` twice, then an answer. After the first stop: quiet Tab, quiet `b`: the row holds `https://chatgpt.com/settings/usage`. Quiet `t`: the journal holds `PlanAccessAnswer { PlanLimit, TryAgain }`; the row is gone; the lead's request is sent again with no new message. It stops again: the note is written a second time and the row is back. Quiet Tab, `b`, `t` again: the answer is shown.
- The same name in `panel/tests.rs`, for the integrator, with a supervisor and a sidekick on the plan: `t` calls `reopen_plan_delegation`; `plan_stops().closed` is empty; a second stopped task brings the row back.
- `try_again_gives_the_go_ahead_only_to_a_lead_the_chat_saw_stop`: a key lead that is working, and a `PlanStops` with one `PlanLimit` stop of a task. Quiet Tab, `b`, `t`: the inbox holds no go-ahead (read through a test-only `PlanGo::is_given`). With a plan lead paused at the limit, the same keys release that wait and the lead's request is sent again.
- `each_answer_and_a_leads_stop_are_journalled`: with no supervisor: a lead's stop writes `PlanAccessStopped { cause, tasks: [] }`; `not now` writes `NotNow`. No entry is written for `b`.
- `not_now_changes_nothing_but_the_row`: after `not now`, no request is sent, the lead stays paused, and a message still tries again. That message's request goes to the plan provider again; when it stops again the notice is shown without `Tab answers.` and no second note is written.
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
cargo test --locked -p fusor-tui --lib -- plan_prompt:: chat_inbox:: commands:: approvals:: landings:: quit::
cargo test --locked -p fusor-code --bin fusor -- chatgpt:: tui_cmd::
git status --short -- Cargo.toml Cargo.lock crates/fusor-policy crates/fusor-store crates/fusor-agent crates/fusor-provider crates/fusor-protocol crates/fusor-supervisor ':!crates/fusor-supervisor/src/reconcile.rs' ':!crates/fusor-supervisor/tests/reconcile.rs' crates/fusor-tui/src/models.rs crates/fusor-tui/src/approvals.rs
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
2. In `on_key` of `app.rs`, the row's lines come after the approval prompt, the overlay and the popup, and before the landing. They take no key while the landing asks to revert. They use the `quiet` computed before this key was counted (line 265). Every branch that handles a key press before those lines calls `leave_front`, and so do `prompt_shown`, `on_paste` and the three places an overlay or dialog opens. Remove the call from `prompt_shown` for a moment: `an_approval_takes_the_row_out_of_front` fails. Restore it.
3. The plain and usage rows take no answer with `quiet` false. Even `n` just after Tab starts the quiet second over. `a_quick_n_after_tab_restarts_the_pause_before_not_now` checks it.
4. Nothing in `plan_prompt.rs`, `app.rs` or `chat_inbox.rs` runs an `Act` except from `on_key`. No timer, no `Drop`, no path from a live event or a poll gives one.
5. The prompt's code never cancels, interrupts or waits on the lead. `git grep -n "interrupt\|cancel" crates/fusor-tui/src/plan_prompt.rs` prints nothing outside comments and tests.
6. Each pass enables the `notified()` future before checking the cause, without awaiting anything in between. `give` stores the cause before it calls `notify_waiters`. Every return clears it. A wake-up alone cannot end the wait. `a_limit_go_ahead_never_releases_a_sign_in_wait` checks both an early go-ahead and one given during the wait.
7. `/sidekick` is behind the hooks check. `COMMANDS` still has twelve entries.
8. Read the notes and the rows by eye against section 7 and corrections 3 to 6.
9. Nothing under "4f: out of scope" appears in the diff.

---

# Part 4g: the key choice

**Base:** `main` after 4f merges **and after the picker's part 2e** ("Merge order": this is the one part that waits for that track). **Estimate:** about 1,120 changed lines (about 340 of code, about 780 of tests), up to the 1,300 stop. If it passes 1,300 the builder stops and reports; the cut would be between Tasks 4g.3 and 4g.4. **Needs from the integrator:** one test with a supervisor; where 2e left `Controls.providers` and its two calls of the builder.

## 4g files

| File | Change |
|---|---|
| `crates/fusor-tui/src/lib.rs` | `PlanHooks` keeps the key builder private. `TuiLaunch.key_before`, `ChatEnd.key_chosen`, `Ended.on_plan` and `Ended.key_chosen`, `TuiText.budget_note`. `Chat::start` puts the session's `access_switch()` in `Controls` and writes the note of Task 4g.4. `Ended::write_end` prints the budget note. `on_event` clears the drawn flag on resize. `draw_inner` withdraws a confirmation that does not fit. `draw` sets the flag after a successful frame and flush. |
| `crates/fusor-tui/src/app.rs` | Check the offer again on a key. Guard an approval that takes the row's place. |
| `crates/fusor-tui/src/chat_inbox.rs` | Test the key choice between the lead's stop and its wait. |
| `crates/fusor-tui/src/commands.rs` | `Controls.access`. `Controls.openai_key`. `Controls::lead_provider`, and the two calls of the builder that 2e made go through it. |
| `crates/fusor-tui/src/plan_prompt.rs`, `plan_prompt/tests.rs` | The offer; `k`; the confirmation, its note, its plain and marked texts, its drawn flag and its withdrawal; the handler; the notes; the `/status` line; `moved_before`; the guard test; tests. |
| `crates/fusor-tui/src/render.rs` | The room reserved for an open confirmation in `render_cursor` (131 to 365). `confirm_fits`, beside `prompt_fits` (474). Two tests. |
| `crates/fusor-tui/src/tests.rs`, `panel/tests.rs` | `key_before: false` in the two `TuiLaunch` literals. `test_text` supplies `budget_note`. Tests in `panel/tests.rs` cover the choice and a refusal. |
| `crates/fusor-code/src/chatgpt/source.rs` | `plan_hooks`, which builds `fusor_tui::PlanHooks` from a source and a key provider. One test. The guard test's list gains one statement. |
| `crates/fusor-code/src/tui_cmd.rs` | `chat` gets the hooks from `plan_hooks` and gives `TuiText` its `budget_note`. The loop passes the last chat's choice to the next launch as `key_before`. |
| `crates/fusor-supervisor/src/plan_access.rs` | Remove the test gate on `use_openai_key`, `PlanState::key_chosen` and their imports. Keep the refusal texts fit to show in the chat. |

`session.rs`, `launch.rs` and `headless.rs` do not change.

## 4g tasks

### Task 4g.1: the hooks, from launch to the chat

**Change.**

- `PlanHooks::new` takes the cause hook and an optional key builder. `has_key` says whether it holds one. Only the confirmed answer gets the builder through `plan_limit_key_hook`. The hooks exist only for a launch on the plan, so this closure does too (D22).
- `chatgpt/source.rs`: `pub(crate) fn plan_hooks(source: &PlanSource, key: Option<KeyProvider>) -> fusor_tui::PlanHooks`. Its `cause` hook calls `source.cause()` and maps each `Cause` (lines 27 to 35) to the `SignInCause` of the same name, by a `match` on the value. The module's rules hold: no printing, no logging, no text of an error.
- `tui_cmd.rs`: `chat` already keeps the launch's source (`let plan = launch.plan.clone();`, line 221). Under it, before the launch's fields are moved into `TuiLaunch`: `let plan_hooks = plan.as_ref().map(|s| crate::chatgpt::source::plan_hooks(s, launch.openai_key.clone()));`. With `Launch.plan` always `None`, the hooks are always `None`, and `launch.openai_key` is `None` too.
- The guard test's `MENTIONS` (`source.rs:1573` to `1581`) gains that statement of `tui_cmd.rs`: each line the formatter leaves of it that names the module or reads the field, written as the code has it. The array's length changes with it. Nothing else in that test changes: `plan: None` is still once in `launch.rs`.
- `Controls.access: AccessSwitch`, from `session.access_switch()`, beside `switch` (`lib.rs:690`).
- `Controls.openai_key: Option<Arc<dyn Provider>>`, `None` at the start of every chat: the key provider the person chose in this chat.
- `Controls::lead_provider(&self, p: ProviderId) -> Result<Arc<dyn Provider>, String>`: when `p` is OpenAI and `openai_key` is set, that provider; else `(self.providers.build)(p)`. **It is the only place in `fusor-tui` that calls the builder.** The two calls the picker's 2e made, in `change_model` and in `request_change`, become calls of it. Nothing else in those two functions changes.

**Test,** in `source.rs`'s tests:

- `the_hooks_report_the_sources_cause_as_a_closed_value`: for the records of `the_cause_follows_the_ended_reason_not_its_text`, after a `current()` that stops, the hook gives the matching `SignInCause`. After a token is handed out, it gives `None`. With no key provider, `key` is `None`. With one, calling it returns the provider the test gave, and nothing called it before the test did.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::`.

### Task 4g.2: the choice, the confirmation and the handler

**Files:** `plan_prompt.rs`, `app.rs`, `lib.rs`, `render.rs` and the tests in the file table.

**Change.** "The central design", part 5.

- `offers_key(app) -> bool`: the hooks hold a key provider; the lead's model, when at OpenAI, has a price row; the sidekicks' model, when at OpenAI, has one. Read from `Controls.model`, `Controls.sidekick` and `ctl.switch.prices()`.
- The limit prompt's row lists `[k] use my API key` only when `offers_key`. `on_key` takes `offer: bool`: with it false, `k` is a stray key.
- A new state, `Confirm`, entered by a quiet, plain `k`.
  - **Entering it writes the full confirmation into the transcript** as a note, the text of part 5, each time.
  - The row reads `Use metered API key? [y] then Enter [n]o`. A plain `y` after a quiet second with that row drawn changes `Confirm` to `Marked`. The row now reads `Yes, metered API key. Enter to confirm`.
  - Only a plain Enter after another quiet second with the marked row drawn gives `Act::UseKey(cause)`. Any other key clears the mark, even when swallowed. Esc, Enter without a mark and a quiet `n` give `NotNow`. A stray key after a quiet second leaves the front and goes to the draft.
- **Room is reserved for the open confirmation** (D30; central design, 5), in `render.rs`.
  - `render_cursor` wraps the confirmation's row at the area's width into lines of its own, apart from the landing's lines, where 4f put the plain row. With no confirmation open there are none, and every size below is today's.
  - Their count is added to `reserved` (line 174), so the status leaves them room. It is taken from `available` (line 189) before the draft's rows (194), the panel's capacity (202) and the control rows (231) are sized. So the panel and the landing get what the confirmation leaves, not the other way round.
  - They are drawn in rows of their own, directly above the draft and below the landing's row, the popup and the file list. `render_bottom` is not given them, so it cannot drop them.
  - `pub fn confirm_fits(app: &App, area: Rect) -> bool`, beside `prompt_fits` (line 474): whether the draw would give every line of the confirmation a row. It is false when the area fails the draw's own size check (line 133); when an approval prompt, the picker or the quit dialog would be drawn in its place; and when fewer rows than the confirmation has lines are left above the status. The draw and this function size the rows with one shared function, so they cannot disagree.
- **Each press needs its row drawn** (D30), in `plan_prompt.rs` and `lib.rs`.
  - The prompt's state gains one flag, `confirm_drawn`. Entering `Confirm` or `Marked` clears it.
  - `draw` clears the flag first. Before flushing the transcript, `draw_inner` closes a confirmation whose offer is gone and calls `withdraw_confirm` for one that does not fit. Only after a successful draw and flush does `draw` set the flag for a whole row. It starts a quiet second when the row first appears or returns.
  - `on_event` clears the flag on `Event::Resize`. Neither `y` nor a confirming Enter can act before the next frame.
  - `withdraw_confirm`: `leave_front`, then the transcript note of part 5: `The API key confirmation does not fit in this window, so it was closed. Nothing changed. Make the window larger, then press Tab and k.` The slot stays `Pending`. Nothing is journalled: it is not an answer.
  - With the flag clear, `on_key` swallows a `y` in `Confirm` or a plain Enter in `Marked` without changing the state. Esc in either state and Enter in `Confirm` decline at once. `n` always needs a quiet second.
  - The chat draws only on its tick, when something changed (`lib.rs:1091` to `1095`), so two keys can arrive with no frame between them. The flag ties each press to the frame it answers.
- **`leave_front` drops both `Confirm` and `Marked` as it drops `Usage`,** and clears the flag. So everything that takes the row out of front (4f: an approval that appears, a paste, the picker, its warning, the quit dialog, any key handed elsewhere) also ends an open confirmation. A later `y` finds a plain row out of front and is typed into the draft.
- `run`, for `UseKey(cause)`, in this order:
  1. check `offers_key` again; if it no longer holds, leave the front and show a notice;
  2. call the hook; an error is the notice `Could not use the API key: <error>. OpenAI stays on your ChatGPT plan.`;
  3. with a supervisor, `use_openai_key(cause, provider.clone())`; without, `Controls::record` of `PlanAccessAnswer { cause, UseKey }`; an error is the notice `Could not record the choice. OpenAI stays on your ChatGPT plan.`, and nothing else happens;
  4. `Controls.access.to_key(provider.clone())`, always, whatever the lead's model is now: the session keeps it and applies it to OpenAI only (4e);
  5. `Controls.openai_key = Some(provider)`, so `lead_provider` returns it for OpenAI from now on;
  6. mark the key as chosen and clear all prompts. Give the go-ahead for `lead_paused().unwrap_or(cause)` (D27, Task 4f.3).
  7. the note of part 5, with its sentence about a paused task when the supervisor's stops name one that is still paused.
- `on_stops` and `on_lead_stop` already raise nothing once the key is chosen; a late task's stop is the note `Task t3 was still on your ChatGPT plan and has paused (ChatGPT plan limit reached). New tasks use your API key. The lead may cancel it and delegate again.`
- `status_lines`: `ChatGPT plan: limit reached; you chose your API key for the rest of this session`.

**Tests,** in `plan_prompt/tests.rs`. The lead is `FakeProvider::on_plan().with_id(ProviderId::OpenAi)` at a model with a price row in the test's table. The key provider is a second scripted provider with the same id, not on the plan; the hook counts its calls. **To confirm, draw the question after `k`, pause, press `y`, draw the marked row, pause again and press Enter.**

- `no_default_enter_esc_or_stray_key_selects_the_api_key` (spec). With the limit prompt up, each of these leaves the hook uncalled, the key provider with no request, the journal with no `UseKey` and the `/status` line without `API key`:
  - Enter, Esc and `n` with the row out of front (they go where they go today);
  - Tab, then Enter; Tab, then Esc;
  - `k` with the row out of front (it is typed into the draft);
  - Tab and `k` with no pause between;
  - quiet Tab, quiet `k`, then Enter; then again with Esc; then with a quiet `n`; then with `x`;
  - quiet Tab, then `ky` typed as a word;
  - quiet Tab, quiet `k`, then `y` with no pause;
  - quiet Tab, quiet `k`, `pause()`, then `y` with no frame drawn since `k`: the `y` is swallowed, the draft is empty and the confirmation is still open;
  - quiet Tab, quiet `k`, a frame drawn in a window too small for the confirmation, `pause()`, then `y`: the `y` is in the draft, because the draw withdrew the confirmation;
  - quiet Tab, quiet `k`, a frame drawn that shows it, then a resize event, `pause()`, then `y` before the next frame: the `y` is swallowed;
  - **the approval sequence:** quiet Tab, quiet `k`, so the confirmation is open; an approval prompt appears; a quiet `y` answers it; `pause()`; one more `y`. The approval was answered yes. The second `y` is in the draft. The row is the plain limit row, out of front. After that, a quiet Tab and a quiet `y`: `y` is a stray key, because the confirmation must be opened again with `k`;
  - **the same with a paste in place of the approval:** quiet Tab, quiet `k`, a paste of any text, `pause()`, `y`;
  - the same with the picker opened and closed, with its warning opened and closed, and with the quit dialog opened by Ctrl+D and closed by Esc, each followed by `pause()` and `y`;
  - a paste of `ky\n` at every one of those states (`on_paste`, `app.rs:673`);
  - the chat ending, by `/quit` and by a closed input stream, with the confirmation open.
- `the_key_is_used_only_after_the_person_chooses_it_and_its_cost_is_metered` (spec). Script on the plan provider: a `PlanLimit` error. Then quiet Tab, quiet `k`: the row is the short confirmation and holds `metered`; the transcript holds the full confirmation once, with `OpenAI bills the key per token`, `dollar budgets count it` and `providers.openai.auth`. A quiet `y` marks the row and leaves the hook uncalled. After a draw and a quiet Enter the hook was called once; the journal holds `PlanAccessAnswer { PlanLimit, UseKey }`; the lead's request goes again, to the key provider; the plan provider gets no further request; the `model_turn` record has no `billing` key and a `cost_usd` above zero; the meter's `spent` equals it; the note of part 5 is in the transcript; `/status` has the key line. With a budget below that cost, the next request is not sent: the budget counts again.
- `the_confirmation_is_whole_on_a_narrow_and_on_a_short_terminal`, in `render.rs`'s tests, with their `draw` and `rows` helpers (the `draw` helper gains a width). **The panel is full:** the app has eight tasks, more than `panel::MAX_ROWS` (6), so the panel asks for all its rows. A held landing is up as at line 807, and at 40 columns its row wraps to two lines; the test asserts that it does. The draft has three lines. The confirmation is open.
  - Drawn at 40 columns and ten rows (`LIVE_HEIGHT`, line 19): one drawn row reads `Use metered API key? [y] then Enter [n]o`, whole, and it is the row directly above the draft. `confirm_fits` is true.
  - The same at 40 columns and every height from 3 to 16, the height a delegating chat's live region has (`LIVE_HEIGHT` and `MAX_ROWS`): the row is drawn whole each time.
  - Drawn at 40 columns and ten rows with the row left out of the app, for contrast, nothing holds `[y] then Enter`.
  - **It fails first.** With the confirmation's lines put above the landing's and nothing reserved, as 4f draws the plain row, the frame at ten rows does not hold `[y] then Enter`. The task list below the status rows leaves one row above the draft and the landing's last line takes that one.
  - The transcript holds the full confirmation note, and wrapped at 40 columns every word of it is there.
  - With no drawing: the row's text is at most 40 characters and holds `metered`.
- `confirm_fits_says_what_the_draw_does`, in `render.rs`'s tests. For each width of 20, 30, 38, 40 and 80, each height from 1 to 16, with no task, three tasks and eight, with and without a held landing, and with a draft of one line and of three: `confirm_fits` is true exactly when the drawn frame holds every line of the wrapped confirmation, whole, in order, on rows that follow one another. The test asserts that both answers occur: at 20 columns the row wraps, and some heights cannot hold it.
- `the_key_is_accepted_only_while_its_confirmation_is_drawn` (D30). A lead paused at the limit, the key offered.
  - Quiet Tab, quiet `k`. No frame is drawn. `pause()`, `y`: the hook was not called, the journal has no `UseKey`, and the confirmation is still open. Then a frame is drawn in a window that holds it; a quiet `y`, a draw and a quiet Enter use the key, as in the test above.
  - Quiet Tab, quiet `k`, then a frame drawn at 20 columns and 2 rows, where the row cannot be whole. After the draw: the row is the plain limit row, out of front; the transcript holds the withdrawal note once; the slot is still pending; the journal has no new entry. `pause()`, `y`: the `y` is in the draft and the hook was not called. In a larger window, quiet Tab, quiet `k`, a frame, quiet `y`, a frame and quiet Enter use the key.
  - Quiet Tab, quiet `k`, a frame that shows the row, then `Event::Resize` through `on_event`, `pause()`, `y`: nothing. After the next frame a quiet `y` marks the row. After another frame a quiet Enter confirms.
  - Quiet Tab, quiet `k`, a frame that shows the row, then a second draw at the small size: the confirmation is withdrawn, though it was drawn before.
- `a_key_confirmed_between_the_leads_stop_and_its_wait_is_not_lost` (D27), beside the test of the same gap in `chat_inbox.rs` (Task 4f.3) and built the same way: a real session on the plan provider, scripted `PlanLimit`, with the wrapper around a real `ChatInbox`. The wrapper's `wait`, the first time it is called with `Pause::PlanStopped`, does what the handler's steps 4 and 6 do, `access_switch().to_key(key)` and `plan_go().give(PlanCause::PlanLimit)`, and only then calls the real `wait`. So the key is confirmed after `plan_stop` found no key client due and before the inbox is waiting. Then, under a timeout: the next request reaches the key provider, with the same messages, and is priced; the plan provider gets no further request; the outcome is `Completed`; no message was sent. **It fails first** against a go-ahead that is only a wake-up: the lead waits until the timeout.
- `the_key_choice_needs_a_key_and_a_price_row_for_every_openai_model_in_use` (spec). The row has no `[k]`, and a quiet `k` is a stray key, in each case: hooks with no key provider; a lead at an OpenAI model with no price row; a sidekick model at OpenAI with no price row (set `Controls.sidekick`). With a lead at Anthropic and a priced OpenAI sidekick, it is offered, and after `y` and Enter the lead's access handle holds the key provider, the lead's next request still goes to its Anthropic provider, and `on_plan()` is unchanged.
- `after_the_key_choice_no_openai_request_of_the_lead_goes_to_the_plan` (the requirement of part 5). The chat's builder is a closure that returns the plan provider for OpenAI and counts its calls, as launch's would under plan access.
  - **A lead at another provider.** A lead at Anthropic; a plan sidekick model; the person chooses the key. Then `/model` to an OpenAI model with a price row, confirmed through the warning. `lead_provider(OpenAi)` returns the key provider and the builder was not called for OpenAI after the choice. At the next turn the lead's request reaches the key provider and not the plan provider, and its record has no mark.
  - **A change that was already waiting.** The same lead asks for the OpenAI model first, so the waiting change carries the plan's client, and then chooses the key. At the next turn the request reaches the key provider.
  - **Before the choice,** for contrast: the same `/model` reaches the plan provider and its record is marked.
- `the_key_choice_ends_with_the_session_and_is_not_replayed_on_resume_or_clear` (spec), the chat's half. After `y` and Enter, the chat ends. A new chat is started on the same store, resuming the same session, with a fresh plan provider and fresh hooks: its first request goes to the plan provider and is marked; `key_chosen()` is false; `/status` has no key line; the hook was not called again; `Controls.openai_key` is `None`. The test's `~/.fusor` holds no `settings.json`. The note of Task 4g.4 is in the new chat's transcript.
- `a_failed_build_or_a_failed_record_changes_nothing`: a hook that returns an error: the notice, no journal entry, the lead still paused, the prompt still pending. A journal that cannot be written (the session's `journal.jsonl` made read-only, as `fusor-supervisor/tests/supervisor.rs:1330` does): the second notice, the lead's access handle was given nothing, and `Controls.openai_key` is `None`.
- `after_the_key_a_late_stop_is_a_note_not_a_prompt`: after `y` and Enter, a `PlanStops` with a new stop writes the note and shows no row.
- `the_note_after_the_key_choice_names_a_paused_task`: with a supervisor's stop for `t3` still paused, the note after `y` and Enter ends `Task t3 stays paused. The lead may cancel it and delegate again.` With no paused task it has the first two sentences only.
- In `panel/tests.rs`, for the integrator: `the_key_choice_moves_new_delegation_and_a_paused_lead`: a delegating chat; a sidekick on the plan stops; quiet Tab, `k`, `y` and Enter, each after its own pause: `use_openai_key` journalled `UseKey`; the next delegated task's requests reach the key provider; the paused task is still paused.

**Run:** `cargo test --locked -p fusor-tui --lib -- plan_prompt:: render::`.

### Task 4g.3: the guard

**Test,** in `plan_prompt/tests.rs`:

- `only_the_confirmed_answer_moves_openai_to_the_key`. It reads, at run time, every `.rs` file under `src` of `fusor-agent`, `fusor-supervisor`, `fusor-tui` and `fusor-code`, found from `CARGO_MANIFEST_DIR`. It leaves out files named `tests.rs`, directories named `tests`, and in each file the text from its last `#[cfg(test)]` on. It drops comment lines.

  *Nothing else moves a request to the key:*
  - `use_openai_key(` appears on exactly two lines: its definition in `fusor-supervisor/src/plan_access.rs`, and one call in `fusor-tui/src/plan_prompt.rs`;
  - `.to_key(` appears on exactly one line, in `fusor-tui/src/plan_prompt.rs`; `fn to_key(` appears once, in `fusor-agent/src/session.rs`;
  - in `plan_prompt.rs`, both calls are inside the one function that handles `Act::UseKey`, and `Act::UseKey` is built on exactly one line, in the `Marked` state's arm for Enter. The `Confirm` state's arm for `y` sets the mark;
  - the key provider's closure is called on exactly one line of `plan_prompt.rs`, in that same function; no file of `fusor-code/src` outside `chatgpt/` calls `openai_key`: it is built once, cloned, and tested for presence;
  - in `fusor-code/src/launch.rs`, `key_provider(` is called on exactly one line, and while that file holds `plan: None` the line reads `key_provider(None,` (D22).

  *After the choice, nothing puts an OpenAI request back on the plan. Every writer of the three cells is pinned:*
  - **the session's provider:** in `fusor-agent/src/session.rs`, a line that assigns the field (`self.provider = `) appears exactly once, and it is inside `fn set_provider`, on the line that reads `self.provider = self.access.over(`. The struct literal in `open` is the only other place the field is given a value, and it is matched by its own text, `provider: deps.provider`, once;
  - **the handle:** in `session.rs`, the key slot of `AccessSwitch` is written on exactly one line, inside `fn to_key`, and no line takes a value out of it (`.take()` does not appear in the `impl AccessSwitch` block);
  - **the supervisor's map:** in `fusor-supervisor/src`, the field is built once, in the `Supervisor` literal of `open` (`providers: `, one line). Every statement that locks it (`lock(&self.providers)`) only reads an entry with `.get(`, except one, which is inside `fn use_openai_key`. So the walk counts the locking statements, and all but that one hold `.get(`;
  - **the chat's builder:** in `fusor-tui/src`, the call of the builder (`providers.build)(`) appears on exactly one line, inside `fn lead_provider` in `commands.rs`; `openai_key = Some(` appears on exactly one line, in the function that handles `Act::UseKey`; `openai_key = None` appears nowhere, and `openai_key: None` once, in the `Controls` literal of `Chat::start`.

  *The walk is not empty:* it found `session.rs`, `plan_access.rs`, `plan_prompt.rs`, `commands.rs`, `launch.rs` and `tui_cmd.rs`.

**From 4c's review, for this task:**

- **This part removes the gate on `use_openai_key`.** 4c put the method, `PlanState::key_chosen` and the imports only they use behind `fusor-supervisor`'s `test-util` feature, so that no production build could call it before its confirmed caller and this guard exist. The pull request that adds the one call in `plan_prompt.rs` and this source-walk test removes every such `cfg` from `plan_access.rs`, in the same commit. Until then a call from `fusor-tui` or `fusor-code` does not compile.
- **The walk of the supervisor's map must count statements, not lines.** The two readers that 4c's review named (`plan_refusal` in `plan_access.rs`, and the session start in `supervisor.rs`) have `lock(&self.providers)` on one line and `.get(` on the next. A walk that looks for both on one line would miss them. The fix round added a third reader, inside `use_openai_key` itself (the check that there is a plan to leave), with both on one line; so `fn use_openai_key` holds two locking statements, one that reads and the one that writes.
- **The handler must expect a refusal when OpenAI is already metered.** `use_openai_key` now returns an error, and journals nothing, when the map's OpenAI entry answers `Metered`. The handler treats it as any other failure of the call.

**Run:** `cargo test --locked -p fusor-tui --lib plan_prompt::`.

### Task 4g.4: the note at a later launch, and the budget stop's words

**Files:** `plan_prompt.rs`, `lib.rs`, `tui_cmd.rs`, `plan_prompt/tests.rs` and the test literals in `tests.rs` and `panel/tests.rs`.

**The note** (correction 20; "Decided with this plan", item 10).

- `plan_prompt::moved_before(store: &SessionStore, id: &SessionId) -> bool`: whether the session's journal holds a `PlanAccessAnswer` whose answer is `UseKey` (`read_journal`, `fusor-store/src/journal.rs:46`). A journal that cannot be read gives `false`. The lookup returns only a bool for the note.
- `TuiLaunch.key_before: bool`: the chat before this one in the process ended with the key chosen.
- `ChatEnd.key_chosen: bool`, from `PlanPrompt::key_chosen()` when the chat ends. `tui_cmd`'s loop keeps it in a variable beside `pending` and `chat` passes it as the next launch's `key_before`. It is overwritten by every chat, so the note follows only the chat that chose the key.
- In `Chat::start`, after the session is opened: **only when `plan_hooks` is `Some`**, and `key_before` is true or the launch resumes a session (`resume` is `Some`) for which `moved_before` is true, write one transcript note: `This session was moved to your OpenAI API key before; this launch uses your ChatGPT plan again.` With no hooks the chat skips this journal lookup.
- The note changes nothing else: no access, no prompt state, no hook call.

**The budget stop's words** (correction 21; item 8).

- `TuiText.budget_note: fn(&TurnOutcome, bool) -> Option<&'static str>`, given `output::budget_note` in `tui_cmd.rs`.
- `Ended` gains `on_plan: bool`, read from `Controls.access.on_plan()` when the chat ends, and `key_chosen`.
- `Ended::write_end` prints `fusor: session <id>: the spend limit was reached`. If the key was not chosen and `(text.budget_note)(o, ended.on_plan)` gives a text, the next line is `fusor: ` and that text. The budget check can stop the lead before it installs a key the person has chosen.

**Tests,** in `plan_prompt/tests.rs`:

- `a_launch_after_the_key_choice_says_it_is_back_on_the_plan`:
  - a chat with hooks that resumes a session whose journal holds `PlanAccessAnswer { PlanLimit, UseKey }`: the note is in the transcript once, and the lead's first request goes to the plan provider;
  - a chat with hooks, a new session and `key_before: true` (as after `/clear`): the note, once;
  - a chat with hooks, resuming a session whose journal has `NotNow` and `TryAgain` only, with `key_before: false`: no note;
  - `moved_before` is false for a journal with no answer and for a session with no journal.
- `a_key_launch_reads_no_journal_and_writes_no_note` (pin): a chat with no hooks that resumes a session whose journal holds `UseKey`, with `key_before: true`: no note. Its transcript's first rows equal those of the same resume at this part's base.
- `a_chat_that_ends_on_a_used_up_budget_says_plan_turns_stop_too`: a plan lead whose meter is already at its limit: the lines the chat's end prints are the session line and then `fusor: the dollar budget is used up; plan turns are stopped too`. After the key was chosen in that chat, and for a key lead, the second line is absent.
- `the_chat_reports_whether_the_key_was_chosen`: `ChatEnd.key_chosen` is true after `y` and Enter, false when the person marks the choice and then declines.

**Run:** `cargo test --locked -p fusor-tui --lib -- plan_prompt::`.

## 4g verification

**The builder runs:**

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-tui --lib -- plan_prompt:: chat_inbox:: commands:: render:: models::
cargo test --locked -p fusor-code --bin fusor -- chatgpt:: output:: stats:: tui_cmd::
cargo tree --locked -p fusor-code -e no-dev -f '{p} {f}' | grep fusor-provider
git grep -n "plan_openai\|PlanSource::new\|OpenAiProvider::plan" -- crates ':!crates/fusor-code/src/chatgpt' ':!crates/fusor-provider'
git status --short -- Cargo.toml Cargo.lock crates/fusor-policy crates/fusor-store crates/fusor-agent crates/fusor-provider crates/fusor-protocol crates/fusor-supervisor ':!crates/fusor-supervisor/src/plan_access.rs' crates/fusor-code/src/launch.rs crates/fusor-code/src/headless.rs
```

The `cargo tree` line shows no feature on `fusor-provider`. The last two commands print nothing.

**Left to the integrator:** the commit hook; the full suites of `fusor-tui` and `fusor-code`; the tests in `panel/tests.rs`.

After 4g merges nothing a person can reach has changed, and a launch on an API key holds nothing new in memory. Every sum, stop and prompt of section 7 is built, behind a `Launch.plan` that is still `None`.

## 4g: out of scope

- Everything in "Out of scope for all of step 4".
- Setting `Launch.plan`, or any command, flag or setting that selects plan access.
- Writing any setting. Replaying the journal entry: `moved_before` reads it for one note and nothing acts on it.
- Moving a sidekick that is already running. Moving the lead to another provider.
- The status line's `API key` (step 5).
- A way back to the plan within the session.
- Any edit of `change_model` or `request_change` beyond the call of the builder. Any edit of `models.rs`.
- A budget note for a sidekick's budget stop: that stop goes to the lead as today.
- Reserved room, or keys tied to the screen, for any row but the key choice's confirmation. The plain row, the usage step and a held landing's row are drawn as 4f and today's code draw them.

## 4g: how the reviewer checks it

1. `only_the_confirmed_answer_moves_openai_to_the_key` passes. Add a second call of `use_openai_key` anywhere in `fusor-tui/src` for a moment: it fails. Remove it. Build `Act::UseKey` from the `Row` state's `k` for a moment: it fails, and so does `no_default_enter_esc_or_stray_key_selects_the_api_key`. Restore it.
2. **The three cells.** Each of these, for a moment, makes the guard fail; restore after each:
   - a second line in `session.rs` that assigns `self.provider` directly;
   - a call of `(ctl.providers.build)(..)` in `change_model` in place of `lead_provider`;
   - a line in `fusor-supervisor/src` that replaces an entry of the provider map outside `use_openai_key`.

   And make `lead_provider` ignore `openai_key` for a moment: the first case of `after_the_key_choice_no_openai_request_of_the_lead_goes_to_the_plan` still ends on the key, because the session replaces the client, and the test fails only on the count of the builder's calls. Then make `Session::set_provider` assign `given` as it is: that test fails on the request's provider. Restore both. Each of the two holds alone; the plan asks for both.
3. In `run`, the order is: offer, build, record, lead, chat, state, note. The record comes before the lead's handle is touched. Swap the two for a moment: the second half of `a_failed_build_or_a_failed_record_changes_nothing` fails. Restore it.
4. `y` marks and Enter confirms only with `quiet` true. `a_word_starting_with_y_and_a_hasty_enter_cannot_choose_the_key` checks that another letter clears the mark and an early Enter leaves it unconfirmed.
5. Take the `Confirm` and `Marked` states out of `leave_front` for a moment: the approval sequence and the paste case of `no_default_enter_esc_or_stray_key_selects_the_api_key` fail. Restore it.
6. Make the confirmation's row the full sentence for a moment: `the_confirmation_is_whole_on_a_narrow_and_on_a_short_terminal` fails. Restore it. **The room.** Give the confirmation's lines to `render_bottom` with the landing's for a moment, with nothing reserved: the same test fails at ten rows with eight tasks. Restore it. **The keys.** Let `y` act with `confirm_drawn` clear for a moment: `the_key_is_accepted_only_while_its_confirmation_is_drawn` fails on its first case. Restore it. Take the clearing out of the resize arm: its third case fails. Restore it. `enter_requires_a_drawn_mark_and_a_plain_press` checks Enter before the marked row is drawn and after a resize. The flag is set in one place, after the draw and flush succeed, and `git grep -n "confirm_drawn = true" crates/fusor-tui/src` shows one line.
7. `moved_before` is called on one line, in `Chat::start`, behind the check for hooks. Its result reaches only the note.
8. `nothing_at_launch_builds_plan_access_yet` passes with one new statement in its list, the one of `tui_cmd.rs`. `launch.rs` is not in the diff.
9. `cargo build --release -p fusor-code` passes. `fusor --help` prints what it printed at this part's base. A chat started with an API key has no hooks: `/sidekick` is unknown, `/status` has no plan line, Tab does what it did.
10. Read the confirmation's note: it says `metered`, says who bills, says budgets count it, and names the setting. Read the row: it says `metered` and fits 40 columns.
11. Nothing under "4g: out of scope" appears in the diff.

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
