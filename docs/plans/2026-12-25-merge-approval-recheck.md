# Recheck merge approval after rebasing

## Cause

The queue asks about the reviewed change before it rebases. A clean rebase
can put an approved executable bit on different text and keep the same
patch ID. The saved approval key also omits the old side of each file,
so it cannot distinguish two deletions of different contents.

## Ruling

On 25 December 2026 the owner decided that a person's yes covers only
the files as shown. Bind it to each listed path and both Git entries, including
absence, mode and object ID. Keep the existing patch review rule. For a
clean rebase with the same patch ID, ask the same merge question again
if the approved files changed. Explain why and show the new comparison.
Keep the question cancellable. Use the immutable tip and commit passed
to the conditional ref update on every try, within the existing limit.

Apply this rule to a person's remembered answers, including after resume
and during reconciliation. Use the existing journal key, with a distinct
input for the new comparison so an old key cannot prove what was shown.
Do not change which files need permission or give a merge answer any new
effect in the folder.

The owner clarified that `--approve-exec-config` covers every version in
an unattended run. Check for a recorded answer first. A refusal still
wins. If an answer is missing, the flag supplies an up-front yes for
the initial or changed files. Without the flag, park the task. Recovery
uses the original session's flag.

## Files

- Start with the real queue in fusor-supervisor/tests/queue.rs. Check
  approval keys and recovery in the supervisor tests.
- In fusor-supervisor/src/flags.rs and queue.rs, bind approvals to both
  sides and check the merged comparison in the live and recovery paths.
- Carry the explanation on the live request in fusor-agent/src/approval/details.rs
  and show it in fusor-tui/src/approvals/merge.rs. Check landing.rs separately
  for the same cause. Update the Unreleased section of CHANGELOG.md.

## Tests

First reproduce the protected script text edit followed by an approved
mode change. Stop if the old queue cannot merge it without asking again.
Cover combined text and mode changes, deletion, rename, symbolic links,
two approved paths with one change, unchanged files, withdrawal during
the second question, a moving tip, unattended runs, remembered answers,
old records and resume. Check the second preview and the explanation.
Change the script after the first answer and verify up-front approval
live and on recovery, parking without the flag and a recorded refusal
with the flag. For the correction, run formatting, both offline Clippy
configurations and the offline supervisor suite with incremental
compilation off and four build jobs.

## Findings

Before the fix, `making_a_rebased_script_executable_needs_a_second_yes`
found the new text at mode `100755` with only one question for the mode
change. Its preview contained the old text. A rename from `a b/build.rs`
to `ab/build.rs` also kept the same patch ID. Use the merged flags, which
retain the old name and include the new protected path.

The folder has a separate issue. In a temporary test the person chose
Apply, another file conflicted, and the person then edited `build.rs`.
After the conflict cleared, the lead's retry made the new text executable.

- `crates/fusor-supervisor/src/landing.rs:2070–2093,2278–2291` records
  approval of the flags before taking the folder snapshot.
- Lines 2222–2224 and 4526–4537 reuse the flags on retry and reopen.
  Lines 2315–2345 check the new plan for additional flags.
- `crates/fusor-git/src/land.rs:264–268,1541–1543` merges against the
  fresh snapshot and checks the destination against that plan.

Leave this unchanged. The folder decision can precede any write plan.
Binding it to versions would require deciding what the person sees
and approves across conflicts, retries and reopened sessions.
