# Background compaction for the lead

**Status** Proposed, 2026-12-18. Three parts. Code references are to `6225b45`.

The lead can keep working while it writes a summary. It can also write one while the person is away.
When the summary is ready, the next safe request starts with it and keeps everything that happened in the meantime.
If the conversation reaches the threshold first, the lead waits for the same summary.

## Rules this spec keeps

- **Only the lead changes its history.** Preparing a summary changes nothing in the conversation. Only a committed `HistoryReplaced` replaces a prefix.
- **Keep the last exchange whole.** A tool call and its result stay on the same side of the cut. A paused reply continues on the history it had.
- **One job per lead session.** The lead uses its own model, provider and access. A summary never chooses a destination, changes who pays or runs a tool.
- **Count every billed attempt once.** A summary can cost money even if nobody ever uses it.
- **No borrowed figures.** The thresholds are rules. The line counts are estimates. Fusor has no measurement here of waiting time saved, cache hits or net cost.

## Summary

| Part | Today | Proposed | Depends on |
|---|---|---|---|
| 1. Prepare and install | One call does both. The threshold misses new messages. A summary can take over the context figure. | Keep the call blocking. Separate the two steps, count the new messages and fix the figure in chat and on resume. | Nothing |
| 2. Identify each summary | Several readers guess which answer was the summary. | Link the attempt and the replacement to the start record. Allow ordinary work between them. | Part 1 |
| 3. Prepare in the background | The next request waits for the whole summary. | Start at 90% of the threshold. Install at the first safe request boundary after completion. Wait only if needed. | Parts 1 and 2 |

## What exists today

In references, `agent/session.rs` means `crates/fusor-agent/src/session.rs`. The same rule applies to the other crates. Paths starting with `crates/` are in full.

- **The threshold.** Launch looks up the model window and supplies the same calculation for a model change (`code/launch.rs:1177-1182`, `code/launch.rs:1548-1551`).
  Automatic compaction defaults to on. An optional `autoCompactWindow` is clamped to 100,000 through 1,000,000 tokens (`config/settings.rs:61-62`, `config/settings.rs:698-711`).
  The threshold is 85% of the smaller window, rounded down. With no model window or with `autoCompactEnabled` false there is no threshold (`agent/compact.rs:23-42`).
- **What is counted.** Prompt tokens are uncached input, cache writes and cache reads (`protocol/usage.rs:151-157`).
  On success the lead records that count and the number of input messages, `last_ok`. Then it appends the answer and its origin (`agent/session.rs:1484-1509`).
  The threshold check uses only the last measured prompt. It can miss a large new tool result. When it fires, it summarizes the whole flushed history (`agent/session.rs:1217-1235`).
- **A second figure already exists.** `history_size()` adds the estimated size of the messages from `last_ok` onwards to the last measured prompt.
  The estimate is their total serialized bytes divided by three, rounded up. Without a baseline it includes the system blocks and tools too.
  On resume it takes at least that whole estimate until the first new success (`agent/session.rs:825-845`, `agent/size.rs:7-38`).
- **Where the lead stops.** The loop takes inbox events, checks the budget, flushes, checks access and a pending model change, then awaits threshold compaction before building the request (`agent/session.rs:1183-1251`).
  A tool reply goes through `answer_tools`. It collects results in the outbox and queues instructions. The flush puts results before events and places pending instructions (`agent/session.rs:1538-1552`, `agent/session.rs:1968-2021`, `agent/session.rs:1636-1655`, `agent/session.rs:1681-1709`).
  A paused answer is sent on again. The loop takes the resend flag before the budget wait. The turn-start check looks across consecutive assistant replies and also asks who spoke after tool results (`agent/session.rs:1522-1526`, `agent/session.rs:1206-1217`, `agent/session.rs:2638-2679`).
