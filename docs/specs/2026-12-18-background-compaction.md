# Background compaction for the lead

**Status** Proposed, 2026-12-18. Three parts. Code references are to `3e8607d`.

The lead can keep working while it writes a summary. It can also write one while the person is away.
When the summary is ready, the next safe request starts with it and keeps everything that happened in the meantime.
If the conversation reaches the threshold first, the lead waits for the same summary.

## Rules this spec keeps

- **Only the lead changes its history.** Preparing a summary changes nothing in the conversation. Only a committed `HistoryReplaced` replaces a prefix.
- **Keep the last exchange whole.** A tool call and its result stay on the same side of the cut. Overflow recovery must keep a paused exchange whole too.
- **One job per lead session.** The lead uses its own model, provider and access. A summary never chooses a destination, changes who pays or runs a tool.
- **Count every billed attempt once.** A summary can cost money even if nobody ever uses it.
- **No borrowed figures.** The thresholds are rules. The line counts are estimates. Fusor has no measurement here of waiting time saved, cache hits or net cost.

## Summary

| Part | Today | Proposed | Depends on |
|---|---|---|---|
| 1. Prepare and install | One call does both. The threshold misses new messages. A summary can take over the context figure. | Keep the call blocking. Separate the two steps, count the new messages and fix the figure in chat and on resume. | Nothing |
| 2. Identify each summary | Several readers guess which answer was the summary. | Link the attempt and its outcome to the start. Record why the lead waited and for how long. | Part 1 |
| 3. Prepare in the background | The next request waits for the whole summary. | Start at 90% of the threshold. Install at the first safe request boundary after completion. Keep a separate switch for serial operation. | Parts 1 and 2 |

## What exists today

In references, `agent/session.rs` means `crates/fusor-agent/src/session.rs`. The same rule applies to the other crates. Paths starting with `crates/` are in full.

- **The threshold.** Launch looks up the model window and supplies the same calculation for a model change (`code/launch.rs:1177-1182`, `code/launch.rs:1548-1551`).
  Automatic compaction defaults to on. An optional `autoCompactWindow` is clamped to 100,000 through 1,000,000 tokens (`config/settings.rs:61-62`, `config/settings.rs:698-711`).
  The threshold is 85% of the smaller window, rounded down. With no model window or with `autoCompactEnabled` false there is no threshold (`agent/compact.rs:23-42`).
- **Where settings come from.** A trusted folder can set both existing compaction keys (`config/settings.rs:368-370`, `crates/fusor-config/tests/settings.rs:2076-2110`).
  The loader distinguishes Fusor's home file, a file named by `--settings` and the folder files (`config/settings.rs:31-52`, `config/settings.rs:901-922`, `code/headless.rs:446-448`).
- **What is counted.** Prompt tokens are uncached input, cache writes and cache reads (`protocol/usage.rs:151-157`).
  On success the lead records that count and the number of input messages, `last_ok`. Then it appends the answer and its origin (`agent/session.rs:1484-1509`).
  The threshold check uses only the last measured prompt. It can miss a large new tool result. When it fires, it summarizes the whole flushed history (`agent/session.rs:1217-1235`).
- **A second figure already exists.** `history_size()` adds the estimated size of the messages from `last_ok` onwards to the last measured prompt.
  The estimate is their total serialized bytes divided by three, rounded up. Without a baseline it includes the system blocks and tools too.
  On resume it takes at least that whole estimate until the first new success (`agent/session.rs:825-845`, `agent/size.rs:7-38`).
- **Where the lead stops.** The loop takes inbox events, checks the budget, flushes, checks access and a pending model change, then awaits threshold compaction before building the request (`agent/session.rs:1183-1251`).
  A tool reply goes through `answer_tools`. It collects results in the outbox and queues instructions. The flush puts results before events and places pending instructions (`agent/session.rs:1538-1552`, `agent/session.rs:1968-2021`, `agent/session.rs:1636-1655`, `agent/session.rs:1681-1709`).
  A paused answer is sent on again. The loop takes the resend flag before the budget wait. The turn-start check looks across consecutive assistant replies and also asks who spoke after tool results (`agent/session.rs:1522-1526`, `agent/session.rs:1206-1217`, `agent/session.rs:2638-2679`).
- **Overflow.** A lead can recover once before another success, even without a threshold. On a trial model, undoing the switch takes priority (`agent/session.rs:1414-1469`).
  The overflow arm has no resend check. Even on a refused `PauseTurn` continuation it summarizes `last_ok` and retries on success. It does not check whether that cut falls between consecutive assistant replies (`agent/session.rs:1437-1451`, `agent/session.rs:1487-1494`, `agent/session.rs:1522-1526`).
- **A requested summary.** The model warning offers `c`. This summarizes the whole flushed history on the old model, even if the history fits (`tui/models.rs:362-373`, `tui/commands.rs:361-379`, `agent/session.rs:962-972`).
  The lead checks the size again afterwards. A new destination needs confirmation and a turn start (`agent/session.rs:916-936`, `agent/session.rs:954-1011`).
  Standalone `/compact` only prints a note (`tui/commands.rs:206-211`).
- **The request.** The lead sends the same system blocks, tools, settings and session key. It copies the first `n` messages and their origins, then adds one user instruction with no origin. The summary does not stream to the chat (`agent/session.rs:1241-1251`, `agent/session.rs:1742-1774`, `agent/compact.rs:10-21`).
  The request owns its data. The client can be shared. The request still passes the check for secrets (`provider/provider.rs:22-38`, `provider/provider.rs:90-104`, `agent/scanning.rs:40-55`).
- **Caching.** Anthropic marks the conversation tail for caching (`provider/anthropic/request.rs:42-64`).
  OpenAI's key request sends the session cache key. The ChatGPT plan request sends no cache key or options. Neither explicitly writes the conversation to cache (`provider/openai/request.rs:258-288`).
  Fusor counts any writes the provider reports separately from uncached input (`provider/openai/sse.rs:42-62`).
- **Acceptance.** There is one attempt. The reply must end with `EndTurn`, have nonblank text, have no tool call and use fewer than half the prompt tokens as output.
  A persistent failure suppresses threshold compaction for this session. Requested failures, retryable errors and plan stops are exceptions (`agent/session.rs:1715-1727`, `agent/session.rs:1775-1844`, `provider/errors.rs:24-35`).
- **Replacement.** The lead redacts the replacement and logs it before the splice. It resets the measured count and `last_ok`, then publishes a size. Live work and replay use the same splice for history, origins and instruction positions (`agent/session.rs:1845-1888`, `agent/rebuild.rs:415-429`).
  Only delegation supplies a supervisor. It folds the current plan, omits tasks of retracted steps and wraps the latest report notes afresh. An unreadable journal can reject the operation (`code/launch.rs:1422-1432`, `supervisor/compactor.rs:18-114`).
