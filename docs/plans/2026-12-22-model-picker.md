# The model picker, one screen for three roles

**Base** — `7980d314` (0.7.0)

**Specs** — [Model picker][picker], [Settings][settings] and the sidekick parts of
[Fusions, step 3][step3]. The [critic plan][critic] describes what the critic already does.

`/model` opens one screen with Lead, Sidekick and Critic side by side and one effort scale
below. `/model sidekick` changes the sidekick in a running chat. This plan lists what is
built, what is left and the order to build it in.

Paths are short. `agent/session.rs` means `crates/fusor-agent/src/session.rs`, and likewise for
the other crates. Tests start at the crate root, as in `code/tests/headless.rs`.

## The answer on the early screen

**The screen can ship before a running sidekick can be replaced.** Lead and Critic can both
change in a chat today, by two separate lists. The first pull request joins them on one screen.

Until part 5 the Sidekick column was there to read. Now it changes the sidekick. It is still
there to read where managed policy sets the sidekick, and the detail line says so:

```text
This chat keeps GPT-6 Luna: managed policy sets it for this session.
```

A chat with no sidekick marks `None` and gives the reason delegation is off. Space does nothing
on these rows, and Enter only uses picks made in another column. A key that does nothing has no
hint. In any other chat `None` can be picked once no task is unfinished. The effort scale has its own
place in Tab's order. Where managed policy sets both efforts it is there to read.

## What is built

| Part | State | Evidence in the code |
|---|---|---|
| 1. Models and tiers | Done | One table of eight rows in `provider/catalogue.rs:36`, with tier and `highest_effort` at `:19-20`. `effort_for` reads it at `provider/openai/request.rs:81`. Tests in `provider/tests/models.rs:49` and `provider/tests/pricing.rs:35`. Astra leads from the list or by ID, `tui/models/tests.rs:3062` |
| 2. Repository models and effort | Done | Per-role choices at `config/settings.rs:809`, efforts at `:913` and `:918`. Each file is tried in turn at `code/headless.rs:205`. Efforts resolve apart at `code/launch.rs:1386-1391`. Test at `code/tests/delegation.rs:2756` |
| 3. Suggested choices | Done | `suggest` in `provider/pairing.rs` reads the plan's list and the prices, OpenAI alone included. `ask_models` in `code/defaults.rs` marks what it returns. A failed plan list suggests nothing on the plan |
| 4. Save solo and shared effort | Done | Both are read. `fusor init` writes both for a repository, `code/repo_settings.rs`. The personal writer in `code/defaults.rs` takes `"none"` and `pairEffort`, from `/model save` and from Enter on the first-run screen. |
| 5a. Pair names and usage tally | Not started | No table of names and no tally. `A+B` reads two model names, `tui/commands.rs` (`named_pair`). The usage summary already splits tokens by role, `code/stats.rs:234` |
| 5b. Starting record and replay | Not started | The record has a role, `protocol/event.rs:501`. Only the lead's is written, `agent/session.rs:1388` |
| 6. Replaceable sidekick | Done | `change_sidekick` in `supervisor/sidekick.rs` |
| 7. Task rows, records, effort | Done | Each task holds its own last model, `supervisor/task.rs:164`, restored at `supervisor/resume.rs:538`. A change writes a record with the sidekick's role, and `task_counts` counts what it finds. The effort changes with the sidekick or alone, `set_sidekick_effort` in `supervisor/sidekick.rs` |
| 8a. Restart transition | Done | `SidekickChanged` in `supervisor/machine.rs` |
| 8b. Wake and restart | Done | `restart_locked` in `supervisor/sidekick.rs` |
| 9. Lead change across destinations at the next request | Not started | Another destination waits for the next turn, `agent/session.rs:1240`. Inside one destination it is the next request, as before |
| 10. Shared effort and `/effort` | Done | `/effort` and the scale, `tui/effort.rs` and `tui/models/board.rs`. The session reads `EffortSwitch` for each request, `agent/session.rs` |
| 11a. Status and typed sidekick | Done | `/model sidekick NAME`, `tui/sidekick.rs`. `/status`, `/cost` and the status line read the supervisor |
| 11b. Typed pair, one warning | Done | `/model A+B`, and one question for up to three roles, `tui/commands.rs` (`change`, `answer`) |
| 12. The shared picker | Done | `/model` opens one screen for three roles, `tui/models/board.rs`. All three columns change their role, None included. The effort scale is under the columns. A new chat opens with the same board, `tui/models/first.rs`, in the loop of `tui/ask.rs`, and so does `fusor setup` |
| 13a. First run | Done | `ask_models` in `code/defaults.rs`, called from `with_defaults` and from `settle` in `code/launch_plan.rs` |
| 13b. Setup | Done | `Screen` in `code/setup/screen.rs`, over the first-run board. Typed names are gone. The record names each setting that the person left for the next setup, `left_in_setup` in `code/carry.rs`. Without the screen, `Reach::offer` in `code/setup.rs` stands in for a default pairing that is missing or cannot run |
| 14a. Open from chat | Done | `/model`, `/model critic`, `/model sidekick`, `/effort` and `/model save` ship, with both places to save |
| 14b. Restore the last pair | Done | `Recorded` in `code/launch.rs` reads the last lead, the last sidekick or None picked in chat or on the first-run screen without a save, whether that sidekick could not run, and the last critic. Policy, flags and `--settings` come first for the sidekick. The effort is resolved afresh |
| 15. The critic | Done | Typed, picked in its column, saved and restored |

