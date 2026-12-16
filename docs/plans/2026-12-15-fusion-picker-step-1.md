# Fusions, build step 1: the lead's model change in the session, then the picker

**Spec:** `docs/specs/2026-12-15-live-model-pairing.md`, "Build order", step 1. Read sections 1, 3, 5 and 7 before building.

**Base commit:** `8de82c3` on `main`. Every file and line reference below was checked against that commit.

**Step 1 is split in three.** As the spec lists it, step 1 is far over what one builder can finish and one reviewer can read: a new log record, new session behaviour in four places, a new screen with its own layout rules, a warning, new handling of the live area's rows, and 28 named tests. There are two seams: the session's edge, and the edge of the typed command.

- **Step 1a (this plan, in full; Tasks 1 to 6):** everything below the chat's command. The `model_switch` record, the size estimate, the switch request and when it takes effect, compaction on request, the trial request and its undo, and stats. The chat gains only the arms for the new live events, so the status line stays right. `/model NAME` is not edited. It builds and passes alone: a change is recorded, and a change the new model cannot hold is dropped or undone.
- **Step 1b (this plan, in full; Task 7):** the chat. `/model NAME` sends the new request, so the threshold follows the new model and a history that does not fit is compacted first. The status line shows a waiting change. It builds on 1a's merged commit.
- **Step 1c (outline at the end):** the picker, the warning, the names table, the rows of the live area and the status line's friendly names. It needs 1a and 1b merged.

Each of 1a and 1b is one pull request and can be handed to a builder alone. Each has its own file list, tasks, verification commands, sandbox limits and reviewer checklist below.

Seven of the spec's 28 step 1 tests are in 1a. None is in 1b. The other 21 are in 1c.

**Estimated size.** The first figure for the whole of this plan, about 1,150 changed lines, was low. The existing tests in `crates/fusor-agent/tests/compact.rs` run 18 to 90 lines, with a median of about 39, and the chat's command tests have a median of about 24.

| Pull request | Code | Tests and harness | Total |
| --- | --- | --- | --- |
| 1a (Tasks 1 to 6) | about 400 | about 900 | about 1,300 |
| 1b (Task 7) | about 150 | about 250 | about 400 |

1a is still about 100 lines over the 1,200-line guide for one pull request. Most of it is tests in one file, which read quickly.

**Between 1a and 1b.** With 1a alone, `/model NAME` to a model the history does not fit is dropped with a note, where today it is applied and compacted on the new model. 1b closes that (decision D15). Do not cut a release between the two.

## Spec corrections needed

These are places where the spec is wrong about the code, leaves a hole, or contradicts itself for step 1. This plan does not work round them silently: each says what this plan does, and what the owner must settle before 1c.

1. **The file list of step 1 is short.** Step 1 cannot be built in the files the spec lists. It also needs:
   - `crates/fusor-agent/src/live.rs`: the chat learns from live events that a change took effect, was dropped or was undone. There is no other channel from the session to the chat.
   - `crates/fusor-agent/src/rebuild.rs`: `billed_attempts` (lines 32 to 57) tracks the model a session's requests go to, as stats does, and a resume takes its spend from it.
   - `crates/fusor-code/src/launch.rs` and `crates/fusor-code/src/tui_cmd.rs`: the session holds only the finished `compact_at` (`session.rs:80`). The two settings it is computed from are read at launch (`launch.rs:551` to `556`) and reach nothing else. Recomputing the threshold at a change needs them passed on.
   - `crates/fusor-protocol/tests/serde.rs` and its fixture, and `CHANGELOG.md`.
2. **A change of OpenRouter upstream works today, mid-turn.** The spec says a change inside the lead's destination takes effect "as today", and that an OpenRouter upstream is part of the destination. But today `/model` checks only the provider (`commands.rs:184`), so `anthropic/...` to `openai/...` at OpenRouter is allowed and takes effect at the next request. A test holds the session to that: `a_model_switch_between_openrouter_upstreams_resolves_the_tier_again` (`crates/fusor-agent/tests/hooks.rs:935`). Step 1's rule, "a typed form that needs a later step answers not available in this build", would take a working form away until step 2. **Decided: step 1 keeps today's behaviour**, in 1a, 1b and 1c. The spec's destination rule, which makes such a change wait for the next turn, arrives with step 2.
3. **Stats reads the model in three places, not one.** The spec says stats reads a lead `model_switch` "as it reads a resume record". That reading happens in `Summary::from_log` (`stats.rs:207`), in `wasted` (`stats.rs:617`) and in `billed_attempts` (`rebuild.rs:40`). 1a changes all three.
4. **`prompt_tokens` in the record is not defined.** The spec does not say whether it is the provider's last figure or the size the check used. This plan records the size the check used (section 3's "size of the history").
5. **The limit's edge is not defined.** The spec says "over the new `compact_at`". The session compacts when the prompt is at or over it (`session.rs:851`). This plan treats a size at or over the limit as too large, so a change is never followed at once by a threshold compaction on the new, uncached model.
6. **The status line has no form for a change that waits inside a destination.** The spec gives only `(Sonnet 5.5 next turn)`, which is the cross-destination case of step 2. A same-destination change also waits, from the command until the next request. 1b shows `(NAME next request)`.
7. **Two of step 1's tests name things step 1 does not have** (both are 1c's):
   - `the_warning_fits_10_rows_and_80_columns` covers "the fusion form too", but fusions arrive in step 3.
   - `an_entry_that_cannot_be_chosen_drops_the_enter_and_s_hints` and `typing_s_or_a_digit_in_the_filter_chooses_nothing` name `s`, but step 1 says `s` is not offered until step 4.

## What is there today