- **The log.** Starts and replacements carry a message count. Successes and errors have no compaction id (`protocol/event.rs:279-289`, `protocol/event.rs:306-322`, `protocol/event.rs:344-356`).
  Replay remembers one count. A history message or provider error clears it. The next answer with the expected extra message is treated as a summary. Only ordinary answers advance the turn limit and measurement (`agent/rebuild.rs:240-287`, `agent/rebuild.rs:297-341`).
  Successful requests rebuild in log order. The prefix blob holds the tools and system blocks alone (`agent/rebuild.rs:86-125`, `provider/prefix.rs:44-50`).
- **The store.** Schema 3 covers the root. Each record has its own minimum version. Append returns the synced sequence number. A newer root or committed line is refused, even when the line parses (`store/schema.rs:11-19`, `store/schema.rs:57-93`, `store/log.rs:35-68`, `store/jsonl.rs:172-209`).
- **Spend.** Attempts charge before logging. Plan use counts reported tokens and adds no dollars to the meter (`agent/session.rs:1291-1310`, `agent/session.rs:1484-1496`, `agent/session.rs:1784-1817`, `agent/session.rs:2503-2534`).
  Plan requests use allowance and may spend credits. Fusor cannot price them (`code/chatgpt/command.rs:79-82`).
  The lead's meter is the session ceiling. Meters check spend up the chain and hold no reservations (`code/launch.rs:1211-1212`, `agent/meter.rs:17-23`, `agent/meter.rs:85-109`).
  Usage arrives only when a stream ends or fails. Dropping it can lose the charge (`agent/session.rs:1375-1377`). Reopening loads known spend and the plan flag into the session meter. Replay restores the lead's own spend separately (`code/launch.rs:1590-1624`, `agent/rebuild.rs:49-83`, `agent/rebuild.rs:166-178`).
- **Rate limits.** The lead's ordinary retries share a wait budget set by `providers.maxWaitMinutes`. A wait beyond it pauses the run (`code/launch.rs:1190-1194`, `provider/retry.rs:174-180`, `agent/session.rs:2621-2628`).
  The lead announces a wait with the provider and the local time it will retry (`agent/session.rs:1322-1340`, `agent/live.rs:103-115`, `tui/app.rs:987-989`).
- **Statistics.** The report also guesses from the count. It counts all successful requests, prices billed errors, tracks the last caller and cache gap, and subtracts replacements from starts to count failures (`code/stats.rs:226-327`).
  Its compaction cost line appears only with a positive install or failure count (`code/stats.rs:1068-1075`).
- **The display.** The same `TurnDone` is sent for a finished summary before validation. The chat takes its prompt as context and closes an attempt. An interrupt during the stream sends no new count. Neither compaction outcome corrects the row (`agent/live.rs:57-75`, `agent/session.rs:1767-1774`, `agent/session.rs:1806-1827`, `tui/app.rs:798-803`, `tui/app.rs:971-986`).
  The percentage uses the full model window. The row highlights the threshold. The model warning uses the presence of a figure as evidence of an answer (`tui/status.rs:64-75`, `tui/status.rs:222-235`, `tui/commands.rs:320-328`).
- **Resume.** The chat takes the last answer's usage even if the transcript hides that answer as a summary. The task panel takes any `EndTurn` as evidence of an inbox wait (`tui/resume.rs:91-153`, `tui/panel.rs:205-245`).
  The chat sets context before opening the resumed session. That session rebuilds its system and tools, answers unfinished calls without running them again, then publishes its size (`tui/lib.rs:767-783`, `tui/lib.rs:825-848`, `agent/session.rs:719-728`, `agent/session.rs:781-822`).
- **Waiting and leaving.** The chat runs the session separately and keeps reading keys. An ordinary end of turn can wait on the inbox with the interrupt disarmed (`tui/lib.rs:867-871`, `tui/lib.rs:1262-1278`, `agent/session.rs:1511-1519`, `agent/session.rs:1573-1617`).
  Esc interrupts a busy lead. A replacing message follows the pause. Solo chat returns untaken messages to the editor. Delegated chat keeps the queue (`tui/app.rs:412-413`, `tui/app.rs:833-861`, `tui/app.rs:993-1019`).
  Quit, clear and resume share the decision about live work. Quit drops queued messages and takes effect at a stop. Clear then starts fresh and resume opens the picker (`tui/commands.rs:581-591`, `tui/quit.rs:229-284`, `tui/app.rs:1058-1081`, `code/tui_cmd.rs:481-488`).
- **Access.** A pending key is applied before sending. An ordinary plan stop or one during overflow recovery can pause a chat. An unattended lead stops. Only a plan limit offers the confirmed move to a key (`agent/session.rs:1015-1030`, `agent/session.rs:1453-1461`, `agent/session.rs:1470-1479`, `agent/session.rs:1555-1570`, `tui/plan_prompt.rs:320-338`, `tui/plan_prompt.rs:376-424`).
- **Unattended runs.** `-p` awaits the same loop. Its live reader prints rate-limit waits. A signal cancels the run. A second forces exit. `stream-json` follows complete log lines (`code/headless.rs:1057-1090`, `code/headless.rs:1350-1352`, `code/headless.rs:1391-1409`).
- **Sidekicks.** Each runs separately with its own brief, plan prefix, task clock, share meter and final `Report`. It gets no threshold or compactor. Only the lead can compact on overflow (`supervisor/supervisor.rs:1489-1494`, `supervisor/supervisor.rs:1918-1941`, `supervisor/supervisor.rs:1995-2017`, `agent/session.rs:1435-1442`).

---

## 1. Prepare and install separately

### Today

`Session::compact` owns the request, charge, decision and splice. It already publishes the new size to the model picker.
The row uses a different value. An accepted summary can leave a nearly full window on screen.
An interrupted one can leave the last measurement on screen after more input was flushed.

### Design

**Keep all three calls blocking in this part.** The caller chooses the cut `n`. Threshold and requested compaction take the flushed history. Overflow takes `last_ok`.
Call `prepare` and then `install` in the same place as the old call. Keep the existing outcomes for interruption, rejection and a plan stop.

**Prepare.** Take an owned copy of the first `n` messages and their matching origins.
Keep the system blocks and tools in order, the model, scanned provider client, access, price, output limit, effort, cache intent and session key.
Append only `COMPACT_INSTRUCTION` as a user message and `None` as its origin. Keep the tools even though the instruction asks for text.
This lets the provider read a warm prefix. A different system prompt or a separate summarizing model would give up that opportunity.

Write the start before sending. Stream privately. Charge and record the result even if the text fails the existing acceptance tests.
Return the cut and accepted text. Leave the plan, history, turn counter, measurement and tool results alone.
Build request metadata from the captured provider. Today the cache tier calculation reads the session's current provider (`agent/session.rs:2370-2386`).

**Install.** Check the cut, origins and tool pairs. Call `reinject()` now if there is a supervisor. Form one user message, in order.

1. The trimmed text inside `<fusor_summary>`.
2. The current supervisor blocks, if any.
3. The on-demand instruction bodies placed before `n`. Bodies at or after `n` stay in their own messages.
4. `Continue from here.`

