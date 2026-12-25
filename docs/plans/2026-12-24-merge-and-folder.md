# The merge and the change waiting for the folder

Build only items 7 and 8. Keep the two decisions separate. A merge answer
belongs to the reviewed change in the private copy. It grants no additional
permission to write to the folder. The existing rules still decide when to
ask and which files to merge, write or restore. Keep the original requests
to models, charges, journal records and noninteractive output.

## Rulings

- Carry the task title, actual reasons and a bounded preview on the live
  question only. Look up both sides of each listed file by object identity
  in the same comparison that identifies the candidate. Never read the
  checkout for this preview. Preserve the existing cancellation, review
  and answer checks. A replacement gets its own question and draw.
- Show the edit once above the question with paths, counts and line marks.
  Identify unreadable, binary or oversized changes by file. Account for
  empty files, deletions and permission changes. Scan literal text before
  formatting it, including titles, paths, contents and failure details.
  Share the existing byte allowance across the two versions of the listed
  files. Keep each file's diff whole within the edit preview's line limit.
- Use the permission card for the merge, the folder decision and the
  confirmation. Explain each distinct cause for each named file. Say
  what happens in the private copy and what happens in the folder only
  as far as the evidence warrants. Decline immediately on n. Keep the
  separate option to give a reason on the merge question.
- Keep the closed reminder above the draft, with a thin bar, a reason
  and the Tab hint. Count held changes, including those put off until
  later, without counting an operation in progress. Respect read-only
  sessions. Use the need colour for the count and the open question.
- Tab gives the folder decision the input area. Reverting takes a second
  question. Require a draw of the corresponding card before accepting
  its answers. Preserve the draft, the typing pause and the existing
  priority of other questions. Keep the task list and status in their
  usual places. Use the existing height and overflow rules for cards.
- Explain every hold and flag in ordinary words. Keep file lists,
  conflicts, failed steps and partial writes distinct. Use recorded
  writes to explain what a revert would try to restore. Avoid guessing
  the whole change from one flagged file or promising a successful restore.
  A flag can survive a rebase which removed the file from the change.
  Name the change for a file only when the comparison confirms it.
  Check the displayed state again after waiting for a concurrent retry.

## Files

- In fusor-agent, extend approval details for display. In fusor-supervisor,
  build them in queue.rs from the reviewed comparison and its flags.
  Use landing.rs for the confirmed file name and the state check.
- In fusor-tui, use approvals.rs, approvals/display.rs and diff.rs for
  the merge. Use landings.rs and its supporting modules for the reminder,
  questions, details and key handling. Share card.rs and the existing
  rendering, status, app and draw paths. Keep delegation lines and task
  behaviour intact. Remember dismissed titles for questions in panel.rs.
- Update affected unit, integration and terminal expectations and the
  Unreleased section in CHANGELOG.md.

## Tests

Start with failing examples. Check selected files against immutable versions,
multiple causes, unavailable previews, redaction and replacement or withdrawal
while waiting. Check every hold and flag, combined and deferred changes,
failed snapshots, partial writes, conflicts, read-only sessions and keys
read before a redraw. Check the draft, task rows, overflow and status at
60 and 100 columns, 14 rows and very small sizes, with wide text, light
and dark backgrounds, 16 colours and no colour. Keep behavioural assertions.
Compile the terminal suite without running it. Check formatting, both offline
lint configurations and the offline suites for all changed crates.