- **The switch.** `ModelSwitch` (`session.rs:344` to `372`) is a handle with one slot: `set(model, cache_intent)` fills it, after checking the model has a price. The session empties the slot in `apply_switch` (`session.rs:708` to `714`), called once per pass of the loop in `drive`, right after `flush` (`session.rs:844` and `845`). It sets `cfg.model`, `price` and `cfg.cache_intent`, and nothing else. No record is written. `Session::set_model` (`session.rs:686` to `694`) fills the slot and applies it at once.
- **The threshold.** `cfg.compact_at` is set at launch by `compact_at(window, enabled, auto_window)` (`compact.rs:35` to `42`) and never changes. The threshold check follows the switch (`session.rs:846` to `859`) and compares `prompt_tokens`, the last ordinary turn's reported prompt (`session.rs:423`, set at `1067`).
- **Compaction.** `compact(reason, n)` (`session.rs:1281` to `1417`) summarises the first `n` messages on the session's current model. It returns `Accepted`, `Rejected` or `Interrupted` (`session.rs:2021`). On acceptance it sets `prompt_tokens` and `last_ok` to 0 (`session.rs:1413` and `1414`). `CompactionReason` has `Threshold` and `Overflow` (`event.rs:344` to `351`).
- **Overflow.** A lead's request refused as `ContextOverflow` compacts `last_ok` messages once and sends again (`session.rs:1035` to `1058`). It does not run when `last_ok` is 0, which is the case straight after a compaction.
- **The log.** `LogEvent` (`event.rs:251` to `341`) has no model change record. Its doc comment requires `#[serde(default)]` on any added field. `ModelTurn.model` is a bare id; `ProviderError.model` is a full reference.
- **Readers of the log.** `Replay::step` (`rebuild.rs:199`) and `resume::transcript_tail` skip records they do not handle, so a new variant does not break them.
- **The chat.** `/model NAME` (`commands.rs:164` to `205`) parses the name, refuses another provider, fills the slot, and at once sets the status line's model and window and `Controls.model`. `App::on_live` (`app.rs:585` to `710`) matches every `LiveEvent`, and every `CompactionReason` at lines 694 to 699, with no catch-all: a new variant of either fails the build until it has an arm there.
- **The system prompt and the tools** are set once in `Session::open` (`session.rs:570` to `573`) and never change.

## Decisions the spec leaves open

Each is decided here.

- **D1. The caller passes the new threshold with the request**, as it already passes the cache intent. Reason: the session does not hold the settings, and the chat already gets one such function from launch (`TierChoice`, `lib.rs:112`).
- **D2. The estimate lives in a new file, `crates/fusor-agent/src/size.rs`.** Reason: `session.rs` is 2,184 lines, and the function is pure.
- **D3. Bytes are JSON bytes.** A message counts as the length of its `serde_json` form. The system prompt and tools count as `prefix_bytes` (`crates/fusor-provider/src/prefix.rs:46`), the bytes already stored for every request. The total is divided by 3 and rounded up. Reason: both forms exist, and JSON framing errs high, which the spec wants.
- **D4. The size.** With `last_ok` at 0 (no ordinary reply yet, or straight after a compaction) the whole request is estimated. Otherwise it is `prompt_tokens` plus the estimate of `history[last_ok..]`. Reason: `last_ok` is how many messages the last reported prompt covered (`session.rs:1068`).
- **D5. The limit** is the request's threshold. When that is `None`, it is the new model's `context_window`. When that is `None` too, nothing is compared. A request made by `set` carries no threshold of its own: its size is compared with the session's `compact_at`, else with the new model's window. A size at or over the limit is too large (correction 5).
- **D6. A request for the model already in use does nothing**: no record, no event. Reason: the spec's "changes nothing else".
- **D7. A requested compaction that is interrupted leaves the change waiting.** One that is rejected drops the change. Reason: Esc stops the turn, not the choice; a rejected summary cannot be retried usefully.
- **D8. A second change before the first reply keeps the first undo target.** If a third model then refuses the request, the session goes back to the last model that answered. Reason: only that model is known to hold the history. A change that lands on the undo target's own model clears the target: the session is back on the model that answered, so there is nothing to undo.
- **D9. The undo resends without a threshold check.** It sets the loop's `resend` flag, as the overflow rule does. Reason: the old model was about to get this request before the change.
- **D10. `profile` in the record is the launch label** (`Controls.profile`), and `fusion` is always absent in step 1. Reason: the profile does not follow the pair until step 3.
- **D11. The role in the record is `AgentRole`** (`event.rs:210`), which already has `lead` and `sidekick` in snake case. Reason: no second enum with the same two values.
- **D12. Stats is tested with a record that names another provider**, written by hand. Reason: a real session cannot produce one until step 2, and inside one provider the change is invisible in the keys.
- **D13. `ModelSwitch::set` and `Session::set_model` stay**, for their existing callers and tests. They queue a request that keeps the session's threshold and asks for no compaction. Its limit is in D5. `set_model` no longer applies at once: the change takes effect at the first request, like any other.
- **D14. A rejected compaction with reason `Requested` does not turn off automatic compaction.** `compact` sets `compact_failed` on any rejection that is not transient (`session.rs:1379` to `1381`), which stops threshold compaction for the rest of the session. For reason `Requested` it does not set it. Reason: a poor summary for an optional "compact first" must not silently end automatic compaction.
- **D15. The typed `/model NAME` sends `compact_first: true`** (1b). Reason: `/compact` is not available in this build (`commands.rs:59`), so a dropped change would leave the person no way forward. The summary runs cached on the old model, which is cheaper than today's compaction on the new one.
- **D16. `ModelSwitchDropped` carries the model still in use**, as `kept`. Reason: in 1a `/model NAME` still sets the status line at once (`commands.rs:196` to `203`), so the chat must be told what to put back.

## Step 1a: files

**Base:** `8de82c3` on `main`, or a later `main` if the file and line references still hold.

| File | Change |
| --- | --- |
| `crates/fusor-protocol/src/event.rs` | Add `LogEvent::ModelSwitch` and `CompactionReason::Requested`. |
| `crates/fusor-protocol/tests/serde.rs`, `tests/fixtures/log_events.jsonl` | The record's golden line and round trips. |
| `crates/fusor-agent/src/size.rs` (new) | The estimate. |
| `crates/fusor-agent/src/session.rs` | `SwitchRequest`; `ModelSwitch` gains `request`, `cancel`, `waiting` and `size`; the change takes effect in a new step that replaces `apply_switch`; the trial and its undo; `compact` leaves `compact_failed` alone for reason `Requested`. |
| `crates/fusor-agent/src/live.rs` | Two new events. |
| `crates/fusor-agent/src/lib.rs` | Export `SwitchRequest`, `SwitchDrop` and `pub mod size`. |
| `crates/fusor-agent/src/rebuild.rs` | `billed_attempts` reads a lead `ModelSwitch`. |
| `crates/fusor-agent/tests/compact.rs`, `tests/rebuild.rs` | The session tests. |
| `crates/fusor-code/src/stats.rs` | `from_log` and `wasted` read a lead `ModelSwitch`. |
| `crates/fusor-tui/src/app.rs` | Arms for the new reason and the two new events, with their effects on the status line and on `Controls.model`. |
| `crates/fusor-tui/src/commands/tests.rs` | Two chat tests for those arms. |