Redact as today. Append `HistoryReplaced` and wait for the append to succeed. Finish the following change without a cancellation point.

```text
before   history[0..n]     history[n..]
after    replacement       history[n..]
origin   None              origins[n..]
```

Use `replace_history` once. Move earlier instruction positions to zero and later ones from `i` to `i - n + 1`.
Keep loaded paths. Keep `spoke` when the tail retains the last user message. Clear it for a whole-history replacement.
Reset `prompt_tokens` and `last_ok` to zero. Publish the size of the whole new request.

**One boundary.** On a fresh pass through `drive`, take the safe-point events and pass the budget check.
Finish `answer_tools` before this pass. Run `flush()` including the pending instructions. Apply any pending access change.
This is the interval in which the lead considers a switch and compaction, before it copies history into the next ordinary `ModelRequest`.
Test the following both for the cut and for the history being sent.

- At an ordinary boundary each call has its matching result in the following user message. Check all consecutive assistant replies. No cut can separate a call from its result.
- There is no open tool batch. A logged individual result does not suffice. A user message containing just results is enough once all are present.
  Keep the extra human-input test in `at_turn_start` for a change of destination.
- Skip automatic and requested installation when building a resend. Consume the resend flag only after the budget check passes. Keep a request fixed throughout its retries.
  Overflow recovery happens after the refusal, before building the next resend. On a paused continuation the cut must precede the entire run of assistant replies.
  Keep that run intact, including any calls still awaiting the continuation. Never collect or invent a partial set of results. Part 3 gives the order.

**Count growth before sending.** After the flush and any switch, compare the following count with the current `compact_at` using `>=`.

```text
growth  = size::tokens(size::message_bytes(history[last_ok..]))
trigger = prompt_tokens.saturating_add(growth)
```

Share this calculation with `history_size()`. It counts the last answer, tool results, new text, runtime events and instructions once.
Require a successful input (`last_ok > 0`), including one restored on resume. Keep the guards for a resend and a persistent failure.
This avoids summarizing the first prompt or immediately summarizing a replacement again.

**On resume use the same trigger.** Keep the whole-request floor in `history_size()` for the display and the model picker only (`agent/session.rs:828-840`).
The byte estimate of a long, already measured history can by itself exceed the threshold. Using that floor could force a cold blocking summary on reopening.
If the measured prompt plus growth reaches the threshold, compact as usual. If the rebuilt prefix really grew too large, overflow recovery still applies.

**One source for the display.** Give the session a context reading with a token count and a measured or estimated mark.
Send it on the live channel. Reserve `TurnDone` and the transcript's `attempt_done` for ordinary answers. Summary charges still update the meter.

| When | Reading |
|---|---|
| Before the first answer | Keep the initial display. No prior answer. |
| An ordinary answer reports its prompt | Show that measurement. The reply belongs to the next request's estimate. |
| The next input is flushed, or an unanswered turn is interrupted | Publish `history_size()` for the current history. Mark it estimated. Do the same before a blocking wait and on rejection or cancellation. |
| A summary starts, finishes or is discarded | Its usage never sets context. Keep following ordinary work. |
| A replacement commits | Immediately show the whole estimate including the tail. Further additions update it. Only an ordinary measurement clears the mark. |
| Resume | After call repair, seed the first frame and picker with the conservative estimate. They can show a high estimate without firing the trigger. |

Discard the backward search for the last `ModelTurn` in `last_context()`. Use the ordinary turn count for a separate `has_answered` bit on resume and set it on ordinary success.
Use that bit for the model warning. An estimate alone cannot trigger or suppress the warning.

### What a person sees

The existing blocking notices stay for now. Both the status row and `/status` show an estimate with `~`, for example `~12%`.
Use the current model's full window as the denominator and the existing highlight rule. Keep “Window unknown” where there is no denominator.
Esc before the splice leaves the estimate for the intact history. Esc after it leaves the smaller conversation's estimate until the next measured answer.

### On disk and compatibility

Keep the existing request bytes, record shapes, order and replay rules. Persist no display value.
A resumed session can have different system blocks or tools. Estimate with the ones it will actually send.

### Failure modes

Keep history intact on a bad reply or failed re-injection. A rejected threshold summary lets the ordinary call proceed.
A persistent failure disables further threshold attempts. A transient failure can try again at a later boundary.
A rejected overflow summary fails the turn. A failed requested summary drops that change. An interrupt leaves the choice pending.
If logging fails, stop. Never splice on a failed append. Never undo a committed replacement on a late interrupt.

### Tests

| Test | What it proves |
|---|---|
| `blocking_summary_round_trips` (regression guard) | These checks pass before the split. Preserve the three blocking paths, origins, instructions, charges and replay. Check the full cut for threshold and requested, the shorter cut for overflow. |
| `preparing_leaves_history_untouched` | Finish preparation and stop before install. Assert one charged result, no replacement, no supervisor read and unchanged history, origins, positions, measurement and ordinary turns. Change the plan, install once and check the fresh state. |
| `resume_floor_does_not_trigger_compaction` | Reopen with the whole estimate above the threshold and the measured prompt plus growth below. Check the high row and picker, then an ordinary first send with no summary. Repeat with prompt plus growth exactly at the threshold and expect blocking compaction. In a third case, refuse the ordinary send for overflow and check recovery. |
| `threshold_counts_a_large_result` | A low measured prompt plus one tool result reaches the threshold. Compact before sending. One token below does not fire. Check the first prompt, disabled and unknown windows too. |
| `context_tracks_the_installed_history` | Hold the ordinary reply after install. Check the whole estimate, highlight, both displays and the next measurement. Refuse and reject a summary without showing its count. |
| `interrupted_compaction_restores_context` | Interrupt in the summary after a flush and again just after a successful splice. Reopen each log. Check the first frame, repaired results and model warning in each case. |
| `only_complete_tool_rounds_can_be_cut` | Allow results alone. Hold back one of several results, put a call in an earlier paused reply and pause for budget during a resend. No split or splice on the resend. |

### Cost and dependencies

About 1,000 changed lines with tests. This includes separate checks of preparation, the resume trigger and both displays. Counting new messages can move a blocking request earlier.
Keep the existing blocking request and replay test (`crates/fusor-agent/tests/compact.rs:2769-2857`).

---

## 2. Give each compaction an identity

### Today

Suppose the start says `n`. A normal request with `n + 1` messages can look like the summary.
An intervening history message or ordinary error can instead erase the clue. The real summary may then appear in the conversation.
Serial execution has hidden the ambiguity.

### Design

**Use the start record's sequence number.** Its scope is one session. Take the number returned by append. The session's short logging helper currently throws it away (`agent/session.rs:2389-2391`).
Never predict the next number. Use the same format for all reasons, including blocking calls. Keep execution serial in this part.

