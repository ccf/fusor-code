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
  Say which files need approval. Count the other paths in the same
  comparison and name as many as fit. Include both ends of a rename.
  Show symbolic link destinations, even if the old file had the same
  contents, and identify Git submodules.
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
  and the Tab hint. Leave one blank row on either side when there is
  room. Give those rows up first. Count held changes, including those
  put off until later, without counting an operation in progress. Respect
  read-only sessions. Use the need colour for the count and the open question.
- Tab gives the folder decision the input area. Reverting takes a second
  question. Require a draw of the corresponding card before accepting
  its answers. Preserve the draft, the typing pause and the existing
  priority of other questions. While the draft is hidden, discard typing,
  paste and submission. Ctrl+C can still interrupt or quit. Keep the
  task list and status in their usual places. Use the existing height
  and overflow rules for cards.
- Explain every hold and flag in ordinary words. Keep file lists,
  conflicts, failed steps and partial writes distinct. Use recorded
  writes to explain what a revert would try to restore. Avoid guessing
  the whole change from one flagged file or promising a successful restore.
  A flag can survive a rebase which removed the file from the change.
  Describe a reason from an earlier version in the past tense. Distinguish
  an absent path from a failed read. Name the change for a file only when
  it is the entire change. Otherwise use the title or count. On v, list
  the files in the comparison, distinguishing deletions, skipped
  submodules and files already written. Keep the full comparison alongside
  the last plan. A plan can skip a matching file or follow a rename. A hold
  before the write intent can leave only a flag for the new name. Show all
  possible names on the card and in the view, including after a retry or
  resume. When names differ, explain that Fusor checks again on Apply.
  Say “earlier version” only when the comparison and any recorded plan
  show that the reason no longer applies.
  Check the displayed state again after waiting for a concurrent retry.
- Bound the confirmation by giving the landing ID and task count. Keep
  the facts and both answers visible at 60×14 however many tasks merged.
  Say what this change wrote. Warn on both Apply and Revert when either
  can release queued changes. List them and their known files on v, up
  to the next hold. Check for arrivals before taking the answer. A changed
  queue or plan needs a fresh draw. In smaller windows use a compact
  confirmation only if it can carry every fact and both answers.
- Keep the merge result in chat. Omit a queue notice when the outcome
  accounts for it right away. Show the notice after five seconds without
  progress, or as soon as a poll detects a failed landing. Let the
  live reminder explain a hold once. On replay and in a read-only chat,
  explain outstanding holds even when the original line fell outside
  the replay window.

## Files

- In fusor-agent, extend approval details for display. In fusor-supervisor,
  build them in queue.rs from the reviewed comparison and its flags.
  Use landing.rs for the complete comparison and the state check.
- In fusor-tui, keep merge-specific preview handling in approvals/merge.rs.
  Use landings.rs and its supporting modules for the reminder,
  questions, details and key handling. Share card.rs and the existing
  rendering, status, app and draw paths. Condense landing notices in
  delegation.rs and panel.rs. Remember dismissed titles for questions.
- Update affected unit, integration and terminal expectations and the
  Unreleased section in CHANGELOG.md.

## Tests

Start with failing examples. Check that the merge question has a `Shown` row
only when the merge includes other files. Check selected files against
immutable versions, multiple causes, unavailable previews, redaction and
replacement or withdrawal while waiting. Check every hold and flag,
combined and deferred changes,
failed snapshots, partial writes, conflicts, read-only sessions and keys
read before a redraw. Check the draft, task rows, overflow and status at
60 and 100 columns, 14 rows and very small sizes, with wide text, light
and dark backgrounds, 16 colours and no colour. Keep behavioural assertions.
Compile the terminal suite without running it. Check formatting, both offline
lint configurations and the offline suites for all changed crates.

## Deferred

- Finding 3 in the last review affects two-row terminals. The reminder
  and status each take a row. After Esc the next draw releases the input
  guard even though it drew no editor. Enter can send the unseen draft,
  paste can change it and Ctrl+C can clear it.
- Finding 5 in the last review affects a symbolic link replacing a binary
  file. The preview classifies the two versions together. A NUL byte or
  invalid UTF-8 in the old file makes both sides binary, so the question
  identifies the link but loses its readable target.
- Finding 2 predates this work. The queue computes the approval key
  from the reviewed paths, modes and objects before rebasing. After a
  clean rebase it compares patch IDs. A mode-only edit can keep the
  same patch ID when another task changed the contents of the file.
  The approved executable bit can then apply to a different blob.
  Checking the approved objects and modes again and asking for a fresh
  review on a mismatch would change when Fusor asks. That decision is
  outside this display change.
- Finding 7, distinguishing whitespace and line endings in the shared
  diff renderer, belongs to the separate renderer work.
- An answer names one landing, and only that landing is compared again
  before it counts. If an earlier hold clears, or a merge arrives while
  the answer runs, a queued change that the card did not name can follow it.
- Quitting while an answer still writes reads the journal once before the
  writing ends. A queued change that lands after that is in the folder and
  the journal, but its last line in the chat says that it is queued.