1a touches no other file. In particular it does not touch `crates/fusor-tui/src/commands.rs`, `status.rs` or `lib.rs`, anything in `crates/fusor-code` but `stats.rs`, or `CHANGELOG.md`. Those are 1b's.

`crates/fusor-policy` is frozen. Do not touch it.

## Step 1a: tasks

Do them in order. After each, the workspace builds and the named tests pass. Write each task's tests first and see them fail.

### Task 1: the record and the new reason

**Files:** `crates/fusor-protocol/src/event.rs`, `crates/fusor-protocol/tests/serde.rs`, `crates/fusor-protocol/tests/fixtures/log_events.jsonl`, `crates/fusor-tui/src/app.rs`.

**Change.**

- Add to `LogEvent`, after `HistoryReplaced` (`event.rs:337`):

  ```rust
  /// The lead's or the sidekicks' model changed. Written to the lead's log when the change
  /// takes effect, before the first request that uses it.
  ModelSwitch {
      role: AgentRole,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      from: Option<ModelRef>,
      to: ModelRef,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      fusion: Option<String>,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      profile: Option<String>,
      prompt_tokens: u64,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      estimate_usd: Option<Decimal>,
      #[serde(default)]
      confirmed: bool,
  },
  ```

  The wire name is `model_switch`, from the enum's `rename_all`. `from` is absent only for step 3's starting record.
- Add `Requested` to `CompactionReason`, documented as "a person asked for it before a model change". Its wire name is `requested`.
- In `App::on_live` (`app.rs:694`), add the arm `CompactionReason::Requested => "Compacting the conversation before the model change…"`. Without it the workspace does not build.

**Tests,** in `crates/fusor-protocol/tests/serde.rs`:

- Extend `log_events_match_golden_lines` (line 416): append one `model_switch` line to the fixture, as line 13, and the matching value to `expected`. Use every field. The test already asserts that the line parses to the value and serialises back to the same bytes.
- `a_model_switch_record_reads_without_its_optional_fields`: `{"type":"model_switch","role":"sidekick","to":{...},"prompt_tokens":0}` parses, with `from`, `fusion`, `profile` and `estimate_usd` as `None` and `confirmed` false, and serialises without those four keys.
- `a_requested_compaction_serializes_as_requested`: `CompactionReason::Requested` is `"requested"` both ways.

**Verify:** `cargo test -p fusor-protocol --test serde`, then `cargo build --workspace --tests`.

### Task 2: the size

**Files:** `crates/fusor-agent/src/size.rs` (new), `crates/fusor-agent/src/lib.rs`, `crates/fusor-agent/src/session.rs`, `crates/fusor-agent/tests/compact.rs`.

**Change.**

- `size.rs`, declared `pub mod size` in `lib.rs`:
  - `pub fn tokens(bytes: usize) -> u64`: bytes divided by 3, rounded up.
  - `pub fn message_bytes(messages: &[Message]) -> usize`: the sum of each message's `serde_json::to_vec` length.
  - `pub fn prefix_len(system: &[SystemBlock], tools: &[ToolSpec]) -> usize`: the length of `fusor_provider::prefix::prefix_bytes` for a request holding them and no messages.
- `ModelSwitch` (`session.rs:350`) gains `size: Arc<AtomicU64>` and `pub fn size(&self) -> u64`. Build it with the other two fields in `open` (`session.rs:579`).
- `Session` gains `prefix_len: usize`, computed once in `open` from `system` and `specs`.
- `Session` gains `fn history_size(&self) -> u64` (decision D4) and `fn publish_size(&self)`, which stores it in the handle. Call `publish_size` at the end of `open`, at the end of `push_history` (after the push at `session.rs:1861`), after the reply joins the history (`session.rs:1071`), and after an accepted compaction (`session.rs:1414`).

**Tests.** Unit tests in `size.rs`:

- `tokens_are_bytes_over_three_rounded_up`: 0 is 0, 1 is 1, 3 is 1, 4 is 2.

In `crates/fusor-agent/tests/compact.rs`, which has the harness (`env` line 46, `prices` 62, `cfg` 85, `Opts` 123, `session` 159, `read` 262, `end` 270, `summary` 275):

- `text_added_since_the_last_request_counts_toward_the_size` (spec): the script is `read("r1", "f.txt", 10_000)` then a final text turn whose usage reports 20,000 prompt tokens. After the run, `s.model_switch().size()` equals 20,000 plus `size::tokens(size::message_bytes(&[the final reply]))`, and is over 20,000. Take the reply from the last `ModelTurn` in the log.
- `after_a_compaction_the_whole_request_is_estimated` (spec): the threshold is `AT`; the script is `read("r1", "f.txt", 2 * AT)`, an accepted summary, then a final turn. Use `HeldProvider`, as `interrupted_compaction_tells_the_ui_it_ended` does (line 834), so the third request waits. When `LiveEvent::CompactionDone { accepted: true }` arrives, read the size, then release. It equals `size::tokens(prefix + messages)` of the third request, computed in the test from `held.requests()[2]` with `prefix_bytes` and `size::message_bytes`. It is not 0, and it is not the summary turn's reported prompt.

**Verify:** `cargo test -p fusor-agent --lib size`, `cargo test -p fusor-agent --test compact`.

### Task 3: the request, when it takes effect, and its record

**Files:** `crates/fusor-agent/src/session.rs`, `crates/fusor-agent/src/live.rs`, `crates/fusor-agent/src/lib.rs`, `crates/fusor-tui/src/app.rs`, `crates/fusor-agent/tests/compact.rs`, `crates/fusor-tui/src/commands/tests.rs`.

**Change.**

- New public type in `session.rs`, exported from `lib.rs`:

  ```rust
  /// A change of the session's model, asked for by a person.
  pub struct SwitchRequest {
      pub model: ModelRef,
      pub cache_intent: CacheIntent,
      /// The new model's compaction threshold, as launch computes one.
      pub compact_at: Option<u64>,
      /// Compact on the old model first when the history is too large for the new one.
      pub compact_first: bool,
      /// Written to the record as given.
      pub fusion: Option<String>,
      pub profile: Option<String>,
      pub estimate_usd: Option<Decimal>,
      pub confirmed: bool,
  }
  ```

  with `SwitchRequest::new(model, cache_intent, compact_at)`, which leaves the rest false or `None`.
- `ModelSwitch`:
  - `request(&self, r: SwitchRequest) -> Result<(), PriceError>`: refuses a model with no price and changes nothing; otherwise replaces whatever waits.
  - `cancel(&self) -> bool`: empties the slot; true when something waited. A change already taken from the slot, whose summary is running (Task 4), is marked cancelled and also counts as waiting.
  - `waiting(&self) -> Option<ModelRef>`.
  - `set` keeps its signature (decision D13). How "keep the threshold" is held in the slot is private; it is not a public field.