| Record | New information and meaning |
|---|---|
| `CompactionStarted` | Keep reason and `messages = n`. Add the full `ModelRef`, access kind and whether preparation is in the background. The record's own `seq` is the id. |
| `ModelTurn` | Add `compaction { id, messages: n }` on the summary only. Keep its own request metadata, reply, usage, billing and cost. A completed request is not an install. |
| `ProviderError` | Carry the same link on every summary error. Keep the actual model, attempt, class, redacted message, billing and any reported usage. The lead still records how the job ended. |
| `HistoryReplaced` | Link to the id. Keep `messages = n` and the final redacted message. Add optional `join_reason` and `waited_ms`. This ends the job and commits the only splice. |
| `CompactionClosed` | Give the id, disposition and the same optional `join_reason` and `waited_ms` for every job that ends without an install. No usage on this record. |

Use `Failed` for a provider error, `Rejected` for a bad summary or failed re-injection and `Cancelled` for an abandoned stream without a terminal result.
Use `Discarded` for a tail too large or a finished job set aside. A stale job ends as `Discarded` even if its provider returned an error.
One start has at most one provider outcome and one ending. Only the outcome carries a charge. Keep credentials and client objects out of the log.

**Measure the wait.** A join is a foreground wait for a running job. Record its first reason, `Threshold`, `Overflow` or `Requested`.
Measure only the time blocked on that handle with the monotonic clock. Stop timing on completion or interruption.
If the lead waits again, add the intervals for that id. Exclude time paused for input. Round the sum down to milliseconds.
Keep the reason even for a wait of zero whole milliseconds. Omit both fields only if the lead never joined the job. Serial attempts have no join.
The start distinguishes serial work from a background job that cost no wait.

**One reader for the distinction.** Share the classification in the agent crate with request replay, resume, statistics, transcript and task panel.
Track the open id and cut. Ordinary events leave them alone. A tagged outcome must name the same start and cut.
Only appends can occur before the job ends. Even a stale stream keeps the slot until it finishes. The first `n` messages and origins remain available across ordinary answers and model changes.
Rebuild the summary from them, the instruction and its empty origin, the recorded settings, prefix blob and session key.
Check `message_count == n + 1` for consistency only. Return successful requests in log order, which can differ from send order. Errors add no successful request.

An ordinary answer still appends exactly once. A summary never clears pending tool results, increments `max_turns` usage, changes `last_ok`, supplies an origin for later answers or sets the measurement.
Ignore background starts and linked outcomes when grouping transcript answers. In particular an error must not close the lead's current text.
Ignore summary `EndTurn` when reconstructing the task panel's last prompt boundary. Only the replacement gives the transcript its success line.

**Money and statistics.** Keep one charge per successful request or billed failure. Attribute summaries to the captured provider and model.
Keep plan tokens in the plan tally. Count successful summaries in the statistics turn total. Put metered summary charges in both total spend and its `compaction_usd` breakdown, including unused ones.
Preserve unknown cost if a billed error has no price. Do not add the breakdown back to the total.
Leave the ordinary tool caller and the previous ordinary request for cache comparisons alone when an overlapping summary completes.

Count linked replacements as `compactions`. Count `Failed` and `Rejected` closes once in `compactions_failed`.
An open, cancelled or discarded job counts as neither. Show the summary cost even if the only paid summary was discarded.
No new bill on close, install or resume.

In `fusor stats` show completed background jobs, installs without a wait, and the number of jobs joined and total milliseconds waited by first reason.
Include waits ending in a close. Count each id once. Separate threshold waits from overflow and requested waits when judging the start fraction.
Show this breakdown in text and as `compaction_waits` in statistics JSON only when there are completed background jobs.
Exclude open jobs, serial calls and legacy records. Keep the unattended `-p` result format unchanged.

### What a person sees

The same chat and blocking notices as in part 1. Reopening shows the ordinary exchanges and one “Conversation compacted” for each installation.
An unused paid summary contributes to spend without appearing as an answer or a failed installation.

### On disk and compatibility

Raise the store schema and highest readable record version from 3 to 4. Add a version-only `v3_to_v4` migration. Rewrite no log, journal or prefix blob.
Make new fields on existing variants optional for decoding. Omit them on ordinary records.
In `LogRecord::write_schema`, select 4 for a new start, linked success or error, linked replacement or close **before** applying the existing version 2 and 3 rules.
Unrelated records keep their current minimum versions.

An older build refuses the **whole upgraded store** on open, even before the first new compaction.
It also refuses a committed version 4 record in a copied log with `NewerSchema`. Adding optional fields alone would let it silently misread interleaved work.

Use the old count rule only for a legacy start in a legacy record. Retain its clearing rules and the old starts-minus-replacements statistic for that segment.
Clear any pending legacy guess at a new-format start or session restart. A resumed log can contain both formats. The root version cannot tell them apart.

### Failure modes

| Last committed evidence at a crash | What resume does |
|---|---|
| Start only | Keep all ordinary history, including later exchanges. Forget the job. Infer no charge or answer. |
| Summary success, no replacement | Restore known spend and plan coverage as today. Count the recorded tokens once in statistics. Keep ordinary history. Discard the prepared text, even if valid. Another request may be needed. |
| Linked error or close | Keep history and any reported charge. An error without its close still counts towards spend. Infer no wait from an incomplete job. |
| Replacement, even before the live splice | Apply the recorded message to the first `n` entries once. Keep the tail and reset the measurement. Never ask the supervisor to reconstruct the old replacement. |

Ignore a torn final line under the store's existing rules. At end of file an unclosed job might still be live.
Expire it when reopening. A new `SessionResumed` cannot inherit it. Repair unanswered ordinary calls as today.
Refuse inconsistent committed links, an impossible cut, duplicate outcomes, an install without its success or a second splice for the same id. Never guess from text.

### Tests

| Acceptance test | What it proves |
|---|---|
| `interleaved_summary_rebuilds_by_id` | Feed a log with an ordinary request of size `n + 1`, a tool result, an ordinary retry error and a late summary. Recover both requests in log order and the exact live tail. Reverse the completion order too. |
| `summary_is_never_an_inbox_wait` | A hidden answer or error leaves the transcript run, caller, task panel, pending results, ordinary turn limit and context intact. Only the install gives a line. |
| `unused_summary_is_billed_once` | Compare reported spend, plan usage, compaction totals and resumed spend for used, rejected, discarded and failed requests. Include a missing price and a late result from the former provider. |
| `stats_distinguishes_ready_from_waited` | Use a controlled clock. Compare an immediate install with a sub-millisecond join, a threshold wait interrupted and resumed, a failed overflow join and a requested discard. Check both terminal records and both statistics formats. |
| `resume_at_each_compaction_record` | Cut the log after each row above and in the last line. Check history, positions, origins, context and spend. No uninstalled work survives. Refuse mismatched and duplicate links. |
| `legacy_and_linked_compactions_share_a_log` | Upgrade a version 3 store, replay old successes and interruptions, then append new records. Preserve old bytes and ordinary field sets. |
| `version_three_refuses_linked_compaction` | Read an upgraded root and copied committed version 4 lines with a reader limited to 3. Require `NewerSchema` and unchanged files, both for a body it can decode and for an unknown one. |

