# Status rows, /status and /cost

Build items 11 and 19 together. Preserve input editing, the start block,
task list, questions, menu and waiting-change behaviour. Nothing here
changes a permission, a request, an account, a charge or a stored record.

## Rulings

- Use a quieter grey for both lines around the input when the terminal
  reports its background and supports true colour. Use `#4b535d` on dark
  and `#afb8c1` on light. Keep the existing fallback everywhere else.
- Measure both rows and both reports in the cells Ratatui draws, one grapheme
  at a time. Keep each amount whole. If even the amount alone is wider than
  the terminal, wrap the report without losing any digits.
- Fit the state and its longest complete key hint first. Use bold blue for active
  keys, dim words and separators, and dim the entire hint during a pause. Show
  Esc and Enter while working when they apply. Follow the landing question
  when it owns the keys and dim a key while the repeat guard ignores it.
  Keep Ctrl+C in the help text and keep its action.
  Ready stands alone. Leave two or more cells before the right edge facts.
- Read the lead, effort, context and cost from left to right. End at the last
  cell. At 60 columns or fewer start with the short effort, as in the idle
  picture. Otherwise try the long form first. Then lose effort, context, lead
  and finally cost, keeping whole facts. Keep the estimate mark, bold the figure
  at the compaction threshold and say when the window is unknown. Keep metered
  beside the amount. Mark partial spend in the footer and /status, including
  on resume. A reached budget colours the amount and takes Ready's place.
- Put mode first on row two. Give Bypass permissions the full words in bold and
  keep mode ahead of everything else. Use the space before the right-aligned
  sidekick for running scouts, current lead plan access and a pending lead with
  its timing, as in `Next lead GPT-6 Luna next turn`. Shorten or drop notes
  before losing the sidekick and keep the detail in /status.
  Name the next sidekick or say No sidekick. A configured sidekick that cannot
  take new work keeps its name with an off note. Move Sandbox and Auto reviewer
  together to /status, both off and unavailable in this build.
- In /status use four groups, one blank line between them, labels at column 2
  and values and continuations at 17, counting from zero. Stack labels and
  values when the label column would take more than half the window. Keep the
  report in scrollback even when the window is short.
- When a slash command writes a report or note in chat, show the submitted
  line above it, as in `› /status` and `› /cost` in pictures 08a and 08b.
  Use the sent message style and one blank row between blocks. Shorten with
  an ellipsis at the current width. Show /cost as soon as it is requested
  and append the result when it arrives, even if other rows have appeared
  in between.
  Bring a pending resize replay forward for sent messages, commands and
  reports, as for approval cards.
- Use one display function for commands, queued and sent messages, the
  resume list and replay. Check for secrets both before formatting and in
  the final text, including after expanding tabs, joining lines and
  collapsing spaces. Preserve the original input for delivery and recall.
- Leave out this live row for built-ins that open a screen, ask a question
  (including a held landing offered by /land), set a notice outside chat or
  end the session. Show /land when it only lists results.
- For a typed skill or project command, show one redacted line above each
  live question, as in `› /changelog v1.4.0` in picture 03c. Leave one blank
  row between the line and the card. Carry the original text in the approval
  display details. Keep it with the waiting asker, even on a shared card.
  Exclude this display field from grouping, grants, model requests and records.
  Drop the line before shortening the card. If the card needs a full copy
  in scrollback, include the line in that copy once per card.
- Show completed activity above the question. Leave unsent messages out
  of chat history, including earlier messages in the same batch. When the
  question closes, its live line goes with it. Return a refused, failed or
  interrupted command to the draft. Show each sent message once, in the
  same order live and on resume, including after a critic releases an answer.
- Models gives effort, payer and the setting shown at launch. Carry the resolved
  source through resume, changes and undo. Omit missing sources. Include a
  pending lead, the reason for disabled delegation and critic depth or the
  reason it stopped. When the person chooses no sidekick, explain that choice
  even after an earlier plan stop. Say how to choose a sidekick without
  promising that delegation will resume. Name a failed policy reload even
  with no sidekick.
  This session holds context, cost, mode, trust, counts of
  enabled skills and commands, unavailable features, active scouts and plan
  decisions. In Auto mode say who answers requests.
- Where your code goes names each receiving role's destination and model id.
  Include the vendor and route, any change after a switch and all models kept
  by tasks in progress, even on the same provider. Leave a stopped critic out
  of the active routes. Include an earlier review while it can still retry.
  For a configured API base URL, show the provider and the host with its
  port. Omit credentials, path, query and fragment.
  Keep session id and profile last, under For a bug report.