- **Two other ways to compact.** A lead can recover from overflow once before another success. It awaits a summary of just the last successful input, even without a threshold. On a trial model, undoing the switch takes priority (`agent/session.rs:1414-1469`).
  The model warning offers `c`. A change can require compaction on the old model even if the history fits. The lead checks the size again afterwards. A new destination needs confirmation and a turn start (`tui/models.rs:362-373`, `tui/commands.rs:361-379`, `agent/session.rs:916-936`, `agent/session.rs:954-1011`).
  Standalone `/compact` only prints a note (`tui/commands.rs:206-211`).
- **The request.** The lead sends the same system blocks, tools, settings and session key. It copies the first `n` messages and their origins, then adds one user instruction with no origin. The summary does not stream to the chat (`agent/session.rs:1241-1251`, `agent/session.rs:1742-1774`, `agent/compact.rs:10-21`).
  The request owns its data. The client can be shared. The request still passes the check for secrets (`provider/provider.rs:22-38`, `provider/provider.rs:90-104`, `agent/scanning.rs:40-55`).
- **Acceptance.** There is one attempt. The reply must end with `EndTurn`, have nonblank text, have no tool call and use fewer than half the prompt tokens as output.
  A persistent failure suppresses threshold compaction for this session. Requested failures, retryable errors and plan stops are exceptions (`agent/session.rs:1715-1727`, `agent/session.rs:1775-1844`, `provider/errors.rs:24-35`).
- **Replacement.** The lead redacts the replacement and logs it before the splice. It resets the measured count and `last_ok`, then publishes a size. Live work and replay use the same splice for history, origins and instruction positions (`agent/session.rs:1845-1888`, `agent/rebuild.rs:415-429`).
  Only delegation supplies a supervisor. It folds the current plan, omits tasks of retracted steps and wraps the latest report notes afresh. An unreadable journal can reject the operation (`code/launch.rs:1422-1432`, `supervisor/compactor.rs:18-114`).
- **The log.** Starts and replacements carry a message count. Successes and errors have no compaction id (`protocol/event.rs:279-289`, `protocol/event.rs:306-322`, `protocol/event.rs:344-356`).
  Replay remembers one count. A history message or provider error clears it. The next answer with the expected extra message is treated as a summary. Only ordinary answers advance the turn limit and measurement (`agent/rebuild.rs:240-287`, `agent/rebuild.rs:297-341`).
  Successful requests rebuild in log order. The prefix blob holds the tools and system blocks alone (`agent/rebuild.rs:86-125`, `provider/prefix.rs:44-50`).
- **The store.** Schema 3 covers the root. Each record has its own minimum version. Append returns the synced sequence number. A newer root or committed line is refused, even when the line parses (`store/schema.rs:11-19`, `store/schema.rs:57-93`, `store/log.rs:35-68`, `store/jsonl.rs:172-209`).
- **Spend.** Attempts charge before logging. Plan use counts reported tokens at zero dollars (`agent/session.rs:1291-1310`, `agent/session.rs:1484-1496`, `agent/session.rs:1784-1817`, `agent/session.rs:2503-2534`).
  The lead's meter is the session ceiling. Meters check spend up the chain and hold no reservations (`code/launch.rs:1211-1212`, `agent/meter.rs:17-23`, `agent/meter.rs:85-109`).
  A dropped stream can leave no usage to charge (`agent/session.rs:1375-1382`). Reopening loads known spend and the plan flag into the session meter. Replay restores the lead's own spend separately (`code/launch.rs:1590-1624`, `agent/rebuild.rs:49-83`, `agent/rebuild.rs:166-178`).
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

- Each call has its matching result in the following user message. Check all replies in a consecutive run of assistant messages. No result can be left on the far side of the cut from its call.
- There is no open tool batch. A logged individual result does not suffice. A user message containing just results is enough once all are present.
  Keep the extra human-input test in `at_turn_start` for a change of destination.
- Skip installation on every resend. In particular, never splice into a paused continuation. Preserve the resend flag across the budget wait by consuming it only after the check passes. Keep a request fixed throughout its retries.
  Overflow recovery is a separate decision after a refusal and before setting up the retry. Part 3 gives the order.