## Where the spec gives way

Each row says what this plan builds. Change the spec's text in the pull request that ships it.

### Overtaken by the code

| The spec says | Now | Build |
|---|---|---|
| The critic gets “only the goal and redacted diff” (322-326, 472, 560) | The default depth is `context`. It also sends surrounding code, commands and the draft answer | Word every line from the depth in use |
| At most one round per task (324) | One by default, or two with `critic.rounds` | Leave rounds alone |
| Critic rows are the lead tier and None (307-312) | The list also has `Auto`, `tui/models/menu.rs:67` | Keep `Auto` in the column |
| A lead that matches the critic clears the draft and asks again (309-312) | The critic turns off when the lead changes, and Fusor says so | Keep that. Say it in the question before Enter |
| “What exists today” (15-50) | Mostly built, per the table above | Replace the section with a link here |
| Pick a critic that must wait for a pending lead (312) | Refused with the reason, for the lead in use and the one that waits | Dim both in the Critic column. Swapping lead and critic takes two steps |
| `effort_for` must clamp each model's effort (192-198) | Every listed model accepts all five efforts | The scale never clamps on a listed model. Keep today's request builders. Log no second effort value |

### Against a settled rule

**A new critic destination in chat needs a question.** The spec asks (318, 471). The critic plan
dropped the question, and the code says so at `tui/commands.rs:352-353`. The settled rule is that
a person is asked before code goes to a new destination in chat. So `/model critic` and the Critic
column ask, from part 1. A repository's critic still starts without a question at launch.

Compare a critic with the critic in use, or with the lead when there is none. The list today also
counts the sidekick's destination as known, `tui/models/menu.rs:44-45`. A sidekick gets briefs and
the files they name. A critic gets the lead's own work, so it asks.

### Simpler rules for rare cases

| The spec's rule | What it costs | Build instead |
|---|---|---|
| A usage tally and blended rate per pair (5a, 344-347) | A line at every charge site, a replay of every child log and a detail line that needs explaining | Leave it out. List rates are on the screen. `/stats` and `/cost` already show use and cost per model. See decision 1 |
| A starting sidekick record on every start and resume (5b) | An extra line in every delegating log and in `stream-json` | Leave it out. Its reader was the tally. Record only a choice made in chat. With no such record a resume reads settings, as today |
| A table of pair names (5a, 494) | A second catalogue to keep in step | `A+B` takes two model names. `opus+luna` and `astra+terra` work with no table |
| A lead change to another destination in the middle of a turn (part 9) | New rules for half-finished calls on every provider path | Keep the next turn. See decision 2 |
| An `effort_changed` record and a logged effective effort (518-526) | A new record kind that nothing reads | Leave it out. Each `ModelTurn` already logs the effort it asked for, `agent/session.rs:3125`, and a resume resolves effort afresh |
| Efforts looked up again after a lead change, an undo and a drop (209-211, 219) | Three more places to keep the sidekick in step. It matters only at `--level max` for Opus with Luna | Look up the sidekick's effort when the sidekick changes. A lead change leaves it |
| Stacked columns under 80 or 120 (413) | A second scrolling layout for the most common width | Keep three columns side by side at 80, as drawn below |
| `r` cycles routes (428, 436) | A key, a hint and a preview state for three models | Show the route in use, else the first usable one, as the critic list does. Type the other route |
| A picker opened from the plan stop with its own Enter (441-442) | A third way to open and close the screen | The plan stop names `/model sidekick` |
| Setup's own footer and typed editing beside the screen (439) | Two flows to test | Setup uses the first-run screen. Where a screen cannot be drawn it offers its suggestion as `y/N` |

## The screen

At 96 columns, in a chat with keys for Anthropic and OpenAI, once every part has shipped:

```text
Choose models · List rates in USD per million tokens, input/output
Enter uses your picks in this chat. /model save keeps them for new chats.

Lead                           Sidekick                       Critic
   Fable 5.2     $8/$40           Sonnet 5.5    $2/$10           None
   GPT-6.3 Astra $8/$40           GPT-6.1 Terra $1/$5            Auto
 ✓ Opus 5.5      $4/$20           Haiku 5.5     $0.10/$0.50      Fable 5.2     $8/$40
   GPT-6.2 Sol   $2/$10         ✓ GPT-6 Luna    $0.10/$0.50   ❯✓ GPT-6.3 Astra $8/$40
                                  None                           Opus 5.5      lead
                                                                 GPT-6.2 Sol   $2/$10
Effort     low ───── [medium] ───── high
openai:gpt-6.3-astra · OpenAI, your API key · new destination
↑↓ move · ←→ column · Tab next · Space pick · Enter use · Esc cancel
```

The critic's question says what it will see, so the detail line does not. That is 13 rows, inside today's cap of 14 (`tui/models.rs:30`) and width of 96 (`tui/models.rs:31`).

- **Three widths.** From 90 columns show every price. From 66 show prices in the focused column
  only, which keeps all three columns side by side at 80. Below that show the focused column and
  one line with the other two picks.
- **Short windows.** Drop blank rows, then the subtitle, then scroll the focused column. The scale
  goes last, only when the detail line would be cut and the scale is not focused. The floor
  stays 10 rows. Under it, say which typed form to use, as today.
- **Marks.** `❯` is the cursor and `✓` the draft. A dim row shows its reason in place of the price,
  with the remedy on the detail line. The reasons are the ones `ModelRoles::usable` gives now
  (`tui/lib.rs:156`), plus `lead` in the Critic column and `too large` as today.
  While a new lead waits, the one still working is marked `in use`. Auto names the critic it
  chose, `Auto (GPT-6.3 Astra)`, and chooses again only when picked.
- **A model outside its column.** Give it a row at the top of the column while it is in use, as the
  critic list does (`tui/models/menu.rs:101`). Pick any other by typing it.
- **Keys** follow the spec's table, without `r`, `s` or digits. Moving selects nothing.

## Parts in order

Line counts are estimates of changed lines, tests included. The older plan's design still
holds where a part names it. Its line numbers are old and its tally is out.

### 1. One question for several roles · 700 lines

**Files** — `tui/models.rs`, `tui/commands.rs`, `tui/app.rs` and their tests.

**What changes.** A warning holds one lead (`tui/models.rs:882`). Let it hold up to three changes,
one per role. Name its rows, so a row is dropped by name and not by its place in an array of ten
(`tui/models.rs:1030`). The lead's own question keeps its text and layout.

Ask about a critic when its destination is new. Build the client before asking, as for a lead.
Resolve the choice again at the answer. Name the model, destination, payer and what it will see:

```text
Change the critic to GPT-6.3 Astra?
  Sent to    OpenAI, using your API key
  It sees    your goal, the changes with surrounding code, commands and the draft answer
Enter change · Esc keep None
```

With `diff` depth the second row reads `your goal and the redacted changes`. A question that names
a new destination cannot be answered until that row is on screen, the lead's rule today.

One answer applies the sidekick, then the critic, then the lead. A refusal stops there and says
what did change.

**Tests**
- `a_critic_at_a_new_destination_is_asked_about_typed_or_picked`
- `the_critic_question_names_what_its_depth_sends`
- `declining_the_critic_question_keeps_the_critic_and_sends_nothing`
- `a_critic_at_the_same_destination_changes_without_a_question`
- `a_question_for_two_roles_shows_both_destinations_before_it_can_be_answered`
- `a_repository_critic_still_starts_without_a_question`
- The lead's existing warning tests pass unchanged.

**Depends on** nothing. **A person sees** a question before a critic sends code somewhere new.

### 2. The screen in chat · 1,900 lines, most of them replaced

**Files** — new `tui/models/board.rs`, then `tui/models.rs`, `tui/models/menu.rs`,
`tui/commands.rs`, `tui/app.rs`, `tui/tests/terminal/models.rs`, `docs/setup.md`, `README.md`.

**What changes.** Build the board from `MODELS`, `ModelRoles::usable` and the route rule in
`critics` (`tui/models/menu.rs:40`). Keep its state apart from the chat, so part 12 can host the same
board before a chat exists. Then remove the provider groups, folds, filter and digit jumps from
`tui/models.rs`, and the critic list from the menu. `Menu` stays for the two places to save.

`/model` opens on Lead and `/model critic` on Critic. Enter sends the changed roles through
part 1. The Sidekick column is as in “The answer on the early screen”. `/model sidekick` opens on it.