**Exercise the old limit.** Let private helpers for the root check and line scan take the highest supported version.
Production passes `SCHEMA_VERSION`. Module tests pass 3 through the same checks, including the scan before append recovery can truncate a file (`store/schema.rs:59-76`, `store/jsonl.rs:83-87`, `store/jsonl.rs:172-209`).

**Change the pins once, in part 2.**

- Pin the extra fields on linked summary turns and errors. Keep ordinary records and the inner request fields unchanged (`crates/fusor-agent/tests/lead_loop.rs:1165-1197`).
  Check both endings with and without wait fields now. Part 3 changes no field sets.
- Move the literal future schema from 4 to 5 and the supported version from 3 to 4 in both committed-line tests, the root refusal tests and the journal refusal test (`crates/fusor-store/tests/store.rs:499-539`, `crates/fusor-store/tests/store.rs:359-367`, `crates/fusor-store/tests/store.rs:556-578`, `crates/fusor-store/tests/journal.rs:157-183`).
- Update new and migrated root expectations to 4. Include the launch and login checks. Login must refuse 5. Keep the older record minima (`crates/fusor-store/tests/store.rs:66-95`, `crates/fusor-store/tests/store.rs:179-191`, `crates/fusor-store/tests/journal.rs:208-231`, `code/launch.rs:2235-2241`, `code/chatgpt/command.rs:617-640`).
- Give the legacy statistics fixture an explicit pre-4 version. Its log writer currently stamps the latest schema on old-style records (`crates/fusor-code/tests/stats.rs:923-935`, `crates/fusor-code/tests/stats.rs:1722-1765`).

### Cost and dependencies

About 1,200 changed lines with tests. Depends on part 1. This includes the reader checks, field pins and wait statistics.
The log gains links and an ending for unused work. No second copy of the snapshot.

---

## 3. Prepare in the background

### Today

The lead owns the summary stream until it ends. A person can type, and sidekicks can finish work, but the lead cannot send another request.
The hardest case to exercise is a slow summary. The held provider lets the oldest stream through first. A scripted error can return before reaching the hold (`agent/fake.rs:114-124`, `agent/fake.rs:146-200`).

### Design

**The setting.** Add the boolean `autoCompactBackgroundEnabled`, on by default. Read it only from `~/.fusor/settings.json` or an explicit `--settings FILE`.
Accept only `Scope::FusorUser` and `Scope::Flag`, with the flag taking precedence. Refuse the key in folder files, including a trusted folder.
Keep the scopes of the two existing keys unchanged. Pass the resolved boolean to the lead so tests can select either path directly.
With this setting false, automatic compaction still runs serially at the threshold. With `autoCompactEnabled` false, neither automatic path runs.
Overflow recovery and requested compaction remain available in both cases.

**When to start.** Call the existing hard threshold `T`. The start is `S = ceil(9 × T / 10)`, or `T - floor(T / 10)`.
For a window of 1,000,000 tokens with no smaller cap, `T` is 850,000 and `S` is 765,000.
These are trigger points. They say nothing about how long a summary takes.

1. After charging and logging a successful ordinary turn, check `trigger >= S` using part 1's count. Include a success already at or above `T`. Check before entering `Pause::EndTurn` or answering tools.
   Start even if the person might never type again. Do not start if the run is known to be ending, for example a final answer with no inbox or the last allowed turn.
2. Check the same count again after the next flush. A tool result or a message can cross either line in one step.
   If the size jumps straight to or past `T` with no job, take the blocking path. Between `S` and `T` the flush can start the job before the next ordinary send.
3. Require a lead, both automatic settings on, a known threshold, a safe cut and an empty job slot. Apply a pending key before starting.
   Skip a resend, a persistent threshold failure, an unresolved access stop and the budget cases below. Do not start from a summary, a failed request or replay.
   Never poll an idle session for more work.

**One speculative attempt per history generation.** The first generation starts with the session. Each committed `HistoryReplaced` starts another.
Count the attempt when the background start commits. Failure, discard, a switch or an interrupt cannot reset the count.
On resume check for a background start since the last replacement. Restore only the count. Never recover the job.
This prevents a billed transient error from repeating after every success between `S` and `T`. The cap applies only to speculative calls.

For an eligible uncapped lead, almost every threshold compaction should use the job already started at `last_ok` and keep a tail.
On the ordinary path the serial summary of the whole flushed history remains for a single flush that jumps over the band or a failed or unusable job.
It also covers a resumed session that needs compaction before its first new success. Capped sessions and sessions with background preparation off always take the serial path.

**What to copy.** Freeze `n = last_ok` for this job. Use the input of that successful request, before its assistant reply.
It is a prefix the provider just accepted. Its bytes can still be warm. The extra instruction may still fail to fit.
The reply can already contain calls whose results do not exist. Keeping the whole reply in the tail keeps those calls with their results.
A later ordinary success moves the session's `last_ok`. It never moves the job's `n`.
If that input ended inside a paused exchange or left a call open, wait for another eligible input.

Take the request and client from part 1. Keep the id, cut and history generation.
Keep a separate counter for effective changes of model, provider, client or access, including an undo.
Record both counters at send time alongside the successful input. Ordinary appends change neither.
Only start from a `last_ok` sent in this run with both counters still current. Switching away and back cannot revive an old input.
Do not freeze the plan, task notes, outbox or a copy of the future tail.

**Who owns the job.** The lead has one slot. A running job can become stale. It then finishes for accounting alone.
The lead logs the start and gives the worker a cancellation signal of its own under the run, independent of the turn interrupt.
The worker owns the private stream and its accounting. It has no mutable session, tools to execute, inbox to drain or authority to replace history.
No lock on the lead spans a provider call.

The worker records the attempt through the same session store and live lock as the lead. It can do so while the lead is waiting for input.
Only a logged, validated reply can become ready. Keep the text and cut, then release the request copy.
The lead collects the outcome and owns the ending record. Listen for completion alongside the inbox wait. Keep waiting for input after collecting it.
Check the handle without waiting at a boundary. When a wait is required, race that handle against the turn and run signals. Time the wait as in part 2.
Keep the handle in the slot if the turn is interrupted. A finished worker can request a redraw of the cost without sending `TurnDone`.
Readiness alone never wakes the model, restarts an interrupted turn or installs into an idle chat.

**The next request.** At the boundary in part 1, settle pending access and model decisions as below. Use `trigger` for comparisons with `T`.
Check the slot immediately before building the ordinary request. A result that arrives after this check waits for the next boundary.
There is no change to a request already being built, streamed or retried.

| State at the check | Below `T` | At or above `T` |
|---|---|---|
| Ready and usable | Install now. | Install now. |
| Running and compatible | Send the ordinary request on the intact history. | Wait interruptibly for that job. Its result is this boundary's compaction attempt. |
| Running but stale | Continue ordinary work. | Wait interruptibly for its close, then take the serial path on the current model. |
| No usable job | Continue. Start only if eligible. | Run today's blocking threshold path once, subject to its usual guards. |