**Count growth before sending.** Call the existing `history_size()` after the flush and any switch. Compare it with the current `compact_at` using `>=`.
It counts the last answer, every tool result, the person's new text, runtime events and instructions exactly once.
Keep the guards for a resend and a persistent failure. Require a previous successful input (`last_ok > 0`), including one restored on resume.
This avoids summarizing the very first prompt or immediately summarizing a replacement again. A size estimate cannot guarantee a fit.

**One source for the display.** Give the session a context reading with a token count and a measured or estimated mark.
Send it on the live channel. Reserve `TurnDone` and the transcript's `attempt_done` for ordinary answers. Summary charges still update the meter.

| When | Reading |
|---|---|
| Before the first answer | Keep the initial display. No prior answer. |
| An ordinary answer reports its prompt | Show that measurement. The reply belongs to the next request's estimate. |
| The next input is flushed, or an unanswered turn is interrupted | Publish `history_size()` for the current history. Mark it estimated. Do the same before a blocking wait and on rejection or cancellation. |
| A summary starts, finishes or is discarded | Its usage never sets context. Keep following ordinary work. |
| A replacement commits | Immediately show the whole estimate including the tail. Further additions update it. Only an ordinary measurement clears the mark. |
| Resume | Seed the first frame from the opened session after call repair. Use its conservative estimate, even if the log ends in a start, a summary or a replacement. |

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

| Acceptance test | What it proves |
|---|---|
| `blocking_summary_round_trips` | Compare the three blocking paths with their existing requests, origins, instructions, charges and replay. Check the full cut for threshold and requested, the shorter cut for overflow. |
| `threshold_counts_a_large_result` | A low measured prompt plus one tool result reaches the threshold. Compact before sending. One token below does not fire. Check the first prompt, disabled and unknown windows too. |
| `context_tracks_the_installed_history` | Hold the ordinary reply after install. Check the whole estimate, highlight, both displays and the next measurement. Refuse and reject a summary without showing its count. |
| `interrupted_compaction_restores_context` | Interrupt in the summary after a flush and again just after a successful splice. Reopen each log. Check the first frame, repaired results and model warning in each case. |
| `only_complete_tool_rounds_can_be_cut` | Allow results alone. Hold back one of several results, put a call in an earlier paused reply and pause for budget during a resend. No split or splice on the resend. |

### Cost and dependencies

About 700 changed lines with tests. No new provider request in the split itself. Counting new messages can move a blocking request earlier.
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
| `ProviderError` | Carry the same link on a summary error, including one without usage. Keep the actual requested model, attempt, class, redacted message, billing and reported usage. This ends the job. |
| `HistoryReplaced` | Link to the id. Keep `messages = n` and the final redacted message. This ends the job and commits the only splice. |
| `CompactionClosed` | Give the id and one of `Rejected`, `Cancelled` or `Discarded` when there is no error record or install to end the job. No usage on this record. |

Use `Rejected` for an unacceptable reply or failed installation checks, `Cancelled` for an abandoned stream without a terminal result and `Discarded` for a finished summary set aside.
One start has at most one provider outcome and one ending. Keep credentials and client objects out of the log.

**One reader for the distinction.** Share the classification in the agent crate with request replay, resume, statistics, transcript and task panel.
Track the open id and cut. Ordinary events leave them alone. A tagged outcome must name the same start and cut.
Only appends can occur before the job ends. The first `n` messages and origins are therefore still available even after several ordinary answers.
Rebuild the summary from them, the instruction and its empty origin, the recorded settings, prefix blob and session key.
Check `message_count == n + 1` for consistency only. Return successful requests in log order, which can differ from send order. Errors add no successful request.

An ordinary answer still appends exactly once. A summary never clears pending tool results, increments `max_turns` usage, changes `last_ok`, supplies an origin for later answers or sets the measurement.
Ignore background starts and linked outcomes when grouping transcript answers. In particular an error must not close the lead's current text.
Ignore summary `EndTurn` when reconstructing the task panel's last prompt boundary. Only the replacement gives the transcript its success line.