Models listed only in a personal price file leave the list. They can still be typed, and one in use
keeps its row.

**Tests**
- `three_columns_fit_at_96_and_at_80`
- `every_width_and_height_keeps_the_focused_name_and_the_keys` (exists for the critic list; extend it)
- `moving_the_cursor_changes_nothing_and_sends_nothing`
- `enter_applies_only_the_roles_that_changed`
- `the_critic_column_dims_the_lead_in_use_and_the_lead_picked`
- `the_sidekick_column_marks_the_one_in_use_and_says_why_it_stays` (part 5 replaced it with `the_sidekick_column_marks_the_one_in_use_and_offers_the_others`)
- `a_chat_without_a_sidekick_marks_none_and_gives_the_reason`
- `a_model_outside_its_column_keeps_a_row_while_in_use`
- `an_approval_takes_the_keys_and_the_draft_returns`
- In a real terminal: `the_picker_changes_the_lead_and_critic_with_one_answer`

**Depends on** 1. **A person sees** all three roles on one screen. Lead and Critic work.

### 3. A sidekick that can be replaced · 900 lines

**Files** — new `supervisor/sidekick.rs`, `supervisor/supervisor.rs`, `supervisor/plan_access.rs`,
`supervisor/end_run.rs`, `supervisor/lib.rs`, new `supervisor/tests/sidekick.rs`.

**What changes.** Build [3c][3c] with [steps 1 to 7 of `change`][change], less the tally. Put the
model, effort and cache choice behind one lock. Move `keep_remote` to its own field, so the compiler
finds every read. An attempt takes one snapshot where it is marked live
(`supervisor/supervisor.rs:2375`) and takes its client by that snapshot (`:2475`). The reads in
`supervisor/plan_access.rs:108` and `:168` use the lock too.

Refuse a change with no price, no client, no confirmation for a new destination, or after the
supervisor has stopped. Write `model_switch` with the sidekick's role to the lead's log before
changing anything. A failed write changes nothing.

Leave out the `Sidekicks` trait. The chat already holds the supervisor (`tui/lib.rs:273`).

**Tests** — from 3c and 3d, by the names given there:
- `every_attempt_runs_on_the_launch_sidekick`, written first and passing before any change
- `a_running_attempt_finishes_on_the_model_it_started_with`
- `a_retry_after_a_switch_uses_the_new_sidekick`
- `a_task_started_after_a_switch_uses_the_new_sidekick`
- `an_unconfirmed_change_to_a_new_destination_is_refused`
- `a_change_needs_a_client_for_its_provider`
- `a_given_client_never_replaces_one_the_supervisor_holds`
- `a_client_given_with_a_change_is_scanned`
- `an_unpriced_sidekick_is_refused`
- `nothing_changes_once_the_supervisor_has_stopped`
- `a_change_that_lifts_the_plan_refusal_tells_the_lead_delegation_is_open`
- `a_switch_writes_one_sidekick_record_in_the_leads_log`
- `a_change_whose_record_cannot_be_written_changes_nothing`

**Depends on** nothing. **A person sees** nothing yet.

### 4. What a change finds · 350 lines

**Files** — `supervisor/sidekick.rs`, `supervisor/supervisor.rs`, `supervisor/tests/sidekick.rs`,
`tui/panel/tests.rs`.

**What changes.** Count the tasks in progress, waiting and paused, as `TaskCounts` in
[step 3][change]. Set a task's own model in the same lock block as its snapshot. Today it is set a
little later, when the session is recorded (`supervisor/supervisor.rs:2479`), so a count could name
the wrong model.

**Tests**
- `the_counts_name_the_tasks_a_change_finds`
- `a_task_counted_in_progress_runs_on_the_model_the_count_named`
- `the_task_panel_shows_each_tasks_own_model`
- `limits_and_routing_stay_as_launched_after_a_switch`

**Depends on** 3. **A person sees** nothing yet.

### 5. Change the sidekick in chat · 900 lines

**Files** — `tui/commands.rs`, `tui/models/board.rs`, `tui/models.rs`, `tui/app.rs`, `tui/lib.rs`,
`tui/plan_prompt.rs`, `code/launch.rs`, `code/tui_cmd.rs`, `tui/tests/terminal/models.rs`,
`docs/setup.md`, `docs/how-it-works.md`, `README.md`.

**What changes.** `/model sidekick NAME` and a pick in the column call the supervisor. Launch
passes one function that gives a pair's profile label and sidekick effort. An effort the person
set still wins.

Ask when the destination differs from the sidekick's now, or when any task is in progress, waiting
or paused. Part 8 came first, so the question says from the start which tasks restart:

```text
Change the sidekick to Haiku 5.5?
  Sent to    Anthropic, using your API key: new task briefs and the files they name
  When       from the next attempt
  Tasks      2 in progress finish on GPT-6 Luna · 1 waiting restarts on Haiku 5.5
Enter change · Esc keep GPT-6 Luna
```

Read the sidekick from the supervisor in place of the launch copy (`tui/commands.rs:48`), so
`/status`, `/cost` and `/model save` name the one in use. `/status` gains
`sidekick: REF · effort VALUE`, and a line for any other destination that running tasks still use.
The plan stop stops saying “from the next launch” (`tui/plan_prompt.rs:117`) and names
`/model sidekick`.

**Tests**
- `a_typed_sidekick_changes_the_next_attempt_and_the_status`
- `a_sidekick_at_a_new_destination_is_asked_about_even_before_the_first_request`
- `the_sidekick_question_counts_running_waiting_and_paused_tasks`
- `declining_the_sidekick_question_keeps_it_and_its_tasks`
- `a_sidekick_change_leaves_a_waiting_lead_change_alone`
- `a_sidekick_change_without_a_supervisor_says_why`
- `an_unpriced_or_unlisted_sidekick_is_refused_before_the_question`
- `save_writes_the_sidekick_now_in_use`
- `the_plan_stop_names_the_sidekick_command`
- In a real terminal: `a_sidekick_picked_in_chat_runs_the_next_task`

**Depends on** 2, 3 and 4. **A person sees** the goal of this plan: `/model sidekick` works in a
running chat, and all three columns work.

### 6. Type a pair · 250 lines

**Files** — `tui/commands.rs`, `tui/commands/tests.rs`, `README.md`.

**What changes.** `/model A+B` sets lead and sidekick with one question. A priced model whose ID
holds a `+` still wins, as today. Both names must resolve and both clients must build before
anything changes. A pick of both names cancels a waiting change to any other lead.