Before installing, check the id, both counters, actual client, model, access, aligned origins and both ends of the cut again.
Rebuild the supervisor blocks **now**, even if the job finished while the chat was idle.
A completed sidekick's latest report belongs in fresh envelopes. A retracted step must not come back as active.
Preserve the actual delivery in the tail too. A result still in the inbox follows the normal delivery rules. Never drain it twice.

Estimate the proposed request with its system blocks, tools, replacement and entire tail before committing it.
Install a background result only if the estimate is **strictly below `S`**. Otherwise the next success could start another summary at once.
At or above `S`, close it as `Discarded`. Keep every tail message. This never sets `compact_failed`, even after a wait at `T`.
Keep the existing persistent failure rule for a failed blocking threshold or overflow attempt (`agent/session.rs:1839-1841`).
Check for interruption just before the replacement append. Finish a committed splice even if the interrupt wins immediately afterwards.
Install at most once per boundary. An automatic wait for a compatible job never starts a second summary in the same pass.

**An example.** The successful request carried `P`. Its answer calls a tool. While the summary of `P` runs, the tool finishes and the lead answers again.
The person sends another message. The next flush finds the summary ready.

```text
summary request   P                 + instruction
ordinary request  P                 + call + result
next request      summary of P      + call + result + answer + new message
```

The last line starts with the full replacement from part 1. The four messages after it keep their exact content, order and origins.

**Why install as soon as it is ready.** Replacing the first messages changes the conversation prefix even for an unchanged tail.
On Anthropic expect a cold conversation write sooner. On OpenAI expect uncached input for the changed conversation. The system blocks and tools may still be warm.
Installing early stops rereading a very large prefix on every turn and leaves a smaller tail.
When preparation finishes quickly, replacement happens near the start point. The room between there and the threshold goes unused.
That means more compactions for the same work. Each summary loses some detail and costs another request.
Holding until the threshold would keep the warm prefix longer and use that room. Fusor has not measured the balance.

**Overflow.** First handle a refused trial as today. Undo the switch and resend on the old model.
For an overflow use the existing lead-only, once-before-success guard. Require a previous successful input.
The refused request has finished. Its history is already flushed. Do not take more inbox events.

For a refused paused continuation, find the first index `r` of the uninterrupted assistant run at the end of history.
If `last_ok <= r`, recover. The cut leaves the whole run in the tail. If `last_ok > r`, the cut falls inside the run. Return overflow and keep the run intact.
For example, after one paused reply to `P`, summarize `P` and resend the replacement followed by that reply.
After a second consecutive pause, the last successful input includes the first reply. A cut there would separate the two replies.
No automatic or requested install occurs while building the continuation itself.

At this recovery boundary install a usable ready job, or wait interruptibly for a compatible running one, even below `T`.
For a paused exchange the job's own cut must also precede the whole run. With no usable job, use the existing blocking overflow summary of `last_ok` when safe.
Only after installation set up the resend. Keep the exact unsummarized tail of the refused request.
A failed recovery or second overflow ends the turn. An interrupted wait or plan stop leaves the recovery attempt available as today.

**Changing model or access.** Recheck a pending key before each new request and before committing an install. Keep one client through a retry group.
A switch marks a running job stale. Let the stream end or fail on its original client so it can report usage.
Charge any reported usage at the captured price and access. Log the linked outcome under the original provider and close it as `Discarded`. Never install it.
The switch and ordinary sends can proceed while it finishes. The stale job keeps the only slot.
If a blocking summary becomes necessary first, wait interruptibly for the stale stream to finish. Record the reason and elapsed time on its close.
Recheck the pending choice, access and limits before starting the required serial call under a fresh id. No two summaries run together.

| Event | Running job | Ready job |
|---|---|---|
| A `/model` choice is queued, cancelled, refused or still waiting for a confirmed turn start | The lead has not changed. Keep the job. | Still eligible on the same lead. |
| The change requires compaction first | Wait for a compatible job on the old model. Check the proposed history before installing. | Apply the same check, with no wait. |
| A model or provider changes without needing compaction, or a trial is undone | Mark stale and let it finish. | Discard. Switching back cannot revive it. |
| The person chooses a key for a provider using the plan | Mark the old plan job stale. It finishes on the plan. | Discard the plan result. Never attribute it to the key. |
| ChatGPT reports `PlanLimit` or `SignInEnded` for that access | Mark stale. Let the request fail on its own and record its error and any usage. A late success is charged and discarded too. | Discard. No install after that stop, even if access is later restored. |

**A requested summary.** Keep the confirmation and turn-start checks on the history before any requested splice. Recheck the exact pending choice after each wait.
For `c` or a required compaction, estimate the candidate including the tail. Check both the background limit `S` and the destination limit before installing.
The destination uses its threshold or, without one, its known full window. Equality does not fit.
If the candidate misses either limit, close it as `Discarded` without a splice.
Run the existing blocking `Requested` path once in the same pass on the old model, over the **whole original flushed history** (`agent/session.rs:971-972`).
Use that same path if there was no usable job when the choice arrived. Give the blocking attempt its own id and charge.
If the joined candidate fits, install it once and skip the blocking call. A provider error during the join follows the requested failure policy.
Recheck fit after the blocking attempt. If it fails or still does not fit, keep the old model.
A cancelled choice cannot authorize the fallback or switch the model. An already committed splice stands. A replacement choice gets its own fit and consent checks.

A speculative plan refusal alone ends the job. Suppress new preparation on that access until a subsequent ordinary request succeeds or the person changes access.
Do not resend an unrelated foreground request. Honor a stop on the lead's own request through the existing chat pause or unattended outcome.
A requested summary stop drops its switch. A threshold summary stop keeps the history. Overflow recovery uses the existing plan-stop wait.
A plan limit can offer a key only through the existing confirmation. An ended sign-in never chooses a key. A late plan failure cannot stop work already moved to a key.
For shared plan access, check the supervisor's stop sequence as well as the client. A stop followed by a reopen still invalidates old work (`supervisor/plan_access.rs:15-23`, `supervisor/plan_access.rs:41-63`).

**Plan allowance.** Run background preparation on ChatGPT plan access by default. It spends allowance even when the summary goes unused.
Show the reported plan usage separately. Fusor cannot put a dollar value on it. The person can turn preparation off and keep serial compaction.

**Pay once.** Skip background dispatch if the lead's meter or any ancestor has a finite dollar limit, even on plan access.
Check the chain before the start record. A raise cannot create a limit on an uncapped meter (`agent/meter.rs:85-109`).
This deliberately forgoes overlap even with plenty left. It needs no guess about the cost of two requests.
For capped sessions keep the serial checks before the summary and each ordinary attempt, including retries (`agent/session.rs:1733-1735`, `agent/session.rs:1343-1352`).
The summary's charge is visible to the next check. A single request can still cost more than the amount left.