**Money and statistics.** Keep one charge per successful request or billed failure. Attribute summaries to the captured provider and model.
Keep plan tokens in the plan tally. Count successful summaries in the statistics turn total. Put metered summary charges in both total spend and its `compaction_usd` breakdown, including unused ones.
Preserve unknown cost if a billed error has no price. Do not add the breakdown back to the total.
Leave the ordinary tool caller and the previous ordinary request for cache comparisons alone when an overlapping summary completes.

Count linked replacements as `compactions`. Count linked errors and rejections as `compactions_failed`.
An open, cancelled or discarded job counts as neither. Show the summary cost in statistics even if the only paid summary was discarded.
Keep the existing output fields. No new bill on close, install or resume.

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
| Linked error or close | Keep history and any reported charge. There is no live job to restart. |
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
| `resume_at_each_compaction_record` | Cut the log after each row above and in the last line. Check history, positions, origins, context and spend. No uninstalled work survives. Refuse mismatched and duplicate links. |
| `legacy_and_linked_compactions_share_a_log` | Upgrade a version 3 store, replay old successes and interruptions, then append new records. Preserve old bytes and ordinary field sets. Test refusal by a version 3 reader and rejection of a future version. |

### Cost and dependencies

About 900 changed lines with tests. Depends on part 1. The log gains links and an ending for unused work. No second copy of the snapshot.
Update the field checks for summary records only (`crates/fusor-agent/tests/lead_loop.rs:1165-1197`). Keep the ordinary records pinned.

---

## 3. Prepare in the background

### Today

The lead owns the summary stream until it ends. A person can type, and sidekicks can finish work, but the lead cannot send another request.
The hardest case to exercise is a slow summary. The held provider lets the oldest stream through first. A scripted error can return before reaching the hold (`agent/fake.rs:114-124`, `agent/fake.rs:146-200`).

### Design

**When to start.** Call the existing hard threshold `T`. The start is `S = ceil(9 × T / 10)`, or `T - floor(T / 10)`.
For a window of 1,000,000 tokens with no smaller cap, `T` is 850,000 and `S` is 765,000.
These are trigger points. They say nothing about how long a summary takes.

1. After charging and logging a successful ordinary turn, check `history_size() >= S`. Do this before entering `Pause::EndTurn` or answering tools.
   Start even if the person might never type again. Do not start if the run is known to be ending, for example a final answer with no inbox or the last allowed turn.
2. Check again after the next flush. A tool result or a message can cross either line in one step.
   If the size jumps straight to or past `T` with no job, take the blocking path. Between `S` and `T` the flush can start the job before the next ordinary send.
3. Require a lead, an active threshold, a safe cut and an empty job slot. Apply a pending key before starting.
   Skip a resend, a persistent threshold failure, an unresolved access stop and the budget cases below. Do not start from a summary, a failed request or replay.
   Never poll an idle session for more work.

**What to copy.** Freeze `n = last_ok` for this job. Use the input of that successful request, before its assistant reply.
It is a prefix the provider just accepted. Its bytes can still be warm. The extra instruction may still fail to fit.
The reply can already contain calls whose results do not exist. Keeping the whole reply in the tail keeps those calls with their results.
A later ordinary success moves the session's `last_ok`. It never moves the job's `n`.
If that input ended inside a paused exchange or left a call open, wait for another eligible input.

Take the request and client from part 1. Keep the id, cut and a session counter for the current history and access.
Advance this generation on a splice or an effective change of model, provider, client or access, including an undo.
Ordinary appends leave it alone. Record the generation at send time alongside the successful input.
Only start from a `last_ok` sent in the current generation of this run. Switching away and back cannot revive an old input.
Do not freeze the plan, task notes, outbox or a copy of the future tail.