- `Session::set_model` only queues (decision D13). Update its doc comment.
- Two events in `LiveEvent` (`live.rs:13`):
  - `ModelSwitched { from: ModelRef, to: ModelRef, undone: bool }`. `undone` is for Task 5.
  - `ModelSwitchDropped { to: ModelRef, kept: ModelRef, size: u64, limit: u64, why: SwitchDrop }`, with `pub enum SwitchDrop { TooLarge, StillTooLarge, CompactionFailed }`. `kept` is the model still in use (decision D16). Task 4 uses the last two reasons.
- Replace `apply_switch` with an async step, called where `apply_switch` is called today (`session.rs:845`), still after `flush` and before the threshold check. In order:
  1. Take the slot. Nothing there: go on.
  2. The model is the one in use: go on (decision D6).
  3. Compute the size (`history_size`) and the limit (decision D5). For a request made by `set` the limit is `cfg.compact_at`, else the new model's window.
  4. Size at or over the limit: send `ModelSwitchDropped` with `TooLarge` and `kept` the model in use, and go on, on the old model. Task 4 adds the other path.
  5. Otherwise apply: set `cfg.model`, `price`, `cfg.cache_intent` and `cfg.compact_at`. A request made by `set` leaves `cfg.compact_at` alone.
  6. Log `ModelSwitch { role: Lead, from: Some(old), to, fusion, profile, prompt_tokens: size, estimate_usd, confirmed }`.
  7. Send `ModelSwitched { from, to, undone: false }`.
- In `App::on_live`, add arms for both events. Without them the workspace does not build. They have their final wording and effects here, so that 1a alone leaves the status line right. `/model NAME` still sets the status line and `ctl.model` at once in 1a (`commands.rs:196` to `203`), so the arms correct them when a change is dropped or undone.
  - `ModelSwitched { to, undone: false, .. }`: set `ctl.model`, `status.model` and `status.window` to `to`. The window comes from `ctl.switch.prices()`, as `commands.rs:196` to `200` reads it today. Aside note `model: now TO`.
  - `ModelSwitched { from, to, undone: true }`: the same three fields, set to `to`. Aside note `model: back to TO. FROM refused the conversation as too long for its window.`
  - `ModelSwitchDropped { to, kept, size, limit, why }`: when `ctl.model` names `to`, set the same three fields to `kept`. When it names another model, a newer change was typed since: leave them. Aside note by `why`:
    - `TooLarge`: `model: not changed to TO. The conversation is about SIZE tokens and its limit is LIMIT.`
    - `StillTooLarge`: the same, ending `even after compacting.`
    - `CompactionFailed`: `model: not changed to TO. The conversation could not be compacted first.`

  Task 7 adds only the clearing of the waiting change to these arms.

**Tests,** in `crates/fusor-agent/tests/compact.rs`. Add a second model to `prices()` with a `context_window` different from the first's, and a small inbox whose `at_safe_point` runs a closure, so a test can ask for a change between two requests. Two cautions about sizes. Before the first reply the size is the estimate of the whole request, system prompt and tools included, which is several thousand tokens: a test with a small limit must ask for its change after the first turn, where the size is the reported prompt plus the reply. And keep reported prompts a clear factor away from the limits, so the estimate cannot tip a test.

- `a_switch_writes_one_model_switch_record_when_it_takes_effect` (spec): ask for a change at the safe point after the first turn. Assert:
  - the log holds no `ModelSwitch` before the second request is built, and exactly one after;
  - it comes after the first `ModelTurn` and before the second;
  - its `from`, `to`, `profile`, `confirmed` and `estimate_usd` are the request's, and `role` is lead;
  - its `prompt_tokens` is computed in the test from the provider's requests: the first turn's reported prompt, plus `size::tokens(size::message_bytes(m))`, where `m` is the second request's messages after the first request's count. That count is `last_ok` (`session.rs:1068`). Do not read the handle for this: inside the safe-point closure it is from before `flush` and so smaller, and after the run it is larger;
  - the second request names the new model;
  - `rebuild_requests` still equals the provider's requests.
- `a_switch_recomputes_compact_at` (spec): the session starts with `Some(AT)`. After a first turn that reports a prompt well under `AT`, a change carries `Some(100 * AT)`. The next turn reports `2 * AT` and nothing compacts. In a second session the change goes the other way, from `None` to `Some(AT)`, again after a small first turn: the next turn reports `2 * AT` and the request after it is the summary's.
- `a_waiting_switch_can_be_replaced_or_cancelled`: two requests before the first turn, with no threshold, give one record, for the second. A request then `cancel()` gives none, and `waiting()` is `None`.
- `a_switch_to_the_model_in_use_writes_no_record`.
- `a_switch_too_large_for_the_new_model_is_dropped`: the last prompt is over the request's threshold and `compact_first` is false. No record, the next request names the old model, and the live channel carries `ModelSwitchDropped` with `TooLarge`, the size and the limit.
- `with_no_threshold_the_size_is_compared_with_the_window`: `compact_at: None` and a new model whose window is under the size: dropped. With a new model that has no window: applied.

In `crates/fusor-tui/src/commands/tests.rs`, driven as the tests there are (`chat`, `send`, `idle`, `launch_with_other` at line 55). In 1a the command still uses `set`, and the chat's session has no threshold, so the limit is the second model's window. Give that model a `context_window` in the launch's price table, and build the first scripted turn by hand so that it reports a prompt several times that window: the helpers `turn` and `end` (`tests.rs:193` and `211`) always report 100.

- `the_status_line_goes_back_when_a_change_is_dropped`: after a first turn, `/model` with the second name, then a message. The transcript holds `not changed to`, the status line shows the first model, `/status` shows it on the `model:` line, and the next request names it.
- `the_status_line_goes_back_when_a_change_is_undone` is written in Task 5, where the undo arrives, not here; Task 3's run does not include it. What it asserts: the second model has no window. The script after the change is an overflow error, then a reply. The transcript holds `back to`, the status line shows the first model, and the requests name the second model, then the first.

These existing tests must pass unchanged:

- `a_model_switch_between_openrouter_upstreams_resolves_the_tier_again` (`crates/fusor-agent/tests/hooks.rs:935`);
- `switched_model_is_used_from_the_next_request` and `switch_to_an_unpriced_model_is_refused` (`crates/fusor-agent/tests/lead_loop.rs:2001` and `:2049`). They use `set` and `set_model`. Their price table has no window and their session no threshold, so nothing is compared;
- the `set_model` test in `crates/fusor-code/src/launch.rs` (line 1232);
- the chat's `model_switch_applies_to_the_next_request`, `model_switch_takes_the_new_models_cache_tier`, `status_keeps_the_launch_profile_after_a_model_switch` and `unpriced_model_is_refused` (`crates/fusor-tui/src/commands/tests.rs`). The first now also sees the note `model: now NAME`. If one fails on that note, stop and report it; do not edit the test in 1a.

The builder's sandbox may not be able to run the first three groups; see "Step 1a: verifying".

**Verify:** `cargo test -p fusor-agent --test compact`, `cargo test -p fusor-tui --lib commands::`, `cargo build --workspace --tests`.

### Task 4: compaction on request

**Files:** `crates/fusor-agent/src/session.rs`, `crates/fusor-agent/tests/compact.rs`.

**Change.** In step 4 of Task 3, when `compact_first` is true:

1. Run `self.compact(CompactionReason::Requested, self.history.len())`. The old model is still in `cfg`, so the summary runs there, with its cache.
2. `Interrupted`: put the request back in the slot, unless a newer one is there, and return to the top of the loop, as the threshold path does (`session.rs:855` to `858`) (decision D7).
3. `Rejected`: send `ModelSwitchDropped` with `CompactionFailed` and go on, on the old model.
4. `Accepted`, and the change was cancelled while the summary ran (`cancel()` marked it): do not apply it. No record is written, no drop event is sent, and the session goes on with the old model; the compaction stands.
5. `Accepted` otherwise: take the size again. At or over the limit: send `ModelSwitchDropped` with `StillTooLarge`. Otherwise apply, as steps 5 to 7 of Task 3.

`compact` already refuses when the meter is exhausted. Leave that as it is. It also marks a rejected summary in `compact_failed` (`session.rs:1379` to `1381`), which turns threshold compaction off for the rest of the session. Change that one condition: do not set `compact_failed` when the reason is `Requested` (decision D14). `Threshold` and `Overflow` keep today's behaviour.

**Tests:**

- `compact_first_runs_on_the_old_model_before_the_switch` (spec): the size is over the new limit and `compact_first` is true. The provider's requests are, in order: the summary, naming the old model and ending with the compaction instruction; then the next request, naming the new model and starting from the summary. The log has `CompactionStarted { reason: Requested }`, then `HistoryReplaced`, then `ModelSwitch`, in that order, and no `Threshold` compaction.
- `a_history_still_over_the_window_drops_the_change` (spec): as above, with a limit so small that the replaced history is still over it. No `ModelSwitch` record, the next request names the old model, and the event is `StillTooLarge`.
- `a_rejected_requested_compaction_drops_the_change`: the summary reply is a tool call. The history is whole, the model is the old one, and the event is `CompactionFailed`. Automatic compaction is still on: the session has a threshold, a later turn reports a prompt over it, and the request after that turn is a summary's, with `CompactionStarted { reason: Threshold }` in the log. Keep the size at the change under the session's threshold and over the request's, so the threshold compaction does not run in the same pass as the drop.
- `a_change_cancelled_while_its_summary_is_held_is_not_applied`: hold the summary, call `cancel()` (it returns true), release it. The log has `HistoryReplaced` and no `ModelSwitch`, the next request names the old model, and `waiting()` is `None`.
- `an_interrupted_requested_compaction_leaves_the_change_waiting`: cancel the turn while the summary is held. `waiting()` still names the new model.

**Verify:** `cargo test -p fusor-agent --test compact`.

### Task 5: the trial request

**Files:** `crates/fusor-agent/src/session.rs`, `crates/fusor-agent/tests/compact.rs`.

**Change.**

- `Session` gains `trial: Option<Undo>`, where `Undo` holds the old `ModelRef`, `ModelPrice`, `CacheIntent`, `compact_at` and the record's `profile`.
- When a change is applied (Task 3, step 5), by decision D8:
  - `trial` is `None`: set it to the old values;
  - `trial` is set and names the model the change lands on: clear it;
  - `trial` is set and names another model: leave it.
- When an ordinary turn succeeds, clear it, beside `self.overflowed = false` (`session.rs:1069`).
- In the match on the request's result (`session.rs:1008`), add an arm before the overflow arm (`session.rs:1035`): an error of class `ContextOverflow` while `trial` is set. It:
  1. takes `trial` and restores the four values;
  2. logs a second `ModelSwitch`, with `from` the refused model, `to` the restored one, the same `profile`, `prompt_tokens` the current size, no `fusion`, no `estimate_usd`, and `confirmed` false;
  3. sends `ModelSwitched { from, to, undone: true }`;
  4. sets `resend = true` and continues (decision D9).

  It does not set `overflowed` and does not compact. The failed attempt was already logged and charged at the new model's price by `on_attempt` (`session.rs:901` to `926`), before this arm runs.

**Tests:**

- `the_status_line_goes_back_when_a_change_is_undone` (in `crates/fusor-tui/src/commands/tests.rs`): as Task 3 describes it. It is written and passes here.
- `a_first_request_refused_for_size_goes_back_to_the_old_model` (spec): the script after the change is an overflow error, then a reply. Assert:
  - the provider's requests name the new model, then the old model, and the two carry the same messages;
  - no compaction started;
  - the log holds two `ModelSwitch` records, there and back, with the `ProviderError` (model: the new one) between them;
  - the live channel carries `ModelSwitched` with `undone: true`;
  - the run completes.
- `after_the_new_models_first_reply_an_overflow_compacts_as_today`: change, one reply, then an overflow. The overflow compaction runs with reason `Overflow`, on the new model, and there is one `ModelSwitch` record.
- `a_second_change_before_any_reply_goes_back_to_the_last_model_that_answered`: B must be applied before C is asked for. Two requests that replace each other in the slot are one applied change and do not test this. So: change A to B, hold B's first request with `HeldProvider` and cancel the turn while it is held. Then ask for C and run again; C refuses for size. The next request names A. The log holds three `ModelSwitch` records: A to B, B to C, C to A.
- `a_change_back_to_the_last_model_that_answered_clears_the_trial`: A to B is applied and B's first request is interrupted while held, as above. Then change back to A, and A's next request is refused for size. The session does not write a record from A to A and does not say "back to": the log holds two `ModelSwitch` records, no `ModelSwitched` has `undone: true`, and the overflow is handled as today, with a compaction of reason `Overflow`.

