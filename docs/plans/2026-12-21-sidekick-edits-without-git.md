# Edits and recovery before the first commit

## The session and its first copy

- In `fusor-git/src/{user_repo,snapshot,lock,harness}.rs`, distinguish a supported checkout, a
  verified unborn branch and a plain folder. Keep discovery read-only. In
  `fusor-code/src/{launch,headless,config_cmd}`, show whether a copy is possible, where history
  will live and which checks are pending. A question alone needs neither a copy nor a landing
  choice. An unsafe project or unavailable copy still allows live questions under the same trust.
- In `fusor-protocol/src/journal.rs` and `fusor-store`, advance the store schema to 6 and keep
  old records readable without rewriting them. Save the canonical root, its device and inode
  and whether there is no repository, an unborn symbolic branch or a checkout. Include the
  Git directory identities where applicable. Add the
  private history path, base, integration ref and landing choice once the copy exists.
- In `fusor-supervisor/src/supervisor.rs`, bind the trusted root to the session. On the first
  private request, check task and storage locations and free space. Take the root lock before
  any common Git directory lock. Reuse `SnapshotSource` for plain folders and unborn branches.
  Keep its exclusions across walks, report counts and honour cancellation. Its bounded walk
  omits unsafe files, links, mounts, nested repositories, secrets, metadata and landing stages.
  Pin even an empty first snapshot above the session's empty commit under
  `folders/<folder>/<session>.git` in private storage. Use the existing feed for committed
  checkouts. Leave the live folder, index, branch and staged files alone.
- Share the session's source across task capture, gates and landing through
  `user_repo/edits.rs` and `snapshot/source/edits.rs`. In `harness/private/omissions.rs`,
  save fingerprints of withheld paths and parents outside the object store. In
  `capture/private/destination.rs`, check rules for proposed names even when no file
  occupies them yet. Show walk counts in `fusor-tui/src/scout.rs` and on standard error.

## From a proposed edit to an accepted change

1. Before another task, merge only the difference from the last synced tree onto integration.
   Keep both a lead's concurrent edits and unlanded work. A conflict blocks a new copy in chat.
   An unattended run records the skipped sync and checks conflicts again at landing.
   Protect omissions, their parents and descendants. Retire an unsafe base and hold affected
   edits. Keep old objects for inspection and undo, outside future checkout history.
2. Pin the integration tip for the task in `fusor-git/src/borrower.rs`. Keep the live root
   protected from worker writes. Capture against that pin with the session's scanner and
   exclusions. Preserve omitted entries. Keep existing path flags and redact review material.
3. In `fusor-supervisor/src/{gates,protected,packet,supervisor}.rs`, run acceptance in fresh
   copies against the task base. Restore protected tests, setup and check configuration in
   the gate tree. A failed check returns evidence for repair. For a passing edit, separate
   preparation of the result from delivery to the lead. Keep the goal, attempt, base, captured
   head and redacted result available at that boundary, including for oversized diffs.
   The lead can reject, request changes or accept. Review with a critic is not built yet.
   It will run in `Supervisor::deliver_edit` after redaction and before `publish`, for both
   the first gated edit and a changed patch. The lead keeps the decision and all checks apply.
4. In `queue.rs`, check approvals, merge against the current tip in order and compare patch
   identity. A different patch goes back for review. Check the resulting tree against the
   integration baseline, journal intent and advance only if the expected tip still matches.

## Landing, recovery and undo

- In `fusor-supervisor/src/{end_run,landing}.rs`, queue each chat merge. In an unattended
  session sync and check the combined result before one final landing. Hold by default or
  on request. For in-place landing, merge onto a fresh snapshot from the chat merge's
  parent or the start of the verified range. Conflicts, pending approvals, changed identities
  and read-only destinations leave the change held with a session and landing address.
- Journal the intended changes and stage nonce in the supervisor before `fusor-git/src/land.rs`
  creates the stage. Recheck identity, parents, nested repositories, exclusions, original content
  and mode or absence for each atomic change. Preserve unrelated files and report partial
  writes. Undo uses the same checks and restores only paths that still match the landed side.
- In `fusor-supervisor/src/{reconcile,resume}.rs` and `fusor-code/src/{history,land_cmd}.rs`, locate
  sessions by saved folder, open each session's own history and validate the original identity
  under lock. Verify each parked task's original base and captured head against fresh
  exclusions before restarting it. List, inspect, reconcile, apply or revert a saved change.
  Compare interrupted writes with both recorded sides and clean only owned stage files.
  Never recreate lost history to resume work. A replaced root, new repository, first commit
  or switched branch prevents further writes. Keep the saved diff available for review in a
  fresh session. Scouting can continue when the root and trust still match.

## Acceptance

Use local fixtures in the Git, supervisor, journal and command suites. Repeat a column rename
in a plain folder and a committed checkout. Check headings and unchanged row values, failed
and passing gates, protected files, ordinary lead review, rejection, changed patches and
concurrent lead edits. Exercise a staged file on an unborn branch. Cover explicit hold,
implicit hold and in-place application, read-only and conflicting destinations, interruption
after a partial write, stage ownership, resume, safe undo, replaced roots, repository creation,
a first commit and branch changes. Check that questions create no copy and old journals open.