**Who owns the job.** The lead has one slot, empty, running or ready.
It logs the start and gives the worker a cancellation signal of its own under the run, independent of the turn interrupt.
The worker owns the private stream and its accounting. It has no mutable session, tools to execute, inbox to drain or authority to replace history.
No lock on the lead spans a provider call.

The worker records the attempt through the same session store and live lock as the lead. It can do so while the lead is waiting for input.
Only a logged, validated reply can become ready. Keep the text and cut, then release the request copy.
A completed result can wait in the job handle. Check it without waiting at a boundary. When a wait is required, race that handle against the turn and run signals.
Keep the handle in the slot if the turn is interrupted. A finished worker can request a redraw of the cost without sending `TurnDone`.
Readiness alone never wakes the model, restarts an interrupted turn or installs into an idle chat.

**The next request.** At the boundary in part 1, settle pending access and model decisions as below.
Check the slot immediately before building the ordinary request. A result that arrives after this check waits for the next boundary.
There is no change to a request already being built, streamed or retried.

| State at the check | Below `T` | At or above `T` |
|---|---|---|
| Ready and usable | Install now. | Install now. |
| Running and compatible | Send the ordinary request on the intact history. | Wait interruptibly for that job. Its result is this boundary's compaction attempt. |
| No usable job | Continue. Start only if eligible. | Run today's blocking threshold path once, subject to its usual guards. |

Before installing, check the id, generation, actual client, model, access, aligned origins and both ends of the cut again.
Rebuild the supervisor blocks **now**, even if the job finished while the chat was idle.
A completed sidekick's latest report belongs in fresh envelopes. A retracted step must not come back as active.
Preserve the actual delivery in the tail too. A result still in the inbox follows the normal delivery rules. Never drain it twice.

Estimate the proposed request with its system blocks, tools, replacement and entire tail.
If a prepared replacement would still reach `T`, set it aside as unusable. Never drop tail messages to make it fit.
Check for interruption just before the replacement append. Finish a committed splice even if the interrupt wins immediately afterwards.
There is at most one install and no second summary after waiting at the same boundary.

**An example.** The successful request carried `P`. Its answer calls a tool. While the summary of `P` runs, the tool finishes and the lead answers again.
The person sends another message. The next flush finds the summary ready.

```text
summary request   P                 + instruction
ordinary request  P                 + call + result
next request      summary of P      + call + result + answer + new message
```

The last line starts with the full replacement from part 1. The four messages after it keep their exact content, order and origins.

**Why install as soon as it is ready.** Replacing the first messages changes the conversation prefix even for an unchanged tail.
Expect a cold conversation write sooner. The system blocks and tools may still be warm.
Installing early stops rereading a very large prefix on every turn and leaves a smaller tail.
Holding until the threshold would keep the warm prefix longer. Fusor has not measured the balance.

**Overflow.** First handle a refused trial as today. Undo the switch and resend on the old model.
For an ordinary overflow, use the existing lead-only, once-before-success guard. Require a previous successful input.
The refused request has finished. Its history is already flushed. Do not take more inbox events.
At this recovery boundary install a usable ready job, or wait interruptibly for a compatible running one, even below `T`.
With neither, use the existing blocking overflow summary of `last_ok`, provided that cut is safe.
Only after installation set up the resend. Keep the exact unsummarized tail of the refused request.

A failed recovery or second overflow ends the turn. An interrupted wait or plan stop leaves the recovery attempt available as today.
A refusal during a `PauseTurn` continuation cannot be repaired by splicing into it. If the trial undo did not resolve it, return overflow.
Keep that continuation distinct from a retry after a completed recovery.

**Changing model or access.** Recheck a pending key before each new request and before committing an install. Keep one client through a retry group.
Use the captured price, access and provider for a late outcome, even if the lead is now elsewhere.