**Verify:** `cargo test -p fusor-agent --test compact`.

### Task 6: stats and spend read the record

**Files:** `crates/fusor-agent/src/rebuild.rs`, `crates/fusor-agent/tests/rebuild.rs`, `crates/fusor-code/src/stats.rs`.

**Change.** Beside each `SessionResumed` arm that sets `requested`, add an arm for `LogEvent::ModelSwitch { role: AgentRole::Lead, to, .. }` that sets it to `to`:

- `rebuild.rs:40`, in `billed_attempts`;
- `stats.rs:207`, in `Summary::from_log`;
- `stats.rs:617`, in `wasted`.

A record with `role: Sidekick` changes nothing in any of the three.

**Tests.**

- In `crates/fusor-agent/tests/rebuild.rs`: `a_failure_with_no_model_after_a_lead_switch_is_priced_at_the_switched_model`. Build the records by hand: a start on one model, a lead `ModelSwitch` to a second with a different price, then a `ProviderError` with usage and `model: None`. `billed_costs` gives the second model's price. With the record's role set to sidekick it gives the first model's.
- In the `tests` module of `crates/fusor-code/src/stats.rs` (line 954), which can call the private `Summary::from_log`: `a_turn_after_a_lead_model_switch_is_keyed_at_its_provider` (decision D12). A start on `anthropic:claude-opus-5-5`, a lead `ModelSwitch` to `openai:gpt-6-luna`, then a `ModelTurn` with model `gpt-6-luna`. `summary.models` has the key `openai:gpt-6-luna` and no `anthropic:gpt-6-luna`. With a sidekick record instead, the key is `anthropic:gpt-6-luna`. Step 2 adds the end-to-end test the spec names.

**Verify:** `cargo test -p fusor-agent --test rebuild`, `cargo test -p fusor-code --bin fusor stats::tests::a_turn_after`.

## Step 1a: verifying