- In /cost show one bold total from this session's records with rows for roles
  and models, including past choices and scouts. Use decimal sums and keep
  at least two places and every significant fraction of a cent so the rows add
  up. Use the task claims to group scouts into one row per model. Distinguish
  identical display names by route after cleaning them. Include the current
  payer even when a previous payer used the same model. Mark the dollar
  total as metered when the plan was used. Keep known portions of incomplete
  sums beside the word Unknown. Mark a model's charge Unknown only when a
  receipt or price is missing. An unused metered model shows zero. A missing
  lead log leaves metered lead and critic amounts unknown. When scouts share
  a model, keep the row partial if any scout's receipt is missing.
- Take the choices and receipt cutoff when the person asks. Read /cost off
  the UI thread, through that time in every log and the journal. Deliver
  each result once to the requesting chat. Keep readable charges on their
  models. Explain missing or unreadable logs, sessions and journals, including
  a lost log after resume and a vanished task that spent no dollars. A queued
  claim alone needs no session yet. When a scout's metadata exists at the
  cutoff but its log starts later, leave it out of that snapshot. Keep
  the known subtotal for other scouts on the same model.
- Compare each step's logs with its latest cumulative spend checkpoint.
  Mark disagreements and show incomplete totals as `Unknown ($X known)`,
  including a known zero. Count every charge the readers return. Add only the excess
  established by the checkpoints, on one `Unattributed` row with no model
  or payer. Count possible overlaps once, even if a later attempt leaves
  the known amount conservative. Leave budget checks and charges alone.
  End with the price date, the interrupted-answer caveat and the pointer
  to /stats. Leave the headless presentation intact.

## Deferred

The existing readers can reject a whole log or journal after one malformed
record. A missing zero-dollar retry can go unnoticed when another attempt
survives, and a broken compaction link can hide a charge. Recovery in these
cases is separate work (findings 3, 5 and 6 from the earlier review).
Also defer the second part of finding 5 in the second review. A truncated
scout log with a surviving end record but no start can make the model
subtotal look complete even when a checkpoint shows more spend.

The review of `abf79068` (rev11e) also leaves three separate issues.

- Formatting can expose secrets in approval arguments and tool
  headers, including on replay. Invalid built-in arguments can also appear
  in notices without a final check (finding 1).
- If a scout has metadata but has yet to write its session start when the
  worker reads it, `/cost` can count its receipt as missing (finding 4).
- Multiple refusals restore drafts in reverse order and leave only the last
  explanation visible (finding 5).

## Files

- In fusor-tui, update status.rs, hint definitions in app.rs and quit.rs, and
  commands.rs with separate report modules. Share styled, wrapping report rows
  through transcript.rs and render.rs. Pass live choices through lib.rs,
  sidekick.rs and the existing model and plan state. Reuse the counts in
  extensions.rs and the provider names in models.rs.
- In fusor-code, use launch.rs and tui_cmd.rs for resolved sources and the
  session summary, with role detail in stats.rs where needed.
- In fusor-store, list logs whose metadata is missing separately. For /cost
  only, use the logged session start to match a child to its parent and task.
- In fusor-agent, carry the display flag for unknown charges on the meter
  and pass the typed line with each skill and shell question. Keep
  `HumanSent` a list of plain texts at the usual delivery point.
  In fusor-supervisor, expose the existing policy reload state for /status.
- Update the status rows and input lines in docs/assets/fusor-startup.svg
  and describe the visible changes under Unreleased in CHANGELOG.md.

## Tests

Start each change with failing examples. Check exact text, cell positions and
styles at 100 and 60 columns, 14 rows, tiny widths, light and dark backgrounds,
16 colours and no colour. Exercise each hint and fit boundary, plan and budget
states, unknown and high context, changes, resume, trust, extension counts,
off reasons, critic depth, task destinations and long paths. Check costs across
roles, model changes, sub-cent amounts, partial prices, plan use, scouts and
read failures. Delay a report across a switch. Lose the lead log. In a
separate test lose one of two scout logs on the same model and step.
Damage a child log and check cumulative checkpoints across steps.
Check the gateway with credentials and IPv6. Preserve existing behavioural
checks and the startup picture comparison. Check command spacing and style,
redaction before and after flattening, recall, a pending resize replay and a
report during a streaming answer. Check a typed skill on both its Skill
and Bash questions, after it ends and on resume. Queue identical commands
with one refused. Check a sidekick question answered or withdrawn ahead of
a skill, an interruption behind it, shared callers and a quiet Read before
the question. Queue `first`, `/ship`, `last` under a Skill ask rule. Interrupt
at the question, discard the draft, clear and resume. With a critic, allow
the command and compare the released answer and batch order live and on
resume. Check the line gives way to the card at 14 rows and goes with a
full copy above a compact card only once. Resize before sending
a skill that needs no question. Check a shared scout model across a start
after the cutoff. Check the /cost row before releasing
a delayed read and the result after another command. Check the skill
question at 100 and 60 columns in the terminal tests. Compile those tests
without running them. Check formatting, both offline lint configurations
and the offline suites of every changed crate.
