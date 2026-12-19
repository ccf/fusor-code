# Fusions, build step 3: the sidekick and the fusions

**Spec:** `docs/specs/2026-12-15-live-model-pairing.md`, "Build order", step 3. Read sections 1, 2, 4, 5, 6 and 9 in full before building. Steps 1 and 2 are merged. Their plans are `docs/plans/2026-12-15-fusion-picker-step-1.md`, `2026-12-16-fusion-picker-step-1c.md` and `2026-12-16-fusion-picker-step-2.md`. Where a plan and the merged code differ, the code wins.

**Base commit:** `503264b` on `main` (the merge of pull request 194, the sign-in track's part 4c). The plan was first written at `cb13457`, before 4c merged, and re-based after its review. Every reference into a file 4c changed was read again at `503264b`; the others were read at `cb13457`, and 4c did not touch them.

**Reviewed once.** An independent review asked for changes: six larger findings and four smaller ones. All ten are folded in below, and the rulings are under "Decided with this plan, shown to the owner". The text they changed has not had a review of its own. The review bot then left three findings on the pull request. All three were real, each named a class, and each class was swept through every part: D30 to D32, "What a choice cancels" and "What is true after a failure" hold the results, and rulings 23 to 25 the reasons. On the next revision the bot left two more. Both were real, and each class was swept: rulings 26 and 27 hold the results.

**What step 3 is.** Until now only the lead can change in a running session. Step 3 lets a person change the sidekick, and choose a fusion, which sets both. It adds the list of fusions with a range bar for each, the count of tokens the bar is drawn from, the screen that lists sidekicks, the question asked before the sidekick's work is sent somewhere new, and the rules for tasks that are running, waiting or paused when the sidekick changes.

**Step 3 is split in eleven parts.** An honest count is about 9,290 changed lines, tests included, before the usual overrun, and about 13,010 with it. About 2,420 of the 9,290 are code and about 6,870 are tests. The review's fixes added about 1,000 of them, the bot's three findings about 480 more, and its next two about 40. Each part is one pull request, but 3e, 3f and 3g, which are two each: the part's first task, then its second. Each builds and passes alone, on the merge commit of the part before it.

| Part | What | Code | Tests | Total | With the usual overrun |
| --- | --- | --- | --- | --- | --- |
| 3a | The table of fusions. The usage tally, fed by every session. One paragraph in the sign-in plan | about 295 | about 555 | about 850 | about 1,190 |
| 3b | The starting sidekick's record, and its one new line in a `stream-json` run. The tally rebuilt at a resume | about 165 | about 690 | about 855 | about 1,195 |
| 3c | The supervisor's sidekick can be replaced; the destination guard; the client; delegation reopened by a change | about 195 | about 580 | about 775 | about 1,085 |
| 3d | Each task's own model; the record; effort and its re-tuning; the counts of tasks | about 125 | about 740 | about 865 | about 1,210 |
| 3e | Waiting and paused tasks restart on the new sidekick, and the lead is told | about 180 | about 855 | about 1,035 | about 1,450, as two pull requests: about 210 and about 1,240 |
| 3f | The bar as functions (Task 12). The pair on the status line and in `/status`; the sidekick's effort follows the lead (Task 13) | about 345 | about 665 | about 1,010 | about 1,415, as two pull requests: about 530 and about 880 |
| 3g | `/model sidekick NAME`, its question, its note with the rates, the note at a resume | about 315 | about 685 | about 1,000 | about 1,400, as two pull requests: about 790 and about 610 |
| 3h | Select sidekick, opened by `/model sidekick`; the allowance marks | about 130 | about 360 | about 490 | about 685 |
| 3i | Choosing a fusion by typing; the question for two models, in its own area | about 260 | about 670 | about 930 | about 1,300 |
| 3j | Select fusion and its rows; the three screens joined | about 220 | about 640 | about 860 | about 1,205 |
| 3k | The range bar in the rows; the narrow layouts; a real terminal | about 190 | about 440 | about 630 | about 880 |

- **How tests are counted.** A test of a pure function takes 15 to 30 lines here. A test that runs a scripted session takes 35 to 50. A test that starts a supervisor takes 45 to 70. A chat test takes 30 to 50. The test columns use those sizes and the lists below: 156 new tests in all, and one existing test changed. The review's fixes added 17 and took one out. The bot's three findings added 8, and new cases in four tests that were already listed. Its next two added 1, and made the set-ups of five listed tests exact.
- **The last column** adds 40 per cent. Earlier parts of this work came in 30 to 50 per cent over.
- **The stop.** No pull request should pass about 1,300 changed lines. A builder whose part passes it stops and reports. The builder does not trim tests to fit. Three parts would pass it as one pull request, so each is two from the start. 3f: Task 12, then Task 13. 3e: Task 10, then Task 11; the machine's new event alone is sent by nothing, so Task 10 merges first. 3g: Task 14, then Task 15; after Task 14 the question can be about a sidekick and can be answered, and nothing opens it. 3i reaches the stop with the usual overrun. Its seam is inside Task 19: `Pick::Pair`, the pair's rows and its short form in `models.rs`, with their tests on the row function and on `layout`, can merge first, with nothing that opens them. The builder of 3i splits there as soon as its count nears the stop. In each split the first half names no function, type or field the second half adds, and each part says the one dead-code allowance its first half needs.
- **What can be built ahead.** Task 12 of 3f, the bar's functions, reads nothing of the supervisor or the chat. It can be built and merged at any time after 3a, while 3b to 3e are built. It was marked so when 3c to 3k all waited for the sign-in track's 4c; 4c has merged since, and Task 12 still need not wait for the supervisor's parts.

**Between the parts.** Every part leaves a session that works and says the truth.

- After 3a and 3b nothing a person can see in a chat has changed. A delegating session's log has one more record, and a delegating `-p --output-format stream-json` run prints it as one more line (correction 9).
- After 3c, 3d and 3e the supervisor can change its sidekick, and nothing can ask it to. The task panel shows each task's own model, which is still the one model.
- After 3f the status line and `/status` show the pair and, in `/status`, the sidekick's effort in use and the blended rate. Nothing can be changed yet but the lead. A change of the lead now re-tunes the sidekick's effort when it takes effect.
- After 3g `/model sidekick NAME` changes the sidekick, with its question.
- After 3h `/model sidekick` with no name opens Select sidekick.
- After 3i `/model SLUG` and `/model A+B` change both models, with one question.
- After 3j `/model` opens Select fusion. Each row shows the two models' list rates, and can be chosen.
- After 3k each row has its range bar, and everything is on.

**The rules the merged code set, which every part keeps.**

- The chat keeps no copy of the session's model-change state. The lead on screen comes from the session's events (`App::show_model`, `app.rs:709`). A waiting change is read from the session's handle at each use (`Controls::waiting`, `commands.rs:51`). Step 3 adds: the sidekick in use is read from the supervisor at each draw and each key, and the usage figures are read from the session's meter at each draw.
- A cost or a destination is never confirmed by a key not pressed for it. An answer counts only after a second with no key, and only while the question is drawn with every row that names a new destination (`models.rs:359`).
- A change to another destination always asks, and is refused by the session unless confirmed (`session.rs:883`). Step 3 adds the same for the sidekick, held by the supervisor.
- The client for a provider comes only from launch's builder (`SwitchRequest.provider`'s comment, `session.rs:351` to `359`).
- Nothing of the picker or the warning is left in the scrollback. The picker is at most 14 rows and scrolls (`PICKER_CAP`, `models.rs:27`).
- `crates/fusor-policy` is frozen. Do not touch it.

## Spec corrections needed

1. **Only fusions that can be chosen are listed.** The spec lists every bundled fusion and dims those with no price or no key. The picker is now at most 14 rows (the review of 2e), and the owner said on 2026-12-16 that there is no point in listing what is not current. This plan lists a fusion only when both models are current, both have a price row and both providers have a key. The pair in use is always listed. The spec's test `a_fusion_with_no_price_row_is_listed_and_cannot_be_chosen` becomes `a_fusion_that_cannot_be_chosen_is_not_listed_and_its_slug_says_why` (decision D3; ruling 1).
2. **A session with no supervisor opens Select lead, as today.** The spec dims its fusions and its Sidekick row. With delegation off there is nothing to choose on that screen, and the task that set this plan asks that such a session behave as before (D12).
3. **Enter still lasts for the session, and `s` is not offered.** The spec's mocks show the saving words. Its build order says they come with step 4. The subtitle stays `Enter uses your pick for this session only.` and the hint `enter use this session`.
4. **Three typed forms are built here, not in step 4.** The step 2 plan put `/model sidekick NAME` and `/model A+B` with saving, in step 4. The spec's step 3 tests include `a_slug_is_tried_before_a_model_name`, and under 10 rows the typed form is the only way to change anything. Step 3 builds `/model SLUG`, `/model sidekick NAME` and `/model A+B`, each for the session. `/model save`, `--fusion` and the `fusions` settings key stay in step 4 (D13).
5. **`/model sidekick` with no name opens Select sidekick alone.** The spec's table has no such form. It is the same function the allowance prompt will call (D14).
6. **The allowance prompt does not exist yet.** The sign-in track's part 4f builds the prompt, and its plan does not build the third choice (its correction 14). Step 3 builds the picker's side: Select sidekick opened alone, entries marked `allowance used up`, Esc closing it. The spec's test `the_allowance_answer_opens_select_sidekick_and_enter_saves_nothing_and_esc_returns_to_the_prompt` is built as `select_sidekick_opened_alone_marks_used_up_models_and_esc_closes_it`. Calling it from the prompt is left to the sign-in track ("What is left for the sign-in track").
7. **Two of the spec's tests cannot be built yet.** `a_signed_in_provider_opens_without_a_key` and `a_plan_covered_lead_gets_no_dollar_estimate_in_the_warning` need a launch on plan access, which sign-in step 5 adds. A third, `a_plan_request_counts_at_list_rates_in_the_blended_rate_and_in_no_dollar_sum`, needs the session to mark a plan request, which the sign-in track's part 4e adds. "Merge order" says who writes it.
8. **The session cannot see the sidekick, and the supervisor cannot write the first record.** The spec says the lead's log gets a sidekick record "at launch, before the first request". The supervisor starts before the lead's session writes `SessionStarted` (`session.rs:672` to `687`), so a record written by the supervisor at its start would come first in the log. The lead's session writes the starting record itself, straight after its start or resume record. It learns the sidekick from the tally, which launch fills (D6).
9. **Every delegating launch writes the starting record, `-p` included, and a `stream-json` run prints it.** The spec says "at launch" and names no mode. So the lead's log of a delegating `-p` run has one more record than today, and so has each delegating resume.
   - **One thing printed changes.** `-p --output-format stream-json` prints every line of the lead's log as it is written (`tail_log`, `headless.rs:1242`), and `docs/headless.md:47` says so. So such a run prints one new line: a `model_switch` with the role `sidekick`, straight after `session_started`, or after `session_resumed` on a resume. A `-p` run printed no `model_switch` line before. This reaches people who never open the picker. 3b says so in the changelog and in `docs/headless.md`, and a test holds that the stream gains exactly that line and nothing else.
   - **Nothing else printed changes, and no sum changes.** The text and `json` formats print no log line. Every reader of the log takes a `model_switch` record only when its role is `lead` (`rebuild.rs:57` to `62` and `234` to `239`, `stats.rs:220` to `225` and `697` to `701`, `fusor-tui/src/resume.rs:56` to `61`). A test pins that.
   - **Older binaries.** The record's type is step 1's: the released `v0.2.0` has it, and `v0.1.0` does not. A log written here is read by `v0.2.0` as any log with a lead's change is.
10. **The tally has no carrier in the spec.** The spec says "sessions share a tally as they share the spend meter". This plan puts the tally on the session's top meter, so every session reaches it through the meter it already has, and no session's dependencies gain a field (D5). `SessionDeps` has 14 literals in the workspace.
11. **The five charge sites.** They are `session.rs:1230` to `1232`, `1335`, `1404` to `1405`, `1681` and `1701` to `1702`. "Where a plan request charges none" is code the sign-in track's part 4e has yet to write.
12. **The lead's effort does not follow the pair in step 3.** The spec says effort becomes the new pair's. Every shipped profile gives the lead the same effort at each level: `medium` at Standard, `high` at Max (`crates/fusor-supervisor/profiles/*.json`). Only the sidekick's differs: `xhigh` at Max for the two Opus and Luna profiles, `high` for the others. So step 3 makes the sidekick's effort follow the pair, whichever of the two models changed (D10), and leaves the lead's code alone. A test pins the fact, and fails the day a profile gives the lead another effort.
13. **The machine cannot see a pause.** The spec's new transition is "from Running with a pause recorded". The state machine has no pause in its input (`Cx`, `machine.rs:177` to `189`): the pause is a field of the task (`task.rs:60` to `62`). The machine takes the event from Waiting and from Running, and the supervisor sends it to a Running task only when a pause is recorded.
14. **The state machine's table is in another spec.** `crates/fusor-supervisor/tests/machine.rs` reads the table of `docs/specs/2026-11-12-fusion-architecture.md` ("State machine", line 351) and fails when the code has a row the table lacks. Part 3e adds two rows to that table.
15. **A task stopped by the plan is not Waiting.** Section 9 says the task that raised the allowance prompt "is Waiting on that limit". The sign-in track's part 4c leaves it Running with the pause `plan_limit` recorded. The restart rule of part 3e covers it as a paused task: a sidekick at another provider removes the cause.
16. **"A new destination" is not defined for the sidekick.** This plan reads it as any destination other than the sidekick's now (D8; ruling 3).
17. **The spec gives no `Sent to` words for the sidekick.** "What the person is told" has them.
18. **The detail line's order.** The spec puts the slug, the ids, the destination and the rate in that order. Since the review of 2e the destination comes straight after the first item, so a narrow picker cuts the rest. Fusion rows follow that.
19. **Step 3's file list is short.** It also needs: `crates/fusor-agent/src/{meter,lib}.rs`; `crates/fusor-supervisor/src/{task,lib,review}.rs`, the sign-in track's `plan_access.rs` and a new `sidekick.rs`; `crates/fusor-tui/src/{app,banner,resume}.rs` and a new `fusions.rs`; `crates/fusor-code/src/{tui_cmd,headless}.rs`; `docs/specs/2026-11-12-fusion-architecture.md`; `CHANGELOG.md`, `README.md` and one sentence of `docs/headless.md`. `crates/fusor-supervisor/src/profile.rs` is read and not changed: `for_pairing` (`profile.rs:180` to `185`) already is the lookup.
20. **The names of three models.** `astra+terra` and `sol+luna` name models with no price row and no name row. Under correction 1 they are not listed, so no row shows a bare id. Step 5 adds their rows.

## What is there today

- **The sidekick is one field.** `Supervisor.sidekick: SidekickConfig` (`supervisor.rs:308`; the type, lines 91 to 99) is set once from `SupervisorDeps` (line 622). Its model, effort and cache intent are read in eight places: the session's config (lines 1911, 1912 and 1914), the client (line 1948), the tool list (line 1966), the task rows (line 3291), and the sign-in track's two in `plan_access.rs`, `plan_refusal` (line 109) and `use_openai_key` (line 172). `keep_remote` is read in three more (`supervisor.rs:1961` and `2868`, `end_run.rs:514`).
- **One sidekick runs at a time.** A task holds the one slot while Running (`hold_slot`, `supervisor.rs:1713`). Other tasks are queued, wait on a provider limit, are paused, or are with the lead.
- **Each attempt is a fresh session.** `run_sidekick` (`supervisor.rs:1847` to `2010`) builds a config, a child session, a tool list and the dependencies, then runs it. It takes the state lock twice before the session runs: once to build the policy and mark the session live (lines 1884 to 1892), and once to take the client and record the new session on the task (lines 1945 to 1956). The child's `meta.json` holds its model.
- **The clients.** The supervisor takes a map of clients (`SupervisorDeps.providers`, line 113), checks that the sidekick's provider is in it (lines 468 to 470), wraps every client in the secret scan and keeps the map behind a lock (lines 601 to 609). One thing replaces a client in it: `use_openai_key` (`plan_access.rs:164`), which is compiled only with the crate's `test-util` feature until the sign-in track's 4g. Launch builds only the lead's and the sidekick's providers (`launch.rs:468` to `474` and `528` to `534`), each by `scanned_provider` (`launch.rs:997` to `1015`).
- **The lead's builder.** Launch hands the chat `LeadProviders` (`fusor-tui/src/lib.rs:89` to `94`): the set of providers with a key, and a closure that returns launch's client or builds one, once (`launch.rs:824` to `846`). Its map is the lead's own. The supervisor's map was copied earlier (`launch.rs:613`).
- **A rate limit.** A sidekick's rate limit goes to its inbox (`session.rs:1345` to `1354`). `wait_out_limit` (`supervisor.rs:2107` to `2171`) moves the task to Waiting, waits for the reset, the task's cancel or the end of the run, moves it back and lets the same session send the same request again.
- **A pause.** A sidekick session that ends `Paused` moves the task by `ProviderPause`, which keeps its state, records the class in `Task.paused` and tells the lead (`supervisor.rs:2041` to `2078`). For a task on a ChatGPT plan that stopped for a plan cause, the same arm records a plan stop, which closes new delegation until the person acts (`plan_access.rs`). Nothing restarts a paused task.
- **The machine.** `Event` (`machine.rs:21` to `121`) and `transition` (lines 291 to 444). A move is journalled with the event's name as text (`supervisor.rs:1108` to `1121`).
- **The task row.** `TaskRow.model` (`supervisor.rs:268`) is the supervisor's one sidekick for every task (line 3291). The list shows its display name after `Sidekick:`.
- **The record.** `LogEvent::ModelSwitch` has a role (`event.rs:359` to `373`). The session writes it for the lead (`session.rs:1012` to `1021`). Nothing writes it for the sidekick.
- **The meter.** Launch makes the session's top meter (`launch.rs:587`). Every sidekick's meter chains up to it (`supervisor.rs:1989`). The chat holds it (`Status.meter`, `status.rs:20`). `mark_plan` walks the chain (`meter.rs:44` to `49`).
- **What the chat knows of the sidekick.** `Controls.sidekick` (`commands.rs:39`) and `Controls.profile` (line 40) are copies made at launch (`lib.rs:706` to `722`). `/status` reads them (`commands.rs:477` and `490` to `499`), and so do `/cost` (line 442) and the lead's change (line 313).
- **The command.** `commands::model` (`commands.rs:198` to `233`) answers `not available in this build` to `save`, `sidekick` and a name with a `+` (lines 218 to 224). `change_model` (lines 250 to 277) is the one place a change of the lead is asked about. `request_change` (lines 285 to 361) is the one place a `SwitchRequest` is built.
- **The picker.** One screen, titled `Select lead` (`models.rs:825`). `Picker` holds a cursor, the folds and the filter (`models.rs:213` to `221`). `picker_rows` (line 204) gives the area's height. `Facts` (lines 474 to 651) reads the marks and the size once for a draw.
- **The warning.** `Warning` holds one target model (`models.rs:930` to `943`). Its rows are an array of ten (`rows`, lines 1072 to 1150). `layout` (lines 1152 to 1245) drops rows by their index, and keeps `Sent to` to the last (lines 1183 to 1230).
- **Colours.** `true_colour` and `colour_enabled` (`banner.rs:23` to `33`); `BLUE` (line 58), `AMBER` (line 59) and `SPARK` (line 63); `mix` (line 90). The banner dims a glyph by mixing its colour toward black at 0.55 (line 119).
- **Profiles.** `run_profile` (`headless.rs:449` to `465`) picks the profile for a pair and the level. `Launch.profile` is its label (`launch.rs:863`).
- **Tests.** A chat with a real supervisor is built by `delegating` (`fusor-tui/src/panel/tests.rs:531`); it needs a git repository. A chat with none is built by `launch` (`fusor-tui/src/tests.rs:77`), with `sidekick: None` (line 144). The supervisor's tests share `crates/fusor-supervisor/tests/common/mod.rs`. The machine's tests list every event (`ALL_EVENTS`, `tests/machine.rs:33`), every row of the spec's table (`table`, line 221) and a second model of the table (lines 842 to 914).

## Merge order with the sign-in track

A separate track (`docs/plans/2026-12-17-chatgpt-sign-in-step-4.md`, parts 4a to 4g) changes the supervisor, the session loop and the chat at the same time. 4a, 4b and 4c are merged and are in this plan's base. 4d to 4g are not started.