| Event | Running job | Ready job |
|---|---|---|
| A `/model` choice is queued, cancelled, refused or still waiting for a confirmed turn start | The lead has not changed. Keep the job. | Still eligible on the same lead. |
| The change requires compaction first | Wait for the compatible job on the old model. With no usable job use the old blocking requested path. | Install on the old model. Recheck the destination limit including the tail. |
| A model or provider changes without needing compaction, or a trial is undone | Invalidate, cancel and collect the old job before switching. | Discard before switching. Switching back cannot revive it. |
| The person chooses a key for a provider using the plan | Cancel the old plan job, including one started before a sidekick's stop. | Discard the plan result. A key request must stand on its own. |
| ChatGPT reports `PlanLimit` or `SignInEnded` for that access | Invalidate the plan job. Record its own error if it reported the stop. Otherwise cancel and collect it. | Discard. No install after that stop, even if access is later restored. |

Keep the confirmation and turn-start checks on the history before any requested splice. Recheck the exact pending choice after a wait.
A cancelled choice cannot switch the model. An already committed splice stands. A replacement choice gets its own fit and consent checks.
If the requested attempt fails or the destination still does not fit, stay on the old model. Do not start another summary in that pass.

A speculative plan refusal alone ends the job. Suppress new preparation on that access until a subsequent ordinary request succeeds or the person changes access.
Do not resend an unrelated foreground request. Honor a stop on the lead's own request through the existing chat pause or unattended outcome.
A requested summary stop drops its switch. A threshold summary stop keeps the history. Overflow recovery uses the existing plan-stop wait.
A plan limit can offer a key only through the existing confirmation. An ended sign-in never chooses a key. A late plan failure cannot stop work already moved to a key.
For shared plan access, check the supervisor's stop sequence as well as the client. A stop followed by a reopen still invalidates old work (`supervisor/plan_access.rs:15-23`, `supervisor/plan_access.rs:41-63`).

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
Record no second start for a wait. Keep the job handle, generation and ready state in memory only.
Before `SessionEnded` on every exit, including failure, stop any outstanding worker, collect its accounting and close unused work while the session lock is still held.
Cancel the provider wait locally. Do not wait for a new remote reply just to quit. A forced exit has the crash semantics of part 2.

### Failure modes

- **Failure before the threshold.** Keep the foreground running. After a transient error allow another early attempt only after a later successful ordinary request.
  After a persistent rejection suppress speculation until the next successful install or model change. Leave the normal blocking fallback available.
- **Failure during a required wait.** Treat it as the one threshold, overflow or requested attempt, with that path's existing failure policy. Never race it or immediately pay for a second attempt.
  If a job was already unusable when the boundary was reached, take the blocking path instead.
- **Stale work.** Check generation and access again after any wait. A cancellation or discard cannot erase a reported charge. Collect the old handle before freeing the slot.
- **Missing state or a write failure.** Reject the replacement if the supervisor cannot rebuild its state. A store failure is fatal.
  Signal the lead even while idle, stop further sends and retries, and finish accounting. A failed append can leave live spend that replay cannot recover.
- **No usage returned.** A provider may bill a stream dropped before it reported usage. Record the cancellation. Do not invent tokens, a price or a refund.

### Tests

**Hold the right stream.** Give the held provider a gate per request and a notification when that request arrives.
Assign its script entry, request index and gate together. Let a test choose separate summary and ordinary scripts so scheduling cannot swap the replies.
Support release by index, including a held error with usage. Keep the oldest-first helper for serial tests.
Wait for observed requests, results and log records. Do not use sleeps to decide which request finished first.