Run from the repository root, in this order, after Task 6:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --workspace --tests
cargo test -p fusor-protocol
cargo test -p fusor-agent --lib
cargo test -p fusor-agent --test compact --test rebuild --test resume
cargo test -p fusor-tui --lib commands::
cargo test -p fusor-tui --lib tests::compaction_shows_a_line_when_it_starts_and_ends
cargo test -p fusor-code --bin fusor stats::tests::a_turn_after
```

The first two are what the pre-commit hook runs (`.githooks/pre-commit`). The third is CI's second lint job. The ninth covers the new arm for `CompactionReason::Requested` in `app.rs`; that test uses a fake `.git` directory and no child process.

If the sandbox allows, also run the chat's tests less the four modules that build git repositories, and say in the hand-back whether it ran:

```sh
cargo test -p fusor-tui --lib -- --skip panel:: --skip landings:: --skip quit:: --skip resume::
```

**The builder's sandbox cannot run tests that start child processes.** The builder does not run these and says so in the hand-back; the integrator runs them:

- `cargo test -p fusor-agent --test hooks --test lead_loop`: they run shell commands and hooks. `hooks` holds the OpenRouter switch test, and `lead_loop` the two `set` tests, that Task 3 must not break.
- `cargo test -p fusor-supervisor`: it builds sidekick sessions on the changed `Session` (`supervisor.rs:1981`).
- `cargo test -p fusor-tui --lib` as a whole: the panel, landing, quit and resume tests build git repositories.
- `cargo test -p fusor-tui --features test-rig --test terminal`: it drives the built program in a terminal.
- `cargo test -p fusor-code` as a whole (the modules are in the `fusor` binary, so a single unit test is run with `--bin fusor`): its integration tests start the built program, and the test fixtures in `launch.rs` and `headless.rs` run git. This includes the existing `set_model` test at `launch.rs:1232`.

The builder cannot commit. The integrator commits through the hooks.

## Out of scope for step 1a

Do not start any of these.

- Any edit to `/model`, `/status`, `Controls`, `Status`, the launch or `CHANGELOG.md`. They are 1b. In 1a `/model NAME` keeps calling `set`.
- The picker, the warning, the names table and friendly names, and any change to the live area's rows. They are 1c.
- The cost estimate and the 20,000-token rule. `estimate_usd` and `confirmed` are carried and recorded, and nothing in 1a or 1b sets them.
- `/model sidekick`, `/model A+B`, `/model save`, `--fusion`. `COMMANDS` (`commands.rs:43`) stays as it is.
- A change to another provider, or any change to what a request carries. That is step 2.
- Restoring the last lead on `--continue` or `--resume`. That is step 4. Until then a resumed session goes back to its first model, as today, and its resume record keeps stats right.
- Effort following the pair, the profile lookup, the sidekick, the usage tally. That is step 3.
- A note for `ModelSwitch` in a resumed session's transcript (`resume::transcript_tail`).
- Settings, and anything in `crates/fusor-policy`.

## Step 1a: how the reviewer checks it

1. `git diff --stat` against the base touches only the files in 1a's table, and nothing under `crates/fusor-policy`.
2. The fixture gained one line, and no existing line of it changed.
3. In `session.rs`, the new step runs after `flush` and before the threshold check, and a requested compaction runs before `cfg.model` is assigned.
4. The trial arm comes before the overflow arm and never compacts. The trial is cleared by the first successful ordinary turn, and by a change that lands on its own model.
5. Every `ModelSwitch` write is paired with a change of `cfg.model`, and every change of `cfg.model` after `open` with a write.
6. The seven spec tests exist by name: `text_added_since_the_last_request_counts_toward_the_size`, `after_a_compaction_the_whole_request_is_estimated`, `a_switch_recomputes_compact_at`, `compact_first_runs_on_the_old_model_before_the_switch`, `a_history_still_over_the_window_drops_the_change`, `a_first_request_refused_for_size_goes_back_to_the_old_model`, `a_switch_writes_one_model_switch_record_when_it_takes_effect`.
7. Reproduce one claim: remove the undo arm and see `a_first_request_refused_for_size_goes_back_to_the_old_model` fail.
8. The three places that track the requested model all read the record, and all three ignore a sidekick record.
9. The existing tests named as "pass unchanged" were not edited.
10. `compact` sets `compact_failed` for a rejected `Threshold` or `Overflow` compaction and not for a rejected `Requested` one, and `a_rejected_requested_compaction_drops_the_change` asserts the later threshold compaction.
11. `a_second_change_before_any_reply_goes_back_to_the_last_model_that_answered` interrupts B's held request before asking for C, and asserts three records.
12. A dropped or undone change leaves the status line and `/status` on the model in use: the two chat tests of Task 3 assert it.

## Step 1b: files

**Base:** 1a's merge commit on `main`. 1b builds on it and cannot be built before it: it uses `SwitchRequest`, `ModelSwitch::request`, `cancel` and `waiting`, and the arms 1a added to `App::on_live`. The line references below are to `8de82c3`; 1a moves the ones in `app.rs` and `commands/tests.rs` by a few lines, and does not touch the other files.

| File | Change |
| --- | --- |
| `crates/fusor-code/src/launch.rs`, `src/tui_cmd.rs` | Pass a function from a model to its threshold. |
| `crates/fusor-tui/src/lib.rs` | `TuiLaunch.compact_at`; fill the new `Controls` fields. |
| `crates/fusor-tui/src/commands.rs` | `/model NAME` sends a `SwitchRequest`; `/model` and `/status` show a waiting change. |
| `crates/fusor-tui/src/app.rs` | The two event arms clear the waiting change. |
| `crates/fusor-tui/src/status.rs` | The waiting model on the status line. |
| `crates/fusor-tui/src/tests.rs`, `src/panel/tests.rs`, `src/commands/tests.rs` | The new launch field; the chat tests. |
| `CHANGELOG.md` | One entry under `[Unreleased]`. |

1b touches nothing under `crates/fusor-agent` or `crates/fusor-protocol`. If it seems to need a change there, stop and report it.

`crates/fusor-policy` is frozen. Do not touch it.

## Step 1b: tasks

One task. Write its tests first and see them fail.

### Task 7: the chat

**Files:** `crates/fusor-code/src/launch.rs`, `crates/fusor-code/src/tui_cmd.rs`, `crates/fusor-tui/src/lib.rs`, `crates/fusor-tui/src/commands.rs`, `crates/fusor-tui/src/app.rs`, `crates/fusor-tui/src/status.rs`, `crates/fusor-tui/src/tests.rs`, `crates/fusor-tui/src/panel/tests.rs`, `crates/fusor-tui/src/commands/tests.rs`, `CHANGELOG.md`.

**Change.**

- **The threshold function.** In `fusor-tui/src/lib.rs`, beside `TierChoice` (line 112): `pub type CompactAt = Arc<dyn Fn(&ModelRef) -> Option<u64> + Send + Sync>;` and a field `TuiLaunch.compact_at`. In `launch.rs`, add `Launch.compact_at` beside `cache_intent` (line 165) and build it beside that closure (lines 824 to 827): it looks the model's `context_window` up in the price table and calls `compact_at` with the same two settings as lines 552 to 556. Three traps, all in `prepare_resuming` (lines 215 to 831), and all compile errors, not silent faults:
  - the function `compact_at` is shadowed there by the local `let compact_at` of line 552, an `Option<u64>`. Call the function by path, as `fusor_agent::compact_at`;
  - `prices` is moved into the `Launch` literal at line 811, before the closure's field. Clone it before the literal and give the closure the clone;
  - do not write the field in shorthand, as `compact_at,`. That would pick up the local.

  `tui_cmd.rs` passes it on (line 253). The three `TuiLaunch` literals gain the field: `tui_cmd.rs:237`, `fusor-tui/src/tests.rs:137` and `fusor-tui/src/panel/tests.rs:631`. The two test ones use `Arc::new(|_| None)`.
- **`Controls`** (`commands.rs:23`): `model` becomes "the lead's model in use". Add `waiting: Option<ModelRef>` and `compact_at: CompactAt`. Fill them in `Chat::start` (`lib.rs:668`).
- **`Status`** (`status.rs:12`): add `next: Option<String>`. `facts` shows `MODEL (NEXT next request)` in place of the model while it is set. Update the `Default` impl and the two literals (`lib.rs:563`, `commands/tests.rs:70`).
- **`/model NAME`** (`commands.rs:164`). The parse and the provider check stay (correction 2). Then:
  - the name is the model in use and nothing waits: the note `model: already NAME`;
  - the name is the model in use and a change waits: `switch.cancel()`, clear `waiting` and `status.next`, and the note `model: staying on NAME; the change to OTHER is cancelled`;
  - otherwise: `switch.request(...)` with `SwitchRequest::new(next, (ctl.cache_intent)(&next), (ctl.compact_at)(&next))`, `compact_first: true` (decision D15) and `profile: Some(ctl.profile.clone())`. On success set `waiting` and `status.next`, and write `model: NAME from the next request. It has nothing cached here, so its first request re-reads the whole conversation.` A refusal is the notice `not switched: ...`, as today.

  The command no longer touches `status.model`, `status.window` or `ctl.model`.
- **`/model`** with no argument adds ` · NAME waits for the next request` when a change waits. **`/status`** (`commands.rs:304`) adds a line `next: NAME, from the next request` after the model line when one waits.
- **`App::on_live`.** 1a gave the two arms their notes and their effects on `ctl.model`, `status.model` and `status.window`. Keep those. Add to both arms: clear `waiting` and `status.next` when they name the event's `to`.
- **`CHANGELOG.md`**, under `[Unreleased]`, one entry in the file's style: a `/model` change is now recorded in the session log; the compaction threshold follows the new model; a change to a model the conversation does not fit now compacts the conversation first, on the model in use; a change the new model still cannot hold is not made, or is undone if the model refuses its first request.

**Tests,** in `crates/fusor-tui/src/commands/tests.rs`, driven as the tests there are (`chat`, `send`, `idle`, `launch_with_other` at line 55):

- Update `model_switch_applies_to_the_next_request` (line 113): after the command the screen says `from the next request` and the live region shows the waiting model; after the next message the requests name the two models in order and the status line shows the new model with no `next request`.
- Update `status_keeps_the_launch_profile_after_a_model_switch` (line 539): with no request sent, `/status` shows the launch model on the `model:` line, the new one on the `next:` line, and the same profile.
- `model_switch_takes_the_new_models_cache_tier` (line 138) and `unpriced_model_is_refused` (line 171) pass unchanged.
- `the_model_command_passes_the_new_models_threshold`: the launch's `compact_at` returns `Some(5_000)` for the second model only. The helpers `turn` and `end` (`tests.rs:193` and `211`) always report 100 prompt tokens, so build by hand one scripted turn that reports 6,000. After the change takes effect and that turn is answered, the next message is preceded by a compaction, seen as `compaction_shows_a_line_when_it_starts_and_ends` sees one (`tests.rs:517`).
- `the_status_line_shows_a_waiting_change_until_its_request`: the status line holds `(claude-sonnet-5-5 next request)` after the command and not after the next reply.
- `choosing_the_model_in_use_cancels_a_waiting_change`: change, then `/model` with the first name. The next request names the first model and the log holds no `ModelSwitch`.
- `the_model_command_compacts_first_when_the_conversation_does_not_fit` (decision D15): the launch's `compact_at` returns `Some(5_000)` for the second model only, and a first turn built by hand reports 6,000. After `/model` with the second name and a message, the provider's requests are, in order: the first turn's, naming the first model; the summary's, naming the first model; then one naming the second model. The transcript holds `model: now`, and the status line shows the second model with no `next request`.
- Update 1a's `the_status_line_goes_back_when_a_change_is_dropped`: the command now compacts first. Make the launch's `compact_at` return `Some(50)` for the second model, so the summarised conversation is still over it, and script an accepted summary. The transcript holds `not changed to` and `even after compacting`, the status line shows the first model with no `next request`, and the next request names the first model.
- `the_status_line_goes_back_when_a_change_is_undone` passes unchanged.

In the `tests` module of `crates/fusor-code/src/launch.rs` (line 980), built as the test that ends at line 1891 builds its launch: `the_launch_gives_each_model_its_own_threshold`: `(launch.compact_at)(&launch.cfg.model)` equals `launch.cfg.compact_at`. Use a model with a known window, so both sides are `Some`. That module's fixture runs git, so the builder writes this test and the integrator runs it.

**Verify:** `cargo test -p fusor-tui --lib commands::`, `cargo build --workspace --tests`.

## Step 1b: verifying

Run from the repository root, in this order, after Task 7:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --workspace --tests
cargo test -p fusor-tui --lib commands::
cargo test -p fusor-tui --lib tests::compaction_shows_a_line_when_it_starts_and_ends
```