On a response or error the worker calls `charge_attempt` once with the shared meter and a local spend total. This keeps plan coverage even on an error without tokens.
Charge before writing the prefix blob or outcome. Return the dollar increment even on a write failure.
Collect it into the lead's own `spend` exactly once when taking the handle. Never debit the meter again.
An idle completion is already in the live meter and log. A ready result carries no charge to apply at installation.
A cancellation racing an available terminal result must account for the result first. Never abandon a worker between charge and append.

### What a person sees

In the normal case the lead keeps working. There is no “Compacting…” line, progress indicator or summary text.
The row keeps following the live conversation, including ordinary answers while a summary is ready.
On installation add one quiet “Conversation compacted” and publish the estimated size from part 1 in the same update.
Use the existing waiting notice only when the lead actually blocks. A speculative miss alone needs no transcript line.
Keep `-p` text, JSON fields, exit handling and rate-limit notices unchanged. Actual usage and cost include the attempt. `stream-json` carries the new records.

Two large requests can bring on a provider rate limit even below the threshold. The lead follows the usual foreground retry policy.
The person sees the provider and the time the lead will try again. Esc can interrupt the wait. If the next wait would exceed the rate-limit wait budget, the run pauses.
Keep the same ordinary request through retries. A summary that finishes during that wait stays ready for the next safe boundary.
Do not attribute a particular rate limit to the summary. The provider may give no cause.

On a small window, one capped tool result can exceed the whole gap between start and threshold.
The default cap is 30,000 characters (`config/settings.rs:55-56`). At a 100,000-token window the gap is 8,500 tokens.
Even plain text at that cap can exceed the gap under the byte estimate. Expect little help from background preparation on runs with frequent results that large.

| What the person does | Running | Ready |
|---|---|---|
| Esc while the lead works, including a wait at the threshold | Interrupt the turn and release the wait immediately. Keep the session job running. | Keep the result. Never install as part of the interrupt. |
| Send a replacing message | Interrupt first. Let the job continue. Deliver the replacement after the pause. | Keep it. Flush the replacement into the tail before considering installation. |
| `/quit` | At session end cancel and collect the worker. | Discard without installing. |
| `/clear` | End the old session as for quit. Start a new session with an empty slot. | Discard. Carry nothing to the new history. |
| `/resume` | End the old session as for quit before opening the picker. | Discard even if the same session is chosen. Replay installed history and charges only. |
| Cancel the run, including a signal to `-p` | Cancel the stream and any wait. Collect the outcome before ending. | Discard and end. No further ordinary request. |

Esc while idle has no compaction action. A blocking summary started without a background job still uses the turn interrupt.
Keep the existing queue order on replacement. A sidekick result alone cannot restart an interrupted lead (`tui/chat_inbox.rs:357-386`).
The quit dialog's Wait leaves both states alone. Park and Cancel keep their existing effects on tasks.
A graceful quit takes effect when the lead takes it. Until that stop ordinary boundaries still apply. Cancel also interrupts the lead.

### On disk and compatibility

Use part 2's records. A background start uses reason `Threshold` even if overflow or a requested change later needs its result.
Record the actual join reason and elapsed wait on the install or close. A wait creates no second start.
Keep the job handle, counters and ready state in memory. Only the start and replacement records are needed to reconstruct the attempt allowance.
Cancel a background stream only at session end or run cancellation.
Before `SessionEnded` on every exit, including failure, stop any outstanding worker, collect its accounting and close unused work while the session lock is still held.
Cancel the provider wait locally. Do not wait for a new remote reply just to quit.
Keep a cancellation guard in the session's running future. Dropping the future fires the worker's cancellation signal even if the session object survives.
Dropping a handle alone would leave the worker running. Without an orderly exit, use the crash rules in part 2.

### Failure modes

- **Failure before the threshold.** Keep the foreground running. Even a transient error uses the generation's one speculative attempt. Leave the serial path available at the threshold.
- **Failure during a required wait.** A joined error or rejection takes the usual failure path for that reason. Do not retry the summary in the same pass.
  A valid summary with too large a tail is a discard. It never disables threshold compaction. After a threshold wait, keep history and let the ordinary request proceed. At the next eligible threshold check take the serial path.
  If the result was already unusable on arrival at the threshold, take the serial path now. A requested change has the single fit fallback above.
- **Stale work.** Check both counters and access after every wait. Collect the old outcome and close the job before freeing its slot. A stale error cannot disable compaction for the new model.
- **Missing state or a write failure.** Reject the replacement if the supervisor cannot rebuild its state. A store failure is fatal.
  Signal the lead even while idle, stop further sends and retries, and finish accounting. A failed append can leave live spend that replay cannot recover.
- **No usage returned.** A provider may bill a stream dropped before it reported usage. Record the cancellation. Do not invent tokens, a price or a refund.

### Tests

**Hold the right stream.** Give the held provider a gate per request and a notification when that request arrives.
Assign its script entry, request index and gate together. Let a test choose separate summary and ordinary scripts so scheduling cannot swap the replies.
Support release by index, including a held error with usage. Make this mode opt-in. Keep advance releases, oldest-first release and immediate scripted errors for serial tests.
Wait for observed requests, results and log records. Do not use sleeps to decide which request finished first.

**Existing tests in `crates/fusor-agent/tests/compact.rs`.** Pass the new boolean through `Opts`.
Keep `autoCompactEnabled` on. Set `autoCompactBackgroundEnabled` false for the following serial cases. Retain their request and history checks.

| Serial guards | What stays pinned |
|---|---|
| `compaction_replaces_history_and_requests_rebuild`, `loaded_instructions_survive_compaction` | The summary covers the full flushed history, including newly loaded instructions (`crates/fusor-agent/tests/compact.rs:2769-2857`, `crates/fusor-agent/tests/compact.rs:3105-3143`). |
| `failed_summary_keeps_history`, `non_shrinking_summary_keeps_history`, `compactor_error_keeps_the_history_and_fails_the_compaction` | Rejection or persistent failure leaves history intact (`crates/fusor-agent/tests/compact.rs:2860-2906`, `crates/fusor-agent/tests/compact.rs:2956-2975`, `crates/fusor-agent/tests/compact.rs:3054-3083`). |
| `retryable_summary_failure_tries_again_at_the_next_safe_point`, `interrupted_compaction_tells_the_ui_it_ended` | A serial retry takes the longer prefix. An interrupted blocking call ends its notice (`crates/fusor-agent/tests/compact.rs:2909-2953`, `crates/fusor-agent/tests/compact.rs:3261-3297`). |
| `a_rejected_requested_compaction_drops_the_change`, `a_first_request_refused_for_size_goes_back_to_the_old_model` | The later automatic attempt still takes all five messages on the old model (`crates/fusor-agent/tests/compact.rs:2223-2261`, `crates/fusor-agent/tests/compact.rs:2492-2578`). |