| File | What this step touches | What that track touches | Rule |
| --- | --- | --- | --- |
| `fusor-supervisor/src/supervisor.rs` | 3c: `Supervisor.sidekick` becomes replaceable; `run_sidekick` reads it once, in the block that marks the session live. 3d: `Task.model`, `task_rows`. 3e: the wait, the restart | 4c: `providers` becomes `Mutex<Providers>`; `run_sidekick` takes the client under the state lock, in a block of its own after the child session is created; `TaskRow.on_plan`; the pause arm | 4c has merged, so nothing here waits. 3c builds on 4c's lock, and 4c's block in `run_sidekick` then takes the client for the provider of 3c's snapshot |
| `fusor-supervisor/src/plan_access.rs` (4c's new file) | 3c: its two reads of `self.sidekick.model`, in `plan_refusal` and `use_openai_key`, go through the new lock; `delegation_open` becomes visible to the crate, and `change` calls it | 4c wrote the file. `use_openai_key` is compiled only with the crate's `test-util` feature until 4g, which removes that gate | The crate's own tests turn `test-util` on, so `cargo build -p fusor-supervisor --tests` compiles both reads. If 4g merges first, keep its removal of the gate |
| `fusor-supervisor/src/task.rs`, `resume.rs` | 3d: one field; one line where a restored task reads its session | 4c added `Task.on_plan`, and three lines in `resume.rs` at the same place | Nothing still to come |
| `fusor-agent/src/session.rs` | 3a: one line beside each of the five charge sites; two lines for the lead in use. 3b: about twelve lines after the start record (line 688) | 4e: the same five charge sites, which gain a branch for a plan request; `request_meta`; a new arm; `set_provider` | **3a merges before 4e opens, or after 4e merges. Never while 4e is open.** The tally line stands before the charge, so it is on both sides of 4e's branch. Whichever merges second keeps both |
| The plan request in the tally | 3a's line passes `turn_cost` at list rates, whatever is charged | 4e charges nothing for a plan request and logs `cost_usd: 0` | **A requirement, whichever merges second.** The tally line stays outside 4e's branch and still gets `turn_cost` of the price row. The second to merge writes `a_plan_request_counts_at_list_rates_in_the_blended_rate_and_in_no_dollar_sum` in `crates/fusor-agent/tests/compact.rs`: a session on a fake with plan access (`FakeProvider::on_plan`, `fake.rs:63`) adds its tokens and their list cost to the tally and nothing to the meter |
| `fusor-agent/src/meter.rs` | 3a: the tally on the top meter | Nothing still to come | None |
| `fusor-code/src/launch.rs` | 3a: the meter is made with a tally (line 587); one line at line 651. 3b: two lines in `reopen` (line 883). 3f: one field of `Launch` | 4d: one field of `Launch`, its line in the literal, `key_provider` | Different hunks. Adjacent lines in the struct: keep both |
| `fusor-code/src/headless.rs`, `tui_cmd.rs` | 3f: one line in `drive`'s pattern (lines 928 to 950); two lines of the `TuiLaunch` literal | 4d, 4f, 4g: one line in each | Keep both |
| `fusor-tui/src/lib.rs` | 3f: `TuiLaunch.sidekick` goes and `TuiLaunch.pair` comes (lines 97 to 133); the pattern at 561; the `Controls` literal at 706 | 4f and 4g: two fields of `TuiLaunch`; the same pattern and literal; `poll_tasks_with`; `on_event` | Adjacent lines: keep both |
| `fusor-tui/src/commands.rs` | 3f: two fields of `Controls`; `status`; `cost`. 3g and 3i: `model`, and the new functions beside `change_model` | 4f: two fields of `Controls`; one arm in `run`; one line at the end of `status`; `leave_front` where the picker opens and where the warning opens. 4g: `Controls::lead_provider` | See the two rules below |
| `fusor-tui/src/app.rs` | 3f: `status_parts`. 3g: two functions that open the picker and the warning | 4f: one field; lines before 327; calls of `leave_front`; one arm; one line in `status_hint` | Different hunks |
| `fusor-tui/src/models.rs` | 3g to 3k | Never edited by that track | None |
| The three `TuiLaunch` literals in tests | `sidekick` goes, `pair` comes | `plan_hooks`, `key_before` | Keep both |

**Two rules for the chat, whichever track merges second.**

- **One place opens the picker and one opens the warning.** 3g adds `App::open_picker` and `App::open_warning` and routes today's two sites through them (`commands.rs:211` and `272`). Every later part opens through them. 4f's `leave_front` then goes in those two functions. If 4f has merged first, 3g moves its two calls into them.
- **One function in the chat calls launch's builder.** After 4g it is `Controls::lead_provider`, which returns the key's client for OpenAI once the person has chosen the key. The sidekick's client comes from the same function. If 4g has not merged when 3g starts, 3g adds `Controls::client(&self, p: ProviderId)`, puts the one call of `providers.build` in it, and routes the three existing calls through it (`commands.rs:269` and `293`, `models.rs:882`). 4g then puts its answer inside that function.

**Order of merging.**

- **3a and 3b** go first, now. They touch no file 4d touches but `launch.rs`, in other hunks.
- **3c, 3d and 3e** follow. 4c, which they build on, has merged. No later part of that track edits the supervisor but 4g, which removes the gate on `use_openai_key`.
- **Task 12 of 3f** can go at any time after 3a, beside 3b to 3e: it touches `fusor-tui/src/fusions.rs`, its tests, `banner.rs` and one line of `lib.rs`, and no file of the supervisor.
- **The rest of 3f, and 3g to 3k,** can merge at any time after 3e. Each rebases over whichever of 4d, 4f and 4g merged before it, by the rules above.

**The sign-in plan must say this too.** Its merge-order section covers only step 2's parts, and its integrator is sent to that section before 4e, 4f and 4g. So 3a's pull request adds one paragraph there. Task 3 of 3a holds the text.

Each part's reviewer checks are worded against "this part's base": the commit of `main` the part's branch was cut from.

## Decisions the spec leaves open

- **D1. A fusion in code is a slug and two model references.** `Fusion { slug, lead, sidekick }` in `crates/fusor-provider/src/pairing.rs`. The bundled table is the spec's six rows, in its order. Reason: the spec's "a slug, a lead and a sidekick, nothing else".
- **D2. A pair with no slug is still a fusion on screen.** It is shown as its two names joined by the spark, with the note `custom`. Its typed form is two model names joined by `+`. Reason: a person can reach any pair by changing one model at a time, and the pair in use must have a row for its mark.
- **D3. What Select fusion lists.** A bundled fusion, when: neither model is in `SUPERSEDED` (`models.rs:74` to `77`); both have a price row; and both providers are usable (`Controls::usable`, `commands.rs:56`). Then the pair in use, first, when no listed row is it. Nothing else. A fusion left out can still be typed, and the refusal says what it lacks. Reason: correction 1.
- **D4. The usage tally is keyed by the pair.** A key is the lead's full reference and the sidekick's, or none. Each entry holds two sides, lead and sidekick. A side holds tokens and their cost at list prices. Reason: the spec's "a fusion's usage is its own entry".
- **D5. The tally hangs on the session's top meter.** `SpendMeter::with_tally` makes that meter. `SpendMeter::tally` walks up the chain to it, as `mark_plan` walks. A tally is made with its lead, so there is no tally with no lead (D32). Reason: correction 10.
- **D6. Who tells the tally which pair is in effect.** Launch names the lead when it makes the tally, before anything can run. The lead's session sets the lead again when it opens, and after the record of each change of model is written. Launch sets the sidekick when delegation starts, and the supervisor sets it at each change. A lead request is filed under the lead's own model and the sidekick set then. A sidekick request is filed under the lead set then and its own model. Reason: each side knows only its own model.
- **D7. The sidekick's model lives in the supervisor, behind a lock.** `Supervisor.sidekick` becomes `Mutex<SidekickConfig>`. `keep_remote` moves to a field of its own, so every read of the old field stops compiling and is looked at. An attempt reads the model, the effort and the cache intent once, under the state lock, in the block that marks its session live, and writes `Task.model` there. Its client is taken later, for that model's provider. Reason: an attempt that has started must finish on what it started with, and a task counted as in progress must already hold the model it will run on.
- **D8. A new destination for the sidekick is any destination other than the sidekick's now.** It is so even when the lead is already sent there. The question for it is never skipped. Reason: a sidekick sends task briefs and the files they name, which is other data than the lead's conversation; and the supervisor can hold this rule alone, without knowing where the lead is.
- **D9. The supervisor refuses what was not confirmed.** `SidekickChange.confirmed` is the person's answer to the chat's question. A change whose destination is not the sidekick's now, and which is not confirmed, is refused and nothing changes. Reason: the rule the session holds for the lead (`session.rs:883`).
- **D10. The sidekick's effort follows the pair, always.** The effort is the profile's for the lead and the sidekick of the pair, at the launch's level. Three things set it:
  - a change of the sidekick alone: the pair is the lead on screen and the new sidekick;
  - a pick of two models: the pair is the pick's lead and the pick's sidekick, though the lead's half may wait for the next turn. The lead's record is labelled with the same pair's profile;
  - a change of the lead alone: the sidekick is tuned again for the new pair when the lead's change takes effect, and again when it is undone or dropped. Until it takes effect the sidekick keeps the effort it has.

  `/status` prints the effort in use, asked of the supervisor, so what it shows is what the next attempt gets. The lead's effort, limits and routing stay as launched. Reason: the spec's sections 2 and 4 ("only efforts follow the pair"), correction 12, and the spec's "limits and routing stay as launched".
- **D11. A client given with a change never replaces one the supervisor holds.** The supervisor installs a given client only when its map has none for that provider. Reason: after the sign-in track's key choice the map holds the key's client for OpenAI. A change that carried launch's client would move the sidekick's bills back to the plan.
- **D12. With no supervisor, `/model` opens Select lead and Esc closes it, as today.** `/model sidekick` and a slug answer `not switched: this session does not delegate, so it has no sidekick`. Reason: correction 2.
- **D13. The typed forms of step 3.** `/model NAME`: a slug sets both; else a model name sets the lead. `/model sidekick NAME` sets the sidekick. `/model A+B` sets both: a slug, else two model names. A name with a `+` that is itself a priced model is a model, as today (`commands.rs:219` to `220`). All last for the session. Reason: correction 4.
- **D14. Select sidekick can be opened alone.** `/model sidekick` opens it with Esc closing the picker. The allowance prompt will open it the same way, with the models whose allowance is used up. Reason: one function, used from the first day, so nothing waits unused for the other track.
- **D15. The picker's area keeps one height while it is open.** It is the tallest of its screens, at most 14. Reason: moving between screens must not re-create the area, which can leave a blank row behind.
- **D16. The bar's line is 10 cells, or 8.** Never fewer: a row with no room for 8 drops its note first, then the line. Reason: the spec's "at least 8 cells", and one fixed length keeps the sparks of two rows comparable.
- **D17. A share that is neither none nor all is never printed `0%` or `100%`.** It prints `<1%` or `>99%`. Reason: the spec keeps the spark off the end cells for such a share; the number must agree with the position.
- **D18. The rate says what it is.** The detail line reads `$0.23 per million at list rates`, and `/status` the spec's `at list rates`. Reason: a rate from list prices must not read as a bill, least of all in a session with plan work.
- **D19. A request that cannot be priced still counts its tokens.** The pair is then marked and has no blended rate. It can happen only at a resume, when a row has left the price file. That model's bookend is then `no price`, so its row has no line and no figure, and nothing more is drawn there. `/status` says `blended rate unknown: one of its models has no price; 69% on GPT-6 Luna`. Reason: leaving the tokens out would move the share.
- **D20. A task's row shows the model of its latest attempt.** Before its first attempt it shows the sidekick in use. Reason: the spec's "each task's latest model".
- **D21. A change of sidekick is refused once the supervisor has stopped or the run is ending.** Reason: no attempt would start on it.
- **D22. A restart by a sidekick change resets the "once more" counters and the count of limit waits, and uses no attempt.** Reason: the spec's "a new attempt that uses none of the attempt limit"; each needs a person's change, so the count stays bounded.
- **D23. Which pauses a change removes.** `rate_limited` and `retired_model`: when the new sidekick is another model than the task's. `spend_cap`, `credits_exhausted`, `auth`, `sign_in_ended` and `plan_limit`: when it is at another provider. Any other class: never. Reason: the spec's two lists; a class outside them is not a property of the model or the account.
- **D24. The fusion's note column.** `via OpenRouter` when both models run there and another listed row has the same two names; `custom` for a pair with no slug. The spec's `default` note is not drawn in step 3. Reason: the pair a new session starts with comes from `lead.model` and `sidekick.model` when the settings name them, and from `default_pairing` only when they do not, so a mark on `default_pairing`'s pair can be false. Step 4 owns those settings and adds the mark with them. The person's own slugs are step 4's too.
- **D25. One answer applies the sidekick first, then the lead.** For a fusion both clients are built before either change is asked for. Reason: the supervisor can refuse; the lead's handle, once the price and the client are known, cannot. So a refusal leaves nothing half done. A sidekick's half that is refused, or that stops the supervisor, ends the pick: the lead's half is not asked for (D31).
- **D26. The lead is told what a change does to its tasks.** One runtime event for each task a change restarts, so the lead does not also do that work itself. One `delegation` event when a change makes the plan-stop refusal pass, in the words the sign-in track's part 4c uses. Reason: the lead was told that a paused task keeps its state and that new tasks are refused; a change that makes either untrue must say so.
- **D27. A resume says when the sidekick's destination is not the log's last.** One note, as the lead's `moved_note` (`fusor-tui/src/resume.rs:53`). Reason: until step 4 a resume starts on the launch's sidekick, and restored tasks start there at once.
- **D28. The note of a sidekick's change gives both models' list rates.** Reason: a change inside a destination with no task is not asked about, and it can be to a model at 80 times the rate.
- **D29. The question for two models has its own area, of up to 14 rows.** Reason: in the lead's 10 rows it fits only with every blank row dropped, and one wrapped row sends it to its short form.
- **D30. A choice names the whole state the person wants, for the models it names.** Anything waiting that disagrees with it is cancelled, and the person is told. A shortcut that finds those models already in use still does this. One thing can wait: a change of the lead that the session has yet to make. So a pick of two models cancels a waiting change to any other lead, also when the pick's lead is the lead in use. A choice of the sidekick alone names no lead, and leaves a waiting change of the lead waiting. "What a choice cancels" has each case. Reason: after `/model opus+haiku` a person expects Opus 5.5 and Haiku 5.5, not a change to Fable 5.2 at the next turn.
- **D31. A change in several steps says what is true after each failure.** A refusal changes nothing. One failure is not a refusal: the sidekick is changed, and then a restart's journal write fails and stops the supervisor. `change` then returns that the change was made and the supervisor stopped. No task is restarted, no event tells the lead of a restart or of open delegation, and the person's note says the supervisor stopped. "What is true after a failure" has every multi-step change of this plan. Reason: each move appends to the journal (`move_locked`, `supervisor.rs:1085` to `1123`), and a failed append stops the supervisor (`append`, lines 995 to 1013).
- **D32. A tally always has a lead.** `Tally::new` takes it, and launch passes the launch's lead where it makes the meter, before delegation starts. Reason: a resume starts the restored tasks' drivers inside `Supervisor::resume` (`fusor-supervisor/src/resume.rs:226` to `229`), which launch calls before the lead's session exists (`headless.rs:817` to `821`; the chat opens the session later, `fusor-tui/src/lib.rs:694`). A sidekick request is filed under the lead set then, so a tally that waited for the lead's session would drop a restored task's first requests.

## Decided with this plan, shown to the owner

Twenty-two points went to the lead with this plan: the planner's eight, and fourteen from the review. Each is ruled here, with its reason.

**The planner's eight. The lead took the plan's default for each.**

1. **Which fusions are listed.** Only those that can be chosen, and the pair in use (correction 1, D3). Reason: the picker is at most 14 rows, and a row that cannot be chosen takes one.
2. **A session with no supervisor.** `/model` opens Select lead, as today (correction 2, D12). Reason: with delegation off there is nothing to choose on Select fusion.
3. **When the sidekick's question is asked.** Whenever the sidekick's destination changes, even to where the lead already is (D8). Reason: it is the one rule the supervisor can hold alone.
4. **The typed forms.** `/model SLUG`, `/model sidekick NAME` and `/model A+B` are built here, for the session (correction 4, D13). Reason: under 10 rows a typed form is the only way to change anything.
5. **One more record in a delegating `-p` run's log, and one more line in its `stream-json` output.** Yes, with the changelog and the headless page saying so (correction 9). Reason: without the record a `-p` session resumed in a chat shows no earlier usage.
6. **The lead's effort.** Left as launched (correction 12). Reason: no shipped profile would change it, and a test fails the day one does.
7. **Two small wordings.** `<1%` and `>99%` for a share that is nearly none or nearly all (D17); `at list rates` beside the blended rate (D18). Reason: the number must agree with the spark's place, and a list rate must not read as a bill.
8. **The size.** Eleven parts, none dropped. Reason: part 3e, the one that could be cut, holds the spec's four restart tests.

**From the review's ten findings.**

9. **Efforts follow the pair, always** (finding 1; D10). A pick of two models tunes the sidekick for the pick's lead and labels the lead's record with the pick's sidekick. A change of the lead alone re-tunes the sidekick when it takes effect, and again when it is undone. `/status` prints the effort in use. Reason: the spec's sections 2 and 4.
10. **The claim about `-p` is corrected** (finding 2; correction 9). A delegating `stream-json` run prints one new line. Reason: "nothing printed changes" was false.
11. **The lead is told** (finding 3; D26). One event for each restarted task, and the delegation-open event when a change lifts the plan-stop refusal. Reason: otherwise the lead does the restarted work itself, or goes on thinking new tasks are refused.
12. **A resume notes a sidekick sent elsewhere** (finding 4; D27). Reason: a silent move of the tasks' destination.
13. **The snapshot is taken where the session is marked live** (finding 5; D7). Reason: a task counted as in progress must already hold its model.
14. **The restart's three gaps are closed** (finding 6). The paused path sets no restart note. The wait is judged by the note, under the state lock. The untouched-task test is reworded to states a task can be in. Reason: a double run, a stuck task and a test that could not be built.
15. **The sign-in plan gets a paragraph** (finding 7). 3a's pull request adds it; its text is in this plan. Reason: that track's builders read their own plan.
16. **The record is appended before the client is installed** (finding 8). Reason: a refused change must change nothing.
17. **The replay leaves no sidekick in effect** (finding 9), and the starting record is written at every delegating resume. Reason: a resume with delegation off was filed under the old pair.
18. **Labels and mocks are made true** (finding 10). The `default` note is dropped until step 4 (D24). Reason: each said something that cannot occur or that can be false.

**From the review's list for the owner.**

19. **A change of sidekick that is not asked about still says the rates** (D28). The note carries both models' list input and output rates. Reason: an 80-times price jump is then visible when it happens.
20. **The question for two models has an area of up to 14 rows** (D29). Its short forms keep both destination rows to the last, and where they cannot both be shown with the title and the answer row, Enter and `c` are not taken. Reason: the merged rule for the lead's warning, applied to two destinations.
21. **Task 12 of 3f can be built ahead**, before the sign-in track's 4c merged and before 3c to 3e. Reason: nine pull requests were serial behind 4c, and this one need not be. 4c has merged since; the task still does not wait for the supervisor's parts.
22. **Parts 3c to 3e say plainly who runs the supervisor's tests.** The builder cannot run them; the integrator does. The builder keeps each such test small and lists them. Reason: about 2,000 lines of concurrency tests are written by a builder who cannot run them, and a small test that fails is cheap to put right.

**From the review bot's three findings on the pull request.** All three were real. The fixes are the planner's, and the owner sees them with this revision.

23. **A choice cancels what waits and disagrees with it** (D30). A pick of two models goes through `request_change` whenever its lead is not the lead on screen or another lead's change waits, and `fusion: already NAME` is said only when nothing waits. The class was every shortcut that answers `already` or does nothing: "What a choice cancels" lists each and what it cancels. Reason: both shortcuts left a different lead's change queued.
24. **The tally is made with its lead** (D32), and the lead's own change sets the tally after its record is written. The class was every moment usage can arrive with no lead or no sidekick in effect: "When usage arrives" under "The usage tally" lists each. Reason: a restored task could finish a request before the lead's session opened, and `add` dropped it.
25. **A change that fails part way says what is true** (D31). Step 8 of the sidekick's change moves every task first and wakes none until every move is journalled. A failed move leaves the sidekick changed and the supervisor stopped, and `change` returns exactly that. The class was every change in several steps: "What is true after a failure" lists each. Reason: the plan promised that steps 7 and 8 could not fail, and a journal write can.

**From the review bot's two findings on the next revision.** Both were real. The fixes are the planner's.

26. **Each half of a split part builds alone.** Task 14 called `apply_sidekick`, which Task 15 added. `apply_sidekick` and `Controls::client` now come with Task 14, so its question can be answered and its tests cover the answer; Task 15 adds what opens the question. The class was every pre-split part and the seam in 3i. 3e and 3f were clean. 3g also declared `Pick::Pair` two parts before anything builds one; 3i now adds it. The seam in 3i now says that `on_key`'s answer for a pair and `apply_pair` go in its second half, and names the one allowance of its first half. Reason: a first half that names the second half's code does not compile, and an allowance a plan does not state fails the reviewer's check.
27. **Every pair row in a test is one D3 lists.** The test of the `→` row used Fable 5.2 with GPT-6 Luna, which is not bundled and not in use. The cancel and the `→` row are now two tests, on Opus 5.5 with Sonnet 5.5 in use and Fable 5.2 waiting, so `fable+sonnet` has the `→`. The class was every mock and test with a pair row: the mocks were right; the test of the `→` mark, the filter test, the test at the 10-row floor, the listing half of the slug test and the long-name test now say set-ups that give the rows they name. Reason: a test that expects a row D3 leaves out cannot pass.

## The design the parts share

### A fusion

In `crates/fusor-provider/src/pairing.rs`, below `default_pairing`:

```rust
/// A named lead and sidekick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fusion {
    pub slug: &'static str,
    lead: (ProviderId, &'static str),
    sidekick: (ProviderId, &'static str),
}

impl Fusion {
    pub fn lead(&self) -> ModelRef;
    pub fn sidekick(&self) -> ModelRef;
}

/// The bundled fusions, in the order the picker lists them.
pub const FUSIONS: &[Fusion];
pub fn fusion(slug: &str) -> Option<&'static Fusion>;
pub fn fusion_of(lead: &ModelRef, sidekick: &ModelRef) -> Option<&'static Fusion>;
```

| Slug | Lead | Sidekick |
| --- | --- | --- |
| `opus+luna` | `anthropic:claude-opus-5-5` | `openai:gpt-6-luna` |
| `fable+sonnet` | `anthropic:claude-fable-5-2` | `anthropic:claude-sonnet-5-5` |
| `opus+haiku` | `anthropic:claude-opus-5-5` | `anthropic:claude-haiku-5-5` |
| `astra+terra` | `openai:gpt-6.3-astra` | `openai:gpt-6.1-terra` |
| `sol+luna` | `openai:gpt-6.2-sol` | `openai:gpt-6-luna` |
| `opus+luna@openrouter` | `openrouter:anthropic/claude-opus-5.5` | `openrouter:openai/gpt-6-luna` |

The table uses the file's own constants where it has them (`LEAD`, `SIDEKICK`, `FALLBACK_SIDEKICK`, `OPENROUTER_LEAD`, `OPENROUTER_SIDEKICK`, lines 10 to 18). `default_pairing` is not changed. A profile's name is not a slug, and no code maps one to the other.

### The usage tally

A new file, `crates/fusor-agent/src/tally.rs`:

```rust
/// One side of a pair: the tokens of its requests and their cost at list prices.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SideUse {
    pub tokens: u64,
    pub list_usd: Decimal,
}

/// What a session ran on one pair.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PairUse {
    pub lead: SideUse,
    pub sidekick: SideUse,
    /// A request had no price row: its tokens are counted and its cost is not.
    pub unpriced: bool,
}

impl PairUse {
    pub fn tokens(&self) -> u64;
    /// List cost over tokens, per million tokens. `None` with no tokens or an unpriced request.
    pub fn blended(&self) -> Option<Decimal>;
}

/// The tokens of one request, as the blended rate counts them.
pub fn tokens(usage: &Usage) -> u64;

pub struct Tally { /* a mutex over the two models in effect and a map */ }

impl Tally {
    /// A tally is made with its lead: there is none without one.
    pub fn new(lead: &ModelRef) -> Self;
    pub fn set_lead(&self, model: &ModelRef);
    pub fn lead(&self) -> ModelRef;
    pub fn set_sidekick(&self, model: Option<&ModelRef>);
    pub fn sidekick(&self) -> Option<ModelRef>;
    pub fn add(&self, role: AgentRole, model: &ModelRef, usage: &Usage, list_usd: Option<Decimal>);
    pub fn pair(&self, lead: &ModelRef, sidekick: &ModelRef) -> Option<PairUse>;
    /// Every pair, for a test to compare two tallies.
    pub fn pairs(&self) -> Vec<((ModelRef, Option<ModelRef>), PairUse)>;
}
```

**The arithmetic, which is the spec's.**

- `tokens(usage)` is `input + cache_writes.total() + cache_read + output`, each added without overflow (`CacheWrites::total`, `usage.rs:32`). `thinking` is not added: `output` already counts it (`pricing.rs:463` to `464`).
- A request's cost is `turn_cost` of its model's price row for that one request (`pricing.rs:465`). So each kind of token counts at its own rate, and the long-prompt rates apply request by request. Costs are summed. A sum of usages is never priced.
- The **blended rate as used** of a pair is `(lead.list_usd + sidekick.list_usd) × 1,000,000 ÷ (lead.tokens + sidekick.tokens)`.
- The **share** is `sidekick.tokens` over the same total.
- It follows that the blended rate is the mean of the two sides' own rates (cost over tokens), weighted by tokens. A test holds it.

**How a request is filed.** `add` for a lead's request uses the key (that model, the sidekick set now) and adds to the entry's lead side. For a sidekick's request it uses the key (the lead set now, that model) and the sidekick side. The model is the request's own, the one its session runs on, and never the sidekick in effect. A lead is always set (D32). `list_usd` of `None` sets `unpriced`. `pair` returns the entry for one lead and one sidekick. A lead with no sidekick has entries of its own, which no fusion reads.

**The meter.** `SpendMeter` (`meter.rs:11` to `14`) gains `tally: Option<Arc<Tally>>`, `with_tally(limit, tally)` for a top meter, and `tally(&self) -> Option<&Arc<Tally>>`, which returns its own or its parent's. `new` sets none. `charge`, `spent`, `exhausted`, `limit` and `raise` never read it.

**The session.** One private helper and seven call lines in `session.rs`:

- `fn tally(&self, usage: &Usage, list: Decimal)`: when the meter has a tally, `add(self.cfg.role, &self.cfg.model, usage, Some(list))`.
- A call beside each charge, with the `turn_cost` already computed there: lines 1230, 1335, 1404, 1681 and 1701. At line 1230 the code is inside a closure that holds `meter` and reads `self.cfg`; it calls the meter's tally directly.
- In `open`, after the price is found (line 614): a session whose role is lead calls `set_lead(&cfg.model)`.
- In `switch_model`, after the record of the change is written (lines 1012 to 1021) and before the event is shown: the same. It is not set where the model is replaced (line 990): a record that cannot be written returns the store's error from there, and the tally must not name a lead the log does not.

A session whose meter has no tally does nothing new.

**Launch.** `launch.rs:587` becomes `SpendMeter::with_tally(budget, Arc::new(Tally::new(&cfg.model)))`. `cfg.model` is the launch's lead, and nothing assigns it after that line. So the tally names the lead before `start_delegation` runs (line 639), and so before a resume starts a restored task's driver (D32). Where launch knows whether the sidekick is active (line 651), it calls `set_sidekick` with the launch's sidekick when delegation is on, and with none when it is off. `Launch.meter` is the same meter as before, so `-p` and the chat reach the tally through it.

**The chat.** It reads `app.status.meter` at each draw and asks its tally for the pair it is drawing. It stores no figure.

**When usage arrives.** Every moment a request can report usage, and what the tally then holds:

| When | The lead in effect | The sidekick in effect | Where the request is filed |
| --- | --- | --- | --- |
| A restored task's request, before the lead's session opens | The launch's, from `Tally::new` | None yet: launch sets it at line 651, after delegation has started | (the launch's lead, the task's own model). A sidekick's request never reads the sidekick in effect |
| A resume that does not delegate | The launch's | None, for the whole run | No supervisor starts, so no sidekick's request arrives. A lead's request is filed under the lead alone |
| A task still running on the old sidekick after a change | The lead set then | The new sidekick | (the lead set then, the task's own model): the old pair. The lead's requests go to the new pair meanwhile |
| Between a sidekick change's record and its effect | The lead set then | The old one, until step 7 | Both are done under the supervisor's state lock, which no session's request takes. A lead's request that finishes in between is filed under the old pair ("Noted, not fixed") |
| Between a lead change's effect and its record | The old one, until the record is written | The sidekick set then | The lead's session sends no request in between. A sidekick's request that finishes in between is filed under the old lead, as the log has it then |
| A lead's request with delegation off, or after the supervisor stopped | The lead in use | None with delegation off; the last one set after a stop | Under the lead alone, or the pair in use |

No request is dropped in any row. What can differ between the live tally and one rebuilt from the logs is under "Noted, not fixed".

### The starting record, and a resume

**The record.** In `Session::open`, straight after the start or resume record is appended (`session.rs:688`): when the role is lead and the tally has a sidekick, the session appends

`model_switch { role: sidekick, from: absent, to, fusion: the slug of (lead, to) if any, profile: absent, prompt_tokens: 0, confirmed: false }`.

It is written by a new session and by every resume that delegates, whatever the log already holds. A resume with delegation off writes none, and nothing else in a log marks that. So the rule for a reader is: a resume starts with no sidekick, until a sidekick record follows it. `Replay` (`rebuild.rs:134`) is not changed, and no replay arm is.

**The rebuild.** `Tally::replay(&self, lead: &[LogRecord], children: &[Vec<LogRecord>], prices: &PriceTable)` in `tally.rs` fills an empty tally:

- It walks the lead's log in order, with two models of its own: the lead and the sidekick at that point of the log. `SessionStarted`, `SessionResumed` and a lead `model_switch` set the lead. A sidekick `model_switch` sets the sidekick, and `SessionResumed` clears it. A `ModelTurn`, and a `ProviderError` with usage, is added as a lead request under the two set then.
- It never sets the tally's own lead or sidekick in effect. They are as it found them: the launch's lead and no sidekick, in a tally just made. So nothing the log's last run used stays in effect after a replay.
- It keeps the times of the lead's changes: each record's `ts` (`fusor-store/src/log.rs:16`).
- It walks each child log. The child's own model is its `SessionStarted` meta's. Each of its `ModelTurn` and usage-bearing `ProviderError` records is added as a sidekick request, under the lead that was set at the record's `ts`.
- **The cost of a record.** A metered `ModelTurn` counts its logged `cost_usd`. A failed attempt with usage counts `turn_cost` at its model's row. A record marked `billing: plan` counts `turn_cost` at its model's row, never its logged 0. A record whose model has no row counts as unpriced.
- A lead request logged before the log's first sidekick record is filed under the lead alone. So a session from before this step shows no usage for what it ran then, as the spec says.

`stats::tally(store, id, prices, into)` in `fusor-code/src/stats.rs` reads the lead's log and the logs of `store.children(id)` and calls `replay` on the tally it is given. A child log that cannot be read is left out. `launch::reopen` (`launch.rs:883` to `918`) calls it with its meter's tally, when the meter has one. Both callers of `reopen` pass the launch's meter (`launch.rs:691`, `headless.rs:728`). The two run at different times: a resume that delegates calls `reopen` while delegation starts, before launch sets the sidekick at line 651; a resume that does not delegate calls it at line 691, after. Either order is right, because the replay sets nothing in effect. The supervisor's own restore charges meters and never the tally, so nothing is counted twice.

### The supervisor's sidekick

A new file, `crates/fusor-supervisor/src/sidekick.rs`:

```rust
/// A person's change of the sidekick.
#[derive(Clone)]
pub struct SidekickChange {
    pub model: ModelRef,
    /// The client for the model's provider, from launch's builder. Used only when the
    /// supervisor has none for that provider.
    pub provider: Option<Arc<dyn Provider>>,
    pub effort: Effort,
    pub cache_intent: CacheIntent,
    /// Written to the record as given.
    pub fusion: Option<String>,
    pub profile: Option<String>,
    /// A person answered the chat's question for this change. A change to another
    /// destination than the sidekick's now is refused without it.
    pub confirmed: bool,
}

/// The tasks a change of the sidekick finds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskCounts {
    /// Tasks whose session runs or waits for the lead: each finishes on its own model.
    pub in_progress: u32,
    /// The models those tasks run on, each once, in the tasks' order.
    pub models: Vec<ModelRef>,
    /// Tasks waiting on a provider limit, which the change restarts.
    pub waiting: u32,
    /// Tasks their provider paused, which the change restarts.
    pub restarts: u32,
    /// Tasks their provider paused, whose cause the change does not remove.
    pub stays: u32,
}

/// A refusal: nothing changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeRefused { Unconfirmed, NoClient, WrongClient, NoPrice(String), Stopped(String), Ending, Journal(String) }

/// A change that was made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changed {
    /// What the change found. With `stopped` set, no task was restarted.
    pub tasks: TaskCounts,
    /// The supervisor stopped while the change restarted tasks: its reason. The sidekick
    /// is changed all the same.
    pub stopped: Option<String>,
}

/// What the chat changes the sidekick through.
pub trait Sidekicks: Send + Sync {
    fn current(&self) -> ModelRef;
    /// The effort an attempt that starts now would get.
    fn effort(&self) -> Effort;
    /// What a change to `next` would find.
    fn tasks(&self, next: &ModelRef) -> TaskCounts;
    /// Changes the sidekick for attempts that start from now. Returns what it found, and
    /// whether the supervisor stopped while restarting tasks.
    fn change(&self, change: SidekickChange) -> Result<Changed, ChangeRefused>;
    /// Sets the effort of attempts that start from now, for a lead that changed under the
    /// same sidekick. It changes nothing else, writes no record and restarts nothing.
    fn tune(&self, effort: Effort);
}

impl Sidekicks for Supervisor { .. }
```

`ChangeRefused` has a `Display` that is the sentence to show. `lib.rs` exports the five names.

**`change`, in this order, all under the state lock.** Steps 1 to 6 can refuse, and a refusal changes nothing. Step 7 cannot fail: it writes to memory only. Step 8 can fail, after the change is made, and that is not a refusal: `change` then returns `Ok` with `stopped` set (D31).

1. The supervisor has stopped (`State.stopped`): `Stopped`. The run is ending (`st.end.ending`): `Ending`.
2. The model is the sidekick now: return the counts, with nothing stopped; nothing changes. Nothing of the sidekick ever waits in the supervisor, so this shortcut has nothing to cancel (D30).
3. The model has no price row in the supervisor's table: `NoPrice`.
4. `Destination::of(&change.model)` is not `Destination::of` the sidekick now, and `confirmed` is false: `Unconfirmed`.
5. The client is checked, and not yet installed. The map has one for the model's provider: it will be used, whatever was given (D11). Else a client was given and its `id()` is the model's provider: it will be installed. Else none was given: `NoClient`. Else: `WrongClient`.
6. The record is appended to the lead's log, with the lead's lock the supervisor holds (`Supervisor.lead`, `supervisor.rs:282`): `model_switch { role: sidekick, from, to, fusion, profile, prompt_tokens: 0, confirmed }`. A failed write is `Journal`, and nothing has changed: not the map, not the config. The store serialises appends from any thread (`fusor-store/src/log.rs:37` to `41`).
7. The changes, all in memory. A client to install is wrapped in the secret scan, as every client is (`supervisor.rs:601` to `609`), and put in the map. The config is replaced: model, effort, cache intent. The tally's sidekick is set. Whether delegation has opened is worked out here (below), and its event is not queued yet.
8. The restarts of part 3e, in two passes.
   - **The moves.** Each task to restart is moved by `SidekickChanged`, which appends its `TaskMoved` to the journal. Nothing else is done to any task in this pass: no pause is cleared, no note is set, no task is woken and no driver is started.
   - **A move fails.** A failed append has already stopped the supervisor (`append`, `supervisor.rs:995` to `1013`): every live task is cancelled and parked, and the lead has the supervisor's own `supervisor_stopped` event (`stop_locked`, lines 1018 to 1047). `change` moves no further task, runs no second pass, queues no event of its own, and returns `Ok(Changed { stopped: Some(reason), .. })`, with `waiting` and `restarts` at 0. A move that fails for another reason, which the checks under the same lock rule out, leaves that one task as it was and the pass goes on.
   - **Every move is journalled.** Only then the second pass: for each moved task, the rest of its restart as 3e has it. Then the lead's events are queued: the `delegation` event of step 7 when delegation opened, then one event for each restarted task.

So the lead is never told that a task runs again, or that new tasks are accepted, by a change that stopped the supervisor. "What is true after a failure" says what stands then.

**`tune`** takes the state lock, then the sidekick's. It sets the effort and nothing else. It does nothing once the supervisor has stopped. It appends no record: the lead's own record, written when the lead's change takes effect, carries the new pair's profile.

**What the lead is told** (D26). The sign-in track's part 4c sends the lead two texts this step must agree with (`supervisor.rs:2062` to `2072`, `plan_access.rs:214` to `218`). When a provider pauses a task: `the sidekick's provider paused the run (CLASS), an error only a person can fix; the task keeps its state`, with `. New tasks are refused until the person acts: Delegate start, and TaskReview rebrief and split. You may cancel this task and do the work yourself.` after it when a plan stop closed delegation. When the person acts: `<fusor_event kind="delegation" status="open">`, `the person acted: new tasks are accepted again`, and a note after it. A change of the sidekick can make both untrue, so it says so, in the same forms.

- **Delegation opened by a change.** 4c refuses a new task while a plan stop stands and the sidekick's provider is on the plan (`plan_refusal`, `plan_access.rs:107`). A change to a model at a provider that is not on the plan makes that check pass. So `change` calls `plan_refusal` before step 7's replacement and after it. When it refused before and passes after, `change` queues 4c's event through `delegation_open`, at the end of step 8 and only when no move failed, with the note `, on the sidekick REF.` and REF the new model's `provider:model`. In part 3c a task paused by a plan cause stays paused, so the note then ends as 4c's own does: ` A paused task stays paused; cancel it and delegate again to redo its work.` Part 3e restarts such a task and takes that sentence out. `delegation_open` (`plan_access.rs:214`) is private to its file today; 3c makes it visible to the crate.
- **What the change does not touch.** The plan stop itself. `PlanState.closed` still lists the cause, and so does `plan_stops()`, because the cause still stands for the plan's provider. A change back to a model there makes the refusal stand again. No event says so: the refusal's own text tells the lead when it next delegates, as it tells any lead.
- **A restarted task** (3e). One event for each: `<fusor_event kind="task" task="ID" state="running" status="restarted">`, then `the person changed the sidekick's model: the task runs again, as a new attempt on REF. Do not do its work yourself; its result comes as usual`, then the closing tag. The state is `events::state_name`'s. `restarted` is a new value of `status`; nothing in the workspace reads that attribute but the lead. A task that stays paused gets no event: what the lead was told of it is still so.

**Records and cost.** The supervisor's journal gains no entry. Each attempt's `meta.json` holds its own model, so `fusor stats` already sums each attempt under the model that ran it, and a resume already prices each child log at its own model (`fusor-supervisor/src/resume.rs:428` to `436`). The record in the lead's log is what lets a replay pair each lead request with a sidekick.

Nothing in a running attempt reads the config again, so it finishes on its model and its effort. The next attempt of any task, and every new task, reads the new one. Limits, routing, the level and `keep_remote` are never read from the change.

**`run_sidekick`** (`supervisor.rs:1847`) takes one snapshot of the config, and takes it in the block that already holds the state lock to build the session's policy and to set `Task.session_live` (lines 1884 to 1892). In that same block it writes the snapshot's model to `Task.model`. So from the moment a task counts as in progress, it holds the model it will run on, and a change made a moment later finds it so. The snapshot fills the session's config and the tool list.

The client cannot be taken there. 4c takes it in a later block (lines 1945 to 1956), after the session's config and its child session are made, because that block also records the new session's id on the task and whether it is on a plan. After 3c that block takes the client for the snapshot's provider, not for the sidekick in use then. A client for that provider is always there: clients are added to the map and never removed.

A change that comes after the task's last check and before that first block is used by the attempt. The task is then not yet counted as in progress, and the person was told nothing else about it.

**The lock order** is: state, then the sidekick, then the providers. None is held across an await. 4c's two readers of the model, `plan_refusal` and `use_openai_key`, read the sidekick through the new lock.

### Consent for the sidekick's destination

Three things hold it, as three hold the lead's.

- **The chat asks.** `commands::choose` opens the question whenever the new sidekick's destination is not the sidekick's now. Nothing skips it: not a small conversation, not a session with no request yet, not an idle supervisor.
- **The answer is a real answer.** Enter counts only after a second with no key, and only while the row that names the new destination is on screen. A window too small to show the title, each row that names a new destination and the answer row cannot confirm; its answer row says so, and Esc declines.
- **The supervisor refuses the rest** (D9). So a producer of a change that goes round the question fails closed.

`as now` is said of the sidekick only when its destination is the sidekick's now.

### What a choice cancels

**The rule** (D30). A choice names the whole state the person wants, for the models it names. Anything waiting that disagrees with it is cancelled, and the person is told. A shortcut that finds those models already in use still does this.

**What can wait.** One thing: a change of the lead that the session has yet to make, read by `Controls::waiting` (`commands.rs:51`). It is never the lead on screen: `waiting` leaves that out. A change of the sidekick is made at the answer or refused, so nothing of the sidekick ever waits.

**How a waiting change is cancelled.** Today's way, and no other: `request_change` asks for the lead on screen (`commands.rs:285`). The session drops a request for the model it is on (`session.rs:873` to `876`), and the note reads `model: staying on anthropic:claude-opus-5-5; the change to anthropic:claude-fable-5-2 is cancelled` (`commands.rs:354` to `355`). A cancel is passed `Change::Skipped`: it sends nothing anywhere, so it needs no answer. From 3f that place also tunes the sidekick for the lead that stays.

| The choice | What it names | Its shortcut | What it cancels |
| --- | --- | --- | --- |
| `/model NAME`, and Enter on a row of Select lead | The lead | The lead on screen: `change_model` goes straight to `request_change` (`commands.rs:254` to `256`) | A waiting change to another lead, as today. With none, `model: already REF`. The sidekick is not named and stays |
| `/model sidekick NAME`, and Enter on a row of Select sidekick | The sidekick | The sidekick in use: `sidekick: already REF` | Nothing. It names no lead, so a waiting change of the lead still waits, and the status line still shows it. The same holds when the sidekick does change |
| `/model SLUG`, `/model A+B`, and Enter on a row of Select fusion | Both | Both in use | A waiting change to any lead but the pick's. Both in use and a change waits: the cancel above, and its note; `fusion: already NAME` is not said. Both in use and nothing waits: `fusion: already NAME` |
| The same, with the pick's lead in use and another sidekick | Both | The lead's half has nothing to change | The same waiting change, after the sidekick's half is made. The lead's half goes through `request_change` whenever the pick's lead is not the lead on screen, or a change waits |
| Enter on the row marked `→` | Both | None | It asks for the waiting lead again, which replaces the waiting change with one for the same model, as typing the name twice does today |
| `Sidekicks::change` to the sidekick in use | The sidekick | Returns the counts | Nothing: nothing waits in the supervisor, and a change to the model in use restarts no task (D23) |
| `Sidekicks::tune` on a stopped supervisor | An effort | Does nothing | Nothing: no attempt will start |

**When the cancel happens.** At the answer, not when the question opens. `apply_pair` reads `Controls::waiting` then, after the chat has drained the session's events (`lib.rs:824` to `833`). Esc on the question cancels nothing. A sidekick's half that is refused ends the pick before the lead's half, so the waiting change then still waits, and the status line shows it.

**What the question shows.** Its title names the pair the person will have. A lead's half that only cancels has no rows, as a side that does not change has none. The cancel is said in the note at the answer.

### What is true after a failure

Every change of this plan that is made in more than one step, each point where it can fail, and what stands then (D31).

| The change | Where it fails | What is true after | The person is told | The lead is told |
| --- | --- | --- | --- | --- |
| The sidekick: `change` | Steps 1 to 5 refuse | Nothing changed | `not switched: ` and the sentence | Nothing |
| | Step 6: the record cannot be written | Nothing changed: not the map, the config or the tally | `not switched: ` and `Journal`'s sentence | Nothing |
| | Step 7 | It cannot fail. It writes to memory, under the state lock that step 6 was written under. No attempt can take its snapshot between the record and the effect: the snapshot needs that lock | | |
| | Step 8: a task's move cannot be journalled | The sidekick is changed: the record, the config, the tally and the client agree. The supervisor has stopped. No task was restarted: none was woken and no driver was started. Live tasks are parked by the stop. A move journalled before the failed one stays in the journal, and a resume replays it as it replays any Running task | `sidekick: changed to REF. Then the supervisor stopped (REASON); nothing more is delegated in this session. No task was restarted.` No `sidekick: now` note | The supervisor's `supervisor_stopped` event. No `restarted` event and no `delegation` event |
| | The process ends between the record and the effect | The log names the new sidekick, and nothing else was kept. A resume starts on the launch's sidekick and writes its starting record, so the log is right for what follows | The note at a resume, when the destinations differ (D27) | Nothing |
| A pick of two models: `apply_pair` | A check before either half: `Local`, the price, a client | Nothing changed. A waiting change of the lead still waits | `not switched: ` and the sentence | Nothing |
| | The sidekick's half is refused | The same | The same | Nothing |
| | The sidekick's half stops the supervisor | The sidekick is changed, as in the row above. The lead's half is not asked for, and a waiting change of the lead still waits | The note of that row, and `The lead stays on NAME.` after it | As in that row |
| | The lead's half is refused by the session's handle | It can refuse only a model with no price (`queue`, `session.rs:444` to `452`), and the price and the client were checked before either half. If it refuses all the same: the sidekick's change stands | The sidekick's note, then `not switched: ` and the sentence | What the sidekick's half told it |
| | The lead's half waits, and is then dropped or undone | The sidekick's change stands. The sidekick is tuned again for the lead that was kept | The sidekick's note said `It stays so if the lead's change is dropped.`; then the session's own note of the drop | What the sidekick's half told it |
| A change of the lead: `switch_model` | Its record cannot be written | As today: the session has replaced the model, and the store's error ends the turn (`session.rs:1012` to `1021`). No event is shown, so the chat shows the old lead and tunes nothing. The tally still names the old lead, as the log does | The turn's error, as today | Nothing |
| The tune after a lead's change | The supervisor has stopped | Nothing is set, and `effort` answers what it answered. `tune` writes no record, so it has no step to fail at | `/status` shows the effort in use | Nothing |
| | The chat ends before it handles the session's event | The effort was in memory only. The next launch sets its own | Nothing | Nothing |
| The starting record: `open` | It cannot be written | `open` returns the store's error, as it does when the start record cannot be written. No lead's session runs | Launch's error | Nothing |
| A restart (3e) | See step 8 above | | | |

`REASON` is the supervisor's own (`Stopped::message`, `supervisor.rs:204` to `209`).

### What the person is told

| When | Where | Text |
| --- | --- | --- |
| Before choosing a sidekick | Select sidekick's detail line | `claude-haiku-5-5 · tasks sent to Anthropic, from the next task · 1,000k window`, or `gpt-6-luna · tasks sent to OpenAI, as now · 1,050k window` |
| Before choosing a fusion | Select fusion's detail line | `fable+sonnet · lead to Anthropic, as now · sidekick to Anthropic, from the next task · claude-fable-5-2, claude-sonnet-5-5 · no usage yet`. When both sides are as now: `opus+luna · sent to Anthropic and OpenAI, as now · …` |
| The sidekick's question | The warning | `  When       from the next task` and `  Sent to    Anthropic, from the next task: task briefs and the files they name`. For the sidekick's destination now: `  Sent to    OpenAI, as now` |
| A fusion's question | The warning | The lead's rows as today, then `  Sidekick   Sonnet 5.5, sent to Anthropic from the next task`, or `  Sidekick   GPT-6 Luna, sent to OpenAI as now` |
| The tasks, in either question | The warning's `Tasks` row | `2 in progress finish on GPT-6 Luna · 1 waiting restarts`. Also `1 paused restarts` and `1 stays paused`. `finish on their own models` when `TaskCounts.models` holds more than one. The title names the model they restart on. No row with no such task |
| At the answer, a sidekick | A note | `sidekick: now anthropic:claude-haiku-5-5 for new tasks. List rates per million tokens: $0.10 in / $0.50 out; openai:gpt-6-luna was $0.10 in / $0.50 out. From the next task, task briefs and the files they name are sent to Anthropic.` Then the tasks, as sentences: `2 tasks in progress finish on GPT-6 Luna. 1 waiting task restarts on Haiku 5.5.` Inside the destination the sentence about where briefs are sent is left out. The rates are always there, asked or not (D28): from Haiku 5.5 to Fable 5.2 the note reads `$8 in / $40 out; anthropic:claude-haiku-5-5 was $0.10 in / $0.50 out`. They are `rates` of each price row (`models.rs:653`) |
| At the answer, a fusion | Two notes | The sidekick's note, ending `It stays so if the lead's change is dropped.` when the lead's change waits; then the lead's note as today. When the pick's lead is in use and another lead's change waited, the lead's note is `model: staying on REF; the change to OTHER is cancelled` (D30) |
| A change that stopped the supervisor | A note | `sidekick: changed to anthropic:claude-haiku-5-5. Then the supervisor stopped (REASON); nothing more is delegated in this session. No task was restarted.` For a pick of two models, `The lead stays on Opus 5.5.` after it (D31) |
| After | The status line | `Opus 5.5 ✦ Haiku 5.5`; with a lead waiting, `Opus 5.5 (Sonnet 5.5 next turn) ✦ Haiku 5.5`; `Opus 5.5 ✦ GPT-6 Luna via OpenRouter` when both run there; the lead's name alone with no sidekick |
| After | `/status` | `fusion: Opus 5.5 ✦ Haiku 5.5 (opus+haiku)`, `sidekick: anthropic:claude-haiku-5-5 · effort high`, the profile, the blended rate, and `code goes to:` for the pair in use. While a task in progress runs on a model whose destination is not the sidekick's now, one more line: `tasks in progress still send code to: OpenAI` |
| At a resume | A note | `this session's tasks were last sent to OpenAI (openai:gpt-6-luna). This launch sends them to Anthropic (anthropic:claude-haiku-5-5).` Only when the two destinations differ (D27) |
| To the lead | Runtime events | One for each restarted task; one when a change opens delegation after a plan stop ("What the lead is told") |
| A refusal | The picker's detail line, or the notice | `not switched: ` and the sentence |

The names are `sent_to` of the destination (`models.rs:119`).

### The question

`Warning.target` (`models.rs:931`) becomes a pick:

```rust
pub(crate) enum Pick {
    Lead(ModelRef),
    Sidekick(ModelRef),
    Pair { lead: ModelRef, sidekick: ModelRef, slug: Option<&'static str> },
}
```

3g builds `Lead` and `Sidekick`. 3i adds `Pair`.

The rows become a struct of named rows, each a `String` or absent: title, subtitle, history, estimate, when, sent, sidekick, tasks, kept, answers. `layout` reads them by name. For `Pick::Lead` every row and every layout is byte for byte what it is today; the existing tests hold that and none changes.

**The sidekick's question,** at 80 columns:

```
Change the sidekick to Haiku 5.5?
New tasks go to Haiku 5.5. Nothing is re-read: every task starts empty.

  Tasks      2 in progress finish on GPT-6 Luna · 1 waiting restarts
  When       from the next task
  Sent to    Anthropic, from the next task: task briefs and the files they name
  Kept       for this session only

enter change · esc keep GPT-6 Luna
```

It is 9 rows, 8 with no task. It has no `c`: nothing is compacted.

**A fusion's question,** at 80 columns, in its own area (D29):

```
Change to Fable 5.2 ✦ Sonnet 5.5?
Fable 5.2 may have no cache here: its first request may re-read everything.

  History    412,000 tokens at $16.00 per million (1h cache write)
  Estimate   up to about $6.59 to re-read this history, then cached reads
  When       at the next request; the sidekick from the next task
  Sent to    Anthropic, as now
  Sidekick   Sonnet 5.5, sent to Anthropic from the next task
  Tasks      2 in progress finish on GPT-6 Luna · 1 waiting restarts
  Kept       for this session only

enter change · c compact first, then change · esc keep Opus 5.5 ✦ GPT-6 Luna
```

It is 12 rows. The figures are examples: the rate is the bundled row's for Fable 5.2 at the one-hour tier. With all four kinds of task the `Tasks` row takes two rows at 80 columns, and the question is 13 rows.

**The area.** A sidekick's question is drawn in the warning's 10 rows, as the lead's is (`LIVE_HEIGHT`, `app.rs:205`). A question for two models is drawn in 14 rows, the picker's cap (`PICKER_CAP`, `models.rs:27`), or in the terminal's rows when it has fewer. `App::overlay_rows` gives that height for a `Pick::Pair`, and it does not change while the question is open. Opened over the picker, any question keeps the picker's area, as today (`app.rs:202` to `203`): 14 rows with keys for Anthropic and OpenAI, and at least 10. So the full form above fits wherever the area has 12 rows, or 13 with every kind of task, and nothing of it goes into the transcript there.

In fewer rows the question first drops its blank rows, as the lead's does (`models.rs:1177` to `1179`): it is then the ten rows above without the two blank ones, which is how it fits a 10-row area. If it still does not fit, it takes its short form.

A side that does not change has no rows: a fusion with the lead in use is the sidekick's question under the fusion's title, and one with the sidekick in use is the lead's question under it.

**When it is asked.** The lead's half asks by today's rule: the change crosses, or the session has answered a request and the size is 20,000 or more (`commands.rs:266` to `267`). The sidekick's half asks when its destination is new (D8) or `tasks` finds any task. A sidekick alone asks by its half. A fusion asks when either half asks, once, with one answer. With neither, the change is made at once and the notes say so. A waiting change that the pick cancels asks nothing by itself: the cancel sends nothing anywhere ("What a choice cancels").

**Too large.** A fusion whose lead is too large has the answer row `c compact first, then change · esc keep`, as today. The sidekick changes at the answer. The lead changes after the compaction, or is dropped, and the note at the answer has already said the sidekick stays.

**The short form.** It is the merged rule for the lead's warning (`layout`, `models.rs:1183` to `1230`), applied to each row that says where something is sent.

- In the lead's own question: `Sent to`, when the change crosses, as today.
- In the sidekick's own question: `Sent to`, when its destination is new.
- In a question for two models: both rows, the lead's `Sent to` and the `Sidekick` row, when either names a new destination. They are the last rows dropped, and they go or stay together: a person who answers sees where both models are sent.

Where the area cannot show the title, those rows and the answer row together, Enter and `c` are not taken, and the answer row reads `window too small to confirm · esc keep NAME`. Esc still declines. A question with no new destination can be answered at any size, as the lead's can.

**The keys.** Enter, and `c` where the lead's half offers it. No new key answers. The chat already drains the session's queued events before Enter, `s` and `c` (`lib.rs:824` to `833`); nothing is added there.

### The screens

> The screens in 3h, 3j and 3k are superseded by [the model picker](../specs/2026-12-19-model-picker.md#what-the-person-sees). Parts 3b to 3e still cover changing the sidekick.

`Picker` gains `screen: Screen`, one of `Fusion`, `Lead`, `Sidekick`; a cursor for each; `alone: bool`; and `used_up: Vec<ModelRef>`.

- **`/model`** with a supervisor opens Select fusion. With none it opens Select lead (D12).
- **Select fusion** lists the fusions, a blank row, then `▸ Lead` and `▸ Sidekick`, each with the name of the model in use. Enter on either opens its screen, with the cursor on the model in use. There are no tabs.
- **Select lead** is today's screen. Reached from Select fusion, its Esc goes back there, with the cursor on the Lead row, and its hint reads `esc back`.
- **Select sidekick** is the same tree: the same groups, the same `no key` rows, the same superseded rule, read for the sidekick. `✓` marks the sidekick in use. No row is `too large`: a task starts empty.
- **Esc** on Select fusion closes the picker. On a screen opened alone it closes the picker too.
- **Keys on Select fusion.** Up and down move. A digit moves to that fusion and chooses nothing. `/` filters by name, id and slug. Enter on a fusion chooses it. Left and right do nothing: nothing folds.
- **The cursor** opens on the pair in use.
- **Marks.** `✓` after the pair in use. `→` after the pair that will be in use when a waiting change of the lead applies.

**The rows of a fusion.** With `W` the width, at most 96:

| Piece | Width | Text |
| --- | --- | --- |
| Prefix | 5 | The cursor or a space, a space, the number, a dot, a space. Rows after the ninth have five spaces after the cursor's cell less one, as model rows do |
| Name | the widest name and mark, plus 2; at most 34 | `LEAD ✦ SIDEKICK`, then ` ✓` or ` →`. Cut with `…` |
| Note | the widest note plus 2; nothing when no row has one | Dim. `via OpenRouter` or `custom` (D24) |
| Left bookend | the widest | The lead's list rates, `$4/$20`, by `rate` (`models.rs:661`); right-aligned |
| Line | 10, or 8 | `─`, with `✦` on the spark's cell; one space each side |
| Right bookend | the widest | The sidekick's list rates; left-aligned |
| Figure | the widest, after 2 spaces; nothing when no row has one | `69% ✦ $0.23`; right-aligned |

The price group, from the left bookend to the figure, is set against the right edge. The spare cells fall between the note and the left bookend. Part 3j draws the fifth form below at every width, and part 3k adds the four before it. The forms are tried in this order, and the first whose widest row fits is used for every row: note and a line of 10; note and a line of 8; no note and a line of 10; no note and a line of 8; no line and no figure, with `$4/$20 · $0.10/$0.50` at the right; the name alone. A note that has no column is on the detail line.

The `▸ Lead` and `▸ Sidekick` rows put the model's name where the note column starts, or would start.

**Select fusion at 100 columns by 30 rows,** with the bundled price table, keys for Anthropic and OpenAI, the pair Opus 5.5 and GPT-6 Luna, no usage, just opened, as part 3k leaves it. It is 13 rows:

```
Select fusion
Enter uses your pick for this session only.

❯ 1. Opus 5.5 ✦ GPT-6 Luna ✓                                       $4/$20 ────────── $0.10/$0.50
  2. Fable 5.2 ✦ Sonnet 5.5                                        $8/$40 ────────── $2/$10
  3. Opus 5.5 ✦ Haiku 5.5                                          $4/$20 ────────── $0.10/$0.50

  ▸ Lead                      Opus 5.5
  ▸ Sidekick                  GPT-6 Luna

opus+luna · sent to Anthropic and OpenAI, as now · claude-opus-5-5, gpt-6-luna · no usage yet

↑↓ move · 1-9 jump · / filter · enter use this session · esc close
```

The area is 14 rows, the height of Select lead with those keys (D15); the last row is blank. With usage on the pair in use, 93,000 tokens on the lead and 207,000 on the sidekick at a list cost of $0.0693, and with an OpenRouter key as well, the list is:

```
❯ 1. Opus 5.5 ✦ GPT-6 Luna ✓                          $4/$20 ──────✦─── $0.10/$0.50  69% ✦ $0.23
  2. Fable 5.2 ✦ Sonnet 5.5                           $8/$40 ────────── $2/$10
  3. Opus 5.5 ✦ Haiku 5.5                             $4/$20 ────────── $0.10/$0.50
  4. Opus 5.5 ✦ GPT-6 Luna    via OpenRouter          $4/$20 ────────── $0.10/$0.50
```

and the detail line ends `· $0.23 per million at list rates, 69% sidekick`. That screen is 14 rows.

**At 80 columns** the note has no column and the line is 10:

```
❯ 1. Opus 5.5 ✦ GPT-6 Luna ✓          $4/$20 ──────✦─── $0.10/$0.50  69% ✦ $0.23
  2. Fable 5.2 ✦ Sonnet 5.5           $8/$40 ────────── $2/$10
  3. Opus 5.5 ✦ Haiku 5.5             $4/$20 ────────── $0.10/$0.50
  4. Opus 5.5 ✦ GPT-6 Luna            $4/$20 ────────── $0.10/$0.50
```

The detail line of row 4 then begins `opus+luna@openrouter · via OpenRouter · …`. **At 60 columns** the line and the figure go:

```
❯ 1. Opus 5.5 ✦ GPT-6 Luna ✓            $4/$20 · $0.10/$0.50
```

and the detail line carries the blended rate after the destination. Under 80 columns the subtitle is `enter: this session`, as today (`models.rs:757` to `758`).

**Heights.** A screen is roomy when its rows, its blank rows and the seven rows around the list fit the area: with the blank row between its two groups, Select fusion is roomy up to four fusions. With more it drops every blank row. **At the 10-row floor** it is the title, the subtitle, six list rows, the detail line and the hints, and the title's right reads `1-6 of 7`. The window follows the cursor, as today (`models.rs:822` to `824`). The footer drops hints in today's order (`models.rs:783` to `804`); it has no fold hint here.

### The range bar

A new file, `crates/fusor-tui/src/fusions.rs`, holds the bar and the figures as functions of plain values. The screens call them at each draw with what they have just read. None keeps a value.

- **The bookends** are the two models' list rates, input and output, as `$4/$20`. A model with no price row has `no price` as its bookend, and then no line is drawn and no figure shown.
- **The line** is `n` cells of `─`, `n` being 10 or 8.
- **The spark** is drawn when the pair has tokens. With `s` the sidekick's tokens and `t` the pair's, its cell from 0 is `(2·s·(n−1) + t) ÷ (2·t)` in whole numbers, which is `s ÷ t × (n−1)` rounded half up. When `0 < s < t` the cell is held to 1 through `n−2`. With `s` of 0 it is cell 0, and with `s` of `t` cell `n−1`.
- **The share** is `(200·s + t) ÷ (2·t)` per cent, in whole numbers. `<1%` and `>99%` by D17.
- **The rate** is `PairUse::blended`. It prints with two decimals, rounded half away from zero. Under $0.10 it prints two significant figures: `$0.043`.
- **The figure** is `69% ✦ $0.23`. With no tokens there is no spark and no figure. A pair with an unpriced request has no figure either (D19): `figure` gives the empty string, and the row has no line, since one of its bookends is `no price`.
- **Before any usage** a pair has its line and bookends and nothing else. **A pair this session ran on earlier** keeps its entry in the tally, so its row has a spark. **A change of the sidekick** starts a pair with no entry.
- **The same model on both sides** is a pair like any other: two equal bookends, and a spark at the sidekick's share.
- **Colour, with full colour** (`App.true_colour`): cell `i` of the line is `mix(BLUE, AMBER, i ÷ (n−1))`. The spark's cell is `SPARK`. For a row that is not the pair in use, each of those colours is mixed toward black at 0.55, the banner's own figure (`banner.rs:119`). The spark in the name is `SPARK`, and so is the one in the figure.
- **Without full colour,** which is a terminal that does not say `truecolor` or `24bit`, or one with `NO_COLOR` set: the line is dim with no colour, and every spark is plain. The position carries the meaning.
- **Nothing animates.** The chat already redraws at every poll of the tasks while it delegates (`lib.rs:1134` to `1137`), so a spark moves within a poll of the request that moved it.

### The pair's profile

Launch gives the chat one more thing, in `TuiLaunch.pair`:

```rust
/// What launch knows of a pair of models.
#[derive(Clone)]
pub struct PairSetup {
    /// The profile of a lead and a sidekick at the launch's level: its label, whether it is
    /// tuned for the pair, and the sidekick's effort.
    pub profile: Arc<dyn Fn(&ModelRef, &ModelRef) -> PairProfile + Send + Sync>,
}

pub struct PairProfile {
    pub label: String,
    pub tuned: bool,
    pub sidekick_effort: Effort,
}
```

The closure calls `profile::for_pairing` and reads the level `run_profile` chose (`headless.rs:449`). `tuned` is false for `generic`. `Controls` keeps `profile: String`, the launch's label, for a session with no sidekick. `TuiLaunch.sidekick` and `Controls.sidekick` go: the supervisor is asked.

**Which pair is asked about** (D10). Every use names its two models; none takes "the pair on screen" by default.

| Use | Lead | Sidekick |
| --- | --- | --- |
| `/status` and `/cost`: the label, and whether it is tuned | The lead on screen | The sidekick in use |
| A change of the sidekick alone: the effort and the record's label | The lead on screen | The new sidekick |
| A pick of two models: the sidekick's effort, and the label on both records | The pick's lead | The pick's sidekick |
| A change of the lead alone: the label on the lead's record | The new lead | The sidekick in use |
| The re-tuning after a change of the lead | The lead the session's event names | The sidekick in use |

**The re-tuning.** The chat learns the lead in use in one place, `App::show_model` (`app.rs:709`). The session's event for a change that took effect and its event for an undo both end there, and so does its event for a change that was dropped (`app.rs:876` and `887`). With a sidekick, `show_model` asks the closure for that lead and the sidekick in use, and calls `Sidekicks::tune` with the effort. So the sidekick is tuned for the new pair when the lead's change takes effect, tuned back when it is undone, and tuned back when the lead's half of a pick is dropped. One more place calls it: where a person cancels a waiting change by choosing the lead on screen again (`request_change`, `commands.rs:354` to `355`), since the session sends no event for that.

`/status` does not work the effort out. It prints `Sidekicks::effort`, the supervisor's own.

### Money, and what is honest

- **Every figure is from list prices and metered tokens.** The bookends are list rates. The blended rate is list cost over tokens. Both say so where they are explained: `at list rates` on the detail line and in `/status`.
- **No new dollar sum.** Step 3 prints no amount of money spent. The lead's estimate in a fusion's question is today's.
- **A turn or a task paid by a ChatGPT plan.** The sign-in track's display table rules every dollar figure, and has one row for this step: "The model picker's estimate and the blended rate: list rates, as today. Not changed by this step." Step 3 agrees with it. A plan request counts in the blended rate at list rates and in no sum. The task row shows `Plan` or `$0.1200 + Plan` when there is room. Step 3 changes only which model the row names. `spend so far` and the status line's spend are not touched.
- **Where the two tracks meet.** The session's tally line, on both sides of 4e's branch ("Merge order"). The replay, which prices a marked record by `turn_cost` (3b). No launch can select plan access until sign-in step 5, so until then every live request is metered.
- **A plan model with no price row** has no line and no blended rate. Sign-in step 5 may open a session on one; the tally then takes `None` for its cost.

### Unchanged behaviour

| What | How it is held |
| --- | --- |
| A session that never opens the picker | No new record but the starting one, which a `stream-json` run prints as one line (correction 9). `a_sidekick_record_changes_no_replay_and_no_sum` (3b). The sidekick's effort is the launch's until a model changes. Every existing test of the agent, the supervisor and the chat passes unchanged, but for the literals named in each part |
| A meter with no tally | `a_session_whose_meter_has_no_tally_runs_as_before` (3a) |
| The supervisor's choice of model for each attempt | `every_attempt_runs_on_the_launch_sidekick`, written first in 3c, before the field is touched |
| A change of the lead alone | Every test of `crates/fusor-tui/src/models/tests.rs` and `commands/tests.rs` that types a lead's name passes unchanged. `the_warning_fits_10_rows_and_80_columns` (`models/tests.rs:2878`), `a_new_destination_is_named_before_the_answer_at_any_size` (line 3065) and `a_window_too_small_to_show_a_new_destination_cannot_confirm_it` (line 4736) are not edited |
| A run with delegation off | `with_no_supervisor_the_picker_opens_on_select_lead` (3j). `status_keeps_the_launch_profile_after_a_model_switch` (`commands/tests.rs:1410`) passes unchanged |
| `-p` | `print_launch_is_unchanged` (`launch.rs:2323`) passes unchanged. The text and `json` formats print what they printed: `a_print_run_has_one_sidekick_record_and_prints_what_it_printed` (3b). `stream-json` gains one line and nothing else: `a_delegating_stream_json_run_gains_exactly_one_line` (3b). Nothing in `headless.rs` calls `Sidekicks::change`, `Sidekicks::tune` or the lead's handle |
| Limits and routing | `limits_and_routing_stay_as_launched_after_a_switch` (3d) |

---

## Part 3a: the table of fusions, and the tally

**Base:** `main` at `cb13457` or later. **Not while the sign-in track's 4e is open** ("Merge order").

### Files

| File | Change |
| --- | --- |
| `crates/fusor-provider/src/pairing.rs` | `Fusion`, `FUSIONS`, `fusion`, `fusion_of`. |
| `crates/fusor-provider/tests/pairing.rs` (new) | Three tests. |
| `crates/fusor-agent/src/tally.rs` (new) | `SideUse`, `PairUse`, `tokens`, `Tally`, without `replay`. |
| `crates/fusor-agent/src/lib.rs` | `pub mod tally;` and `pub use tally::{PairUse, SideUse, Tally};`. |
| `crates/fusor-agent/src/meter.rs` | The tally on the top meter. |
| `crates/fusor-agent/src/session.rs` | The helper and the seven lines. |
| `crates/fusor-agent/tests/tally.rs` (new), `tests/compact.rs` | Tests. |
| `crates/fusor-code/src/launch.rs` | The meter's tally, made with the launch's lead; the sidekick set when delegation starts; two tests. |
| `docs/plans/2026-12-17-chatgpt-sign-in-step-4.md` | One paragraph, copied from Task 3. |

### Task 1: the table of fusions

**Change.** As in "A fusion".

**Tests,** in `crates/fusor-provider/tests/pairing.rs`:

- `every_bundled_fusion_names_models_that_parse` (spec): for each row, `parse_model_ref` (`models.rs:229`) of `provider:id`, with an empty environment, gives the row's reference back, for the lead and for the sidekick. The slugs are the spec's six, in its order, and no two are equal. No slug holds a space, and none is `save` or `sidekick`.
- `a_fusion_is_found_by_its_slug_and_by_its_pair`: `fusion("fable+sonnet")` and `fusion_of` of its two models are the same row. `fusion("opus-luna")`, a profile's name, is `None`. `fusion_of` of the OpenRouter pair is `opus+luna@openrouter`, not `opus+luna`.
- `each_default_pairing_is_a_bundled_fusion`: for the three sets of keys `default_pairing` accepts (`pairing.rs:66` to `91`), `fusion_of` of its pair is `opus+luna`, `opus+luna@openrouter` and `opus+haiku`.

**Verify:** `cargo test -p fusor-provider --test pairing`.

### Task 2: the tally

**Change.** `tally.rs` and the meter, as in "The usage tally".

**Tests,** in `crates/fusor-agent/tests/tally.rs`. A helper makes a price row with no long-prompt rates, and a `Usage` from four counts.

- `the_blended_rate_is_list_cost_over_tokens_priced_per_request` (spec). A lead request of 1,000 input, 90,000 cached reads and 2,000 output at $4, $0.20 and $20 per million costs $0.062 for 93,000 tokens. A sidekick request of 20,000, 180,000 and 7,000 at $0.10, $0.01 and $0.50 costs $0.0073 for 207,000. `blended` is `0.231`. Then, on a row with long-prompt rates: two requests, each under the threshold, whose prompts together pass it, cost the sum of two base-rate costs, not one long-rate cost.
- `the_blended_rate_is_the_weighted_mean_of_the_two_effective_rates` (spec): for the entry above, `blended` equals the two sides' own rates weighted by their tokens. A second case where the sidekick's own rate is the higher of the two.
- `tokens_are_input_every_write_tier_cached_reads_and_output`: a usage with writes in two tiers and a `thinking` count; `tokens` is the sum without `thinking`.
- `a_request_is_filed_under_the_pair_in_effect`: with the lead A and the sidekick X set, a lead request and a sidekick request land in (A, X). After `set_lead(B)`, a sidekick request by X lands in (B, X) and (A, X) is as it was.
- `a_sidekick_change_starts_the_new_pair_with_no_usage` (spec): after `set_sidekick(Y)`, `pair(A, Y)` is `None`, and `pair(A, X)` still holds its tokens. A request then lands in (A, Y).
- `a_lead_with_no_sidekick_is_filed_alone`: with no sidekick set, a lead request is in no pair `pair` returns. A tally just made with the lead A answers A from `lead()`, and a sidekick request by X then lands in (A, X): no `set_lead` was called and no sidekick was set (D32).
- `an_unpriced_request_counts_its_tokens_and_gives_no_rate` (D19): the entry is marked `unpriced`, `tokens` counts the request, and `blended` is `None`.
- `the_tally_is_found_from_any_meter_of_the_chain`: a meter two below a top meter made `with_tally` returns that tally. A chain made with `new` returns none. `charge` and `exhausted` are as before on both.

**Verify:** `cargo test -p fusor-agent --test tally`.

### Task 3: every session feeds it

**Change.** The helper and the seven lines in `session.rs`, as in "The usage tally".

**Tests,** in `crates/fusor-agent/tests/compact.rs`, on its harness (`session_on`, line 216; `Opts`, line 151; `prices`, line 79). `Opts` gains a meter, so a test can hand in one made `with_tally`.

- `every_request_that_reports_usage_is_tallied_once`: a session with a tally and the sidekick X set runs: a turn; a failed attempt that reports usage, then its retry; and a requested compaction whose first attempt fails with usage. The pair (lead, X) holds, on its lead side, the sum of `tokens` of every usage the fake reported and the sum of their `turn_cost`. The session's `spend_usd()` equals that cost: nothing was counted twice or missed.
- `a_change_of_the_lead_files_later_requests_under_the_new_pair`: one turn, a change inside the destination, one turn. Each pair holds its own turn.
- `a_sidekick_session_is_filed_under_the_lead_in_use_and_its_own_model`: a second session with the role sidekick (`lead_loop.rs:1949` shows the setting) on a meter whose parent is the tallied one. Its turn lands on the sidekick side of (lead, its model).
- `a_session_whose_meter_has_no_tally_runs_as_before`: the first test's script on a plain meter gives the same log, record for record but for times, and the same spend.
- `a_plan_request_counts_at_list_rates_in_the_blended_rate_and_in_no_dollar_sum` (spec): only when 4e is in this part's base ("Merge order").

In the test module of `crates/fusor-code/src/launch.rs`, on its `Fixture`:

- `the_launch_meter_has_a_tally_and_names_the_sidekick_only_when_it_delegates`: an interactive launch in a repository: `launch.meter.tally()` is there and its `sidekick()` is the launch's sidekick. With `--no-delegate` the tally is there and has no sidekick.
- `the_launch_names_the_tallys_lead_before_the_lead_session_opens` (D32): the lead's startup is held, which here means the test never calls `Session::new` or `Session::resume` on what launch returned. A new launch, a launch with `--no-delegate`, and a resumed launch of a session that delegated (`delegated_session`, line 1941, and `prepare_resuming`, as `a_resume_applies_the_current_mode_before_restarting_tasks` uses them, line 2022): in each, `launch.meter.tally()` answers the launch's lead from `lead()`. In the resumed one the supervisor is there, so its resume has already run. A sidekick request added to that tally then, as a restored task's session would add it, lands on the sidekick side of (the launch's lead, its model). The same request on a restored task's own session is 3d's test, where the supervisor's harness has a tally.

**The paragraph for the sign-in plan.** That plan's section "Merge order with the model picker's track" covers step 2's parts only. Copy the paragraph below to the end of that section, after its line that begins `**Each part's reviewer checks are worded against "this part's base":**` and before the heading `## Decisions the spec leaves open`. Change no other line of that file.

> **And step 3 of that track.** `docs/plans/2026-12-17-fusion-picker-step-3.md` (parts 3a to 3k) has the table for it, under "Merge order with the sign-in track". Five things there bind this step's builders.
>
> - **4e.** Part 3a puts one line beside each place `session.rs` charges a cost. The line feeds a tally of tokens and their cost at list rates. It stays outside 4e's branch for a plan request, and still gets `turn_cost` of the price row when nothing is charged. 3a is not open while 4e is open.
> - **4e or 3a, whichever merges second,** writes `a_plan_request_counts_at_list_rates_in_the_blended_rate_and_in_no_dollar_sum` in `crates/fusor-agent/tests/compact.rs`.
> - **4f.** Part 3g adds `App::open_picker` and `App::open_warning`, the only places the picker and the warning open. `leave_front` goes in those two functions. If 4f merges first, 3g moves its two calls there.
> - **4g.** The key's client goes inside the chat's one function that calls launch's builder. That is `Controls::lead_provider`, or `Controls::client` if 3g merged first; 4g then puts its answer inside it.
> - **4c, which has merged.** Parts 3c to 3e build on its lock and its block in `run_sidekick`. They make `delegation_open` visible to the crate, and call it when a change of the sidekick makes `plan_refusal` pass. They put the two reads of the sidekick's model in `plan_access.rs` behind a lock; 4g, which removes the gate on `use_openai_key`, keeps that.
>
> That plan's "What is left for the sign-in track" lists what 4f and 4g still owe the picker.

**Verify:** `cargo test -p fusor-agent --lib`, `cargo test -p fusor-agent --test compact --test tally`.

### Verifying 3a

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --workspace --tests
cargo test -p fusor-provider --test pairing
cargo test -p fusor-agent --lib
cargo test -p fusor-agent --test tally --test compact --test rebuild --test resume
```

The first two are the pre-commit hook (`.githooks/pre-commit`). The third is CI's second lint job. These seven are "the seven commands" in the parts below, with each part's own tests in place of the last three.

**The builder's sandbox cannot run** tests that start a process or need git, and cannot commit. **Integrator only:** `cargo test -p fusor-agent --test hooks --test lead_loop`; `cargo test -p fusor-supervisor`; `cargo test -p fusor-code`, which holds this part's launch test; `cargo test -p fusor-tui --lib`.

### How the reviewer checks 3a

1. `default_pairing` and every constant of `pairing.rs` are as they were.
2. In `session.rs` the diff is one helper and seven call lines. Each of the five sits beside a `turn_cost` that was already there, and passes that value. The call in `switch_model` stands after the record is written.
3. The tally is never read by `charge`, `exhausted` or any budget check. `Tally::new` takes the lead, and nothing makes a tally without one. In `launch.rs` the tally is made on the meter's own line, before `start_delegation` is called.
4. No `SessionDeps`, `LeadConfig` or `SupervisorDeps` gained a field. No file under `crates/fusor-supervisor` is in the diff.
5. The sign-in plan's diff is the one paragraph of Task 3, word for word, at the end of its merge-order section.
6. Reproduce one claim: remove the tally line at `session.rs:1681` and see `every_request_that_reports_usage_is_tallied_once` fail on the failed summary's tokens.

---

## Part 3b: the starting record, and the tally at a resume

**Base:** 3a's merge commit.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-agent/src/session.rs` | The starting record in `open`. |
| `crates/fusor-agent/src/tally.rs` | `Tally::replay`. |
| `crates/fusor-code/src/stats.rs` | `tally`. |
| `crates/fusor-code/src/launch.rs` | `reopen` fills the tally. |
| `crates/fusor-agent/tests/{tally,resume,rebuild}.rs`, the test modules of `stats.rs` and `launch.rs` | Tests. |
| `crates/fusor-code/tests/delegation.rs` | One test of the printed stream, for the integrator. |
| `CHANGELOG.md`, `docs/headless.md` | One entry; one sentence. |

### Task 4: the starting record

**Change.** As in "The starting record, and a resume", and the two pages:

- `CHANGELOG.md`, under `[Unreleased]`, `Changed`: a session that delegates writes one more record at its start and at each resume: a `model_switch` with `role: sidekick`, which names the sidekick. `-p --output-format stream-json` prints it as one more line, straight after `session_started` or `session_resumed`. No other line changes, and no total changes.
- `docs/headless.md`, after the `--output-format` item (lines 46 to 47), one sentence: a run that delegates prints a `model_switch` line with `role: sidekick` straight after `session_started`, naming the sidekick's model.

**Tests,** in `crates/fusor-agent/tests/resume.rs`:

- `a_session_records_its_starting_sidekick_before_the_first_request` (spec): a new lead session on a meter whose tally has the sidekick X. Its log's second record is `model_switch` with the role sidekick, no `from`, `to` X and `confirmed` false. It comes before the first `ModelTurn`. The `fusion` is the slug when the pair is a bundled one, and absent else.
- `a_resume_that_delegates_records_its_sidekick_again`: resumed with the tally still on X, the log gains `SessionResumed` and then one sidekick record to X. Resumed with Y, it gains one to Y. Resumed with a tally that has no sidekick, it gains `SessionResumed` alone.
- `a_session_with_no_sidekick_records_none`: a tally with no sidekick, and a meter with no tally: the log has no `model_switch`. A session with the role sidekick writes none either.

In `crates/fusor-agent/tests/rebuild.rs`:

- `a_sidekick_record_changes_no_replay_and_no_sum`: a hand-written log with a tool round, a lead change and a compaction, and a copy with sidekick records put at five places, the first place included. `rebuild_requests` gives equal requests for both. `billed_costs` gives equal costs. In the test module of `stats.rs`, under the same name: `Summary::from_log` gives equal summaries.

**Verify:** `cargo test -p fusor-agent --test resume --test rebuild`.

### Task 5: the tally at a resume

**Change.** `Tally::replay`, `stats::tally` and the two lines of `reopen`, as in "The starting record, and a resume".

**Tests,** in `crates/fusor-agent/tests/tally.rs`, on hand-written records with set times:

- `a_plan_record_is_priced_by_turn_cost_when_the_tally_is_rebuilt` (spec): a lead `ModelTurn` with `billing: plan` and `cost_usd` 0 adds its tokens and `turn_cost` of its row. A metered turn whose logged cost is not `turn_cost` of today's row adds its logged cost.
- `a_sidekick_record_is_placed_by_its_time`: a lead log that changes its lead at a known time, and a child log with one turn before it and one after. Each lands under the lead of its time.
- `a_log_from_before_the_starting_record_leaves_its_earlier_requests_out`: a lead log with two turns and then a sidekick record. The first two are in no pair `pair` returns; a third turn after the record is.
- `a_resume_with_no_sidekick_record_is_filed_under_the_lead_alone`: a lead log with a sidekick record and a turn, then `SessionResumed` with no sidekick record after it, and a turn. The second turn is in no pair `pair` returns. After the replay the tally's `sidekick()` is what it was before it: none in a tally just made, and Y in a tally whose sidekick was set to Y first.
- `a_record_with_no_price_row_marks_the_pair` (D19).

In the test module of `crates/fusor-code/src/stats.rs`, as `a_turn_after_a_cross_provider_switch_is_keyed_at_the_new_provider` builds a real session:

- `the_tally_rebuilt_on_resume_equals_the_live_tally` (spec): a store in a temporary directory. A lead session on a tallied meter with the sidekick X runs a turn, changes its lead, runs a turn. A child session of it, with the role sidekick and the model X, runs two turns on a meter below the lead's, one before the change and one after. Then a new tally filled by `stats::tally` for the lead's id equals the live tally, pair for pair: tokens and cost on each side. A second case: the session is then resumed on a tally with no sidekick, as a resume with delegation off is, and runs one more turn. The live tally files that turn under the lead alone, and a new tally filled from the log equals it.

In the test module of `launch.rs`:

- `a_resumed_launch_has_the_earlier_usage_in_its_tally`: on `billed_session` (line 1594), a resumed launch's tally holds the lead's tokens. Resumed with `--no-delegate`, after a sidekick record is added to that log, the tally has no sidekick in effect.
- `a_print_run_has_one_sidekick_record_and_prints_what_it_printed`: a delegating `-p` launch, driven to its end on fakes as `resumed_delegating_session_counts_earlier_spend_once` is (line 1784). The lead's log holds exactly one `model_switch`, with the role sidekick, and it is the log's second record. `Summary::from_session` equals the summary of the same log with that record taken out, so the text and `json` results are what they were.

In `crates/fusor-code/tests/delegation.rs`, which runs the binary and needs git, so it is the integrator's:

- `a_delegating_stream_json_run_gains_exactly_one_line`: a delegating `-p --output-format stream-json` run, set up as `p_delegates_merges_and_lands_in_place` is (line 397). As in `stream_json_prints_one_line_per_log_event_then_the_result` (`tests/headless.rs:250`), the printed lines are the lead's log, line for line, then the result. Exactly one printed line has the type `model_switch`. It is the second line, its role is `sidekick` and its `to` is the sidekick's model. With that line taken out, the types of the printed lines, in order, are a list the test holds: what the same run prints at this part's base. The integrator runs the test once at the base, with the three `model_switch` assertions off, to confirm the list. The result object's `model_usage` and its total cost equal those of the run at the base.

**Verify:** `cargo test -p fusor-agent --test tally`, `cargo test -p fusor-code --lib stats::`.

### Verifying 3b

The seven commands, with `cargo test -p fusor-agent --test tally --test resume --test rebuild --test compact` and `cargo test -p fusor-code --lib stats::`. **Integrator only:** the four of 3a. `cargo test -p fusor-code` holds the two launch tests and the stream test. If a test elsewhere fails only because a delegating lead's log now has one more record, change that test by the one record and say which in the hand-back.

### How the reviewer checks 3b

1. The record is written in one place, after the start or resume record, and only by a session whose role is lead. It is written whenever the tally has a sidekick, at a start and at a resume.
2. `rebuild.rs` is not in the diff. No arm that sets the replay's lead changed.
3. `Tally::replay` reads a plan record's tokens and prices it by `turn_cost`. It never reads a marked record's `cost_usd`.
4. `Tally::replay` keeps its two models in locals. It calls neither `set_lead` nor `set_sidekick`, and it clears its sidekick at each `SessionResumed`.
5. `reopen` fills the tally once. The supervisor's restore (`fusor-supervisor/src/resume.rs:416` to `440`) is not in the diff.
6. The changelog and `docs/headless.md` both name the new `stream-json` line. Neither the changelog nor the pull request says that nothing printed changes.
7. Reproduce one claim: let `replay` take the lead in use at the end of the log for every child record, and see `a_sidekick_record_is_placed_by_its_time` fail.

---

## Part 3c: the supervisor's sidekick can be replaced

**Base:** `main` after 3b. The sign-in track's 4c is in it. Read `crates/fusor-supervisor/src/plan_access.rs` first: `use_openai_key` there replaces a client in the map under the same locks this part uses, and `delegation_open` there is the event this part sends too.

**Who runs this part's tests.** This holds for 3c, 3d and 3e. Every test in `crates/fusor-supervisor/tests/` but those of `machine.rs` builds a repository with git, and the builder's sandbox has none. So the builder writes these tests and compiles them, and never sees one run. The integrator runs them, and a test that fails then is fixed by the integrator or sent back. To keep that cheap, the builder:

- keeps each such test small: one behaviour, one scripted run, about 70 lines at most, with its set-up in a shared helper;
- follows a test that exists for each piece of scripting, and names it in a comment: the plan names one for each;
- lists every test it could not run in its hand-back, by name, with the helper each uses.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-supervisor/tests/sidekick.rs` (new) | The pin, then this part's tests. |
| `crates/fusor-supervisor/src/sidekick.rs` (new) | `SidekickChange`, `TaskCounts`, `ChangeRefused`, `Changed`, `Sidekicks`, and its `impl` for `Supervisor`. |
| `crates/fusor-supervisor/src/lib.rs` | The module and its exports. |
| `crates/fusor-supervisor/src/supervisor.rs` | `sidekick: Mutex<SidekickConfig>`; `keep_remote: bool`; the reads; the snapshot in `run_sidekick`. |
| `crates/fusor-supervisor/src/end_run.rs` | Line 514 reads the new `keep_remote`. |
| `crates/fusor-supervisor/src/plan_access.rs` | 4c's two reads of the model go through the lock. `delegation_open` becomes `pub(crate)`. |

`SidekickConfig` and `SupervisorDeps` are not changed, so none of their literals is. In this part `change` does steps 1 to 5 and 7 of "The supervisor's sidekick", less the tally. Step 7's event for delegation is in this part. Step 6, the tally, `tune` and `tasks` are 3d's. Step 8 is 3e's. Until 3d, `tasks` returns the default and `tune` does nothing; `effort` is built here. `Changed.stopped` is always none until 3e: nothing in `change` writes to the journal before then. The `delegation` event is queued at the end of `change`, where 3e will put its restarts before it can be reached.

### Task 6: pin what an attempt runs on

This task comes first, and is finished before any file under `src` is touched.

**Test,** in `crates/fusor-supervisor/tests/sidekick.rs`, on the shared harness (`H`, `tests/common/mod.rs:750`; `Opts`, line 554; `model`, line 541):

- `every_attempt_runs_on_the_launch_sidekick`: one Edit task whose gates fail once, so it runs two attempts, and a second task after it. Each of the three child sessions has the launch's sidekick in its `meta.json`. Each request the sidekick's fake received names that model's id. `task_rows()` gives that model for both tasks, while they run and after.

Run it at this part's base and see it pass.

### Task 7: the replaceable sidekick, the guard and the client

**Change.** As in "The supervisor's sidekick" and D7, D9, D11 and D21.

**Tests,** in the same file. A helper builds a `SidekickChange` for a model with the launch's effort and cache intent. Two more fakes stand for other providers (`FakeProvider::with_id`, `fake.rs:55`), and the test price table gains a row for a model at each.

- `a_running_attempt_finishes_on_the_model_it_started_with` (spec): the sidekick's provider is held mid-request (`HeldProvider`, `fake.rs:146`). A confirmed change to a model at a second provider is made. The held request is released. Every request of that attempt reached the first fake and names the first model. The second fake received nothing.
- `a_retry_after_a_switch_uses_the_new_sidekick` (spec): the gates fail the first attempt; the change is made while the gates run; the second attempt's session has the new model in its `meta.json`, and its requests reach the second fake.
- `a_task_started_after_a_switch_uses_the_new_sidekick`.
- `an_unconfirmed_change_to_a_new_destination_is_refused`: `Err(Unconfirmed)`; `current()` is the old model; the next attempt runs on it; the second fake received nothing. The same change with `confirmed` true is taken. A change inside the destination, to a second model at the first provider, is taken with `confirmed` false.
- `a_change_needs_a_client_for_its_provider`: to a provider the map lacks, with no client: `Err(NoClient)`. With a client of another provider: `Err(WrongClient)`. Neither changes `current()`.
- `a_given_client_never_replaces_one_the_supervisor_holds` (D11): a change to a second model at the launch sidekick's provider carries another fake with that provider's id. The next attempt's requests reach the first fake.
- `a_client_given_with_a_change_is_scanned`: the harness's scanner knows one value. A change carries a bare fake. A task whose brief holds the value is started. The fake received nothing, and the attempt failed with the scanner's refusal.
- `an_unpriced_sidekick_is_refused`: `Err(NoPrice)`, whose text names the model.
- `nothing_changes_once_the_supervisor_has_stopped` (D21): after `stop_for_tests` (`supervisor.rs:868`), `Err(Stopped)`.
- `a_change_that_lifts_the_plan_refusal_tells_the_lead_delegation_is_open` (D26), built as 4c's `after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again` is, on its `stopped` helper (`tests/plan_access.rs`): a task has stopped on the plan's limit, so delegation is closed. A confirmed change to a model at a metered fake of another provider is made. The lead's next events hold one `delegation` event with `status="open"`, whose text names the new model and ends with 4c's sentence about a paused task. A `Delegate start` is accepted. `plan_stops().closed` still holds the limit. Then a change back to the plan's model: no event is queued, and a `Delegate start` is refused with the limit's text. A change between two metered models queues no `delegation` event.

The pin of Task 6 passes unchanged.

**Verify:** `cargo build -p fusor-supervisor --tests`. The tests need git: they are the integrator's.

### Verifying 3c

The seven commands, with `cargo build -p fusor-supervisor --tests` in place of the test runs. **Integrator only:** `cargo test -p fusor-supervisor`, all of it; `cargo test -p fusor-code`; `cargo test -p fusor-tui --lib`.

### How the reviewer checks 3c

1. No read of the sidekick's model, effort or cache intent is left outside the lock. `keep_remote` is read from its own field in the three places it was read.
2. `run_sidekick` takes one snapshot of the config, in the lock block that sets `session_live`. The session's config and the tool list come from it, and 4c's later block takes the client for the snapshot's provider. No line of `run_sidekick` reads the sidekick's lock a second time.
3. `change` holds the state lock from its first check to its last write. Nothing is written before its last refusal. The order of locks is state, sidekick, providers, and none is held across an await.
4. The guard compares destinations with `Destination::of`, and nothing else decides it.
5. A given client goes into the map only when the map has none for that provider, and only wrapped in the scan.
6. Nothing outside tests calls `change`. No file under `crates/fusor-tui` or `crates/fusor-code` is in the diff.
7. The `delegation` event is queued only when `plan_refusal` refused before the change and passes after it. `PlanState` is not written by `change`.
8. The hand-back lists the tests the builder could not run.
9. Reproduce one claim: let a given client replace the map's, and see `a_given_client_never_replaces_one_the_supervisor_holds` fail.

---

## Part 3d: each task's own model, the record, effort and the counts

**Base:** 3c's merge commit.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-supervisor/src/task.rs` | `Task.model: Option<ModelRef>`. |
| `crates/fusor-supervisor/src/supervisor.rs` | The claim's literal (line 1424 region); `run_sidekick` sets it; `task_rows` reads it. |
| `crates/fusor-supervisor/src/resume.rs` | A restored task takes its last session's model (lines 421 to 427). |
| `crates/fusor-supervisor/src/sidekick.rs` | The record; the tally; `tasks`; `tune`. |
| `crates/fusor-supervisor/tests/sidekick.rs`, `tests/resume.rs`, `tests/common/mod.rs` | Tests; the harness can be given a session meter made `with_tally`. |
| `crates/fusor-tui/src/panel/tests.rs` | One test. |
| `crates/fusor-code/src/stats.rs` | One test in its test module. No other change. |

### Task 8: a task's own model

**Change.** `Task.model` is set from the snapshot, in the lock block where the snapshot is taken and the session is marked live (D7). `task_rows` (`supervisor.rs:3283`) gives it, or the sidekick in use for a task with no attempt yet (D20). On a resume, the loop that reads each child session's meta (`resume.rs:421`) sets it from that meta; the sessions come in id order, so the last one stands.

**Tests.**

- `the_task_panel_shows_each_tasks_own_model` (spec), in `tests/sidekick.rs`: a first task finishes on the launch's sidekick; after a change a second runs on the new one. `task_rows()` gives each its own model. A third task, queued behind the second, shows the new one.
- `a_resumed_task_shows_its_last_attempts_model`, in `tests/resume.rs`: a session whose task ran one attempt on each of two models is resumed. The row shows the second.
- `a_task_row_names_its_own_model` in `crates/fusor-tui/src/panel/tests.rs` checks that two rows with different models show their respective display names.

### Task 9: the record, effort and the counts

**Change.** Steps 6 and 7 of `change` in full, in their order: the record is appended before a given client is installed and before the config is replaced. `tune`, as in "The supervisor's sidekick". `tasks(next)` counts, under the state lock:

- **waiting**: the state is Waiting and the saved state is Running;
- **restarts** and **stays**: the state is Running and a pause is recorded; which of the two is D23's rule, on the task's own model and `next`;
- **in progress**: a session of the task is live (`Task.session_live`, `task.rs:119`) and the task is in neither group above;
- **models**: `Task.model` of each task in progress, each model once.

**Tests,** in `tests/sidekick.rs`:

- `a_switch_writes_one_sidekick_record_in_the_leads_log`: after a confirmed change the lead's log has one new `model_switch`: the role sidekick, `from` the old model, `to` the new, `confirmed` true, and the `fusion` and `profile` the change carried. A refused change writes none. A change to the model in use writes none.
- `a_change_whose_record_cannot_be_written_changes_nothing`: the lead's log is made unwritable as 4c's `a_failed_answer_write_leaves_plan_delegation_closed` makes the journal so (`tests/plan_access.rs`). A confirmed change that carries a client for a provider the map lacks is `Err(Journal)`. `current()` is the old model. The map did not keep the client: the test's own handle is the only one left (`Arc::strong_count` is 1), and a second change to that provider with no client is `Err(NoClient)`.
- `a_retune_changes_the_effort_of_new_attempts_and_nothing_else`: at the Max level, with the launch's effort `xhigh`, `tune(high)` is called while an attempt is held mid-request. `effort()` is `high`. The held attempt's `meta.json` keeps `xhigh`; the next attempt's has `high`, the same model and the same cache intent. The lead's log gained no record, and the lead no event.
- `a_new_attempt_takes_the_new_effort_and_cache_intent`: the next session's `meta.json` has the change's effort and cache intent.
- `limits_and_routing_stay_as_launched_after_a_switch` (spec): after a change, a brief the launch's routing keeps on the lead is still advised against, and the attempt limit is still the launch's: the task goes to Takeover after the same number of failed attempts.
- `the_counts_name_the_tasks_a_change_finds`: one task held mid-request, one waiting on a rate limit, one paused with `credits_exhausted`. For a model at another provider: 1 in progress, `models` the launch model alone, 1 waiting, 1 restarts, 0 stays. For another model at the same provider: 1 stays and 0 restarts.
- `a_task_counted_in_progress_runs_on_the_model_the_count_named` (D7; the review's finding 5): a task is started, and a confirmed change to a second provider's model is made as soon as the task is Running, without waiting for its first request. Whenever the counts that `change` returned have one task in progress, their `models` is the launch model alone, that attempt's `meta.json` names the launch model, and its requests reached the first fake. Whenever they have none, the attempt ran on the new model. The test runs the pair twenty times on a runtime of several threads, so that some runs make the change between the block that marks the session live and the block that takes the client. Either outcome is right in any run; what must never happen is a task counted in progress on one model that runs on the other.
- `a_change_tells_the_tally`: on a harness whose session meter was made `with_tally`, with a tally made for a lead L as launch makes it. The harness opens no lead's session, so nothing else sets the lead. The tally's `sidekick()` is the new model after a change, and a turn of the next attempt lands in (L, the new model).
- `a_task_still_running_on_the_old_sidekick_is_filed_under_its_own_model` (the bot's finding 2): on the same harness, a task is held mid-request on the launch's sidekick X. A confirmed change to Y is made, so the tally's `sidekick()` is Y. The held request is released and reports usage. It lands on the sidekick side of (L, X). (L, Y) has no sidekick tokens until a task runs on Y.

In `tests/resume.rs`:

- `a_restored_task_is_tallied_though_no_lead_session_has_opened` (D32; the bot's finding 2): on the tallied harness, a task is parked while Running and the supervisor is reopened, as `park_and_quit_then_continue_restarts_tasks` does it (line 823). The reopened harness makes a new tally for L, as a launch does, and opens no lead's session: the lead's startup is held for the whole test. The restored task's driver starts inside `Supervisor::resume`, and its session answers one request. That request's tokens are on the sidekick side of (L, the task's model). The tally's `sidekick()` is none throughout, as it is in a launch until delegation has started.

In the test module of `crates/fusor-code/src/stats.rs`:

- `a_task_run_on_two_models_is_summed_under_each`: a lead session and two child sessions of one task, built as `billed_session` builds a child (`launch.rs:1594`), each child with another model in its meta and one logged turn. `Summary::from_session` has a key for each child's `provider:model` with that child's cost, and `sidekick_usd` is their sum. It holds what the spec says is already so, so it passes before any change of this part.

**Verify:** `cargo build -p fusor-supervisor --tests`, `cargo test -p fusor-tui --lib panel::tests::a_task_row_names_its_own_model`, `cargo test -p fusor-code --lib stats::`.

### Verifying 3d

As 3c. **Integrator only:** as 3c.

### How the reviewer checks 3d

1. `Task.model` is written in the block that sets `session_live` and where a resume reads a session's meta, and nowhere else.
2. The record is appended before the config is replaced and before a client is put in the map, under the state lock. A failed append changes nothing.
3. The supervisor's journal gains no entry.
4. `tune` writes the effort and nothing else: no record, no event, no restart.
5. The hand-back lists the tests the builder could not run.
6. Reproduce one claim: let `task_rows` give the sidekick in use for every task, and see `the_task_panel_shows_each_tasks_own_model` fail on the first task.

---

## Part 3e: waiting and paused tasks restart

**Base:** 3d's merge commit.

**Two pull requests.** Task 10 is the first: the spec's two rows, `machine.rs` and `tests/machine.rs`. Task 11 is the second, on Task 10's merge commit, and holds every other file below.

### Files

| File | Change |
| --- | --- |
| `docs/specs/2026-11-12-fusion-architecture.md` | Two rows in the State machine table. |
| `crates/fusor-supervisor/src/machine.rs` | `Event::SidekickChanged` and its two rows. |
| `crates/fusor-supervisor/tests/machine.rs` | The event in `ALL_EVENTS` (line 33), the two rows in `table` (line 221) and in the second model (lines 842 to 914). |
| `crates/fusor-supervisor/src/supervisor.rs` | The third way out of the limit wait; the loop's restart. |
| `crates/fusor-supervisor/src/task.rs` | `Task.restart: Option<String>`; a `Notify` for the wait. |
| `crates/fusor-supervisor/src/sidekick.rs` | Step 8 of `change`, with its events for the lead; the delegation event loses its sentence about a paused task. |
| `crates/fusor-supervisor/tests/sidekick.rs`, `tests/resume.rs` | Tests. |

### Task 10: the transition

**Change.**

- The table of `docs/specs/2026-11-12-fusion-architecture.md` gains, after its provider-limit row (line 384): `| Waiting, saved state Running | The person changes the sidekick | Running, as a new attempt on the new sidekick | No |` and `| Running, paused by the sidekick's provider | The person changes the sidekick, and the change removes the cause | Running, as a new attempt on the new sidekick | No |`.
- `machine.rs`: `SidekickChanged`, "the person changed the sidekick". From Waiting with the saved state Running, and from Running: to Running, `uses_attempt` false, `new_attempt` true, the "once more" counters reset, the attempt count untouched (D22). From Waiting with any other saved state, and from every other state: no row.

**Tests,** in `tests/machine.rs`:

- The table and the second model gain the rows, so `every_other_transition_is_invalid` (line 982) and the table's own tests cover them.
- `a_sidekick_change_restarts_without_using_an_attempt`: from Waiting saved Running with two attempts used and every "once more" counter used, the step goes to Running, the attempts are still two and the counters are clear. From Waiting saved Review it is invalid.

**Verify:** `cargo test -p fusor-supervisor --test machine`.

### Task 11: the restart

**Change.**

- **Two fields of the task.** `Task.restart: Option<String>` is the note for a restart that the task's own driver must make. Only the waiting path sets it, and only `wait_out_limit` and `run_loop` read it. `Task.woken: Arc<Notify>` wakes the wait.
- **The wait ends early.** `wait_out_limit` (`supervisor.rs:2107`) gains a third branch in its `select` (lines 2145 to 2150): the task's `Notify`. The `select` runs in a loop around one timer, and what a wake means is decided by `Task.restart`, read under the state lock, never by which branch fired:
  - **A note is there.** Return `None` at once, without `LimitLifted` and without the slot. This holds for the timer's branch too: when the timer and a change fire together, the `select` is biased and takes the timer, and the note still decides. The check stands where the function takes the lock after the wait (line 2158), before `LimitLifted`.
  - **Woken by the `Notify`, and no note.** A permit was left by a change that another wake already answered. Go round and wait again, on the same timer.
  - **The timer, and no note.** Today's path.

  So a permit that is left over can cost one empty turn of the loop, and can never end a wait. The session then ends as a paused one: its inbox returned nothing (`session.rs:1503`).
- **Step 8 of `change`,** under the same lock, in the two passes of "The supervisor's sidekick" (D31). The first pass moves every task below by `SidekickChanged` and does nothing else. A move whose journal write fails has stopped the supervisor: `change` returns `Changed` with `stopped` set, and the second pass does not run. The second pass, for each task the first moved:
  - **It was Waiting with the saved state Running.** Clear the pause; set the count of limit waits to 0; set `Task.restart` to the note; wake its `Notify`. The task's own driver is still alive inside the wait, and it makes the restart.
  - **It was Running with a pause recorded that D23 says is removed.** Clear the pause; mark it busy; raise its driver generation; and start a driver with `rerun` (`supervisor.rs:1491`), as the lead's decision does (`review.rs:224` to `244`). The note goes to `rerun` and nowhere else. This path does not set `Task.restart`: the task has no driver in a wait to read it, and a note left there would be found by `run_loop` after the new session ends, which would throw away that session's Report and run the task once more.
  - **Any other task.** Untouched. A task at Lead decision, in Review or in Takeover is not restarted, whatever its session's provider did. No pause is ever recorded on such a task: `Task.paused` is set only on a Running task (line 2048) and for the limit wait (line 2129).
  - **The lead is told.** After the second pass, and so only when every move was journalled: the `delegation` event of step 7 when delegation opened, then one event for each task restarted, in the words of "What the lead is told". A change that stopped the supervisor queues neither; the lead has the supervisor's own `supervisor_stopped` event. The `delegation` event of step 7 no longer says a paused task stays paused: a change that opens delegation is to another provider, and D23 restarts a task paused by a plan cause then.
- **The loop.** In `run_loop` (`supervisor.rs:1656`), after a session ends and after the check for a cancel (lines 1687 to 1700), before `after_run` (line 1701): take `Task.restart` under the state lock. When there was a note, use it as the next session's note and go round again. The old session is never resumed. A cancelled task returns before this, and its note is dropped with it.
- **The note** is `The sidekick's model was changed. An earlier attempt on another model may have left changes in the working directory. Continue the task.`
- A change made while the run ends is refused before this step (D21), so nothing restarts then.

**Tests,** in `tests/sidekick.rs`. `sidekick_rate_limit_waits_and_resumes` (`tests/supervisor.rs:3562`) shows how a wait is scripted, and `a_provider_pause_keeps_the_task_and_does_not_hang_the_lead` (line 2022) a pause. None can be run by the builder ("Who runs this part's tests", in 3c).

- `a_waiting_task_is_retried_on_the_new_sidekick_without_using_an_attempt` (spec): a task waits on a rate limit with no reset time. A confirmed change to a model at another provider is made. Without the clock moving, a new session starts on the new model: its `meta.json` names it and its request reaches the second fake. The first fake receives no further request. The journal holds a `TaskMoved` with the event `SidekickChanged` and the same attempt number. The task's attempt count is as before.
- `a_task_paused_by_its_provider_restarts_on_another_providers_sidekick` (spec): paused with `credits_exhausted`; after the change a new session runs on the new model, and the row has no pause.
- `a_restarted_paused_task_runs_once` (the review's finding 6): the same set-up. The new session ends with a Report that says done. The task leaves Running by that Report, the second fake received the requests of one session and no more, and the task has two sessions in all.
- `a_paused_task_stays_paused_when_the_change_does_not_remove_the_cause` (spec): the same pause, and a change to another model at the same provider. No session starts, and the row keeps its pause. A second case: paused with `retired_model`, the same change restarts it.
- `a_task_paused_by_the_leads_provider_is_untouched` (spec): three tasks that a change must not restart: one at Lead decision whose session waits for the lead's answer, one in Review and one in Takeover. After a confirmed change to another provider, each has its state and its sessions as before, the journal holds no `SidekickChanged` move, and the lead has no `restarted` event. The session that waits for the lead still finishes on its own model when the lead answers.
- `a_change_at_the_moment_the_limit_lifts_restarts_once_and_the_next_wait_still_waits` (the review's finding 6): the change is made from the hook that runs after the timer fires and before the lock is taken (`set_after_limit_wait_for_tests`, `supervisor.rs:789`). The task restarts on the new model once. The new session is rate limited too, with no reset time. That second wait does not end at once: the task is Waiting with its pause until the clock moves by the backoff, and then the same session sends again.
- `the_lead_is_told_of_each_restarted_task` (D26): one waiting task and one paused task are restarted by one change, and a third stays paused. The lead's next events hold one `task` event with `status="restarted"` for each of the two, naming the new model, and none for the third. With a plan stop standing, the `delegation` event comes first and has no sentence about a paused task.
- `a_restarted_tasks_brief_says_an_earlier_attempt_may_have_left_changes`: the new session's first message holds the note. A file the first attempt wrote is still in the working directory.
- `a_restart_starts_the_count_of_limit_waits_again`: after two waits and a restart, the next wait with no reset time is the first backoff, 60 seconds (`limit_backoff`, `supervisor.rs:380`).
- `a_waiting_task_whose_change_is_refused_goes_on_waiting`: an unconfirmed change to a new destination. The task is still Waiting, and when the limit lifts the same session sends again.
- `a_failed_task_move_leaves_the_sidekick_changed_and_restarts_nothing` (D31; the bot's finding 3): one task waits on a rate limit and one is paused with `credits_exhausted`. The journal is made unwritable as 4c's `a_failed_answer_write_leaves_plan_delegation_closed` makes it (`tests/plan_access.rs:634`): `journal.jsonl` alone, so the lead's log can still be written. A confirmed change to a model at another provider returns `Ok`, with `stopped` holding the journal's reason and `waiting` and `restarts` at 0. The lead's log has the sidekick record. `current()` is the new model and the tally's `sidekick()` is too. The journal holds no `SidekickChanged` move. No session started: the second fake received nothing, and each task has the sessions it had. Both tasks are Parked. The lead's events hold one `supervisor_stopped`, no `restarted` event and no `delegation` event; a second case, with a plan stop standing, holds no `delegation` event either. A further change is `Err(Stopped)`.

In `tests/resume.rs`:

- `a_journal_with_a_sidekick_changed_move_is_replayed`: a session with a `SidekickChanged` move in its journal resumes with the task Running and its attempt count as journalled.

**Verify:** `cargo test -p fusor-supervisor --test machine`, `cargo build -p fusor-supervisor --tests`.

### Verifying 3e

As 3c, with `cargo test -p fusor-supervisor --test machine`, which needs no git. **Integrator only:** as 3c.

### How the reviewer checks 3e

1. The machine's diff is one event and two rows. The architecture spec's table has the same two rows, and the table test passes.
2. The supervisor sends `SidekickChanged` to a Running task only when a pause is recorded and D23 says it is removed.
3. A wait that finds a note returns without `LimitLifted` and without the slot, whichever branch woke it. A wake with no note goes on waiting. The old session is not sent another request.
4. `Task.restart` is set in one place, the waiting path of step 8, and taken in two: the wait and `run_loop`. The paused path never sets it.
5. A restart uses no attempt: the attempt in the new session's `ParentRef` is the old one.
6. Nothing restarts without a person's change: `change` is still called only by tests.
7. One event is queued for each task restarted, and none for a task left as it was. Step 8 is two passes: nothing but the moves happens before the last move is journalled. After a failed move there is no wake, no `rerun`, no `restarted` event and no `delegation` event, and `change` returns `stopped`.
8. The hand-back lists the tests the builder could not run.
9. Reproduce one claim: let the woken wait fall through to `LimitLifted`, and see `a_waiting_task_is_retried_on_the_new_sidekick_without_using_an_attempt` fail because the first fake receives the request again.

---

## Part 3f: the pair on the status line and in `/status`; the bar as functions

**Base:** for Task 12, `main` at 3a's merge commit or later. For Task 13, 3e's merge commit, with Task 12 merged.

**Two pull requests.** Task 12 is the first: `fusions.rs`, its tests, the three names of `banner.rs` and `mod fusions;`. Task 13 is the second, and holds every other file below.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/fusions.rs` (new) | The bar, the figures, a pair's name. |
| `crates/fusor-tui/src/fusions/tests.rs` (new) | Their tests. |
| `crates/fusor-tui/src/banner.rs` | `AMBER`, `SPARK` and `mix` become `pub(crate)`. |
| `crates/fusor-tui/src/lib.rs` | `mod fusions;`; `PairSetup`, `PairProfile`; `TuiLaunch.pair` in place of `TuiLaunch.sidekick`; `Chat::start`. |
| `crates/fusor-tui/src/commands.rs` | `Controls.sidekicks` and `Controls.pair` in place of `Controls.sidekick`; `Controls::sidekick`, `Controls::profile_now`; `status`; `cost`; the profile in `request_change`. |
| `crates/fusor-tui/src/app.rs` | `status_parts`; the re-tuning in `show_model`. |
| `crates/fusor-code/src/launch.rs`, `tui_cmd.rs`, `headless.rs` | `Launch.pair`; the literal; `drive`'s pattern. |
| `crates/fusor-tui/src/tests.rs`, `panel/tests.rs` | The `TuiLaunch` literals; a stand-in for `Sidekicks`. |
| `crates/fusor-tui/src/commands/tests.rs`, the test module of `launch.rs` | Tests. |
| `CHANGELOG.md` | One entry. |

### Task 12: the bar and the figures

**Change.** `fusions.rs`, by "The range bar":

```rust
pub(crate) fn pair_name(lead: &ModelRef, sidekick: &ModelRef) -> String;   // `Opus 5.5 ✦ GPT-6 Luna`
pub(crate) fn bookend(price: Option<&ModelPrice>) -> String;               // `$4/$20`, or `no price`
pub(crate) fn spark_cell(sidekick: u64, total: u64, cells: usize) -> Option<usize>;
pub(crate) fn share(sidekick: u64, total: u64) -> String;                  // `69%`, `<1%`, `>99%`
pub(crate) fn rate(per_million: Decimal) -> String;                        // `$0.23`, `$0.043`
pub(crate) fn figure(used: Option<&PairUse>) -> String;                    // `69% ✦ $0.23`, or empty
pub(crate) fn line(cells: usize, spark: Option<usize>, look: Look) -> Vec<Span<'static>>;
pub(crate) enum Look { Full, Dimmed, Plain }
```

`Look::Full` is the pair in use with full colour, `Dimmed` any other row with full colour, `Plain` a terminal without it.

**Nothing calls most of these yet.** Task 13 calls `pair_name`, `share` and `rate`. `bookend` is first called in 3j, and `spark_cell`, `figure`, `line` and `Look` in 3k. A function of the crate with no caller outside tests fails the lint the hook runs. So `mod fusions;` carries `#[allow(dead_code)]` with a comment that names 3k, in the form of `crates/fusor-code/src/main.rs:5`. 3k removes it.

**Tests,** in `fusions/tests.rs`:

- `the_spark_sits_at_the_sidekicks_share_of_tokens` (spec): for 10 cells, 207,000 of 300,000 is cell 6; a half is cell 5; 0 of any total is cell 0; all is cell 9. For 8 cells, 207,000 of 300,000 is cell 5. No tokens is `None`.
- `a_share_between_none_and_all_is_never_on_an_end_cell` (spec): 1 of 1,000,000 is cell 1 and 999,999 of 1,000,000 is cell 8, for 10 cells; and their shares print `<1%` and `>99%`.
- `the_figure_shows_the_share_with_the_blended_rate` (spec): the entry of 3a's first test gives `69% ✦ $0.23`. An unpriced one gives the empty string (D19), and so does no entry.
- `a_figure_under_ten_cents_has_two_significant_figures` (spec): `0.04321` is `$0.043`; `0.00456` is `$0.0046`; `0.0995` is `$0.10`; `0.105` is `$0.11`; `12.345` is `$12.35`.
- `a_fusion_row_has_its_lead_at_the_left_bookend_and_its_sidekick_at_the_right` (spec): `bookend` of the bundled Opus 5.5 row is `$4/$20`, of GPT-6 Luna `$0.10/$0.50`; of no row, `no price`.
- `the_line_runs_from_the_banners_blue_to_its_amber` (spec): with `Look::Full` and 10 cells, cell 0 is `colour(BLUE)`, cell 9 `colour(AMBER)`, and cell `i` `colour(mix(BLUE, AMBER, i/9))`. A spark on cell 6 is `✦` in `colour(SPARK)`. Every other cell is `─`.
- `only_the_fusion_in_use_draws_the_full_gradient` (spec): with `Look::Dimmed` each cell's colour is the full one mixed toward black at 0.55, the spark's too.
- `without_full_colour_the_line_is_plain_dim_and_the_spark_plain` (spec): with `Look::Plain` no span has a foreground colour; the line's spans are dim and the spark's is not.
- `a_fusion_with_no_usage_has_a_line_and_no_spark_or_figure` (spec): `line(10, None, ..)` is ten `─`, and `figure(None)` is empty.

**Verify:** `cargo test -p fusor-tui --lib fusions::`.

### Task 13: the pair in the chat

**Change.**

- `PairSetup` and `PairProfile`, as in "The pair's profile". Launch fills them.
- `Controls.sidekicks: Option<Arc<dyn Sidekicks>>`, set in `Chat::start` from the supervisor. `Controls::sidekick(&self) -> Option<ModelRef>` asks it. `Controls::profile_now(&self) -> (String, bool)`: with a sidekick, the closure's label and whether it is tuned for the lead on screen and that sidekick; with none, the launch's label and true. `Controls::profile_for(&self, lead: &ModelRef) -> String`: the label for another lead and the sidekick in use; the launch's label with no sidekick.
- **The re-tuning** (D10), as in "The pair's profile". `App::show_model` (`app.rs:709`), with a sidekick, calls `Sidekicks::tune` with the closure's effort for the model it was given and the sidekick in use. `request_change`, where it cancels a waiting change (`commands.rs:354` to `355`), does the same for the lead on screen. With no sidekick neither does anything.
- `App::status_parts` (`app.rs:1053`): the model's piece is the lead's name, the waiting change in brackets as today, then ` ✦ ` and the sidekick's name when there is a sidekick, then ` via OpenRouter` when both models are at OpenRouter. `Status::facts` is not changed.
- `status` (`commands.rs:460`): with a sidekick it adds `fusion: NAME (SLUG)` before the `model:` line, the slug's brackets left out when the pair has none; `sidekick: REF · effort EFFORT` after it, the effort being `Sidekicks::effort`, in the form of the `model:` line; ` (no tuning for this pair)` after a profile that is not tuned; and, after `spend so far:`, either `blended rate $0.23 per million tokens at list rates, 69% on GPT-6 Luna`, or `blended rate: no usage yet`, or `blended rate unknown: one of its models has no price; 69% on GPT-6 Luna`. `code goes to:` takes the sidekick in use. After it, when `tasks(&sidekick in use).models` holds a model whose destination is not the sidekick's now: `tasks in progress still send code to: NAMES`, the names being `sent_to` of each such destination, each once, joined by `, `. With no sidekick `/status` is byte for byte today's.
- `cost` (`commands.rs:442`) takes `profile_now`'s label. The lead's change (line 313) takes `profile_for` of the model it changes to: the record of a change names the pair it makes, not the pair it leaves.
- `CHANGELOG.md`, under `[Unreleased]`, `Added`: the status line shows the lead and the sidekick as a pair; `/status` shows the sidekick, its effort, the pair's profile and its blended rate at list prices. `Changed`: when the lead changes, the sidekick's effort becomes the new pair's profile's, as soon as the change takes effect.

**Tests.** A stand-in in `crates/fusor-tui/src/tests.rs`, `FakeSidekicks`: it holds a model, an effort and a `TaskCounts`, and records each change and each `tune` it is given; a `tune` sets its effort. Its answer to a change is the counts with nothing stopped, unless a test gives it a refusal or a stop to answer with. `with_sidekick(c, model)` puts one in a chat's `Controls`. Its meter is made `with_tally`.

In `commands/tests.rs`:

- `the_status_line_shows_the_fusion_lead_first` (spec): `Opus 5.5 ✦ GPT-6 Luna`. With a lead waiting: `Opus 5.5 (Sonnet 5.5 next request) ✦ GPT-6 Luna`. After the stand-in's model is set to another: the next draw shows it, with no event.
- `two_fusions_with_the_same_names_differ_on_the_status_line`: both models at OpenRouter give `Opus 5.5 ✦ GPT-6 Luna via OpenRouter`; the direct pair has no such words.
- `status_shows_the_blended_rate_and_the_status_line_does_not` (spec): with the tally of 3a's first test, `/status` holds the line above. With an empty tally, `blended rate: no usage yet`. The status line holds no `$0.23` and no `blended`.
- `a_pair_with_no_tuned_profile_uses_generic_and_says_so` (spec): with a closure that answers `generic@2/standard` and not tuned, `/status` holds `profile: generic@2/standard (no tuning for this pair)`. With a tuned answer there are no brackets.
- `status_names_the_fusion_the_sidekick_and_where_code_goes`: the `fusion:` line with `(opus+luna)`, the `sidekick:` line with the stand-in's effort, and `code goes to:` in the stand-in's form (`tests.rs:177` to `192`). For a pair with no slug the `fusion:` line has no brackets.
- `status_says_where_tasks_in_progress_still_send_code`: the sidekick in use is Haiku 5.5 and the stand-in's counts have one task in progress on GPT-6 Luna. `/status` holds `tasks in progress still send code to: OpenAI`. With the task on Haiku 5.5, or with no task, there is no such line.
- `a_lead_change_retunes_the_sidekick_when_it_takes_effect` (D10), at the Max level: the closure answers `opus-luna@2/max` and `xhigh` for Opus 5.5 and GPT-6 Luna, and `generic@2/max` and `high` for any other pair. On Opus 5.5 and GPT-6 Luna with the stand-in at `xhigh`, `/model fable` is typed. Before the session's event for the change is handled, the stand-in has received no `tune`, `/status` still says `effort xhigh`, and the `SwitchRequest` the session's handle was given carries the profile `generic@2/max`. Then the event is handled: the stand-in received `tune(high)`, and `/status` says `sidekick: openai:gpt-6-luna · effort high` and `profile: generic@2/max (no tuning for this pair)`.
- `an_undone_or_dropped_lead_change_retunes_the_sidekick_back` (D10), at the Max level: after the test above, the session's event for an undo back to Opus 5.5 arrives. The stand-in received `tune(xhigh)`, and `/status` says `effort xhigh`. A second case: a change that the session drops ends with `tune` for the lead that was kept. A third: a waiting change cancelled by typing the lead on screen ends the same way.
- `a_chat_with_no_sidekick_shows_the_lead_alone`: the status line and `/status` equal what `the_status_line_shows_the_models_name_and_status_keeps_the_reference` (line 174) and `status_shows_the_profile_and_level` (line 1400) already assert; both pass unchanged.

In the test module of `launch.rs`:

- `the_launch_names_each_pairs_profile`: `(launch.pair.profile)` for Opus 5.5 and GPT-6 Luna at `--level max` is `opus-luna@2/max`, tuned, with the sidekick effort `xhigh`; for Fable 5.2 and Sonnet 5.5 it is `generic@2/max`, not tuned, `high`.
- `every_shipped_profile_gives_the_lead_the_same_effort_at_each_level` (correction 12): over `profile::builtins()`, the Standard lead effort is `medium` and the Max lead effort `high`.

**Verify:** `cargo test -p fusor-tui --lib fusions::`, `cargo test -p fusor-tui --lib commands::`.

### Verifying 3f

For Task 12's pull request: the seven commands, with `cargo test -p fusor-tui --lib fusions::`. Nothing is the integrator's alone. For Task 13's: the seven commands, with `cargo test -p fusor-tui --lib fusions::`, `cargo test -p fusor-tui --lib commands::` and `cargo test -p fusor-tui --lib models::`. **Integrator only:** `cargo test -p fusor-tui --lib` as a whole; `cargo test -p fusor-tui --features test-rig --test terminal`; `cargo test -p fusor-code`.

### How the reviewer checks 3f

1. `Controls` holds no sidekick, no effort and no figure. The sidekick and its effort are asked at each use; the tally is read from `status.meter` at each use.
2. `fusions.rs` takes plain values and holds no state. It reads no environment variable: the look is passed in.
3. With no sidekick, the status line and `/status` are byte for byte what they were, and the two existing tests named above are not edited.
4. `status.rs` is not in the diff.
5. `Sidekicks::tune` is called from `show_model` and from the cancel in `request_change`, and nowhere else. `/status` prints the supervisor's effort and works none out.
6. The allowance on `mod fusions;` names 3k. Nothing else in the diff allows dead code.
7. Reproduce one claim: round the spark's cell down, and see `the_spark_sits_at_the_sidekicks_share_of_tokens` fail on the half.

---

## Part 3g: `/model sidekick NAME`, and its question

**Base:** 3f's merge commit.

**Two pull requests.** Task 14 is the first: the question can be about a sidekick and can be answered, and nothing opens it. It holds `open_picker`, `open_warning`, `Pick`, the warning's rows and layout, `apply_sidekick`, `Controls::client` unless 4g has merged, and their tests in `models/tests.rs` and `commands/tests.rs`. Task 15 is the second, on Task 14's merge commit: `choose`, `sidekick NAME` in `model`, the note at a resume, the help text, the pages and their tests. Task 14 names nothing Task 15 adds. One name of Task 14 is built only by tests until Task 15: the variant `Pick::Sidekick`. It carries `#[allow(dead_code)]` with a comment that names Task 15, and Task 15 removes it. Nothing else in Task 14 needs an allowance: `on_key` calls `apply_sidekick`, and `apply_sidekick` calls `Controls::client`.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/app.rs` | `open_picker`, `open_warning`; `close_answered`'s caller. |
| `crates/fusor-tui/src/commands.rs` | `Pick`; `choose`; `apply_sidekick`; `Controls::client` unless 4g has merged; `model` takes `sidekick NAME`; the help text. |
| `crates/fusor-tui/src/models.rs` | `Warning` holds a `Pick`; the named rows; the sidekick's rows; the layout's named rows. |
| `crates/fusor-tui/src/resume.rs`, `lib.rs` | The note at a resume, and its call. |
| `crates/fusor-tui/src/models/tests.rs`, `commands/tests.rs`, `resume/tests.rs` | Tests. |
| `CHANGELOG.md`, `README.md` | One entry; one line. |

### Task 14: the question can be about the sidekick

**Change,** as in "The question":

- `App::open_picker(Picker)` and `App::open_warning(Warning)`: each sets its field and calls `wait_out_enter`, as the two sites do today (`commands.rs:211` to `212` and `272` to `273`). The two sites call them.
- `Pick`, with `Lead` and `Sidekick` only; 3i adds `Pair`. `Warning::new(Pick)`. `change_model` passes `Pick::Lead`.
- The rows as a struct. `WarningFacts` gains the sidekick in use and the `TaskCounts`, both read once for the draw or the key.
- `layout` keeps a list of the rows that name a new destination, and treats each as it treats `Sent to` today.
- `announce` (`models.rs:1251`) writes a sidekick's question above the area once when it does not fit; it has no figure to write again.
- `close_answered` (`models.rs:1279`) closes a sidekick's question when the sidekick in use is its target.
- `on_key` (`models.rs:349` to `378`): Enter on a sidekick's question calls `commands::apply_sidekick` with the lead on screen, `confirmed` true and no slug. `c` does nothing there.
- `Controls::client(&self, p: ProviderId)`, unless 4g has merged ("Two rules for the chat"): the one call of `providers.build`, and the three existing calls routed through it.
- `apply_sidekick(app, lead, model, confirmed, slug)`: builds a `SidekickChange` with the client from `ctl.client` for the model's provider, the effort and the label of `pair.profile` for `lead` and the model, and launch's cache intent for the model (`Controls.cache_intent`). On `Err` from the client it refuses with its sentence and changes nothing. `lead` is the caller's: a change of the sidekick alone passes the lead on screen, and a pick of two models passes the pick's lead (3i). The function never reads the lead on screen itself. It calls `sidekicks.change`. On `Err` it refuses with the error's sentence and closes the question. On `Ok` with nothing stopped it writes the note of "What the person is told" from the counts returned, with the list rates of the new model and of the one it replaces (D28), and closes the overlay. On `Ok` with `stopped` set it writes the other note, `sidekick: changed to REF. Then the supervisor stopped (REASON); nothing more is delegated in this session. No task was restarted.`, and no `sidekick: now` note: no task will run on the new model, so its rates are not said (D31). It returns which of the three happened, so `apply_pair` can end the pick (3i). It never touches the lead's handle (D30).

**Tests,** in `models/tests.rs`, on the row function and on `layout`:

- `the_sidekicks_question_fits_10_rows_and_80_columns`: the nine rows of "The question", row for row, for the sidekick GPT-6 Luna, the target Haiku 5.5 and the counts 2, 1, 0, 0. With no task it is eight rows and has no `Tasks` row.
- `as_now_is_never_said_of_a_new_sidekick_destination`: a target at the sidekick's destination gives `  Sent to    OpenAI, as now`. A target elsewhere gives `from the next task`, and no row of that question holds `as now`. It is so when the target's destination is the lead's.
- `the_tasks_row_says_what_each_task_does`: the four counts in their words; `finish on GPT-6 Luna` when `models` holds one model and `their own models` when it holds two; singular and plural.
- `a_short_window_keeps_the_sidekicks_destination_to_the_last`: at 4 rows the title, the `Sent to` row and the answers are there. At 2 rows the layout is not answerable, and the answer row is `window too small to confirm · esc keep GPT-6 Luna`.
- Every existing warning test passes unchanged.

In `commands/tests.rs`, with `with_sidekick` on the bundled price table and a `LeadProviders` that returns a fake for a keyed provider (`wide_launch`, `models/tests.rs:1059`, shows one). Nothing opens a sidekick's question yet, so each test opens it with `app.open_warning(Warning::new(Pick::Sidekick(model)))`, then waits the pause and presses Enter, as a person does:

- `esc_on_the_sidekicks_question_changes_nothing`: Esc closes it and the stand-in received nothing. `c` before it changes nothing either.
- `the_supervisors_refusal_is_shown_and_nothing_is_said_to_have_changed`: the stand-in answers `Err(Unconfirmed)`. The notice is `not switched: ` and its sentence; no `sidekick: now` note.
- `the_note_says_what_each_task_does`: the stand-in received one change, `confirmed` true. Counts of 2, 1, 1 and 1 give the four sentences. The note also holds both models' list rates (D28).
- `a_change_that_stopped_the_supervisor_says_so` (D31; the bot's finding 3): the stand-in answers `Ok` with `stopped` set. The note is the stopped note, word for word, with the reason. No note holds `sidekick: now`, `restarts` or a rate. The overlay is closed.

**Verify:** `cargo test -p fusor-tui --lib models::`, `cargo test -p fusor-tui --lib commands::`.

### Task 15: the typed form

**Change.**

- `commands::model` (`commands.rs:198`): `sidekick NAME` parses `NAME` with `parse_model_ref` and calls `choose(app, Pick::Sidekick(model))`. `save`, `sidekick` alone and a pair still answer `not available in this build` in this part.
- `choose` for a sidekick, in this order:
  1. no `sidekicks`: refuse with `this session does not delegate, so it has no sidekick` (D12);
  2. the model is the sidekick in use: the note `sidekick: already REF`, and nothing else. Nothing is cancelled: the choice names no lead, so a waiting change of the lead still waits (D30);
  3. the provider is `Local`: refuse with `MissingProvider`'s words (`fusor-provider/src/providers.rs:18` to `22`);
  4. no price row: refuse with the price error's words;
  5. the client: `ctl.client(provider)`; on `Err`, refuse with its sentence. Nothing is asked and nothing changes. The builder makes a client once, so `apply_sidekick`'s own call then gets the same one;
  6. the destination is new, or `tasks(&model)` finds a task: `open_warning`;
  7. else `apply_sidekick` (Task 14) with the lead on screen and `confirmed` false.
- `Pick::Sidekick` loses the allowance Task 14 gave it: `choose` builds it.
- **The note at a resume** (D27). `resume::sidekick_moved_note(records: &[LogRecord], sidekick: &ModelRef) -> Option<String>` in `crates/fusor-tui/src/resume.rs`, beside `moved_note` (line 53). It finds the log's last `model_switch` whose role is sidekick. When that record's `to` has another destination than `sidekick`, it gives `this session's tasks were last sent to OpenAI (openai:gpt-6-luna). This launch sends them to Anthropic (anthropic:claude-haiku-5-5).`, the names being `sent_to` of each destination. It gives nothing when the destinations are equal or the log has no such record. `Chat::start` calls it after `moved_note` (`lib.rs:682`), with the log as read before the session resumes and the supervisor's sidekick, only when the session delegates, and writes the note through the scanner as it writes the lead's. Until step 4 restores the last sidekick, this is the only word a person gets that restored tasks now run somewhere else.
- `refuse` (`commands.rs:237`) is used as it is: an open picker shows the sentence on its detail line.
- `COMMANDS` (`commands.rs:78` to `82`): `/model` is `[name] choose the lead's model from a list, or switch to NAME: at once inside its destination, from the next turn at another. /model sidekick NAME changes the sidekick for new tasks`.
- `CHANGELOG.md`, `Added`: `/model sidekick NAME` changes the sidekick during a session. New tasks use it; a task in progress finishes on its own model; a task waiting on a provider limit, or paused by its provider, restarts on the new one when that removes the cause. Fusor asks first whenever task briefs would be sent somewhere new, and whenever tasks are in progress. The note that follows a change gives both models' list rates. The task panel shows each task's own model. A resumed session says when its tasks were last sent to another destination than this launch sends them to.
- `README.md:116`: the `/model` row gains `/model sidekick NAME`.

**Tests,** in `commands/tests.rs`, on Task 14's set-up, each opening the question by typing:

- `a_sidekick_inside_its_destination_changes_at_once`: the sidekick `anthropic:claude-haiku-5-5`, and `/model sidekick sonnet` with no task. No question. The stand-in received one change, `confirmed` false, with the effort and the label the closure gives for the lead on screen and Sonnet 5.5, and launch's cache intent. The note is `sidekick: now anthropic:claude-sonnet-5-5 for new tasks. List rates per million tokens: $2 in / $10 out; anthropic:claude-haiku-5-5 was $0.10 in / $0.50 out.` The status line shows the new pair.
- `a_change_that_is_not_asked_about_still_says_both_models_rates` (D28): the sidekick `anthropic:claude-haiku-5-5`, and `/model sidekick fable` with no task. No question opens. The note holds `$8 in / $40 out` and `anthropic:claude-haiku-5-5 was $0.10 in / $0.50 out`. The same two figures are in the note that follows an answered question.
- `a_new_destination_for_the_sidekick_is_always_asked_about`: the sidekick `openai:gpt-6-luna`, and `/model sidekick haiku` before any request and with no task. The question is open; the stand-in received nothing. After a pause and Enter: one change with `confirmed` true, and the note names Anthropic.
- `an_enter_typed_with_the_command_does_not_confirm_the_sidekicks_destination`: the command's Enter and a second Enter with no pause. The question is still open and the stand-in received nothing.
- `tasks_in_progress_are_asked_about_inside_the_destination`: the stand-in's counts have one task in progress. The question opens, with the `Tasks` row, and `Sent to` says `as now`.
- `a_session_with_no_supervisor_has_no_sidekick_to_set` (spec): `/model sidekick haiku` in a chat with no `sidekicks` gives `not switched: this session does not delegate, so it has no sidekick`.
- `a_sidekick_whose_client_cannot_be_built_is_refused_before_the_question`: no key for the provider. The notice is launch's sentence; no question; the stand-in received nothing.
- `a_sidekick_choice_leaves_a_waiting_lead_change_waiting` (D30; the bot's finding 1): on Opus 5.5 with a change to Fable 5.2 waiting. `/model sidekick luna` with the sidekick GPT-6 Luna gives `sidekick: already openai:gpt-6-luna`; the session's handle still has Fable 5.2 waiting, and the status line still shows it. Then `/model sidekick sonnet`, answered: the stand-in received its change, tuned for Opus 5.5, the lead on screen, and Fable 5.2 still waits.
- `forms_of_later_steps_answer_not_available_in_this_build` (line 971) changes: `/model sidekick haiku` leaves its list. The reason: the form is built.

In `crates/fusor-tui/src/resume/tests.rs`, beside the tests of `moved_note` (line 297 on):

- `a_resume_says_when_tasks_were_last_sent_somewhere_else` (D27): a log whose last sidekick record is to `openai:gpt-6-luna`, and the launch's sidekick `anthropic:claude-haiku-5-5`: the note above, word for word. With the launch's sidekick `openai:gpt-6-luna`, or another OpenAI model: none. With a log that has no sidekick record: none. With two sidekick records, the later one decides.

**Verify:** `cargo test -p fusor-tui --lib models::`, `cargo test -p fusor-tui --lib commands::`.

### Verifying 3g

For each of the two pull requests: the seven commands, with `cargo test -p fusor-tui --lib models::` and `cargo test -p fusor-tui --lib commands::`. **Integrator only:** as 3f, and, on Task 15's pull request, one test on a real supervisor in `crates/fusor-tui/src/panel/tests.rs`, `a_typed_sidekick_change_reaches_the_supervisor`: on `delegating` (line 531), with a second fake for another provider in the chat's builder, `/model sidekick` to a model there, a pause, Enter: `sup.current()` is the new model, the lead's log has the sidekick record with `confirmed` true, and the next task's row names the new model.

### How the reviewer checks 3g

1. Every open of the picker and of the warning goes through the two new functions.
2. A `SidekickChange` is built in one place, `apply_sidekick`. Its `confirmed` is true only from Enter on a drawn question, after the pause. Its effort and its label come from the closure for the lead the caller passed.
3. The client comes from the chat's one function that calls the builder.
4. The rule for asking is one expression: the destination is new, or a task was found. No path to a new destination goes round it.
5. For `Pick::Lead` no row and no layout changed: no existing warning test was edited.
6. The chat stores nothing new: the counts and the sidekick are read at each draw and key.
7. Every `sidekick: now` note holds both models' list rates, asked or not. A change that stopped the supervisor gets the stopped note alone.
8. The note at a resume compares destinations, as `moved_note` does, and reads the log as it was before this resume wrote to it.
9. Task 14's pull request names nothing Task 15 adds, and builds and passes alone. Its one dead-code allowance is on `Pick::Sidekick`, naming Task 15, and Task 15's diff removes it. Nothing outside tests opens a sidekick's question until Task 15.
10. `Pick` has no `Pair` variant in this part.
11. Reproduce one claim: take the destination out of the rule for asking, and see `a_new_destination_for_the_sidekick_is_always_asked_about` fail with a change of `confirmed` false. On the real supervisor the same change is refused.

---

## Part 3h: Select sidekick, opened by `/model sidekick`

**Base:** 3g's merge commit.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/models.rs` | `Screen`; the tree read for the sidekick; `Picker::sidekick_alone`; the used-up marks. |
| `crates/fusor-tui/src/commands.rs` | `/model sidekick` with no name opens it. |
| `crates/fusor-tui/src/models/tests.rs` | Tests. |
| `CHANGELOG.md` | One entry. |

### Task 16: the screen

**Change.**

- `Picker.screen`, with `Lead` and `Sidekick` used in this part. `Picker::open` is today's, on `Lead`. `Picker::sidekick_alone(ctl, used_up)` opens on `Sidekick` with `alone` set.
- On `Sidekick`: the title is `Select sidekick`. `groups` (`models.rs:138`) is called with the sidekick in use in the lead's place and no waiting change, so the superseded rule keeps a superseded sidekick listed while it is in use. `✓` marks the sidekick in use. The detail line is "What the person is told"'s. No row is `too large`.
- Enter on a model row with a price calls `choose(app, Pick::Sidekick(model))`.
- `picker_rows` and `render` take the screen from the picker. `/model sidekick` with no name calls `open_picker(Picker::sidekick_alone(ctl, Vec::new()))`, or refuses as step 1 of `choose` with no supervisor, or notes the 10-row floor as `/model` does (`commands.rs:208` to `209`).

**Tests,** in `models/tests.rs`, on `wide_launch` with `with_sidekick`:

- `select_sidekick_lists_the_same_models_and_marks_the_one_in_use`: keys for Anthropic and OpenAI, the sidekick GPT-6 Luna. The area's 14 rows equal those of `select_lead_lists_every_provider_with_a_priced_model` (line 1070) but for the title, the `✓`, which is on GPT-6 Luna, the cursor, which opens there, and the detail line.
- `a_sidekick_row_says_where_tasks_would_be_sent`: the two detail forms; and for a target at the lead's destination that is not the sidekick's, `from the next task`.
- `enter_on_a_sidekick_row_asks_or_changes`: Enter on Sonnet 5.5 with the sidekick Haiku 5.5 changes at once and closes the picker. Enter on Haiku 5.5 with the sidekick GPT-6 Luna opens the question over the picker; Esc returns to the picker on the same row. Enter on GPT-6 Luna, the sidekick in use, with a change of the lead waiting: `sidekick: already …`, and the lead's change still waits (D30).
- `a_superseded_sidekick_in_use_keeps_its_row`.
- `no_sidekick_row_is_too_large`: with a conversation over a model's window, its row in Select sidekick has no tag and its Enter needs no compaction.
- `esc_on_select_sidekick_opened_alone_closes_the_picker`.
- `sidekick_with_no_name_needs_a_supervisor_and_ten_rows`.
- `forms_of_later_steps_answer_not_available_in_this_build` loses `/model sidekick`.

### Task 17: the marks for an allowance used up

**Change.** A model in `Picker.used_up` is drawn dim, with `allowance used up` after its rates. Its detail line is `ID · allowance used up · choose a model at another provider`. Enter on it does nothing, and the footer has no enter hint there. No new function opens it: the allowance prompt will call `Picker::sidekick_alone` with its list and `App::open_picker`, as `/model sidekick` calls them with an empty list (D14). So nothing here is unused code.

**Tests:**

- `select_sidekick_opened_alone_marks_used_up_models_and_esc_closes_it` (the spec's allowance test, correction 6): opened by `Picker::sidekick_alone` and `open_picker` with GPT-6 Luna used up. Its row is dim and ends `$0.10 in / $0.50 out  allowance used up`. Enter on it changes nothing, and the footer there has no `enter`. Enter on Haiku 5.5 asks, and after the answer the change the stand-in received is for the session: nothing is written to any settings file, which the test checks by the home directory's contents before and after. Esc closes the picker; the chat is as it was; no draw held `Select fusion` or `Select lead`.
- `a_model_row_with_a_reason_keeps_its_rates` (spec): the used-up row and a `too large` row of Select lead each show their rates before the reason.

`CHANGELOG.md`, `Added`: `/model sidekick` with no name lists the models a sidekick can be.

**Verify:** `cargo test -p fusor-tui --lib models::`.

### Verifying 3h

As 3f. **Integrator only:** as 3f.

### How the reviewer checks 3h

1. Select lead is drawn by the code that drew it; with `Screen::Lead` no row changed, and no existing picker test was edited but the one named.
2. The picker holds the screen, the cursors, the folds, the filter and the used-up list. Marks and detail lines are worked out at each draw.
3. No function was added for the allowance alone, and no dead-code allowance was added: the used-up list is a parameter of the function `/model sidekick` calls.
4. Reproduce one claim: let Enter act on a used-up row, and see the allowance test fail.

---

## Part 3i: choosing a fusion by typing, and the question for two models

**Base:** 3h's merge commit.

**Where it splits, if its count nears the stop.** The first pull request: `Pick::Pair`; the pair's rows and its short form in `layout`; in `on_key`, a pair's question takes Esc and nothing else; and three tests of Task 19, all on the row function and on `layout`: `the_warning_fits_10_rows_and_80_columns_for_a_fusion`, `a_fusion_with_one_side_in_use_asks_about_the_other_alone`, and the layout half of `a_short_window_keeps_both_destinations_to_the_last` (which rows are kept at 5 rows and at 3, and that 3 rows is not answerable). Nothing outside tests builds `Pick::Pair` there, so the variant carries `#[allow(dead_code)]` with a comment that names the second pull request, and nothing else in the first allows dead code. The second pull request, on the first's merge commit: Task 18; `choose` for a pair; `apply_pair`; Enter and `c` on a pair's question in `on_key`, which call `apply_pair`; `close_answered` and `overlay_rows` for a pair; the notes; the pages; the rest of Task 19's tests, with the key half of the short-window test (Enter and `c` change nothing at 3 rows, and Esc declines). It removes the allowance. The first names nothing the second adds: it does not call `apply_pair` or `choose`. Unsplit, 3i is one pull request with all of this.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/commands.rs` | `model` takes a slug and `A+B`; `choose` for a pair; `apply_pair`. |
| `crates/fusor-tui/src/models.rs` | `Pick::Pair`; the pair's rows and its layout; `on_key` for a pair. |
| `crates/fusor-tui/src/app.rs` | `close_answered` for a pair; `overlay_rows` gives a pair's question its own height. |
| `crates/fusor-tui/src/models/tests.rs`, `commands/tests.rs` | Tests. |
| `CHANGELOG.md`, `README.md` | One entry; one line. |

### Task 18: what may be typed

**Change,** in `commands::model`, after `save` and `sidekick` are taken out:

1. the whole argument is a bundled slug: `Pick::Pair` with its models and its slug;
2. else it parses as a model with a price row: the lead, as today. This keeps a priced id that holds a `+` a model (`commands.rs:219` to `220`);
3. else it holds a `+`: split at the first `+`; parse each half as a model; `Pick::Pair` with `fusion_of`'s slug, if any. A half that does not parse refuses with that half's error;
4. else: the lead, as today, with today's errors.

`/model save` still answers `not available in this build`.

**Tests,** in `commands/tests.rs`:

- `a_slug_is_tried_before_a_model_name` (spec): `/model fable+sonnet` opens the question for Fable 5.2 and Sonnet 5.5. With a price row added under the key `fable+sonnet`, the slug still wins. `/model opus+luna@openrouter` names the OpenRouter pair.
- `two_model_names_joined_by_a_plus_are_a_pair`: `/model sonnet+haiku` is the pair of the two aliases, with no slug. `/model sonnet+nope` refuses with the second half's error. A priced id with a `+` in it is still a model (`a_priced_model_id_holding_a_plus_is_switched_to`, line 1002, passes unchanged).
- `a_fusion_that_cannot_be_chosen_is_not_listed_and_its_slug_says_why` (correction 1; its listing half is 3j's): `/model sol+luna` gives `not switched: openai:gpt-6.2-sol has no price; add it to ~/.fusor/prices.json`. `/model opus+luna@openrouter` with no OpenRouter key gives launch's key sentence. Nothing changed and no question opened.
- `forms_of_later_steps_answer_not_available_in_this_build` keeps `/model save` alone.

### Task 19: one question, two changes

**Change.**

- `choose` for a pair:
  1. no `sidekicks`: refuse (D12);
  2. both models are in use. A change of the lead waits: it is cancelled through `request_change` for the lead on screen, with `Change::Skipped`, whose note says so (D30). Nothing waits: the note `fusion: already NAME`. Either way nothing else is done;
  3. each half that changes is checked as its own pick is: `Local`, the price, the client. Any refusal refuses the whole pick;
  4. either half asks ("When it is asked"): `open_warning`;
  5. else `apply_pair` with neither confirmed.
- `apply_pair(app, pick, answer)`, by D25: the sidekick's half first, through `apply_sidekick` with the pick's lead and the slug, when the sidekick changes. On its refusal, stop: nothing changed, and a waiting change of the lead still waits. When it stopped the supervisor, stop too: write `The lead stays on NAME.` after its note, and leave the lead's handle alone (D31). Then the lead's half through `request_change` (`commands.rs:285`), with the slug in `SwitchRequest.fusion`, when the pick's lead is not the lead on screen, or when a change of the lead waits. Both are read at the answer, never kept from when the question opened. `confirmed` on each half is whether the question was answered.
- **The lead's half that only cancels** (D30). The pick's lead is the lead on screen and a change to another lead waits. `request_change` is called for the lead on screen with `Change::Skipped`, as `change_model` calls it today (`commands.rs:254` to `256`). The session drops that request and the waiting change with it, and the note is today's `model: staying on REF; the change to OTHER is cancelled`. So `/model opus+haiku` on Opus 5.5, with a change to Fable 5.2 waiting, ends on Opus 5.5 and Haiku 5.5 with nothing waiting.
- **The pair's profile on both halves** (D10). The sidekick's half is tuned and labelled for the pick's lead, not the lead on screen, which the pick is about to replace. The lead's half is labelled by `profile_for` of the pick's lead (3f); the sidekick in use is by then the pick's, so the label is the pick's pair's. So `/model opus+luna` at the Max level gives the sidekick `xhigh` and both records `opus-luna@2/max`, whatever pair it was typed from. A pick whose sidekick is already in use changes the lead alone, and the sidekick is tuned when that change takes effect (3f). If the lead's half is dropped, the session's event tunes the sidekick again for the lead that was kept (3f).
- The rows, the area and the short form for a pair, as in "The question". `App::overlay_rows` (`app.rs:201`) gives `PICKER_CAP` for a warning whose pick is a pair, when no picker is open. `on_key`: Enter and `c` answer a pair as they answer a lead; `c` is offered when the lead's half offers it.
- The notes of "What the person is told". When the lead's half waits, the sidekick's note ends `It stays so if the lead's change is dropped.`
- `CHANGELOG.md`, `Added`: `/model SLUG` and `/model LEAD+SIDEKICK` change both models with one question; the bundled fusions are `opus+luna`, `fable+sonnet`, `opus+haiku` and `opus+luna@openrouter`.
- `README.md`: one line under the `/model` row.

**Tests,** in `models/tests.rs`:

- `the_warning_fits_10_rows_and_80_columns_for_a_fusion` (the spec's "the fusion form too, blank rows dropped"): in an area of 10 rows, the ten rows of "The question" that are not blank, row for row.
- `a_fusions_question_has_an_area_of_14_rows` (D29): typed in a chat of 80 columns by 30 rows, the area is 14 rows and holds the 12 rows of "The question", row for row, blank rows kept. With all four kinds of task it holds 13 rows and is still the full form. In both, nothing of the question is written into the transcript, and the area's height is the same at every draw while it is open. In a terminal of 12 rows the area is 12.
- `a_fusion_with_one_side_in_use_asks_about_the_other_alone`: with the lead in use, the rows are the sidekick's under the fusion's title, and there is no `c`. With the sidekick in use, they are the lead's under it.
- `both_new_destinations_are_named_before_one_answer`: lead Opus 5.5, sidekick Haiku 5.5, and `/model opus+luna@openrouter` before any request. The question holds `  Sent to    Anthropic through OpenRouter as well, from the next turn` and `  Sidekick   GPT-6 Luna, sent to OpenAI through OpenRouter from the next task`. Nothing waits and the stand-in received nothing. After a pause and Enter: the stand-in received one change with `confirmed` true and the slug; the lead's change waits with `confirmed` true and the slug in its record once it applies. The sidekick-only case: lead Opus 5.5, sidekick Haiku 5.5, and `/model opus+luna`, where the lead stays and only the sidekick's destination is new. The question opens, it holds the row `  Sent to    OpenAI, from the next task: task briefs and the files they name`, and the stand-in has received nothing before the answer.
- `a_fusion_pick_tunes_the_sidekick_for_the_picks_lead_and_labels_both_records` (D10), at the Max level, with the closure of 3f's tests: on Fable 5.2 and Sonnet 5.5, whose profile is `generic@2/max` with the sidekick at `high`, `/model opus+luna` is answered. The change the stand-in received has the effort `xhigh` and the profile `opus-luna@2/max`. The `SwitchRequest` the lead's handle was given has the profile `opus-luna@2/max`. Then the session's event says the lead's change was dropped: the stand-in received `tune(high)`, the effort of Fable 5.2 with GPT-6 Luna.
- `a_short_window_keeps_both_destinations_to_the_last`: at 5 rows the title, `Sent to`, `Sidekick` and the answers are there. At 3 rows the layout is not answerable, Enter and `c` change nothing, and Esc declines. The same holds for a pick that changes both models and sends only one of them somewhere new: both rows are kept, and both must be shown.
- `a_fusion_with_nothing_to_ask_changes_at_once`: before any request, inside both destinations, with no task. No question; both changes made; two notes.
- `a_refused_sidekick_half_leaves_the_lead_alone` (D25): the stand-in refuses. Nothing waits on the lead's handle, and the notice is the refusal. With a change to another lead waiting before the pick, that change still waits. A second case (D31): the stand-in answers `Ok` with `stopped` set. The lead's handle was given nothing, and the notes are the stopped note and `The lead stays on Fable 5.2.`
- `a_pick_of_two_models_cancels_another_lead_that_waits` (D30; the bot's finding 1), for both shortcuts. On Opus 5.5 and GPT-6 Luna with a change to Fable 5.2 waiting, `/model opus+haiku` is typed and answered: the stand-in received the change to Haiku 5.5, the session's handle has nothing waiting once the session has taken the request for Opus 5.5, `Controls::waiting` is none at once, the note is `model: staying on anthropic:claude-opus-5-5; the change to anthropic:claude-fable-5-2 is cancelled`, and the status line is `Opus 5.5 ✦ Haiku 5.5`. Then the other shortcut: on Opus 5.5 and Haiku 5.5 with a change to Fable 5.2 waiting, `/model opus+haiku` opens no question, writes the same cancel note and no `fusion: already`, and the stand-in received nothing. With nothing waiting it writes `fusion: already Opus 5.5 ✦ Haiku 5.5`. Esc on the first case's question cancels nothing: Fable 5.2 still waits.
- `a_fusion_whose_lead_is_too_large_offers_compaction_only`: the answer row is `c compact first, then change · esc keep`. After `c` the stand-in received its change, the lead's change waits with its compaction, and the sidekick's note ends `It stays so if the lead's change is dropped.`
- `a_second_enter_does_not_confirm_a_fusion`.

**Verify:** `cargo test -p fusor-tui --lib models::`, `cargo test -p fusor-tui --lib commands::`.

### Verifying 3i

As 3f. **Integrator only:** as 3f.

### How the reviewer checks 3i

1. The lead's half of a pair goes through `request_change`, which is still the only place a `SwitchRequest` is built. The sidekick's half goes through `apply_sidekick`.
2. A pair asks when either half would ask alone. The lead's half uses today's expression, not a copy of it.
3. Both rows that say where a model is sent are kept to the last by the short form, and a window that cannot show both with the title and the answer row cannot confirm.
4. Both clients are built before either change is asked for.
5. `apply_pair` passes the pick's lead to `apply_sidekick`. No effort and no label is looked up for the lead on screen when a pick replaces it. It reads the lead on screen and the waiting change at the answer, and calls `request_change` whenever either disagrees with the pick's lead. `fusion: already` is written only when nothing waits. After a sidekick's half that was refused or that stopped the supervisor, the lead's handle is given nothing.
6. A pair's question has one height while it is open: 14 rows, or the terminal's, or the picker's when one is open under it.
7. Split in two, the first pull request builds and passes alone, calls neither `apply_pair` nor `choose`, and has one dead-code allowance, on `Pick::Pair`, which the second removes.
8. Reproduce one claim: let a pair skip the question when only its sidekick's destination is new, and see `both_new_destinations_are_named_before_one_answer` fail in its sidekick-only case.

---

## Part 3j: Select fusion, and the three screens joined

**Base:** 3i's merge commit.

In this part a fusion's row has its two bookends and no line: the fifth form of "The rows of a fusion", at every width. Part 3k adds the bar. The screen is whole without it: every row can be chosen, and every figure on it is true.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/models.rs` | `Screen::Fusion`; the list of fusions; its rows; the hub rows; moving between screens; one height. |
| `crates/fusor-tui/src/commands.rs` | `/model` opens Select fusion with a supervisor. |
| `crates/fusor-tui/src/models/tests.rs` | Tests. |
| `CHANGELOG.md`, `README.md` | One entry; the `/model` row. |

### Task 20: the list and its rows

**Change.** As in "The screens": D3's list; the name, the mark and the note (D24); the two bookends as `$4/$20 · $0.10/$0.50` at the right edge; the detail line, with the blended rate on it; the cursor. A row too narrow for its note drops the note, then the bookends.

The screen of this part at 100 columns by 30 rows, for the same session as the mock of "The screens":

```
Select fusion
Enter uses your pick for this session only.

❯ 1. Opus 5.5 ✦ GPT-6 Luna ✓                                                $4/$20 · $0.10/$0.50
  2. Fable 5.2 ✦ Sonnet 5.5                                                      $8/$40 · $2/$10
  3. Opus 5.5 ✦ Haiku 5.5                                                   $4/$20 · $0.10/$0.50

  ▸ Lead                      Opus 5.5
  ▸ Sidekick                  GPT-6 Luna

opus+luna · sent to Anthropic and OpenAI, as now · claude-opus-5-5, gpt-6-luna · no usage yet

↑↓ move · 1-9 jump · / filter · enter use this session · esc close
```

**Tests,** in `models/tests.rs`, on `wide_launch` with `with_sidekick` and a tallied meter:

- `a_fusion_row_shows_lead_spark_sidekick_and_its_slug_on_the_detail_line` (spec): the 13 rows above, row for row, in a 14-row area. The spark in each name is `colour(SPARK)` with full colour and plain without.
- `the_detail_line_gives_the_blended_rate_as_used`: with 93,000 tokens on the lead and 207,000 on the sidekick at a list cost of $0.0693, the detail line of row 1 ends `· $0.23 per million at list rates, 69% sidekick`.
- `two_fusions_with_the_same_names_differ_by_their_note_and_on_the_status_line` (spec): with an OpenRouter key, rows 1 and 4 have the same name; row 4 alone has the note `via OpenRouter`, and their detail lines begin `opus+luna ·` and `opus+luna@openrouter · via OpenRouter ·`; with the OpenRouter pair in use the status line says `via OpenRouter`.
- `a_fusion_that_cannot_be_chosen_is_not_listed_and_its_slug_says_why`, the listing half: with keys for Anthropic and OpenAI the list has three fusions and no row holds `no price` or `no key`. With an OpenAI price row for `gpt-6.2-sol` added, `sol+luna` is listed after `opus+haiku`, its lead named by its id, as a model with no name row is, and its sidekick `GPT-6 Luna`.
- `the_pair_in_use_is_listed_first_when_it_has_no_slug`: lead Fable 5.2, sidekick Haiku 5.5: row 1 is `Fable 5.2 ✦ Haiku 5.5 ✓` with the note `custom`, and its detail line begins with the two ids.
- `a_waiting_lead_marks_the_pair_it_will_make`: on Opus 5.5 and Sonnet 5.5, a pair with no slug, with a change to Fable 5.2 waiting. Row 1 is `Opus 5.5 ✦ Sonnet 5.5 ✓` with the note `custom`, and the row of `fable+sonnet` is `Fable 5.2 ✦ Sonnet 5.5 →`. No other row has a mark. With nothing waiting no row has `→`.
- `a_sidekick_change_under_the_open_picker_moves_the_mark`: the stand-in's model is set to Haiku 5.5. The next draw has `✓` on `opus+haiku`, and `▸ Sidekick` names Haiku 5.5. No key was pressed.

### Task 21: the screens joined

**Change.** `/model` with a supervisor opens Select fusion. Enter on `▸ Lead` and `▸ Sidekick`; Esc back; one height (D15); digits, the filter and the footer on Select fusion; Enter on a fusion calls `choose` with its `Pick::Pair`.

- `CHANGELOG.md`, `Added`: `/model` opens Select fusion: each pair of a lead and a sidekick that the keys and prices allow, with both models' list rates. `Changed`: `/model` no longer opens on the list of leads when the session delegates; that list is one row down.
- `README.md`: the `/model` row and a short paragraph on fusions.

**Tests:**

- `the_lead_and_sidekick_rows_open_their_screens_and_esc_comes_back`: Enter on `▸ Lead` shows `Select lead` with the cursor on the lead in use and the hint `esc back`. Esc shows Select fusion with the cursor on `▸ Lead`. The same for the sidekick. A second Esc closes the picker. On the two rows the hint is `enter open`.
- `the_pickers_area_keeps_one_height_across_its_screens` (D15): the area's height is equal on all three screens, and `c.committed()` gains no row while moving between them.
- `enter_on_a_fusion_asks_once_and_changes_both`: Enter on `fable+sonnet` opens the question over the picker. After a pause and Enter both changes are made and the picker closes. Enter on the fusion in use writes `fusion: already …` and closes it.
- `enter_on_the_pair_in_use_cancels_a_waiting_lead` (D30; the bot's finding 1): the set-up of `a_waiting_lead_marks_the_pair_it_will_make`: on Opus 5.5 and Sonnet 5.5 with a change to Fable 5.2 waiting, row 1 has `✓` and `fable+sonnet` has `→`. Enter on row 1 writes the cancel note and no `fusion: already`, and closes the picker. `Controls::waiting` is none. Opened again, no row has `→`.
- `enter_on_the_waiting_pair_asks_for_the_waiting_lead_again` (D30): the same set-up. Enter on the `fable+sonnet` row, marked `→`, goes the way `/model fable` goes, question or none. The stand-in received nothing, since the sidekick is the one in use, and Fable 5.2 still waits after it.
- `a_digit_moves_among_fusions_and_the_filter_matches_a_slug`: with keys for Anthropic, OpenAI and OpenRouter, so four fusions are listed. `2` moves to row 2 and chooses nothing. `/haiku` leaves `opus+haiku`, and the title's right reads `1 match`. `/opus+l` leaves `opus+luna` and `opus+luna@openrouter`. The Lead and Sidekick rows are not listed while a filter is on.
- `select_fusion_fits_the_ten_row_floor`: at 80 by 10, with keys for Anthropic, OpenAI and OpenRouter and the pair Fable 5.2 and Haiku 5.5 in use, which has no slug: five fusions are listed, the pair in use first and the four bundled ones D3 allows after it. The title with `1-6 of 7`, the subtitle, six rows, the detail line and the hints. Down past the sixth scrolls.
- `with_no_supervisor_the_picker_opens_on_select_lead` (D12): the screen equals what `the_picker_shows_every_row_at_30_rows_by_100_columns` (line 1001) asserts, and Esc closes it. That test, and every test of the file that opens the picker with no sidekick, passes unchanged.
- `sidekick_with_no_name_still_opens_select_sidekick_alone`.

**Verify:** `cargo test -p fusor-tui --lib models::`.

### Verifying 3j

As 3f. **Integrator only:** as 3f.

### How the reviewer checks 3j

1. The list is D3's and nothing else: no dimmed row, no `no key` row, and the pair in use always has a row. No row has the note `default` (D24).
2. Every figure on the screen is read at that draw: the sidekick from the supervisor, the waiting lead from the session's handle, the usage from the meter's tally. The picker holds none of them.
3. Select lead and Select sidekick are drawn as in 3h. A chat with no supervisor is as it was before step 3.
4. The area's height does not change between screens, and nothing of the picker is in the scrollback after it closes: `a_closed_picker_leaves_nothing_in_the_scrollback` (line 574) passes unchanged.
5. Enter on a fusion goes through `choose`, the path 3i built. The picker builds no change itself.
6. Reproduce one claim: list every bundled fusion, and see the listing half of `a_fusion_that_cannot_be_chosen_is_not_listed_and_its_slug_says_why` fail on a `no price` row.

---

## Part 3k: the range bar in the rows

**Base:** 3j's merge commit.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/models.rs` | The first four forms of a fusion's row: the line, the spark, the figure. |
| `crates/fusor-tui/src/lib.rs` | The allowance on `mod fusions;` goes: every function of the file now has a caller. |
| `crates/fusor-tui/src/models/tests.rs` | Tests; the rows of two of 3j's tests gain their lines. |
| `crates/fusor-tui/tests/terminal.rs` | One rig test. |
| `crates/fusor-code/src/launch.rs` | The rig can delegate to a scripted sidekick. |
| `CHANGELOG.md`, `README.md` | One entry; one sentence. |

### Task 22: the bar

**Change.** A fusion's row calls `fusions::line`, `spark_cell` and `figure` (3f) with the pair's entry in the tally, read at that draw. The look is `Full` for the pair in use, `Dimmed` for any other, `Plain` without full colour. The figure column, and the forms of "The rows of a fusion", tried in their order.

**Tests:**

- `a_fusion_row_shows_lead_spark_sidekick_and_its_slug_on_the_detail_line` and `two_fusions_with_the_same_names_differ_by_their_note_and_on_the_status_line` change: their rows are now those of "The screens", with the lines. The reason: the bar is built.
- `the_spark_and_the_figure_come_from_the_sessions_usage`: with the usage of "The screens" and an OpenRouter key, the four rows of its second mock, row for row.
- `the_line_of_the_pair_in_use_is_the_only_full_one`: on that screen the cells of row 1's line run from `colour(BLUE)` to `colour(AMBER)` with the spark in `colour(SPARK)`; the cells of rows 2 to 4 are those colours mixed toward black at 0.55.
- `a_fusion_not_in_use_has_a_spark_only_when_this_session_ran_on_it` (spec): the tally holds usage for `fable+sonnet` and none for `opus+haiku`. The first has a spark and a figure; the second neither.
- `a_fusion_with_no_price_draws_no_line` (spec): on the row function, a pair whose sidekick has no price row has `no price` as its right bookend, no line and no figure.
- `the_spark_moves_when_a_sidekick_request_finishes_under_an_open_picker` (spec): Select fusion is open. The test adds a sidekick request to the tally, as a sidekick's session would, and draws. The spark of the pair in use has moved and its figure has changed. No key was pressed and no event was sent.
- `without_full_colour_the_screen_carries_no_colour_on_its_lines`: with `App.true_colour` false, and again with `colour_enabled` false: no cell of any line has a foreground colour, the sparks are plain, and the text of every row is the same as with colour.

### Task 23: the narrow layouts

**Tests:**

- `a_narrow_fusion_row_drops_its_note_then_its_line_then_its_rates` (spec): the four rows at 80 columns, and the row at 60, as in "The screens"; at 44 the name alone. At 80 the detail line of row 4 begins `opus+luna@openrouter · via OpenRouter ·`. At 60 it holds the blended rate.
- `a_line_is_never_shorter_than_eight_cells`: from 96 columns down to 40, every drawn line has 10 or 8 cells, or the row has none.
- `a_long_name_is_cut_with_an_ellipsis`: the pair in use is two unnamed 40-character ids, each with a price row the test adds, so D3 lists it first. Its row ends its name with `…`, and the price group is still set against the right edge.
- `the_subtitle_and_the_footer_shorten_as_on_select_lead`.

**Change.** None beyond Task 22's forms; these tests hold each of them.

### Task 24: a real terminal, and the pages

**Change.**

- The terminal rig runs with `--no-delegate` (`crates/fusor-tui/tests/terminal.rs:2038`). `Rig::launch` (line 2005) gains a way to start in a git repository without that flag, with `FUSOR_FAKE_PROVIDER_SIDEKICK` naming a script. In `launch.rs`, under the rig's gate (lines 476 to 480), a scripted sidekick's provider is built from that variable as the lead's is.
- `the_fusions_are_chosen_on_a_real_terminal`, for the integrator: start so. Send `/model` and Enter; `see("Select fusion")`; the screen holds `▸ Lead`, `▸ Sidekick` and a line of `─`. Move to `Opus 5.5 ✦ Haiku 5.5` and press Enter; `see("Change to Opus 5.5 ✦ Haiku 5.5?")`. Wait more than a second; press Enter; `see("sidekick: now")`; the status line holds `✦ Haiku 5.5`. The screen with its history holds no `Select fusion` and no `Change to`.
- `CHANGELOG.md`, `Added`: each fusion's row has a range bar: the lead's list rates at one end, the sidekick's at the other, a spark where this session's tokens have fallen between them, and the blended rate they came to.
- `README.md`: one sentence on the bar.

**Verify:** `cargo test -p fusor-tui --lib models::`, `cargo test -p fusor-tui --lib fusions::`.

### Verifying 3k

As 3f. **Integrator only:** as 3f. The terminal rig holds this part's one new test and needs a real terminal multiplexer.

### How the reviewer checks 3k

1. The bar is drawn by the functions of 3f from values read at that draw. The picker holds no figure. `mod fusions;` has no allowance left.
2. The row for row tests compare whole rows. The 13-row test, the four-row test and the 80-column test agree with the mocks of this plan, cell for cell.
3. Only the pair in use has the full gradient. Without full colour nothing on a line is coloured, and the rows' text is the same.
4. A line has 10 or 8 cells or is not drawn.
5. Each line of "What the person is told" is asserted by a test of 3g, 3h, 3i, 3j or this part.
6. Of the spec's 41 tests for step 3, 38 exist by name or by the new name a correction gives. One more, the plan request's, is written by whichever of 3a and the sign-in track's 4e merges second. Two wait for sign-in step 5 (correction 7).
7. The integrator's run of the terminal rig is green.
8. Reproduce one claim: draw the gradient for every row, and see `the_line_of_the_pair_in_use_is_the_only_full_one` fail on row 2.

---

## What is left for the sign-in track

Step 3 builds everything the spec's section 9 asks of the picker. Four things are that track's, in its own files:

- **The third choice of the allowance prompt.** It calls `App::open_picker(Picker::sidekick_alone(ctl, used_up))` with the models whose allowance is used up: the plan's models at the signed-in provider. When that picker closes, it puts its row back in front (`plan_prompt::bring_back`).
- **`leave_front`** in `App::open_picker` and `App::open_warning`.
- **What the allowance prompt shows after a change of sidekick.** A change to a model at another provider makes new tasks accepted again, and the supervisor tells the lead so (D26). It does not clear the plan stop: `plan_stops().closed` still lists the cause, since the cause still stands at the plan's provider. 4f, which reads that list, decides what its row says then.
- **The key's client** inside the chat's one function that calls the builder, so a sidekick changed to an OpenAI model after the key choice is on the key. The supervisor already keeps the client it holds (D11).

Sign-in step 5 adds, with plan access: the `plan` note after a covered model's rates; a signed-in provider that opens without a key; `covered by your plan` on the lead's Estimate row; and the two tests of correction 7.

## For step 4

1. **Enter saves and `s` does not.** The subtitle, the hints, the `Kept` row and the `s` key are step 4's. `s` is a new answer path into `choose`; the chat's drain before a key already covers it.
2. **A picker opened for an allowance saves nothing.** `Picker.alone` is set for `/model sidekick` too, which should save. Step 4 needs a flag for the allowance's own opening; `used_up` not being empty is not it, since the list may be empty.
3. **The person's own fusions** join D3's list with their slugs as notes, and join `/model SLUG`. `save` and `sidekick` are refused as slugs.
4. **A resume restores the last lead and the last sidekick.** The log now has the sidekick's records to read. Until then a resume starts on the launch's sidekick, writes its record again (3b), and says so in one note when the destination is not the log's last (3g, D27). Step 4 takes that note out, or keeps it for a launch whose flags name another sidekick.
7. **The `default` note** on the pair a flagless launch would start with (D24): from `lead.model` and `sidekick.model` when the settings name them, else `default_pairing`.
5. **`/model save` and `--fusion`.**
6. **The lead's effort.** If a profile ever gives the lead another effort, `every_shipped_profile_gives_the_lead_the_same_effort_at_each_level` fails, and the lead's change must then carry an effort.

## Out of scope for every part

Do not start any of these.

- **Saving.** Enter saving a default, the `s` key, `/model save`, `--fusion`, the `fusions`, `lead.model` and `sidekick.model` settings keys and who may set them. Step 4.
- **Resume restoring the last lead or sidekick.** Step 4.
- **New models.** Price rows, effort rows and name rows for GPT-6.3 Astra, GPT-6.2 Sol and GPT-6.1 Terra. Step 5.
- **Plan access in the picker.** The `plan` note, a provider that opens without a key, the Estimate row of a covered lead. The sign-in track.
- **Moving a running attempt to another model.** The spec leaves it out.
- **Restarting a task the lead's provider paused.** The spec leaves it out.
- **The lead's effort, limits, routing and level.** They stay as launched. The sidekick's effort follows the pair (D10).
- **`-p`.** It has no live change. `headless.rs` gains one ignored field in `drive`'s pattern (3f). A delegating run's log gains its starting record, which `stream-json` prints (3b).
- **Plan usage, other sessions' usage on the bar, an effort line in the picker.**
- **`fusor setup`'s words and the setup and headless pages.** They say "pairing" until step 4. The one sentence 3b adds to `docs/headless.md` is the only change there.
- **Anything in `crates/fusor-policy`.**

## Live checks to add to the release gate

No test in this plan makes a live call. These are run by a person with keys, by hand, on a build of 3k's merge commit, before the first release that holds 3j. Step 2's own list still stands.

1. **A sidekick moved to another provider.** With keys for Anthropic and OpenAI, on `opus+luna`: `/model sidekick haiku`, answer the question, delegate a task. It runs on Haiku 5.5 end to end: the brief is accepted, its tools are accepted, and the report comes back. Then the reverse, from Haiku 5.5 to GPT-6 Luna, whose tool list differs (`ToolRegistry::sidekick_for`, `supervisor.rs:1966`).
2. **A fusion across providers.** From `opus+haiku` to `opus+luna@openrouter` with an OpenRouter key: both changes apply, the lead's first request there is answered, and a task runs there.
3. **The figures against a real bill.** After a session of a few turns and one task, `/status`'s blended rate times the tokens `/stats` shows is within a cent of `/cost`'s total for a session with no plan work.
4. **The gradient.** On a terminal with full colour the line fades from blue to amber and the spark is the brightest cell. Inside a multiplexer that does not pass full colour, and with `NO_COLOR=1`, the line is dim, nothing is coloured, and the spark's place still reads.
5. **A restart.** If a rate limit can be had on a low-tier key: while a task waits on it, change the sidekick to another provider's model. The task starts again there within a second.

## Noted, not fixed

- A lead request is filed under the sidekick in use when the request finished. A sidekick changed in the middle of a long lead request moves that one request to the new pair.
- A lead request that finishes between the record of a sidekick's change and step 7 of that change is filed live under the old pair. If its own record lands in the log after the sidekick's, a rebuilt tally files it under the new pair. It is one request, and no token is lost.
- A restored task's request that finishes before the lead's session has written its resume record is filed live under the launch's lead. A rebuilt tally places it by its time, under the lead the log named last before the resume. The two differ only when a resume starts on another lead than the log's last. Step 4, which restores the last lead, ends that.
- A move journalled by a sidekick change before a later move of the same change failed stays in the journal, though the supervisor stopped and the task never ran again. A resume restarts it as it restarts any task journalled Running, on the launch's sidekick.
- A question for a pick of two models does not say that a waiting change of the lead will be cancelled. Its title names the pair the person will have, and the note at the answer says what was cancelled.
- A sidekick request is placed in a rebuilt tally by its log time against the lead's change times. A lead change in the instant between a sidekick's reply and its log record can file that one request under the other lead than the live tally did.
- A pair that is not in use and has no slug is not listed, though the session may have run on it (D3). Its usage stays in the tally and shows again if the pair is chosen again.
- A fusion that cannot be chosen is not shown at all, so a person does not learn from the picker that a key or a price row would add one. The README names the bundled slugs.
- The question for a sidekick is asked when its destination is the lead's now, though the lead's conversation already goes there (D8).
- A change of sidekick made while a task's gates run is used by the retry the gates may cause. The person was told `new tasks`; the note's own words cover it only loosely.
- A task's row shows the model of its latest attempt. A task at Lead decision whose session waits shows the model that session runs on, which may no longer be the sidekick in use.
- The sidekick's effort follows the pair's profile; a pinned `--effort` is the lead's and never reached the sidekick.
- Between the answer to a pick of two models and the lead's change taking effect, the sidekick already has the new pair's effort while the old lead still runs (D10). `/status` shows the effort in use throughout.
- The chat re-tunes the sidekick when it handles the session's event, a moment after the lead changed. An attempt that starts in that moment takes the effort from before.
- An undo's record in the lead's log carries the profile label of the change it undoes (`Undo.profile`, `session.rs:1007`). With one label for a whole launch that was right. From 3f the label names a pair, so an undo's record names the pair that was refused. The session does not know the label of the pair it goes back to. No sum and no replay reads the label.
- A change of the sidekick back to a model at the plan's provider, while a plan stop stands, closes delegation again without an event. The lead learns it from the refusal of its next `Delegate start` (D26).
- A change of the sidekick made between a task's last check and the block that marks its session live is used by that attempt. The task was not yet counted as in progress, so the person was told nothing else.
- The note at a resume compares destinations only. A resume on another model at the same destination says nothing, as the lead's note says nothing.
- A resume reads the children's logs twice: once for the spend, once for the tally.
- The detail line of a fusion is long. At 96 columns the ids of the two longest bundled OpenRouter models are cut.
- `Picker.alone` cannot tell an allowance's opening from the person's own ("For step 4", item 2).