The first two are what the pre-commit hook runs (`.githooks/pre-commit`). The third is CI's second lint job. The last covers `app.rs` and `status.rs` outside the command tests; it uses a fake `.git` directory and no child process.

If the sandbox allows, also run the chat's tests less the four modules that build git repositories, and say in the hand-back whether it ran:

```sh
cargo test -p fusor-tui --lib -- --skip panel:: --skip landings:: --skip quit:: --skip resume::
```

**The builder's sandbox cannot run tests that start child processes.** The builder does not run these and says so in the hand-back; the integrator runs them:

- `cargo test -p fusor-tui --lib` as a whole: the panel, landing, quit and resume tests build git repositories. `panel/tests.rs` holds one of the three `TuiLaunch` literals.
- `cargo test -p fusor-tui --features test-rig --test terminal`: it drives the built program in a terminal.
- `cargo test -p fusor-code` as a whole (the modules are in the `fusor` binary, so a single unit test is run with `--bin fusor`): its integration tests start the built program, and the test fixtures in `launch.rs` and `headless.rs` run git. This includes Task 7's `the_launch_gives_each_model_its_own_threshold`.

The builder cannot commit. The integrator commits through the hooks.

## Out of scope for step 1b

Do not start any of these.

- Any change under `crates/fusor-agent` or `crates/fusor-protocol`. The session's side is 1a's and is merged.
- The picker, the warning, the names table and friendly names, and any change to the live area's rows. They are 1c. The status line shows the model's id, as today.
- The cost estimate and the 20,000-token rule. 1b always sends no `estimate_usd` and `confirmed` false.
- `/model sidekick`, `/model A+B`, `/model save`, `--fusion`. `COMMANDS` (`commands.rs:43`) stays as it is.
- A change to another provider. That is step 2. The provider check in `/model` stays, and a change of OpenRouter upstream keeps working as today (correction 2).
- Everything else listed as out of scope for 1a.

## Step 1b: how the reviewer checks it

1. `git diff --stat` against 1a's merge commit touches only the files in 1b's table, and nothing under `crates/fusor-agent`, `crates/fusor-protocol` or `crates/fusor-policy`.
2. `/model NAME` no longer touches `status.model`, `status.window` or `ctl.model`. Only the two event arms do.
3. The request carries the new model's cache intent, the new model's threshold, `compact_first: true` and the launch profile, and no estimate.
4. In `launch.rs`, the closure calls `fusor_agent::compact_at` by path, with the same two settings as the launch's own threshold, on a clone of the price table.
5. The waiting change is cleared in every way it can end: it takes effect, it is dropped, it is undone, and the person chooses the model in use.
6. The provider check and its wording are unchanged, and the existing OpenRouter test was not edited.
7. `model_switch_takes_the_new_models_cache_tier` and `unpriced_model_is_refused` were not edited.
8. Reproduce one claim: send `compact_first: false` and see `the_model_command_compacts_first_when_the_conversation_does_not_fit` fail.
9. The changelog entry is under `[Unreleased]`, and says that a change to a model the conversation does not fit now compacts first.

## Step 1c: outline

Needs 1a and 1b merged, and the owner's answer to correction 7. Correction 2 is decided: a change of OpenRouter upstream keeps working as today. It will be written in full just before it is built.

- **`crates/fusor-tui/src/models.rs` (new):** the names table (id, friendly name, description); the rows of Select lead for the lead's destination, each with its rates or its reason (`no price`, `too large`); the picker's state: cursor, filter, numbers, folded providers.
- **`render.rs`:** the picker and the warning, laid out to the width and to 10 rows or more, with the narrow and short forms of section 1.
- **`lib.rs`:** the live area is re-created at the picker's height on open, on a resize while open, and on close, capped at the terminal's height. The model is the resize branch of `draw_inner` (`lib.rs:830` to `847`) and `inline_terminal` (`lib.rs:460`).
- **`app.rs`:** the open picker or warning owns every key but Ctrl+C; an approval prompt takes priority.
- **`commands.rs`:** `/model` opens the picker; `/model NAME` shows the same warning; the forms of later steps answer "not available in this build".
- **`status.rs`:** friendly names on the status line.
- **The estimate:** the size times the new model's cache-write rate for the resolved tier, with `cost unknown` when the rate is missing. The warning is skipped under 20,000 tokens or before the first request. It fills `estimate_usd` and `confirmed` in 1a's `SwitchRequest`, makes `compact_first` the person's choice where the warning is shown, and reads 1a's `ModelSwitch::size`.
- **Tests:** the other 21 of the spec's step 1 list.

1c is itself likely over what one pull request should hold. Its seam, if it is split: first the picker (rows, keys, filter, the area's rows), then the warning (the estimate, too large, compact first, the confirmation).