| Acceptance test | What it proves |
|---|---|
| `preparation_starts_before_idle` | Test just below, at and above the start, and an early crossing on flush. Complete and charge a summary while waiting for the person. No wake, splice or notice until the next request. |
| `two_turns_pass_a_held_summary` | Hold the summary across two ordinary turns and a tool round. Release it below the threshold. Compare the snapshot, each subsequent message and origin, replay, spend and the single install line. |
| `ready_during_tools_or_resend_waits` | Finish between two tool results and during a paused resend. Install only after the next complete flush. Check instructions on both sides of the cut. |
| `install_reads_the_current_plan` | Finish a sidekick, change the active plan and retract a step after the snapshot. Check fresh notes, omitted tasks, retained event and rejection on an unreadable journal. |
| `hard_threshold_joins_one_job` | Cross with one large result. Observe no second send. Interrupt the wait, replace the message and continue. Also test no job, an unusable tail and a failure during the wait. |
| `overflow_joins_before_retry` | Refuse an ordinary send while a job runs. Join it, retry once with the tail, then fail a second overflow. Exercise a ready job, no job, interruption, paused continuation and trial undo. |
| `switch_invalidates_old_work` | Switch model and provider with running and ready jobs. Exercise compact-first, cancelled and replaced choices, a destination too small, plan limit, ended sign-in and confirmed key use. Bill only the original access. |
| `one_request_fits_the_ceiling` | Give the lead, then its parent, room for only one call. No speculative send. Check a blocking charge prevents the next send or retry when exhausted. |
| `every_exit_collects_the_job` | Exercise both columns of the action table, idle Esc, a queued replacement and an ordinary end. No leak, late append, duplicate charge or reuse across sessions. Race completion with cancellation and break the log after payment. |
| `unattended_compaction_stays_quiet` | Compare text and JSON output with a serial run. Only the log stream exposes job events. Check cancellation and reported totals. |

### Cost and dependencies

About 1,300 changed lines with tests. Depends on parts 1 and 2.
One extra request can be in flight. The snapshot holds a copy of a large input until the request finishes.
An unused summary can cost a prompt read, any new writes and the output. A second summary after a restart can cost all three again.

---

## Build order

Each part can ship on its own once its predecessors have landed. Estimates include tests and count changed lines.

| Order | Part | Lines | What can ship |
|---|---|---:|---|
| 1 | Prepare and install | 700 | Blocking calls, corrected size checks and display. Same log. |
| 2 | Identity | 900 | Serial calls with versioned records. Every reader can handle overlap. |
| 3 | Background execution | 1,300 | One job per eligible lead. Keep the serial path for fallback and capped runs. |
| | Total | 2,900 | |

## Out of scope

- **Sidekick compaction.** Sidekicks still do not compact. Their step clocks, slots, budget shares and duty to finish with `Report` need a separate decision about what waits and who pays.
- **Standalone `/compact`.** It does not come for free. It needs a command that reaches an idle lead and rules for a pending job without a model change. Keep the existing `/model` route.
- Another summary model, provider-specific compaction, a different prompt, trimming older tool results or dropping part of the tail.
- Reusing a prepared summary after restart, reserving spend across concurrent requests or recovering usage the provider never reported.

## Proposals for the owner

1. **Where to start.** Use 90% of the existing threshold. Keep the fraction fixed for the first version. Measure how often the lead still has to wait before tuning it.
2. **When to install.** Install at the first safe boundary. Holding until the threshold preserves more warm reads, at the cost of carrying a longer tail.
3. **An off switch.** Keep just `autoCompactEnabled` for now. False disables both automatic paths. Overflow recovery and requested compaction remain. A separate switch would let people keep blocking automatic compaction while declining speculative spend.
4. **Paying for an unused summary.** Accept that cost in an uncapped session to avoid waiting. Count it even on quit or a switch. Keep capped sessions serial.
5. **Reuse after a restart.** Discard in the first version. Revisit only if repeat charges matter enough to justify checking the old prefix, model, access and cut against a reopened session.

## Not settled by reading the code

- How often a summary finishes before the threshold in long sessions, how long the remaining waits are and how much simultaneous traffic slows an ordinary reply.
- How much of the prefix each provider actually reads from cache, and the cost of the first conversation write after installation. A matching system-and-tools hash cannot answer either question.
- How often a paid summary goes unused, what the extra copy costs in memory and how often a large tail makes a prepared result unusable.
- Whether installing early costs less overall than holding. Compare the same workloads with both policies. Record waiting time, input reads and writes, output, unused attempts and total spend. Report plan usage separately.
- What a provider bills after cancellation when the stream supplies no final usage. The session log alone cannot establish it.