Rewrite these three with background preparation on. Set a fixture threshold high enough for the system, tools, replacement and tail to fit below `S`.
Scale the scripted prompt counts with it. Leave the overflow-only and requested-only cases on their existing paths.

| Test to rewrite | New expectation |
|---|---|
| `a_switch_recomputes_compact_at` | Recompute both points. Only a successful input on the new model can start its job. Keep the second call and result after the cut at three messages (`crates/fusor-agent/tests/compact.rs:1864-1894`). |
| `after_a_compaction_the_whole_request_is_estimated` | Release the summary by index. Cut at one message. Include the retained call and result in the whole estimate before releasing the ordinary answer (`crates/fusor-agent/tests/compact.rs:2727-2766`). |
| `rejected_summary_then_ordinary_turn_rebuilds` | Keep the lead below `T`. Finish an ordinary turn before rejecting the held summary. Compare rebuilt requests in log order (`crates/fusor-agent/tests/compact.rs:3086-3102`). |

**Acceptance tests.** Run the ten cases below with controlled responses.

| Acceptance test | What it proves |
|---|---|
| `preparation_starts_before_idle` | Test just below, at and above the start, a success above `T` and an early crossing on flush. Complete and charge while idle without a wake, splice or notice. Check the default, home and flag overrides, refusal of a folder override and both automatic switches. |
| `two_turns_pass_a_held_summary` | Hold across two ordinary turns and a tool round. Release below the threshold. Compare snapshot, tail, origins, replay, spend and one install line. Repeat with a foreground rate limit. Check its notice and unchanged retry. |
| `ready_during_tools_or_resend_waits` | Finish between two tool results and during a paused resend. Install only after the next complete flush. Check instructions on both sides of the cut. |
| `install_reads_the_current_plan` | Finish a sidekick, change the active plan and retract a step after the snapshot. Check fresh notes, omitted tasks, retained event and rejection on an unreadable journal. |
| `hard_threshold_joins_one_job` | Cross with one large result, with and without a job. Interrupt and resume the join. Test estimates just below and exactly at `S`. A large tail never disables serial fallback. A billed transient failure gets no more early attempts across turns, switches or resume until a splice. |
| `overflow_joins_before_retry` | Join once, retry with the tail, fail a second overflow. Exercise ready, absent, interrupted and trial cases. Refuse a continuation after one pause and keep the whole reply. After two pauses refuse a cut inside the run. |
| `switch_invalidates_old_work` | Switch while running and ready. Send on the new model before the stale stream finishes. Charge it once to the old provider. Hold another required summary until it closes. Cover both plan stops and a key choice. For `c`, test a joined result that fits, a successful full fallback, a failed fallback and a cancelled or replaced choice. |
| `one_request_fits_the_ceiling` | Give the lead, then its parent, room for only one call. No speculative send. An exhausted meter blocks the next send or retry. On uncapped plan access count reported usage once, including discarded work. |
| `every_exit_collects_the_job` | Exercise both columns of the action table, idle Esc, replacement and ordinary end. Drop the session future with a stream held and observe cancellation. Race completion with cancellation and break the log after payment. No leak or duplicate charge. |
| `unattended_compaction_stays_quiet` | Compare text and JSON output with a serial run. Only the log stream exposes job events. Check cancellation and reported totals. |

### Cost and dependencies

About 2,000 to 2,600 changed lines with tests. Depends on parts 1 and 2.
This includes the ten cases, independent control of held requests, the setting, the serial fixtures and the three test rewrites.
One extra request can be in flight. The snapshot holds a copy of a large input until the request finishes.
An unused summary can cost a prompt read, any new writes and the output. A second summary after a restart can cost all three again.

---

## Build order

Each part can ship on its own once its predecessors have landed. Estimates include tests and count changed lines.
Fusor's first compaction change (`6efc14a`) added 1,767 lines. Of those, 801 were in `crates/fusor-agent/tests/compact.rs` alone.
The estimates allow for comparable test work, including the new cases that run two requests at once.

| Order | Part | Lines | What can ship |
|---|---|---:|---|
| 1 | Prepare and install | 1,000 | Blocking calls, corrected size checks and display. Same log. |
| 2 | Identity and wait timing | 1,200 | Serial calls with versioned records. Every reader can handle overlap. |
| 3 | Background execution | 2,000–2,600 | One job per eligible lead. Keep serial operation for fallback, capped runs and opt-out. |
| | Total | 4,200–4,800 | |

Keep part 3 together. Building the worker and install path first makes sense within the part.
Shipping them alone would expose a live worker before switches, overflow, budget and status can handle it, or require a second temporary switch.

## Out of scope

- **Sidekick compaction.** Sidekicks still do not compact. Their step clocks, slots, budget shares and duty to finish with `Report` need a separate decision about what waits and who pays.
- **Standalone `/compact`.** It does not come for free. It needs a command that reaches an idle lead and rules for a pending job without a model change. Keep the existing `/model` route.
- Another summary model, provider-specific compaction, a different prompt, trimming older tool results or dropping part of the tail.
- Reusing a prepared summary after restart, reserving spend across concurrent requests or recovering usage the provider never reported.

## Proposals for the owner

1. **Where to start.** Use 90% of the existing threshold. Keep the fraction fixed for the first version. Use the threshold join counts and wait times in `fusor stats` before tuning it.
2. **When to install.** Install at the first safe boundary to stop rereading the large prefix and keep the tail short. Installing near the start leaves the room up to the threshold unused. That means more paid, lossy summaries per unit of work. Holding uses the room and keeps the warm prefix longer.
3. **An off switch.** Add `autoCompactBackgroundEnabled`, on by default, so a person can decline speculative spend while keeping automatic compaction. Keeping one setting is simpler but leaves a dollar ceiling as the only way to keep threshold compaction serial.
4. **Paying for an unused summary.** Accept that cost in an uncapped session to avoid waiting. Count it even on quit or a switch. Keep capped sessions serial.
5. **Reuse after a restart.** Discard in the first version. Revisit only if repeat charges matter enough to justify checking the old prefix, model, access and cut against a reopened session.
6. **ChatGPT plan access.** Enable preparation on the plan. It uses the same kind of summary as the blocking path and the person can turn it off. Leaving it off would protect allowance and any credits from unused summaries that Fusor cannot price.

## Not settled by reading the code

- How often a summary finishes before the threshold in long sessions, how long the remaining waits are and how much simultaneous traffic slows an ordinary reply.
- How much of the prefix each provider actually reads from cache, and the cost of the first uncached conversation input after installation. A matching system-and-tools hash cannot answer either question.
- How often a paid summary goes unused, what the extra copy costs in memory and how often a large tail makes a prepared result unusable.
- Whether installing early costs less overall than holding. Compare the same workloads with both policies. Record waiting time, input reads and writes, output, unused attempts and total spend. Report plan usage separately.
- What a provider bills after cancellation when the stream supplies no final usage. The session log alone cannot establish it.