**Tests**
- `a_typed_pair_asks_once_and_changes_both`
- `a_priced_model_id_holding_a_plus_is_switched_to` (exists; an unpriced ID with a plus now gives the pair's refusal)
- `a_pair_with_one_bad_name_changes_nothing`
- `a_pair_cancels_a_waiting_change_to_another_lead`
- `a_refused_sidekick_leaves_the_lead_and_says_so`

**Depends on** 5. **A person sees** `/model astra+terra`.

### 7. The restart transition · 200 lines

**Files** — `supervisor/machine.rs`, `supervisor/tests/machine.rs`, and the State machine table in
[the architecture spec][arch], which that test reads.

**What changes.** Add `SidekickChanged`, as in [3e][3e]. It moves a task from Waiting, saved as
Running, or from a paused Running to a new attempt. It uses none of the attempt limit.

**Tests** — `a_sidekick_change_restarts_without_using_an_attempt`, and the table test that refuses
the move from every other state.

**Depends on** nothing. **A person sees** nothing yet.

### 8. Restart waiting and paused tasks · 900 lines

**Files** — `supervisor/sidekick.rs`, `supervisor/supervisor.rs`, `supervisor/task.rs`,
`supervisor/tests/sidekick.rs`, `supervisor/tests/resume.rs`, and the `Tasks` row in `tui/models.rs`.

**What changes.** Add step 8 of `change`. Journal every move first, then wake the tasks. A limit wait
gains a fourth way out beside cancel, end of run and timer. Which pauses a change clears is
[D23][decided]. Tell the lead of each restarted task.

A change to a plan that has stopped, where new tasks are refused, restarts none: each waiting or
paused task stays and is counted so. A limit wait ends by itself, and a restart there would turn it
into a pause.

**Tests** — from 3e:
- `a_waiting_task_is_retried_on_the_new_sidekick_without_using_an_attempt`
- `a_task_paused_by_its_provider_restarts_on_another_providers_sidekick`
- `a_restarted_paused_task_runs_once`
- `a_paused_task_stays_paused_when_the_change_does_not_remove_the_cause`
- `a_task_paused_by_the_leads_provider_is_untouched`
- `a_change_at_the_moment_the_limit_lifts_restarts_once_and_the_next_wait_still_waits`
- `the_lead_is_told_of_each_restarted_task`
- `a_failed_task_move_leaves_the_sidekick_changed_and_restarts_nothing`
- `a_journal_with_a_sidekick_changed_move_is_replayed`

**Depends on** 5 and 7. **A person sees** `1 waiting restarts on Haiku 5.5` in the question. A task
stuck on a rate limit moves on.

### 9. One effort for lead and sidekick · 900 lines

**Files** — `agent/session.rs`, `supervisor/sidekick.rs`, `tui/commands.rs`, `tui/models/board.rs`,
`tui/lib.rs`, `code/launch.rs`, `code/tui_cmd.rs`, `docs/setup.md`, `README.md`.

**What changes.** Give the session's effort a slot of its own beside the model change. A request
reads it when it is built (`agent/session.rs:2357`). This avoids the rule that drops a change to the
model in use (`agent/session.rs:1218`), and a new effort never disturbs a waiting lead. The
supervisor's effort changes under part 3's lock and restarts nothing.

Add the scale and `/effort`, `/effort low`, `/effort medium` and `/effort high`. The scale opens on
the lead's effort. With `xhigh` or `max` in force, or two different efforts, print the values and mark
no stop. An untouched scale changes nothing. Level, limits and routing stay as launched. The
critic keeps its own effort.

**Tests**
- `an_effort_change_starts_at_the_next_request_and_the_next_attempt`
- `an_effort_change_during_a_request_leaves_that_request_alone`
- `an_effort_change_keeps_the_prefix_threshold_and_waiting_lead`
- `a_retune_changes_the_effort_of_new_attempts_and_nothing_else`
- `effort_max_in_settings_is_shown_and_never_rounded`
- `typed_effort_max_names_the_flag_and_the_setting`
- `effort_works_without_a_sidekick`

**Depends on** 5. **A person sees** the scale, and `/effort high`.

### 10. Resume the last lead · 300 lines

**Files** — `code/launch.rs`, `tui/resume.rs`, `docs/setup.md`.

**What changes.** A resume takes the last lead that was in effect, an undo included. `moved_note`
already finds it (`tui/resume.rs:69`). Share that search with launch in place of `meta.model`
(`code/launch.rs:975`). `--model` still wins. The history stays where it was last sent, so this
removes a surprise: today a resume can send it back to the first lead's provider. A lost key or price
leads to the question a resume asks now.

**Tests**
- `continue_uses_the_last_lead_after_a_model_switch`, in place of `continue_uses_the_original_lead_after_a_model_switch`
- `resume_after_an_undone_switch_uses_the_lead_it_went_back_to`
- `a_model_flag_still_overrides_the_last_lead`
- `a_last_lead_without_its_key_asks_in_chat_and_stops_in_print`

**Depends on** nothing. **A person sees** `fusor --continue` start on the model they left.

### 11. None in a running chat, and the last sidekick · 800 lines

**Files** — `protocol/event.rs`, `store/log.rs`, `store/schema.rs`, `supervisor/sidekick.rs`,
`supervisor/plan_access.rs`, `tui/commands.rs`, `tui/models/board.rs`, `tui/lib.rs`,
`code/critic/chat.rs`, `code/launch.rs`.

**What changes.** `/model sidekick none` closes delegation to new tasks and keeps the supervisor.
Allow it only when no task is unfinished. Otherwise the row reads `busy`. Tell the lead to do the work
itself. A later pick opens delegation again. Write permissions never widen.

Record None as `role_disabled`. This is the one new record kind here. It raises the store's schema
from 7 to 8 (`store/schema.rs:13`), so an older Fusor refuses the store. A resume takes the last
sidekick or None chosen in chat, below policy and flags. With no such choice it reads settings.

A flag holds for its launch. A pick of the sidekick in use, or of None in a chat without one, is
recorded when the session's last recorded choice is another. It restarts no task and tells the lead
nothing. On resume the lead is told that delegation is open only if the last it read is that it is
closed.

An answer that goes on without a sidekick that cannot run is a `role_disabled` with `unavailable`
set. Resumes then start alone without asking, until that sidekick can run again. It is no choice of
None, so `/model save` leaves the sidekick out.

A sidekick or None that was answered or saved before a new chat is recorded right after the session
starts, so a resume keeps it. It is not recorded if the first file that sets the sidekick,
`--settings` aside, has the same one. That None has `at_start` set, and `/model save` leaves it out
as well.

For each role and the effort, what the person last answered before a chat or saved in this run
comes first in new chats: the first and those `/clear` starts (`code/held.rs`). Only managed policy
comes before it. Flags, a `--settings` file and all settings files come after it. An answer on the
first-run screen, or to a question asked for a new chat, sets the roles it was about and no other. An
answer given during a resume is for that session only. A successful `/model save` sets each role it
wrote, and the None in use where the file has that already. A failed or declined save, and a change
made in a chat, set nothing.

A resumed session reads its own record first, also before the flag and the `--settings` file of a
role that is held. If it has no sidekick or None of its own it uses the held one, and its log does
not get it. The held lead, critic and effort are never used there. Where the person has answered about
a saved critic that cannot run, a resumed session without its own has no critic and is not asked.
A question about a sidekick from managed policy that cannot run, or a managed lead that names no
model where no pair can run, is also asked once. The later chats use that answer as it was given: a
saved sidekick that the screen left out because it cannot run is not turned into None.

A launch without a supervisor names every unfinished task. It suggests `--sidekick-model` only for
those a supervisor could still finish or cancel, not for one that only recovery can settle.

`/model save` then writes `"none"` when the person chose None, and otherwise says that the
sidekick setting stays as it is and how to save None. A chat that was forced solo still
leaves the saved sidekick alone (`tui/lib.rs:131`).

**Tests**
- `none_stops_new_tasks_and_a_later_pick_opens_them_again`
- `none_is_refused_while_a_task_is_unfinished`
- `none_never_widens_the_leads_permissions`
- `save_writes_none_only_when_a_person_chose_it`
- `resume_takes_the_last_sidekick_or_none_chosen_in_chat`
- `a_resume_without_a_sidekick_choice_reads_settings`
- `a_flag_or_policy_overrides_the_restored_sidekick`
- `an_older_store_still_opens_and_a_newer_one_is_refused`
- `picking_the_sidekick_in_use_keeps_it_for_a_resume`
- `none_typed_in_a_chat_without_a_sidekick_is_kept_for_a_resume`
- `an_answer_without_a_sidekick_holds_until_it_can_run_again`
- `a_sidekick_after_a_recorded_none_tells_the_lead_it_can_delegate`
- `a_task_only_recovery_can_settle_is_named_without_advice`

**Depends on** 5, 10 and 13. **A person sees** None as a live choice that lasts through a resume.

### 12. The screen on first run · 1,200 lines

**Files** — `tui/ask.rs`, `tui/models/board.rs`, `code/defaults.rs`, `code/launch_plan.rs`,
`tui/tests/terminal/models.rs`, `docs/setup.md`.

**What changes.** Host the board in the terminal loop `ask` already has (`tui/ask.rs:606`). It replaces
the list of pairs (`code/defaults.rs:336`) and the question that offers Luna alone
(`code/launch_plan.rs:1101`). Enter saves to `~/.fusor/settings.json` and uses the picks. `s` uses them
for this run only. Esc starts a launch that can already run and quits one that cannot. Open when the
lead or sidekick is unset, with the rules `with_defaults` has now (`code/launch_plan.rs:473`).

Also open it for an Anthropic key and a plan with neither Luna nor Terra, where the spec asks for an
answer. Part 13 only prints why Opus starts alone, and prints nothing when a flag or a settings file
names the lead and the plan has Terra. Say it in both cases here.

**Tests**
- `first_run_with_an_openai_key_offers_astra_and_terra_and_enter_saves_both`
- `first_run_on_a_plan_dims_what_the_plan_lacks`
- `a_failed_plan_list_enables_no_plan_row`
- `none_and_an_effort_chosen_on_first_run_are_saved`
- `an_untouched_scale_saves_no_effort`
- `s_uses_the_picks_and_saves_nothing`
- `esc_starts_a_working_launch_and_quits_one_that_needs_a_choice`
- `a_pair_can_be_saved_where_this_folder_cannot_delegate`
- `without_a_terminal_nothing_is_asked_or_saved`

**Depends on** 2, 9 and 13. **A person sees** the same screen before the first prompt.

### 13. Suggestions and saving · 600 lines

**Files** — `provider/pairing.rs`, `code/launch_plan.rs`, `code/defaults.rs`, `code/critic/chat.rs`
and their tests.

**What changes.** Add one function that suggests a lead and a sidekick from what can run. Use the
spec's access table and its rules for a plan with gaps. Keep `default_pairing` as it is, since `-p`
and settings named `default` rely on it (`code/headless.rs:291`). An unattended run without a pair
still stops. Remove the Luna check (`code/launch_plan.rs:158-161`), so a plan with Astra and no Luna
reaches the question.

Let the personal writer take `"none"` and `pairEffort` (`code/defaults.rs:41`). An omitted value
leaves the file as it was.

**Tests**
- `every_row_of_the_access_table_gets_its_suggestion`
- `a_plan_without_luna_suggests_opus_with_terra_or_opus_alone`
- `a_plan_with_only_luna_suggests_it_as_a_solo_lead`
- `an_empty_or_failed_plan_list_suggests_nothing`
- `a_gap_in_a_plan_is_never_filled_by_a_key`
- `print_with_an_openai_key_alone_still_needs_a_named_model`
- `the_writer_saves_none_and_pair_effort_and_leaves_omitted_keys`
- `a_failed_write_leaves_the_old_file`

**Depends on** nothing. **A person sees** Astra with Terra offered in today's question when OpenAI is
the only access.

### 14. The screen in setup · 500 lines

**Files** — `code/setup.rs`, `code/setup/screen.rs` (new), `code/carry.rs`, `tui/models/first.rs`,
`docs/setup.md`.

**What changes.** Replace the typed names and effort (`code/setup.rs:1071-1094`) with the board. Check
the plan's list before offering a plan row, as this path does now (`code/setup.rs:908-921`). Mark
suggestions from Claude Code and name their source. Enter saves only. `--non-interactive` keeps its
rules.

**Tests**
- `setup_offers_the_screen_and_enter_only_saves`
- `setup_keeps_a_saved_model_that_can_run`
- `setup_marks_a_claude_code_suggestion_and_names_its_source`
- `setup_reports_a_write_that_fails`
- `non_interactive_setup_moves_no_code_to_a_new_destination`

**Depends on** 12. **A person sees** the same screen in `fusor setup`.

## What can be built at the same time

Three tracks share no source file until part 5 joins them.

| Track | Parts | Crates |
|---|---|---|
| Screen | 1, then 2 | `fusor-tui` |
| Sidekick | 3, then 4. Part 7 beside them | `fusor-supervisor` |
| Launch | 10 and 13, beside each other | `fusor-code` and `fusor-provider`, with one function in `tui/resume.rs` |

Part 4 adds one test to `tui/panel/tests.rs`, which the screen track leaves alone. Parts 2 and 10
both edit `docs/setup.md`, in different sections. After part 5, build 6, 8, 9 and 11 one after
another. They share `tui/commands.rs`, `tui/models.rs` or `supervisor/sidekick.rs`. Part 12 needs the
scale, so it follows 9.

## Pull requests

Each leaves `main` working and says only what it does.

| | Parts | After it merges |
|---|---|---|
| A | 1 | A critic at a new destination asks first |
| B | 2 | `/model` shows three roles. Lead and Critic change, Sidekick is there to read |
| C | 3, 4 | No visible change. The supervisor can replace its sidekick |
| D | 5, 6 | `/model sidekick`, the live column and `/model A+B` |
| E | 7, 8 | Waiting and paused tasks restart on the new sidekick |
| F | 10 | A resume starts on the last lead |
| G | 13 | Better suggestions for OpenAI alone. None and effort can be saved |
| H | 9 | The effort scale and `/effort` |
| I | 11 | None in chat, and a resume with the last sidekick |
| J | 12 | The screen on first run |
| K | 14 | The screen in setup |

Merge A before B, and C before D. F and G can merge at any time. The goal is met after D and H.
The shortest way there is A, B, C, D, H. Setup is the last and least urgent.

`crates/fusor-policy` needs no change in any part.

## Decisions

Settled by the owner on 2026-12-22.

1. **No blended rate or usage tally.** The screen shows list rates. `/stats` and `/cost`
   already show use and cost per model.
2. **A lead change to another provider waits for the next turn.** The status line says when, and
   Esc stops a long turn. The spec's part 9 is dropped.
3. **Enter in chat changes this chat only.** `/model save` stays the one way to save defaults from
   a chat. On first run and in setup, Enter saves.
4. **Chat can change a lead, sidekick or critic that a flag or a `--settings` file set.** A flag
   sets the start. Only managed policy fixes a role, for the lead as well as the critic.
5. **With OpenAI access alone, suggest Astra with Terra.** Show the rates and require an answer.

Parts 2, 5, 9 and 11 follow decision 4. Part 12 follows decision 5.

## Checks before release

Tests use scripted providers. These need a live account and are for a person to run:

- change the sidekick between Anthropic and OpenAI with a task running, then again on a plan
- hit a real rate limit, change the sidekick and watch the task restart
- change effort in a long chat and compare cached reads before and after, on each provider

[picker]: ../specs/2026-12-19-model-picker.md
[settings]: ../specs/2026-12-19-settings.md
[critic]: 2026-12-19-critic.md
[arch]: ../specs/2026-11-12-fusion-architecture.md
[step3]: 2026-12-17-fusion-picker-step-3.md
[change]: 2026-12-17-fusion-picker-step-3.md#the-supervisors-sidekick
[3c]: 2026-12-17-fusion-picker-step-3.md#part-3c-the-supervisors-sidekick-can-be-replaced
[3e]: 2026-12-17-fusion-picker-step-3.md#part-3e-waiting-and-paused-tasks-restart
[decided]: 2026-12-17-fusion-picker-step-3.md#decisions-the-spec-leaves-open
