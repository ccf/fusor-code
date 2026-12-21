# The sidekick works everywhere

**Status** Proposed, 2026-12-19. Code references are to `e9db73a76cb1b4c017c31d284fb205db9c914b0b`.
Here `git/snapshot.rs` means `crates/fusor-git/src/snapshot.rs`, and likewise for the other crates.

## Summary

The lead can ask a scout to find every promise about a delivery date in a folder of
minutes. The scout decides where to look. The lead checks the quotes and writes the letter.
For help wording a sentence the lead can answer alone.

A scout reads the live folder. An editing sidekick uses a private copy even before the
first commit. Both the lead and a sidekick in a copy can keep a server running. The optional
[critic](2026-12-17-delegation-next.md#b6-a-critic-for-finished-work) can review the goal
and redacted diff for prose, data or code. A question alone needs no critic call.

## Where delegation works

**Today.** The nearest ancestor with `.git`, starting in the working directory, sets the
root. Otherwise the working directory does (`config/paths.rs:22-42`). Delegation needs a commit
(`git/user_repo.rs:67-119,122-177`). In a plain folder or before the first commit, chat,
`-p` and `fusor config` all show the sidekick as unavailable. Failure to make the private
repository or first snapshot also loses queries (`code/launch.rs:870-906,1545-1586,1630-1648`,
`code/headless.rs:853-915,1011-1045`, `code/config_cmd/resolve.rs:117-134`).

**Proposed.** In any trusted folder choose the roles, check access and prices, and share the
session budget. Honour `--no-delegate` and a sidekick set to `none`. A solo lead needs no
private copy (`code/launch.rs:1200-1217,1342-1360`, `supervisor/limits.rs:35-37`).
When Git, space or a safe copy is unavailable, the sidekick can still scout.

Keep folder trust, the checks on settings and new rules, and exclusions from
`~/.fusor/fusorignore` and `.fusorignore` (`git/fusorignore.rs:1-15`). Home and its ancestors,
including `/`, are too broad to trust. Chat there runs the lead alone. In `-p` use `--no-trust`
or start in a narrower trusted folder. An untrusted folder can hide more paths but gains no settings, delegation
or persistent commands (`config/trust.rs:252-265`, `code/first_run.rs:433-458,467-489,523-565`,
`code/launch.rs:875-892,1407-1424,1545-1547`).

Today `-p` needs a landing choice unless given `--no-delegate` or `--no-trust`
(`code/launch.rs:708-728`). Let a question run without that choice. If the lead delegates
edits without a choice, hold them for the person. The lead's own permissions stay the same.

## The sidekick as a scout

### What a query does today

The lead hands off an active, non-sensitive plan step. An edit needs an acceptance command.
A query takes none but still needs free space and a worker policy. File hints are starting
points (`supervisor/tools.rs:325-344,371-402`, `supervisor/admit.rs:40-119`, `protocol/task.rs:186-214`).
Both kinds can read, search, retrieve stored output, edit, run commands and report. Commands
start in a copy of the integration tip with filtered credentials and private caches
(`supervisor/supervisor.rs:1268-1296,1795-1825,1978-2019`, `tools/registry.rs:22-65`, `tools/task_env.rs:77-108`).

The worker inherits the lead's mode and rules plus the brief's denials. Its root moves to
the copy. Ordinary edits there can proceed outside plan mode. The person's tree, its Git
files, settings directories and other tasks are protected from writes. Reads within the
task and non-secret reads in listed toolchain directories need no extra question. Other
outside reads, working directories and command operands need a person even in bypass mode
and fail unattended (`policy/worker.rs:4-26,48-63,109-157`, `policy/evaluate.rs:990-1014,1073-1094,4533-4539`).

A completed query discards edits. Findings must quote the stated lines of a regular text
file at the base commit. Fusor drops invalid and excess findings. Outside files and live
output cannot supply those citations (`supervisor/task.rs:297-305`,
`supervisor/citations.rs:3-9,35-43,173-188`, `supervisor/supervisor.rs:2279-2292,2313-2345,3095-3111`).

### Which question is the lead asking?

**Default to a live scout.** Start a sidekick session in the person's working directory
with the lead's project root, a question and a budget. It chooses files, searches and
read-only commands. It can read any path the lead may read, including outside the folder.
It can change nothing. Use the lead's live environment with the usual credential filtering.
Keep the plan, journal and spending limits independent of Git, snapshots and checkouts.

**Use a private query** for a proposed change when a copy exists. To check how a new
column is used before it lands, pin the proposed version as the query's base. Discard
edits and check quotes against that commit. Show which version the sidekick examined.

### The scout's permissions

**The scout needs no change to `fusor-policy`.** The supervisor can copy a policy and set
its mode, roots, rules and optional worker limits through the public interface
(`policy/lib.rs:170-185`, `policy/evaluate.rs:96-122,153-188`).

- Copy the lead's effective policy at each call, including grants, exclusions and unattended
  status. Add the brief's denials. Leave worker limits unset. They add the outside-folder
  question a lead does not have (`policy/evaluate.rs:4090-4178`). Set plan mode after each
  refresh. Take the stricter of the plan and lead decisions so `dontAsk` still applies
  (`policy/overlay.rs:72-124`, `policy/evaluate.rs:1073-1094`, `supervisor/approvals.rs:414-442`).
- Use the full plan check. Every part of the command must pass the read-only classification
  in both the shell parser and the strict lexer. Allow rules cannot override this or enable edits
  (`policy/evaluate.rs:1197-1235,1958-1978,4208-4210`). Show any permission question as
  the scout's, with the path or command and directory.
- Give the session only reads, searches, its stored output, commands and reporting.
  With worker limits unset, reporting loses its default permission and lead controls
  would be eligible. Omit those controls and add a session rule allowing reports, subject
  to explicit ask and deny rules (`policy/evaluate.rs:1041-1058,4280-4286,4725-4751`).

The scout can read installed versions from package records, check a service's status file
and take the tail of a live log. The classifier covers specific commands and options.
Direct queries to package or service managers outside that set would require extending
the shared classification (`policy/readonly.rs:5-50,213-233`). Plan mode checks command
text. This build has no operating-system sandbox to guarantee what a program actually
does (`policy/lib.rs:3-22`, `code/launch.rs:789-805`).

### Evidence and the lead's instructions

Allow live observations in place of the commit required in a task and result today
(`protocol/task.rs:286-292,347-354`). Keep old records readable. For each read or command
save the redacted text the scout saw in the private session, with an id for this attempt,
source, time, digest, line range and omissions. Include command, directory, exit status
and cuts. Bound evidence by the query and output limits (`supervisor/limits.rs:62-67,98-99`,
`tools/cap.rs:15-31`). Redact before storage and scan every outgoing request for known
secrets (`agent/session.rs:2116-2126`, `agent/scanning.rs:19-20,40-56`).

Match each finding's id, lines and exact quote against saved evidence. Drop mismatches,
quotes across cuts and withdrawn results. Compare file identity and digest at delivery.
Flag stale or incomplete evidence. A partial search cannot prove absence. Treat excerpts
and reports as untrusted text. The lead checks the inference and repeats a live check when
freshness matters. On resume show dated results without rerunning commands.

Replace the checkout assumption for scouts (`crates/fusor-agent/prompts/sidekick.md:1-8`).
Add this advice to the lead's instructions (`crates/fusor-agent/prompts/delegation.md:3-9`).

> Ask a scout a question you can check. Let it find the sources and quote them. Use a
> private query for a proposed change. Keep quick lookups, sensitive work, decisions and
> the final answer yourself. Give an editing sidekick a check that shows the work is done.
> It's fine to do the whole job yourself.

## Edits without Git history

### What Git does today

1. **History.** Fusor refreshes branches and the checkout's `HEAD` under a landing lock.
   The common Git directory identifies the lock and private bare copy
   (`git/harness.rs:120-160,226-246,1057-1075`, `git/user_repo.rs:194-219`, `git/lock.rs:1-3`).
2. **Snapshots.** Fusor walks the live folder and commits the result privately above
   `HEAD` without using the person's index. It already captures eligible **untracked files**.
   Git ignores and secret names exclude new files. Tracked files generally survive Git
   ignores. Hidden or converted paths keep base entries where present. Only task capture
   scans streamed content for secrets (`git/snapshot.rs:1-3,40-61,125-180`,
   `git/capture.rs:5-19,1668-1697,1731-1768,1946-1972`).
3. **Private copies.** The first snapshot starts the integration branch. Before each task
   Fusor tries to merge intervening changes. A conflict blocks the task in chat and skips
   the sync in `-p`. The checkout pins the tip, borrows objects and omits hidden paths from
   its history. Capture uses the original base (`supervisor/supervisor.rs:506-529,1268-1296,1549-1638`,
   `git/borrower.rs:80-105,137-165`, `git/snapshot.rs:159-180`).
4. **Gates.** Acceptance commands must pass in fresh copies, compared with the task base
   or the integration tip at merge. When needed, a temporary gate commit restores protected
   tests, setup and check settings to their base state (`supervisor/gates.rs:68-70,263-305,343-366`,
   `supervisor/protected.rs:273-299`).
5. **Integration.** The queue checks approvals and applies each accepted change in order
   with a three-way merge. A changed patch id triggers another review. Fusor checks the
   result, records intent and advances the private branch only if the tip still matches
   (`supervisor/queue.rs:1-24`).
6. **Landing.** Chat queues each merge. An unattended run checks the combined work at the
   end and lands once or holds it. Fusor checks holds and branch identity, merges onto a
   fresh snapshot and journals the writes. It stages and verifies files without moving
   the person's branch. Private commits record the sync and any revert
   (`supervisor/landing.rs:1-30,148-176,3016-3020,3651-3699`, `supervisor/end_run.rs:1-20`,
   `git/land.rs:1-33,224-240`).

### Where to keep history

Choose **private history outside the folder**. It costs storage and a bounded walk, but
preserves review and undo. Offering to initialise a repository writes Git metadata and
still leaves the first commit to the person. Queries alone avoid a copy but leave every
edit to the lead.

On the first delegated edit use the supported checkout if there is one. In a plain folder
or on a verified unborn branch create a bare repository under
`~/.fusor/folders/<folder>/<session>.git`, respecting the person's Fusor home. Start with a
private empty commit in place of the fetch. The first snapshot, even if empty, starts
integration. Merge only the difference from the last synced snapshot on each later walk.

Keep the real folder protected from worker writes. Reuse capture, gates, review, queue,
redaction and holds for protected paths and secrets (`supervisor/packet.rs:72-88`,
`supervisor/queue.rs:167-188`). For a column rename, check headings and unchanged row values.

### Making the copy

Fusor trusts processes running as the same user to leave its owner-only storage
(`~/.fusor` by default) intact. Pinned directory descriptors guard against accidents and
stale links, but such a process can still redirect Git's writes into the project by swapping
an object directory inside the session or temporary rules repository.

Fusor rechecks rules before publishing to catch ordinary edits by an editor or tool during
capture. It cannot guarantee consistency if another process running as the same user
precisely times swaps of rule files or the capture root. A refused snapshot of a committed
checkout or a refused task capture may leave unreferenced Git objects that Git removes
during normal cleanup.

- Key the folder by canonical path and check device and inode. Keep storage private. Check
  for overlap between the folder, storage and task directories before and after creation,
  including aliases (`config/paths.rs:60-92`). Preparing history writes nothing in the folder.
- Verify an unborn branch's symbolic name and missing target. Keep all repository checks
  and leave staged work and Git metadata alone. A damaged or unsupported repository still
  permits live scouting.
- Walk from an open directory without following links. Skip links, special files, mount
  crossings, Git metadata, landing stages and whole nested repositories. Today's walk
  includes embedded repositories as plain files (`git/capture.rs:5-16`).
- On every walk treat each path as new for exclusions. Apply personal and folder Fusor
  exclusions, Git ignores and excludes, and attribute rules as data. Keep earlier exclusions.
  An unsafe rules read stops the snapshot (`git/fusorignore.rs:1-15`, `git/user_repo.rs:223-260`).
  Skip secret names before reading. Scan the exact bytes and path before storing. Omit hits.
- Show progress and allow cancellation for large folders. Reuse unchanged objects and check
  free space on both volumes. Skip files over 100 MiB before reading. At the 1 GiB stream
  or 1,000,000 entry limit, discard any incomplete snapshot and suggest a smaller folder
  (`git/capture.rs:47-58,68-77,90-104,1887-1899`). Scouting continues.
- Record omissions separately. A skipped file still occupies its path. Protect it and its
  parents from replacement. If a copied path becomes unsafe, retire that base, hold affected
  work and keep its contents out of future checkouts and their history. Retain objects for
  resume, holds and undo until the last referring session is removed.

### Landing without a branch

Today the journal expects a branch or detached commit, resume needs the integration branch
and listing landings requires repository discovery (`protocol/journal.rs:110-116,270-281,383-390`,
`supervisor/resume.rs:111-144`, `code/land_cmd.rs:36-46,132-148`). Record the root identity
and “no repository” or the unborn branch and Git directory identity. Add private history,
base and integration branch when created. Keep old journals readable.

Lock the root before any repository lock. Recheck identity and repository state at sync,
resume, landing, undo and just before writing. If the folder becomes a repository, the first
commit arrives, the branch changes or the root moves, hold outstanding edits. Show the saved
diff for review against the new base in a fresh session. Scouting can continue under the
same root and trust.

Merge onto a fresh snapshot using the merge's parent in chat or the start of the verified
range in `-p` (`supervisor/landing.rs:26-30,1541-1563`). After final checks `--land hold`
saves the result and `--land in-place` applies it. Conflicts, protected paths awaiting
approval and read-only folders leave the work held with an address.

Journal intent before creating the temporary landing stage. At each atomic file change
recheck parents, exclusions, nested repositories, prior bytes, mode or absence. After
interruption compare before and after, report partial writes and clean only owned files.
Undo restores only files still as landed. Let `fusor land` list, reconcile, apply and
revert by saved folder and session. A changed identity permits inspection only.

## Keeping a command running

**Today.** The shell has no background mode. It closes input, combines output and stops
the group on timeout, cancellation or a shell leaving processes behind. Foreground timeouts
also respect the step's remaining time (`tools/bash.rs:430-433,492-521,574-606,641-695`).
Only sidekick and gate groups have a guard to stop them if Fusor dies
(`tools/process.rs:51-65,117-149`, `tools/guard.rs:37-47`).

### One permission check

The lead or a sidekick in its private copy can ask to keep a command running, for example
to test a development server. Use the usual command check, protected paths and filtered
environment (`agent/session.rs:2015-2070,2096-2123`, `tools/bash.rs:33-49`, `tools/env.rs:47-72`).
When the mode or an allow rule permits it, start it immediately, including in `-p`. Show
any question once with the command, directory, owner and lifetime. Only chat can take the
person's answer (`code/launch.rs:1732-1738`).

Add `KeepRunning(<command pattern>)` for this request only. Merge allow, ask and deny
rules from managed settings, `--settings`, trusted repository local and shared files, then
personal files. Keep origins and include new folder grants in the trust check
(`config/settings.rs:541-548,1089-1096,1221-1255,2114-2135`, `config/accepted.rs:18-23,41-74`).

On a keep request, translate the new rules to command rules in a copy of the effective
policy. Evaluate once alongside the ordinary rules. Deny takes precedence over ask, and
ask over allow. The public rules let Fusor reuse command matching without changing policy
(`policy/rule.rs:21-28,56-98,139-174`, `policy/evaluate.rs:1721-1741,1980-1988,2155-2179`).
Plan and worker restrictions still apply. No prior registration is needed.

### Ownership, output and stop

Start each kept command in its own group with input closed. A watcher owns the pipe and
group. A guard stops the group if the watcher dies. Neither holds the terminal or session
locks. Before execution record the owner, environment mark, inherited marker file identity
and any Linux control group (`tools/reap.rs:3-17,86-102`). Give each command its own marks
and, where available, its own control group. Return an id at startup.

- **Limits.** Default to the lead session or sidekick task lifetime. `commands.maxSeconds`
  optionally shortens it. Foreground timeouts stay separate. `commands.maxRunning` limits
  concurrent commands per session. By default each needs room for its full output tail.
- **Output.** In the session's private `commands/<id>/` keep the last `commands.tailBytes`
  per command up to `commands.outputBytes` across the session. Start with 1 MiB and 64 MiB
  respectively (`tools/cap.rs:15-31,80-110`). Reserve space for live tails, evict oldest
  completed output first and keep draining both streams. Redact across chunks before
  storage. Read by id from a saved position or the end. Report gaps and apply
  `output.capChars` per read (`config/settings.rs:879-885`). Output is untrusted text.
- **Stop.** The owner or person can list, inspect and stop by id. Terminate the group,
  allow the usual grace period, force remaining members to stop and reap marked descendants
  (`tools/process.rs:177-190,294-314`). Report the outcome and any leftovers.

### Lifetime and unattended handoff

Turns and ordinary waits leave kept commands running. Today a task can reap leftovers even
while waiting (`supervisor/review.rs:632-668`, `supervisor/supervisor.rs:2126-2135,2215-2232`).
Track kept commands separately through waits. Stop the sidekick's commands before capture,
takeover, parking or task end. Interrupt, failure or session end stops the affected work,
including late starts. An ordinary command still cleans up when it finishes.

At the end of `-p` stop everything by default. With `--leave-running` or
`commands.leaveRunningAtExit` set to true, leave all the lead's kept commands running on
normal exit. The flag overrides the setting. Use the usual settings order and show a
folder's opt-in at trust time. Sidekick commands always end with their task.

The lead closes its ordinary groups before the final outcome today (`agent/session.rs:1215-1225`,
`code/headless.rs:1206-1226,1253-1255`). Keep watchers responsible through that decision.
After all watchers confirm, record every transferred id in one durable entry. Until then,
loss of the session stops its groups. Report ids, deadlines and stop instructions on standard
error and in structured results. Watchers continue to enforce configured limits.

Keep lead marks separate from the task and gate sweep. On launch and resume, even without
Git, check ownership under lock. Leave live owners and confirmed handoffs running. Reap
orphans by matching control group or by rechecking owner, start time and either mark.
Report uncertain matches. Show status and saved output without restarting anything
(`tools/reap.rs:3-17,894-910`, `supervisor/reconcile.rs:3-12,657-682`).

## What the person sees

Add the applicable launch lines beside the models, sources, destinations and accounts in
chat and on standard error in `-p` (`code/launch.rs:106-145`).

    Your sidekick scouts in this folder. Edits use a private copy.
    This folder has no Git history. Fusor will keep its own outside the folder for edits.
    Git is unavailable. Your sidekick can scout and the lead can make edits.
    The lead works alone because this session started without the folder's files.
    Kept commands stop when their session or task ends.
    On normal exit, the lead's kept commands will stay running.

Explain later limits when found. “This folder is read-only. Your change is ready and held.”
Show the scout's question, sources, checked findings and omissions. Show command starts,
stops and failures once. Count scouts and running commands on the status line. Offer output
and stop in `/status` and after exit through `fusor jobs` by session and id. In `fusor config`
and its JSON show roles, trust, both query choices, copy and landing status, permission rules,
limits and handoff with sources and reasons. Report pending checks without making a copy.

## Work a sidekick still cannot do

The lead handles system package installs, edits outside the folder and service restarts.
A later **direct mode** could let a sidekick act in place when a copy is impossible or
serves no purpose. That would put more tasks within reach, but the lead would review them
after they took effect. Unattended sandboxes and throwaway environments are the natural
first uses.

## Build order and tests

1. **Start a live scout.** Test both launches without Git, outside reads, secret paths,
   plan checks, rule reload, mode changes, reporting, no trust and no checkout.
2. **Check evidence.** Test live logs, cuts, invented quotes, stale data, redaction,
   retraction, resume and private queries about changes awaiting landing.
3. **Make private history.** Test empty and large folders, staged files before the first
   commit, limits, ignores, secrets, nested repositories, home, root and no writes.
4. **Integrate edits.** Check a prose or data edit, gates, protected files, changed patches,
   concurrent lead edits and review with and without a critic. Repeat in a repository.
5. **Land and recover.** Test both landing choices, read-only folders, conflicts, undo,
   interruption, a replaced root, repository creation and a first commit mid-session.
6. **Keep commands.** Test ordinary rules and `KeepRunning`, trusted settings, unattended
   use, sidekick cleanup, waits, limits, output rotation, split secrets and interrupts.
7. **Hand off and recover.** Test default cleanup, flag and setting, watcher loss, reused
   process numbers and resume on macOS and Linux. Check chat, status and `fusor config`.

## Open decisions for the owner

1. **Which query first?** Default to a live scout in plan mode. Use a copy for proposed changes.
2. **How should edits work before a first commit?** Keep private history outside the folder.
3. **What if `-p` omits a landing choice?** Hold delegated edits. Questions need no choice.
4. **Which commands survive exit?** Only the lead's, on an explicit unattended handoff.
5. **Offer direct mode later?** Yes, as an explicit opt-in, starting in disposable environments.
