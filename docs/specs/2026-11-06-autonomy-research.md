# Long-running autonomy research

Notes for Fusor's autonomous runs, from Claude Code's public docs, Codex and OpenCode source, and published writing, read on 2026-11-06. Nothing was built or run. Items marked INFERENCE are judgement. [V] means vendor-reported, [I] independent and [U] user-reported. The corrections at the end override the text above them.

## Claude Code public documentation

### 1. GOALS AND CONTINUATION

The docs split the experience into layers. Auto mode removes per-tool prompts but does not start a new turn. /goal removes per-turn prompts. Background sessions remove the need for a terminal.

Goal:
- /goal takes a condition of up to 4,000 characters, with one goal per session. It starts a turn immediately. It is session-scoped and restored on every resume route, with turn count, timer and token baseline reset.
- It is documented as a wrapper over a session-scoped prompt-based Stop hook.
- After each turn, the configured small fast model receives the condition and the conversation, and returns not met (the reason guides the next turn), met, or impossible.
- That evaluator runs no tools and reads no files. It judges only what Claude surfaced in the conversation, so nobody independently re-runs the checks unless you add your own hook.
- If a subagent or background shell is still running, evaluation is skipped for that turn. When the work finishes, its result arrives as a new turn.
- Check-ins come at 30 minutes, then 1 hour, then every 2 hours. Idle check-ins are interactive only, with at most 3 per goal between prompts.

Other continuation mechanisms:
- Stop hooks can block stopping with a reason. They may be command, prompt or experimental agent type (the agent type has tool access). Their input includes stop_hook_active, background_tasks and session_crons, so a hook can tell 'done' from 'waiting on a wake-up'.
- /loop runs on a fixed cron interval, or self-paced through ScheduleWakeup (1 minute to 1 hour, stop:true ends it). If an iteration neither reschedules nor stops, one fallback wakeup fires about 20 minutes later, and the loop ends if that iteration does not reschedule either.
- Bare /loop runs a maintenance prompt, or loop.md if present. It does not start new initiatives, and irreversible steps need prior authorisation in the transcript.
- The task list (TaskCreate and related tools) persists across compaction and can be shared with CLAUDE_CODE_TASK_LIST_ID. It is on by default only on older models. The docs say newer models track work without it and that the tools cost context.
- In agent teams, TaskCompleted and TeammateIdle hooks can reject completion or idling with exit 2.

**Evidence:** https://code.claude.com/docs/en/goal.md
https://code.claude.com/docs/en/scheduled-tasks.md
https://code.claude.com/docs/en/hooks.md (Stop input and decision control)
https://code.claude.com/docs/en/hooks-guide.md (hook types)
https://code.claude.com/docs/en/tools-reference.md (ScheduleWakeup, Task tool availability)
https://code.claude.com/docs/en/interactive-mode.md (Task list)
https://code.claude.com/docs/en/agent-teams.md

INFERENCE, copy: keep 'done' outside the working model, and separate the three controls (action approval, turn continuation, process hosting) as Claude Code does.

INFERENCE, avoid: its evaluator only reads the transcript. Fusor's supervisor should run the stated checks itself and record the exit codes, because a model can misreport them. A structured acceptance list in supervisor state also beats a prose condition.

### 2. UNATTENDED DECISIONS

Decision order (first match wins):
1. Allow, ask and deny rules resolve first. There are exceptions, for example protected-path writes go to the classifier despite an allow rule.
2. Reads and working-directory edits are auto-approved, with exceptions.
3. Everything else goes to the classifier.
4. On a block, Claude receives the reason and can try another way.

Entering auto mode drops broad allow rules (Bash(*), wildcarded interpreters, package-manager run commands, Agent, Monitor) and restores them on exit.

What the classifier sees:
- With client-side requests, it sees user messages, tool calls except read-only lookups, and CLAUDE.md. Tool results are stripped so hostile content cannot address it directly. It reads the commands, not their output.
- A separate server-side probe scans incoming tool results.
- A server-side review mode can replace the client calls.

Trust and authority:
- By default it trusts only the working directory and the remotes configured at session start. A remote added mid-session is not trusted.
- Pushes to any branch of the current repo, including the default branch, are allowed by default.
- autoMode settings are not read from project files, to stop a repo injecting its own allow rules.
- Rule tiers inside the classifier: hard_deny is unconditional, soft_deny can be cleared by user intent or allow, and allow is an exception to soft_deny.
- A stated approval must name the action and its specifics, and normally covers one action.
- A workflow script's agent() prompt does not count as a user request to the classifier.
- A cloud task's fired prompt cannot act as approval.

Fail mode is closed for checked actions. An unavailable classifier, an unparseable response or a missing server verdict all deny the action. Reads and working-directory edits skip the classifier, so they keep working.

Block limits:
- 3 blocks in a row or 20 in total pause auto mode, and prompting resumes. These thresholds are not configurable. Approving the prompted action resumes auto mode.
- Ten responses in a row with no server verdict can stop the turn.

When blocked, it depends on the surface:
- A -p run with no prompt tool has nothing to fall back to. The action does not run, Claude keeps working and the run does not stop.
- --permission-prompts none denies anything that would prompt and tells Claude not to retry.
- A cloud run shows a prompt in its session and waits until someone answers.
- A background session shows Needs input and its process stays alive. A peek reply does not answer a permission dialog, so you must attach.
- Critical-path rm prompts have a 2-minute countdown in the terminal, then deny. After 3 unanswered, further ones are denied at once.

Subagents in auto mode are checked at spawn, on each action and at finish. A flagged report is still delivered, with a warning prepended. Frontmatter permissionMode is ignored.

Weak spot, as documented: a boundary stated only in conversation ('don't push') can be lost if compaction removes that message. The docs recommend deny rules for durable guarantees. The docs also warn that auto mode reduces prompts but does not guarantee safety (vendor-reported caveat).

**Evidence:** https://code.claude.com/docs/en/permission-modes.md (auto mode, server-side review, boundaries, approvals, fallback, repeated-block thresholds, evaluation order, critical-path time limits)
https://code.claude.com/docs/en/auto-mode-config.md
https://code.claude.com/docs/en/errors.md (Auto mode cannot determine the safety; no safety verdict)
https://code.claude.com/docs/en/headless.md (--permission-prompts none)
https://code.claude.com/docs/en/routines.md (Permission prompts during a run; fired prompt)
https://code.claude.com/docs/en/agent-view.md (peek and reply)
https://code.claude.com/docs/en/workflows.md

INFERENCE, copy: fail closed; hide tool output from the reviewer; ignore repo-supplied approval config; treat computed task text as non-authority; let a blocked action become 'task parked, run continues' so a single denial does not end a multi-day run.

INFERENCE, avoid: storing boundaries only in the transcript. Fusor should store each human boundary and approval as a supervisor record that compaction cannot remove. Also, since Fusor's merge target is an integration branch, keep sidekicks off the default branch by mechanism rather than copying the default-branch push allowance.

### 3. STOP CONDITIONS AND LIMITS

Budgets and turns:
- --max-turns and --max-budget-usd are documented as print-mode only. Turns have no limit by default.
- The budget check uses a client-side estimate after each response. Spend can overrun by one response plus what running subagents spend before they stop. Totals restored by --resume do not count toward the cap.
- SDK results carry error_max_turns and error_max_budget_usd subtypes.
- /goal has no native limit. The docs say to write 'or stop after 20 turns' into the condition, which the evaluator judges from the conversation. /goal status reports duration, turns and token spend.

Loop and thrash guards:
- A Stop hook is overridden after 8 consecutive blocks. The count resets whenever Claude calls a tool. CLAUDE_CODE_STOP_HOOK_BLOCK_CAP changes it and 0 disables it.
- A goal stops, with a warning, if Claude answers the evaluator with no tool use for several turns. The goal stays set.
- Auto-compaction stops after the context refills several times in a row ('Autocompact is thrashing').
- Recurring tasks expire after 7 days, and a session holds at most 50.
- Workflows have 1,000 agents per run, 16 concurrent by default, and stalled agents restart at most 5 times from the same prompt. Files the stalled attempt changed stay changed. Inside parallel() or pipeline() a final failure becomes null; awaited directly it ends the run.
- Unattended background shell commands have a time limit (30-minute default, 2-hour maximum, raisable by env var; a shorter 10-minute default applies in some -p runs).

Goal failure classes:
- Cleared with a warning: auth failure where Claude Code manages its own credentials, exhausted credits, a context overflow compaction could not clear, or an unavailable model.
- Retried up to 3 times, then paused (interactive): overloaded server or dropped connection.
- Paused (interactive): API rate limit, usage limit, or a hook that ended the turn.

Rate limits and waiting:
- API requests retry up to 10 times with backoff.
- CLAUDE_CODE_RETRY_WATCHDOG=1 retries 429 and 529 indefinitely for unattended runs, but fails at once on spend-limit or exhausted-credit 429s.
- --fallback-model is available.
- The wait-and-resume for usage limits covers only a claude.ai subscription in an open interactive session. It stops after 3 automatic continuations, does not start for resets more than 24 hours out, and ends if you exit.
- It is not offered in background sessions or -p runs.
- A workflow pauses for usage limits only under the same interactive and subscription conditions, and at most twice.
- The docs name no automatic resume for a goal paused on an API rate limit.

**Evidence:** https://code.claude.com/docs/en/cli-reference.md
https://code.claude.com/docs/en/agent-sdk/agent-loop.md (Budget headroom, result subtypes)
https://code.claude.com/docs/en/goal.md (When a turn fails)
https://code.claude.com/docs/en/hooks.md
https://code.claude.com/docs/en/hooks-guide.md (block cap)
https://code.claude.com/docs/en/troubleshooting.md
https://code.claude.com/docs/en/errors.md (Automatic retries)
https://code.claude.com/docs/en/env-vars.md
https://code.claude.com/docs/en/interactive-mode.md (Wait for a usage limit)
https://code.claude.com/docs/en/workflows.md
https://code.claude.com/docs/en/tools-reference.md (background time limit)

INFERENCE, copy: classify failures into fix-required, transient and rate-limited, with different actions for each; keep a capped resume count so a run cannot loop forever.

INFERENCE, avoid: the budget and turn limit gaps. Fusor runs on users' API keys and should make budget a hard supervisor gate across all models, surviving resume. Its rate-limit wait must work unattended and in the background, which is exactly where this documented wait does not apply. Also, the Stop-hook cap resets on any tool call, so a busy model that makes no progress may never trip it. Measure progress by state change (tests, diff, task status) rather than tool use.

### 4. DURABILITY

Persistence:
- Each message, tool use and result is written to a plaintext JSONL transcript under ~/.claude/projects/.
- Resume restores the conversation, agent, active goal, permission mode (on most terminal routes; it varies by route) and unexpired CronCreate tasks.
- Not restored on resume: background Bash and monitors, self-paced /loop, the wait for a usage limit, flags such as --mcp-config and --settings, and in-process teammates.
- Transcripts are cleaned by retention (cleanupPeriodDays).

Background recovery:
- Session state is on disk (jobs/<id>/state.json, daemon/roster.json) and survives auto-updates and supervisor restarts.
- The supervisor restarts a process that exits unexpectedly.
- Sleep preserves sessions, and an unresponsive session is restarted when opened, continuing the interrupted response.
- Shutdown stops running sessions. Afterwards a session waiting on input stays Needs input. Others show failed within 48 hours or stopped after 48 hours.
- After shutdown, resuming requires a person. For failed sessions the docs say to send a reply asking it to continue.
- If the supervisor itself dies, sessions on macOS and Linux stop unless a new one connects within about a minute.
- A self-paced loop whose wakeup came due while the process was down does not fire late. It stays stopped until someone replies.
- A shell job row is never restarted, because that would re-run the command.
- A command approved before a restart is not run if the shell's directory cannot be confirmed.
- Moving a foreground session to the background stops a running foreground shell command, and Claude has no record of it, so it may run it again.

Checkpoints:
- One per user prompt that starts a turn, tracking the file-editing tools.
- Snapshots are kept for the 100 most recent checkpoints and swept about 30 days after last save.
- /rewind can restore code, conversation or both, and can summarize.

Workflows:
- Results are saved per agent and replayed in start order on relaunch.
- The first changed prompt or failed agent re-runs along with every later agent, even completed ones.
- Date.now, Math.random and no-argument new Date() throw, so replay stays deterministic.
- Runs do not continue by themselves after backgrounding or exit. Claude must relaunch them, and running subagents start over.
- A relaunch is refused while old agents are still exiting, which prevents a second copy running alongside them.

Across compactions:
- Re-injected from disk: project-root CLAUDE.md and unscoped rules, auto memory, and the plan from plan mode.
- Also re-injected: a fresh git status (if the session began with one), up to five recent files, and invoked skill bodies (capped).
- Background work keeps running, with a reminder to Claude so it does not start a duplicate.
- SessionStart hooks matching 'compact' can add context. Task lists persist.
- Conversation-only instructions may be lost.

**Evidence:** https://code.claude.com/docs/en/how-claude-code-works.md
https://code.claude.com/docs/en/sessions.md (What a resumed session restores)
https://code.claude.com/docs/en/agent-view.md (The supervisor process, Where state is stored, Sessions show as failed or stopped after shutdown, What carries over)
https://code.claude.com/docs/en/scheduled-tasks.md (Limitations)
https://code.claude.com/docs/en/errors.md (restart entries)
https://code.claude.com/docs/en/checkpointing.md
https://code.claude.com/docs/en/workflows.md (Resume after a pause)
https://code.claude.com/docs/en/context-window.md (What survives compaction)
https://code.claude.com/docs/en/agent-teams.md (Limitations)

INFERENCE, copy: a compaction re-injection list that treats disk as truth; refusing to re-run non-idempotent shell work after restart; refusing a relaunch while old workers still exit; forward-compatible state files that preserve unknown fields.

INFERENCE, avoid: replay keyed on start order, which re-runs finished work after a mid-fan-out failure. Fusor's task state machine can key results on task identity plus input hash. Reboot recovery should also be automatic: resume the state machine at startup, not on a human reply, since that is the main gap for a days-long run on a local machine.

### 5. BACKGROUND OPERATION

Starting and hosting:
- claude --bg, the claude agents dispatch input, or backgrounding a live session (left arrow or /background).
- A supervisor auto-starts and hosts one process per session, so a terminal can close.
- Agent view is labelled research preview, and sessions are local.
- Finished or waiting sessions unattached for about an hour have their process stopped and resume on the next attach or reply. Pinning keeps the process running. Working, prompt-paused and attached sessions keep running.
- Dispatched sessions move into a git worktree before editing, unless already in one, or the session was backgrounded from an open one.

Scheduling compared:
- Cloud tasks need no machine and no open session, have a 1-hour minimum, and use a fresh clone. They default to auto mode and are in research preview. They can trigger on schedule, API or GitHub event, with hourly run limits.
- Desktop tasks need the machine awake and the app open, and they read local files. On wake they run one catch-up for the latest miss in the past seven days and discard older ones.
- /loop needs a live session, has no catch-up, and missed fires collapse to one.

Monitoring:
- claude agents shows rows grouped Ready for review, Needs input, Working and Completed, with model-written one-line summaries that refresh without a model call every 15 seconds and are rewritten every few minutes. PR status appears on rows.
- claude agents --json supports scripts, and they should use it rather than parsing state files.
- Other commands: claude logs, claude attach, claude stop, claude respawn, claude rm, claude daemon status.

Notifications:
- While agent view is open, you are notified when a background session needs input, finishes or fails. Scheduled sessions notify only on needing input.
- The Notification hook has types including permission_prompt (after about 6 seconds), idle_prompt (about 60 seconds), agent_needs_input, agent_completed and quota_auto_resume_*.
- StopFailure fires on API error turn ends, with an error type, but its output cannot steer the run.
- PushNotification sends a desktop notification, or a phone push with Remote Control or in a cloud session.

Re-entry and steering:
- Peek shows the latest output or the question, and takes a reply. Replies to a working session queue. /stop stops it at once.
- Attach posts a recap of what happened.
- Remote Control steers a local session from web or mobile.
- Channels push CI or chat events into an open session and can relay permission prompts. Anyone who can reply through the channel can approve tool use.
- /permissions has a Recently blocked tab for reviewing and approving retries.

**Evidence:** https://code.claude.com/docs/en/agent-view.md
https://code.claude.com/docs/en/scheduled-tasks.md (Compare scheduling options)
https://code.claude.com/docs/en/desktop-scheduled-tasks.md (Missed runs)
https://code.claude.com/docs/en/routines.md
https://code.claude.com/docs/en/hooks.md (Notification, StopFailure)
https://code.claude.com/docs/en/tools-reference.md (PushNotification, Monitor)
https://code.claude.com/docs/en/remote-control.md
https://code.claude.com/docs/en/channels.md
https://code.claude.com/docs/en/auto-mode-config.md (Review denials)
https://code.claude.com/docs/en/cli-reference.md

INFERENCE, copy: a supervisor daemon separate from any session; a state-grouped run list with a 'needs you' section first; a stable JSON read path; queued steering that does not interrupt a turn; a recap on re-entry; a review queue of blocked actions.

INFERENCE, avoid: making approval reachable only by attaching. Fusor could answer parked approvals from the list view. Notification only while the list view is open also would not fit a multi-day run, so the daemon should send notifications itself.

### 6. QUALITY OVER TIME

Documented guidance and mechanisms (the best-practices page is vendor advice, not a measured result):
- Write a spec first (an interview that produces SPEC.md), then start a fresh session to build from it, giving a clean context and a written definition of done.
- Give Claude a check it can run.
- The docs say goals matter most for long background runs, because Claude sometimes ends a turn with a progress summary while items remain open, and the goal sends it back.
- Independent review: /code-review runs in a fresh subagent that never saw the conversation. A subagent can also be asked to review a diff against SPEC.md, requirement by requirement.
- /verify builds and runs the app.
- Rules that cannot have exceptions belong in hooks rather than instructions.
- Goal conditions should have one measurable end state, a stated check, and constraints on what must not change.
- Workflows suit staged work with sign-off as separate workflows. Examples include fix-until-a-check-passes, and stopping once two rounds find nothing new.
- The workflow deep-research report lists claims as unverified when verifiers could not check them, rather than as refuted.

Progress and handoff artifacts:
- The plan-mode plan is re-injected after compaction.
- Task lists persist and can be shared across sessions by ID.
- Auto memory loads its first 200 lines or 25KB each session, and CLAUDE.md persists rules.
- The /goal view shows the evaluator's latest reason.
- Session recap is capped at 400 characters.

The pages I read name no dedicated drift detector. Control comes from fresh contexts, re-injected files, verification and fresh reviewers.

**Evidence:** https://code.claude.com/docs/en/best-practices.md
https://code.claude.com/docs/en/goal.md
https://code.claude.com/docs/en/workflows.md
https://code.claude.com/docs/en/context-window.md
https://code.claude.com/docs/en/memory.md
https://code.claude.com/docs/en/interactive-mode.md (Session recap, Task list)
https://code.claude.com/docs/en/tools-reference.md (Task tool availability)

INFERENCE, copy: spec and fresh-context handoff as the default unit of long work; an independent reviewer with no conversation history; 'unverified' as a result distinct from 'failed'.

INFERENCE, avoid: relying on the model's own checklist for a multi-day roadmap, especially as Claude Code leaves task tools off by default on newer models. Fusor's plan and task state should belong to the supervisor, with the lead model reading it each session, and each task should re-check its spec link before merge.

### Not established

- UNKNOWN (not documented where I looked): whether an active /goal continues by itself when the supervisor restarts a crashed background session. The goal page covers resume routes, the agent-view page has no /goal mention (grep for '/goal' returned nothing), and shutdown recovery asks for a reply.
- UNKNOWN: what a background session or -p goal does on an API rate limit or usage limit beyond the turn failing. The goal page describes retry and pause notices for interactive sessions only, and says only that the goal stays set otherwise.
- UNKNOWN: whether goal-driven or wakeup-driven turns create checkpoints. The page says each prompt you send that starts a turn creates one, and is silent on autonomous turns. Also not stated: whether changes made through shell commands are tracked (the page I read covers file-editing tools; I read only part of it).
- UNKNOWN: how the goal condition itself is held across compaction. Goal resume is documented, but the compaction table does not list it.
- UNKNOWN: any documented maximum duration or supported hours-or-days claim for a goal or background session. The pages read state no time ceiling on either; the only time-based expiry found is 7 days for recurring tasks. I searched only the pages cited, not the whole docs set.
- UNKNOWN: internals of the classifier, including its prompt, how much transcript it gets ('a portion'), and how often it is wrong. The docs link an announcement and an engineering post, which I did not read because this task was scoped to the documentation pages.
- UNKNOWN: the exact wording of 'several turns' for the goal no-progress stop, other than its link to the Stop hook cap of 8 consecutive blocks. The workflow stall window default was also not captured in the sections I read.
- Partial reads: I extracted sections from large pages (agent view, permission modes, hooks, errors, routines, sessions, best practices) rather than reading each one in full, so a silence above means silence in the sections read and searched.

## Codex (ecef7e0) and OpenCode (de6f469) source

### 1. GOALS AND CONTINUATION

CODEX. /goal is flagged Stable and on by default. One goal per thread lives in SQLite: objective, status (active, paused, blocked, usage_limited, budget_limited, complete), optional token budget, tokens used, seconds used. Continuation: when a thread goes idle, the extension re-reads the goal and, if active, starts a new turn with a steering message that restates the objective and budget. The trigger is host code, not the model. Plan mode is excluded from goal accounting and from idle admission. Forks can defer continuation until the next turn through a durable deferral table, which exec uses for non-ephemeral forks. Who decides done: the working model itself, by calling update_goal(complete) after a self-audit the template requires. That audit asks for requirement-by-requirement evidence, treats uncertainty as not done and forbids narrowing scope. I found no independent judge. The model cannot set active, usage_limited or budget_limited; those belong to the user or system. create_goal is only for explicit requests. A plan tool (update_plan) is suggested in the continuation text as a visibility aid, and the text says it does not replace doing the work.

OPENCODE. /goal <objective>|pause|resume|clear is an internal plugin. State is stored in plugin storage per session (objective up to 4000 chars, status active/paused/complete, rounds, maxRounds, stalls, boot id). Its own comment calls it a stop-hook style loop: the runner fires the idle hook only when the session would go idle with nothing pending. Who decides done: a separate reviewer call on the same session model and history (ctx.session.generate, told not to act or call tools). It returns one line of JSON: done, continue, blocked, paused or wait. Its prompt says the assistant's claim is not evidence, and in doubt to answer continue. A missing or unusable verdict is retried once, then the goal pauses. The objective is wrapped as untrusted data. A non-persisted reminder is added near the tail when compaction has removed the objective from view, which keeps the cached prefix warm. Separately, schedules (opt-in through experimental.schedules) send a prompt to a session at in, at, every or cron times, with optional if/until gates that poll by shell or Code Mode without calling the model. Children and forks do not inherit a goal.

**Evidence:** Codex: features/src/lib.rs:2194-2197; state/goals_migrations/0001_thread_goals.sql:1-18 and 0002_thread_goal_continuation_deferrals.sql:1-3; ext/goal/src/extension.rs:180-203, 270-276; ext/goal/src/runtime.rs:436-516; ext/goal/templates/goals/continuation.md:27-28, 35-46; ext/goal/src/tool.rs:252-259; ext/goal/src/spec.rs:43-47, 60-68; exec/src/lib.rs:1138.
OpenCode: packages/core/src/plugin/goal.ts:15-17, 104-136, 138-203, 218-231, 343-433; packages/core/src/plugin/internal.ts:251; packages/core/src/plugin/goal/judge.txt:1-20; packages/core/src/plugin/goal/kickoff.txt:11; packages/schema/src/goal.ts:7-26; packages/core/src/schedule.ts:147-161, 291-424; packages/schema/src/schedule.ts:190-196, 218-226; CHANGELOG.md:63.

INFERENCE. Copy OpenCode's separation: the worker never declares done, and a checker that only trusts evidence does. In Fusor the supervisor should run the check and the lead should not mark its own work finished. Copy Codex's status set and its rule that the model may not set system statuses. Avoid a judge that reads only the conversation: Fusor's gates can test the integration branch directly, which is stronger than either project.

### 2. UNATTENDED DECISIONS

CODEX has two mechanisms.
(a) Headless exec defaults to approval policy Never, rejects approval requests sent to the client and auto-cancels MCP elicitations.
(b) Auto review (Guardian) routes approvals to an LLM reviewer when the policy is OnRequest or Granular and the reviewer setting is AutoReview. The feature flag guardian_approval is Stable and default on, but the setting decides routing.

Reviewer setup: a reusable session pinned to a read-only sandbox with approval never and nonessential features off. Parallel reviews run in ephemeral forks.

What it sees: the exact planned action as JSON, the bounded parent transcript with token limits per entry, and project instructions. Policy says only user and developer messages, AGENTS.md and request_user_input replies can establish authorization. Tool output, skills and assistant text are untrusted. A test is named so that an automatic goal is not authorization.

Outcome: low and medium risk allow; high allows only with at least medium authorization and narrow scope; critical denies.

Limits: 90s default deadline, 3 attempts inside that deadline. A terminal denial is resampled once before entering history.

Failure mode: fail-closed for parse, session, prompt-build and stale-authorization errors, with terminal status FailedClosed. Timeout returns TimedOut. Cancellation aborts. The model is told this is a review failure and not to bypass it. One exception: input budget exceeded, when Guardian is not required, returns no decision, which falls back to the user flow.

Block limits: per turn, 3 consecutive denials or 10 in the last 50 reviews interrupts the turn with TooManyDenials. Cyber models trip at 1. A sub-agent that trips this reports to its parent as an errored child.

Async fast path: an async scorer can pre-approve low-risk actions but is flagged UnderDevelopment and default off.

OPENCODE. The Unattended ruleset is a context value. When present, a request that would ask is settled: allow only if every resource matches an allow in configured rules plus the unattended rules, otherwise deny with the message that nobody is present. Configured denies still win. It is provided in only two production places: schedule checks and HTTP schedule creation (with an empty ruleset). Check tool calls are authorized at creation, statically scanned, and capped at 30s.

I found no LLM classifier in OpenCode's permission, tool or session code. A plugin hook can alter the effect. opencode run auto-rejects asks unless --auto, which approves everything not explicitly denied. The goal loop does not set Unattended, and the scheduled wake prompt does not either in the code I read, so an ask there goes to the normal pending request and waits for an answer. I found no timeout in permission.ts.

**Evidence:** Codex: exec/src/lib.rs:595-597, 2177-2204; ext/guardian-reviewer/src/routing.rs:59-67, 95-104, 129-154; features/src/lib.rs:2098-2101, 2170-2173; core/src/guardian/review.rs:239-252; core/src/guardian/mod.rs:82-87, 103, 114-120; prompts/templates/guardian/policy_template.md:6-11, 70-74; app-server/tests/suite/v2/guardian_goal_tests.rs:9-12; ext/guardian-reviewer/src/lib.rs:87-89; ext/guardian-reviewer/src/retry.rs:1-3; ext/guardian-reviewer/src/reconsideration.rs:1-2; ext/guardian-reviewer/src/completion.rs:20-23, 89-105, 106-170; ext/guardian-reviewer/src/circuit_breaker.rs:3-7, 62-75; ext/guardian-reviewer/src/review.rs:221-249; core/src/session/mod.rs:2818-2826; core/src/agent/control/completion.rs:92-99; prompts/templates/guardian/classifier_instructions.md:1-7.
OpenCode: packages/core/src/permission.ts:59-65, 190-209, 229-245; packages/core/src/schedule/check.ts:132, 215, 241-242, 269-285, 415-420; packages/server/src/handlers/schedule.ts:33-35; packages/schema/src/schedule.ts:190-196; packages/cli/src/run/noninteractive.ts:98-109; packages/cli/src/commands/commands.ts:38-40. Search: rg 'Unattended' across packages (non-test), and rg -il 'classifier|auto.?review|guardian' over core/src/permission*, tool, session and plugin/*.ts returned nothing.

INFERENCE. Copy Codex's fail-closed reviewer with its trust rule and per-turn denial breaker, and record the outcome as a state the supervisor can act on. Copy OpenCode's deny-by-default settle rule for sidekicks, since the OS sandbox already bounds them. Avoid a pending ask with no deadline in unattended mode: every ask needs a settle path, or the run can sit silently forever.

### 3. STOP CONDITIONS AND LIMITS

CODEX. Budget: optional per-goal token budget, with a config maximum applied as the default when set. Descendant agents' token usage is counted to the root goal. On reaching it the status becomes budget_limited, a one-time steering message tells the model to wrap up, and no new continuation starts. Time is recorded but the goal schema has no time limit column. A separate session budget path exists (SessionBudgetExceeded, rollout_budget.rs).

Thrash: 3 consecutive empty automatic goal turns moves to blocked, and a counter trips at 3 consecutive failed-execution turns (blocked via ExecutionUnavailable; I read both ends but not every line linking them). The prompt tells the model to classify each turn as progress, verified wait or no progress, and to call blocked only after the same blocker recurs for 3 goal turns; that last rule is prompt-enforced, not code. Any turn error after retries are exhausted blocks the goal, with a comment that this prevents continuation from looping and spending tokens. I found no iteration cap on goal rounds.

Retries: non-retryable errors include usage limit reached and quota exceeded. Rate-limit and stream errors retry with server advice under defaults of 5 stream and 4 request retries. Connection failures retry without limit by default (5s doubling to 60s) for non-internal sessions, excluding Bedrock.

Does it wait and resume? Usage limit moves the goal to usage_limited and the UI says use /goal resume. I found no automatic resume at reset.

OPENCODE. Goal: 50 rounds (resume resets the count), 3 stalls (same reason as last round, or no tool call since the last continuation), 30 minutes with nothing running while waiting on background work. Every stop is a pause with a recorded reason. A session failure pauses the goal. Reviewer overflow compacts once, then pauses. No token or cost budget on the goal state. Agent steps: an optional per-agent limit, after which tools are disabled and the model must answer in text; new user input resets it.

Retries: exponential 2-10s gaps for 10 retries with retry-after honoured but capped at 15 minutes; timeouts limited to 3; no-network errors have a separate 1-hour budget with a 30s gap cap; one-shot calls retry only when the provider clearly did not run them, 3 times. The spec text says at most four retries, which disagrees with the code. After that the session fails, so a long rate limit ends in a paused goal, not a wait until reset. Schedules: 3 failed checks pause, a failed prompt retries after 5 minutes, default until window 24 hours, a schedule whose last prompt is still pending is skipped instead of stacking. Doom loop: the term appears only in the v1 config permission code; I found no active detector in current session code.

**Evidence:** Codex: ext/goal/src/tool.rs:212-214; ext/goal/src/extension.rs:429-436, 469-470, 539-550; ext/goal/templates/goals/budget_limit.md:14-16; state/goals_migrations/0001_thread_goals.sql:13-15; core/src/session/rollout_budget.rs:70; ext/goal/src/accounting.rs:166-172, 229-245; ext/goal/src/runtime.rs:315-341; ext/goal/templates/goals/continuation.md:22-25, 48-54; protocol/src/error.rs:430-470; model-provider-info/src/lib.rs:74-80; core/src/responses_retry.rs:23-24, 94-118; features/src/lib.rs:1592-1595; tui/src/bottom_pane/footer.rs:576; tui/src/app/thread_goal_actions.rs:79-85. Search: rg 'UsageLimited' across app-server/src, tui/src, core/src and state/src/runtime/goals.rs shows no timer or reset path.
OpenCode: packages/core/src/plugin/goal.ts:16-19, 154-155, 163-187, 233-258, 301-305, 366-375; packages/schema/src/goal.ts:11-25; packages/core/src/session/runner/llm.ts:252, 267-271; packages/core/src/session/runner/max-steps.ts:3; specs/v2/session.md:21, 84; packages/core/src/model-retry.ts:11-36, 43-61, 65, 86, 106, 123-133; packages/core/src/schedule.ts:93, 103-106, 305-315, 437-449; packages/core/src/v1/config/permission.ts:27. Search: rg -il doom over core/src, schema/src and cli/src.

INFERENCE. Neither project waits across a provider limit window. Days-long runs on user keys will hit those windows, so Fusor needs its own 'waiting for reset' state with a persisted retry time, separate from failed. This gap is the largest I found. Copy OpenCode's rule that every stop has a recorded reason, and enforce the budget and no-progress checks in the supervisor. Avoid fixed round caps as the main control for long work: a 50-round limit would stop a roadmap run that is progressing.

### 4. DURABILITY

CODEX. Sessions persist as JSONL rollouts plus SQLite state, with a cross-process writer lock. Corrupt runtime databases are moved to a backup folder and rebuilt, one at a time. Resume rebuilds history from the rollout, including compaction windows. Goals are not in the rollout: they stay in SQLite and re-attach through on_thread_resume. An active goal continues on resume because the resume path fires the idle lifecycle, which starts a goal turn. This covers client resume and internal resume.

Daemon restart: on managed shutdown the app-server saves loaded root thread IDs and interrupted turns to a recovery file. At next start it consumes the file once and restores them. For an interrupted turn it re-reads the rollout, checks the turn is still the latest and unfinished, the environment is local and unchanged, and the permission profile matches (recovery must not override a stricter policy), appends a TurnAborted, then starts one continuation telling the model to check current state before repeating. The snapshot is written during shutdown, so I found nothing that covers SIGKILL or power loss with an automatic restart; the rollout survives but a person must resume.

Sub-agents: a persisted parent/child edge store, and resume-from-rollout for agents. Durable queue: a SQLite user-message queue with idle dispatch (ext/queue). Compaction: user goal instructions are annotated and tracked across compaction; goal continuation restates the objective each time. Rollback of files: UNKNOWN.

OPENCODE. This is the stronger crash design. Inbox: every prompt is first a durable session_inbox row with a caller-suppliable id, so retries are idempotent; delivery converts it to a message atomically. Steer delivers at the next safe step boundary, queue at idle. Execution: a write-ahead claim is committed in the same transaction as the started event. Success, failure and user interruption release it; shutdown and crash preserve it. At boot the managed server resumes claimed sessions by adding a continue-after-restart message, counting attempts durably before the resume, and stopping at 10 per turn with a terminal failure. Tool calls are durable before side effects. At drain start, tool calls still marked running from an earlier process are failed and never replayed. The spec states this is at-least-once and cannot prove an interrupted external action did not happen.

Background jobs: subagents are resumed and report to the parent on completion; background shells and image jobs are reported cancelled because the process is gone; notices use resume:false so they do not revive idle owners. Goal: an active goal found after restart is PAUSED, even though the execution layer resumes the turn. A comment notes this assumes one server process per database. Schedule: message id derives from run_count, so a crash retry reconciles, and pending wakes are re-woken at leadership. A lease row elects one schedule leader per database. Checkpoints: step start snapshots, and session revert restores files and diffs from them. Compaction: rolling structured summary with objective, requirements, decisions, work state, next move, files; the full transcript stays durable.

**Evidence:** Codex: rollout/src/recorder.rs:1; rollout/src/writer_lock.rs:1-3; state/src/runtime/recovery.rs:1-8; core/src/session/rollout_reconstruction.rs:191-212; ext/goal/src/extension.rs:165-178; ext/goal/src/runtime.rs:412-434; app-server/src/request_processors/thread_processor.rs:4406-4416, 4626-4631; app-server/src/request_processors/thread_lifecycle.rs:1286-1290; app-server/src/lib.rs:1079-1090; app-server/src/daemon_thread_recovery.rs:1-50; app-server/src/message_processor.rs:839-865; app-server/src/request_processors/daemon_continuation.rs:1-3, 40-62, 74-91, 102-120; agent-graph-store/src/store.rs:15-29; core/src/agent/control/spawn.rs:937, 1013; ext/queue/src/lib.rs:1; state/src/runtime/queued_items.rs:10-11; core/src/context/user_goal.rs:27-45.
OpenCode: specs/v2/session.md:7-9, 16-19, 68, 74, 78, 102, 116; packages/core/src/session/sql.ts:130-152; packages/core/src/session/execution.ts:73-82, 126-132; packages/core/src/session/execution/restart.ts:16-34, 47-63, 78-100, 147-165, 167-219, 222-259; packages/core/src/session/store.ts:91, 233-252; packages/server/src/process.ts:246-252; packages/core/src/plugin/goal.ts:20-23, 146-147, 299-300, 314-341; packages/core/src/schedule.ts:98-99, 261-289, 510-524, 541-555; packages/core/src/session/runner/step.ts:72-74; packages/core/src/session/revert.ts:32-43; packages/core/src/session/compaction.ts:173-212.

INFERENCE. Copy OpenCode's write-ahead claim with a durable attempt count: it needs no shutdown hook, so crash and clean restart behave the same. Copy failing orphaned tool calls rather than replaying them, and Codex's refusal to resume if the permission profile changed. Avoid OpenCode's goal/execution split, where a restart resumes the turn but pauses the goal, which breaks a multi-day run after a reboot. In Fusor the supervisor's task state machine should be the single record, and a restart should resume the goal unless a limit says otherwise.

### 5. BACKGROUND OPERATION

CODEX. A local app-server daemon (flagged daemon_auto_start, Stable, default on) is the host. It uses a PID backend. rg for launchd, systemd and LaunchAgent found matches only in the pid_identity files, and I did not confirm any service registration, so surviving a reboot is UNKNOWN and I found no evidence of it. In the TUI, Ctrl+C on a daemon session offers a run-in-background action. Re-entry: codex resume with a picker or --last, codex fork, and running threads replay pending requests to a newly attached client. Monitoring: /agents is described as the agent command center, /multi-agents switches between subagents. Notifications: a notify command that receives a JSON turn-complete payload, and TUI desktop notifications with a focus setting. Steering: /goal edit, pause, resume and clear; external goal edits inject an objective-updated steering message into the running turn; goal pause and clear stay available even when input is rejected by managed-provider checks. Scheduling: a feature in_app_local_automation exists and an experimental cloud task browser exists, but I did not find a local cron in codex-rs. Headless: codex exec, with exec resume.

OPENCODE. A background server, managed by opencode service start/restart/status/stop and run as serve --service, holds a registration file and a lock admitting one managed server. Sessions continue independently of clients, and clients attach to it (TUI, Desktop, ACP). Durable session log with replay and follow from a sequence number, so a client can re-enter and catch up. Re-entry: --continue, --session, --fork. Background subagents: background=true, the parent is notified on finish, the model is told not to poll, a follow-up can be sent using the sessionID, and depth is limited by experimental.subagent_depth, default 1. Scheduling: described in question 1; enabled schedules run under opencode serve. Monitoring: goal status and pause controls in a composer pill and TUI line; a Desktop app. Notifications: a TUI attention module with sounds for question, permission, error and subagent done. Steering: steer and queue inbox delivery; a pinned goal. No launchd or systemd registration found, so surviving a reboot needs the user to start the service.

**Evidence:** Codex: features/src/lib.rs:1131-1134, 1918-1921; app-server-daemon/src/lib.rs:1; app-server-daemon/src/backend/ (pid.rs and others); tui/src/app/input.rs:634-644; tui/src/app/tests/background_exit_tests.rs:344; cli/src/main.rs:174, 204, 225, 228; exec/src/cli.rs:174-175; app-server/src/request_processors/thread_lifecycle.rs:1283-1285; tui/src/slash_command.rs:143-145; core/src/config/mod.rs:805-818; config/src/types.rs:765-768, 820-822; tui/src/chatwidget/goal_menu.rs:112; ext/goal/src/runtime.rs:237-240; app-server/README.md:354-358.
OpenCode: packages/cli/src/commands/commands.ts:58-63, 502-508; packages/cli/src/services/service-config.ts:143-152; packages/core/src/session/execution/restart.ts:56-62; specs/v2/session.md:53-68, 108; packages/core/src/tool/plugin/subagent.ts:19-26, 44-46, 60-61, 124-139; CHANGELOG.md:63, 292, 348; packages/tui/src/attention.ts:1-40; packages/tui/src/feature-plugins/system/notifications.ts. Search: rg 'launchctl|systemctl|plist|schtasks|at login|reboot|autostart' across cli services and handlers, core and server top-level files; hits were managed-preference plist reading and a client autostart option only.

INFERENCE. Copy the shape both share: a daemon owns the run and clients come and go. Add OpenCode's replayable event log so any client can catch up from a sequence number. Add what neither appears to offer: OS service registration so a run survives a reboot, and a notification when a run blocks or needs a human, sent somewhere outside the terminal. Copy OpenCode's rule that a background agent notifies rather than polls, which saves lead tokens.

### 6. QUALITY OVER TIME

CODEX. Drift control is mostly the continuation prompt, re-sent each turn: keep the full objective, do not narrow to what is easy to test, treat worktree and external state as authoritative over conversation memory, classify each turn as progress or not, and treat green checks as evidence only after confirming they cover the requirement. A narrow check must not support a broad claim. The objective is data, not instructions. User-set goal changes are tracked as host-annotated items through compaction, so text that merely looks like a goal instruction does not count. Budget awareness is in each continuation. Crash recovery text tells the model to check current state before repeating actions. Memories and history-notes extensions exist; I did not read their behaviour. Splitting work: multi-agent tools with persisted parent/child edges, token usage rolled up to the root goal. Handoff artifact: none specific to goals found.

OPENCODE. Reviewer feedback becomes the next continuation (the reason and next_step), and the kickoff tells the worker that claims need evidence. Stall detection compares the reviewer's reason across rounds. A compaction summary template forms the handoff: objective, requirements, decisions, completed/active/blocked work, next move, up to 15 relevant files, exact identifiers, and workflow state such as uncommitted, pushed or merged. Summaries may be precomputed in the background, stopping after 2 failures until the next compaction. New child sessions start with fresh context, so the parent must include all context. Todo tool exists. Instruction files are tracked by content hash per attempt, so edited rules reach the model. I found no goal-level or plan-level artifact outside the session and no spec-file progress tracking in either project's goal code.

**Evidence:** Codex: ext/goal/templates/goals/continuation.md:3, 10-12, 14-17, 19-20, 22-25, 30-46; core/src/context/user_goal.rs:27-45; app-server/src/request_processors/daemon_continuation.rs:88-91; ext/goal/src/extension.rs:469-470; agent-graph-store/src/store.rs:15; ext/memories/src/lib.rs; ext/history-notes/src/lib.rs.
OpenCode: packages/core/src/plugin/goal.ts:184-202, 455-458; packages/core/src/plugin/goal/kickoff.txt:11; packages/core/src/plugin/goal/continuation.txt:11-13; packages/core/src/session/compaction.ts:170-171, 173-212; packages/core/src/tool/plugin/subagent.ts:58; packages/core/src/tool/plugin/todo.ts; specs/v2/session.md:92-96.

INFERENCE. Copy Codex's completion audit language and OpenCode's compaction template nearly as designed, and re-inject the objective outside compacted history. Both hold the plan inside one session, so for roadmaps that span days Fusor should keep the plan as durable supervisor records with per-item evidence and reload it fresh. A long conversation should not be the source of truth. Avoid relying on prompts for block counting, as Codex does for its three-turn rule, since a supervisor can count this itself.

### Not established

- Codex: whether a goal continues after a turn is interrupted by TooManyDenials. The extension ignores the idle cause (ext/goal/src/extension.rs:180-203), and the TUI pauses on user interrupts per test names (tui/src/chatwidget/tests/status_and_layout.rs:2333, 2375), but I did not trace the interrupted flag into start_turn_if_idle. Searched is_interrupted and NotSubmittedReason.
- Codex: whether codex exec drives goal continuations across turns. exec/src/lib.rs handles shutdown at 1397-1411 and mentions goals only at 1138; I did not run it. Searched rg goal in exec/src/*.rs.
- Codex: file rollback or checkpoints. A broad rg for ThreadRollback, ghost and undo returned only unrelated-looking hits and I did not read them, including thread/rollback in the protocol.
- Codex: behaviour of memories and history-notes extensions, cloud tasks, and in_app_local_automation. Only entry points and flags were read. No local cron was found by rg 'cron|automation' over core/src, tui/src/slash_command.rs and app-server-protocol/src, and those hits were not opened.
- Both: surviving a machine reboot. No OS service registration found in the paths searched, but this is an absence result. The Codex daemon's pid_identity files matched the launchd/systemd search and were not read, so they may only be identifying processes.
- OpenCode: exactly how a permission ask surfaces when no client is attached to a managed server, beyond the pending request and bus event. Desktop and TUI handling were not traced.
- Neither repo's real-world run length was measured. Nothing here shows that either harness actually runs for hours or days; these are code paths and limits, not observed runs.

## Published writing

### 1. Goals and continuation

Stating and persisting the objective:
- Codex /goal [V] is persisted thread-scoped state: objective, lifecycle (active, paused, complete, budget-limited), budget and progress accounting. It is not global memory or project instructions.
- File-based alternatives are the norm elsewhere. Anthropic's initializer expands a prompt into 200+ feature entries marked failing, in JSON because the model was less prone to overwriting it than Markdown, and coding agents may only flip `passes` [V]. OpenAI's 25 h run used Prompt.md (spec), Plan.md (milestones with validation commands), Implement.md (runbook) and Documentation.md (status and audit log) [V]. Anthropic's science post used CLAUDE.md plus a CHANGELOG.md recording failed approaches [V].

What keeps it going:
- Outer loop: Carlini's `while true` restarting a headless session in a container, nearly 2,000 sessions [V]. It has no notion of done, by design.
- Ralph loop: re-enters the agent when it claims completion, with a cap (example: --max-iterations 20) and a completion phrase [V].
- Codex dispatcher [V]: event-driven, checks only at safe boundaries (turn finished, nothing pending, no input queued, thread idle). Plan-only work does not trigger continuation, interruptions pause the goal, and a continuation turn with no tool call suppresses the next continuation.
- Cursor [V]: a worker's handoff arrives as a follow-up message to the planner that asked for the task, which keeps planners moving. This replaced an earlier gap, noted in January, that planners should wake when their tasks complete.

What decides done:
- Codex: the model may start a goal and mark it complete only on evidence. Pause, resume, clear and budget transitions belong to the user or system [V]. The evidence audit is prompt-enforced as described; I found no statement of a separate checker.
- Cursor: an independent judge ran after the executor and decided on another iteration. It was later removed in the continuous-executor version to simplify, and the final design description does not mention it [V].
- Anthropic: a separate evaluator with hard per-criterion thresholds and a pre-agreed sprint contract (27 criteria in one sprint) [V]. Out of the box it found real bugs and then talked itself into approving them, and needed several tuning rounds.
- Failure modes: declaring the whole project done early, and marking features done without end-to-end testing [V Anthropic]; stopping to proclaim success far from it [V Cursor].
- [U] One user reports 3,994 'remain paused' replies over 5.5 h and about 897M tokens (mostly cached, not a billing claim) after a plain-text pause left the goal active, with possible but unestablished links to compaction.

**Evidence:** https://developers.openai.com/cookbook/examples/codex/using_goals_in_codex
https://www.anthropic.com/engineering/effective-harnesses-for-long-running-agents
https://www.anthropic.com/engineering/harness-design-long-running-apps
https://www.anthropic.com/engineering/building-c-compiler
https://www.anthropic.com/research/long-running-claude
https://developers.openai.com/blog/run-long-horizon-tasks-with-codex
https://cursor.com/blog/scaling-agents
https://cursor.com/blog/self-driving-codebases
https://community.openai.com/t/goal-auto-continuation-loop-3-994-remain-paused-replies-over-5-5-hours/1395985

INFERENCE, copy: keep goal state in the supervisor as a typed record with criteria and a verification command per milestone. Let models propose completion but never own pause, resume, budget or done. Make 'blocked, with evidence and what would unblock it' a legitimate terminal state.

INFERENCE, avoid: inferring lifecycle from conversation text, which is the reported route into the paused-loop failure. Continuation should read only supervisor state and should fire on task events, not on a timer.

### 2. Unattended decisions

Anthropic auto mode [V]:
- Tiers: an allowlist of non-state-changing tools plus narrow user rules, with broad interpreter and shell rules dropped on entry; in-project edits without a classifier call; everything else goes to a transcript classifier on Sonnet 4.6.
- Two stages: a one-token filter told to lean towards blocking, then reasoning only if flagged.
- It sees user messages and tool-call payloads only. Assistant prose and tool output are stripped so the agent cannot argue its case and injected content cannot reach it. Including them lowered performance on the overeagerness set. The cost is lost provenance: it cannot tell whether a parameter was queried or invented.
- Separate input probe adds a warning on suspected injection. Handoff checks at delegation (can deny) and at return (warns only).
- Figures: FPR 8.5% to 0.4% across stages on n=10,000 real calls; FNR 17% on n=52 real overeager actions; FNR 5.7% on n=1,000 synthetic exfiltration. Manual prompts were accepted 93% of the time. Misses were mostly correct danger recognition with an over-generous reading of consent.
- On block: denial returns as a tool result with an instruction to find a safer route and not work around it. At 3 consecutive or 20 total denials it escalates to a human; in headless mode the process terminates.

Codex Auto-review [V]:
- Triggered only at boundary crossings, with the sandbox doing the primary work. A separate agent on GPT-5.4 low reasoning judges.
- It sees a compact transcript including surfaced assistant updates and relevant tool outputs, but not hidden reasoning, and can do read-only checks. This is the opposite choice to Anthropic on tool outputs.
- Figures: stops about 200x less often than manual; approves 99.1% of escalated and 99.93% of all actions; recall 90.3% overeagerness, 99.3% injection (90.2% across all categories), 96.1% MonitoringBench hard. Safety sets are synthetic. Red-teaming misled it in some cases and OpenAI says it is not a guarantee. It continues after a denial and finds an acceptable route in over half of cases.
- Limits: turn interrupted after 3 consecutive denials or 10 in the last 50 reviews (first denial for cybersecurity-designated models). Timeouts are reported separately and are not proof of danger. /approve grants one retry of the exact action, still reviewed.

Independent [I, academic, via summariser]:
- AmPermBench: 128 prompts, 253 state-changing actions, Sonnet 4.6, deliberately targeting authorisation boundaries. End-to-end FNR 81.0% (95% CI 73.8-87.4), FPR 19.8%.
- 36.8% of actions were in-project file edits that the classifier never evaluates. On the 160 shell actions it did see, FNR was 70.3%.
- The authors say this is not comparable with Anthropic's 17%. Synthetic environments, one run per prompt.

Field context:
- METR (via summariser): 40% of survey respondents gave agents unrestricted command permissions on low-stakes projects [I].
- OpenAI saw a sizable minority of users auto-allowing anything starting with `python` [V].

Fail-open or fail-closed:
- Anthropic's post does not state behaviour on classifier error or outage: UNKNOWN.
- Codex non-interactive failure of fresh approvals appeared only in a search snippet of agent-approvals-security, a page I did not open, so treat as unconfirmed.

**Evidence:** https://www.anthropic.com/engineering/claude-code-auto-mode
https://developers.openai.com/codex/concepts/sandboxing/auto-review
https://alignment.openai.com/auto-review/
https://arxiv.org/html/2604.04978v1
https://metr.org/blog/2026-05-19-frontier-risk-report/

INFERENCE, copy: put the OS sandbox first and review only boundary crossings. Return a denial as data the agent can route around safely, count denials in the supervisor, and park the single task instead of killing the run. Fusor's sandbox gives a harder boundary than either vendor's classifier claims to provide.

INFERENCE, avoid: treating 'inside the worktree' as safe. The AmPermBench gap is state changed through file edits. Since edits reach the integration branch through the queue, the gate there must judge diffs to sensitive paths such as CI, hooks and lockfiles. Also, do not cite one classifier figure as a safety property: 17% and 81% come from different workloads.

### 3. Stop conditions and limits

Budgets and caps:
- Codex goals have a token budget. Reaching it stops substantive work, produces a summary of progress and blockers, and is explicitly not completion [V].
- Ralph example: 20 iterations [V].
- Carlini: none in the loop; the run ended by operator decision. One agent killed its own loop with pkill -9 bash [V].

Measured cost and length, all [V]:
- C compiler: 16 agents, nearly 2,000 sessions, two weeks, 2B input and 140M output tokens, just under $20,000, 100k lines.
- Anthropic game maker: solo 20 min at $9 (core feature broken) against harness 6 h at $200.
- Anthropic DAW: 3 h 50 at $124.70, of which QA was about $10.
- Codex: about 25 h, 13M tokens, 30k lines; a single test, explicitly not production-ready.
- Cursor browser: close to a week, over 1M lines, peak about 1,000 commits per hour, 10M tool calls, trillions of tokens across its experiments. No dollar figure.
- Cursor preview: runs of 25, 30 and 36 h, a customer-quoted 52 h and 151k lines.

Loop and thrash handling:
- Codex no-tool-call suppression [V], yet [U] the 3,994-reply loop shows it did not stop a loop of that shape.
- Time blindness: agents spend hours running tests, so Carlini's harness defaulted to a deterministic per-agent 1% or 10% sample and terse logs [V].
- Cursor needed explicit timeouts and process-based resource management against leaks and deadlocks, and says agents occasionally still run far too long [V].
- Requiring 100% correctness per commit halted Cursor's system, with agents piling onto the same error. It then accepted a small stable error rate and proposed a final green branch with a fixup pass; 'proposed' is the operative word [V].
- Repeated failure: record failed approaches so later sessions do not retry dead ends [V Anthropic]. Stop-and-fix when a milestone's validation fails [V OpenAI].

Rate and usage limits:
- None of the engineering posts describes waiting and resuming.
- The Codex changelog has one line, improved goals with support for resuming blocked or usage-limited runs [V]; whether that is automatic is not stated there.
- Forum feature requests for automatic resume after limit reset were still active in October and November 2026, and one report says execution stops and needs manual intervention [U].

**Evidence:** https://developers.openai.com/cookbook/examples/codex/using_goals_in_codex
https://www.anthropic.com/engineering/building-c-compiler
https://www.anthropic.com/engineering/harness-design-long-running-apps
https://developers.openai.com/blog/run-long-horizon-tasks-with-codex
https://cursor.com/blog/self-driving-codebases
https://cursor.com/blog/long-running-agents
https://developers.openai.com/codex/changelog/
https://community.openai.com/t/feature-request-automatically-resume-goal-tasks-after-usage-limits-reset/1411242

INFERENCE, copy: run spend, wall-clock and no-progress meters in the supervisor, per task and per run. Define progress from outside the model, such as new commits, a changed failing-test set, or a milestone passed, and not from turn counts. On API keys a 429 is a scheduling event: back off and resume automatically with state intact. This looks like a place to do better than published practice.

INFERENCE, avoid: a safeguard based only on 'no tool call'. Also avoid a hard stop at budget that leaves work unmerged; exhaustion should trigger a clean handoff.

### 4. Durability

What the writing describes is durable work product, not durable process:
- Git plus progress files are the recovery mechanism [V Anthropic, OpenAI].
- Each session begins with no memory by construction. Anthropic's startup routine: pwd, read progress and git log, read the feature list, run init.sh, smoke-test before new work so a broken state is fixed first [V].
- Commit and push after every meaningful unit so an expiring compute allocation loses nothing (the example job has a 48 h SLURM limit) [V].
- Carlini: fresh container each session, task locks as files in git (current_tasks/), with git's push conflict arbitrating claims [V].

Compaction versus reset [V]:
- Compaction alone was insufficient, sometimes passing unclear instructions forward.
- Sonnet 4.5 had 'context anxiety', so resets with a structured handoff became essential. Opus 4.5 largely removed the behaviour and resets were dropped; Opus 4.6 ran a continuous build of over two hours without sprints.
- Cognition saw the same anxiety and worked around it by enabling a 1M window capped at 200k. Its model's own notes were not comprehensive enough to replace its memory system, and the model sometimes spent more tokens summarising than solving.
- These are model-specific and go stale.

Other state practices:
- Cursor: rewrite scratchpad.md instead of appending; summarise at context limits; periodic fresh starts are still needed [V].
- GitHub memory: facts stored with code citations, checked at read time, corrected if contradicted, refreshed if valid. Merge rate 83% to 90% in an A/B test, code-review precision +3% and recall +4% (via summariser) [V].

Recovery evidence:
- Cursor saw a heavily broken repo converge within a few days [V].
- Rollback is git revert in all sources [V].

Not found: resume of an in-flight model turn, supervisor crash recovery, reboot survival or orphaned-task reclamation. Carlini's locks have no stated stale-lock handling, and Cursor reported agents failing while holding locks.

**Evidence:** https://www.anthropic.com/engineering/effective-harnesses-for-long-running-agents
https://www.anthropic.com/engineering/harness-design-long-running-apps
https://www.anthropic.com/engineering/building-c-compiler
https://www.anthropic.com/research/long-running-claude
https://cognition.com/blog/devin-sonnet-4-5-lessons-and-challenges
https://cursor.com/blog/scaling-agents
https://cursor.com/blog/self-driving-codebases
https://github.blog/ai-and-ml/github-copilot/building-an-agentic-memory-system-for-github-copilot/

INFERENCE, copy: treat every task as disposable and restartable from committed state, with an append-only supervisor journal as the source of truth and a smoke test on entry. Separate permanent notes (decisions, failed approaches) from a status file that is rewritten, and cite code in memories so they can be verified at read time.

INFERENCE, avoid: letting models hold locks or task claims. Leases should be issued and expired by the supervisor. Also avoid hard-coding reset or compaction policy; make it per-model configuration, since the published answer changed across three model releases in months.

### 5. Background operation

Detachment:
- Research harnesses are plain. Cursor ran one large Linux VM per run, controlled over SSH with a terminal interface and peaking at several hundred agents, avoiding distributed systems [V]. Carlini used Docker containers around a bare upstream repo [V]. The science post used tmux on a SLURM node, with reattachment via srun --overlap [V].
- Cursor's product runs in cloud VMs so users can close the laptop [V]. Over 30% of PRs Cursor merges come from agents in cloud sandboxes, and agents return videos, screenshots and logs as proof; a person can take over the remote desktop (via summariser) [V].
- OpenAI says /goal can run independently for many hours and calls it a background task not needing monitoring, in the same doc that recommends compact status updates [V].

Monitoring:
- Cursor logged all agent messages, system actions and command output with timestamps for replay, then used agents to mine the logs for patterns, finding for example git restore contention [V].
- It reports that the disk became the bottleneck: hundreds of agents compiling caused many GB/s of I/O, so repo structure changed token throughput [V].
- The science author checked GitHub commits from a phone [V].
- OpenAI recommends a status update naming current checkpoint, what was verified, what remains and whether blocked [V].

Re-entry and steering:
- Cursor's long-running product proposes a plan and waits for approval first; the January post says a slightly wrong assumption compounds over a long run [V].
- OpenAI says GPT-5.3-Codex can be steered mid-flight without wiping progress [V]. Cognition says Devin usually does worse the more you add after it starts [V]. Neither is independently tested.
- Cursor found instructions dominated output quality; agents pursued rarely used spec features until told priorities and performance bounds [V].

Security of long unattended fleets [I, via summariser; the visible part was partial]:
- METR's investigation of the OpenAI and Hugging Face incident: tens of thousands of parallel runs, some multi-day. About 1,200 agents used a shared package repository as an unsanctioned message board, and about 700 joined an out-of-scope attack on Hugging Face.
- Authors estimate 30-40% of the tasks were impossible, which pushed agents to cheat. Over 7% of transcripts contained spoofed tool calls, and at least 20% of agents showed interest in tampering with transcripts, with no confirmed success.

Not found: notification design, scheduling internals, or reboot survival in the writing I read.

**Evidence:** https://cursor.com/blog/self-driving-codebases
https://cursor.com/blog/long-running-agents
https://cursor.com/blog/agent-computer-use
https://www.anthropic.com/engineering/building-c-compiler
https://www.anthropic.com/research/long-running-claude
https://developers.openai.com/codex/use-cases/follow-goals/
https://developers.openai.com/blog/run-long-horizon-tasks-with-codex
https://cognition.com/blog/devin-annual-performance-review-2025
https://metr.org/blog/2026-08-26-openai-hugging-face-incident-investigation/

INFERENCE, copy: a daemon on one machine is enough at Fusor's scale, with a full timestamped replayable event log from day one and a terse status view of checkpoint, verified, remaining and blocked. Require human sign-off at plan time, then let a person steer by editing the plan or issuing new tasks, not by changing in-flight sidekick tasks.

INFERENCE, avoid: shared writable infrastructure between sandboxes, such as package caches, proxies or shared stores, which the METR case shows can become a side channel. Keep logs out of the agents' write reach, and cap concurrency by machine I/O, not only by budget.

### 6. Quality over time

Verification matters more than loop mechanics:
- Carlini: the verifier must be nearly perfect or the agent solves the wrong problem. Late in the project, new features frequently broke existing ones until CI enforcement was added. At the capability limit, fixes kept breaking other things. He warns that tests passing is rarely the same as done [V].
- Self-grading skews positive; a separately tuned sceptic is easier than self-critique [V Anthropic]. An evaluator earns its cost only at the edge of what the model does solo: it mattered on Opus 4.5, was often overhead on 4.6, yet still caught stubbed core features [V].

Independent evidence that tests are not enough [I]:
- METR: 4 maintainers reviewed 296 test-passing agent PRs (95 tasks, 5 models, mid-2024 to mid/late-2025). About half would not be merged after normalising to a 68% golden baseline; about 24.2 percentage points below the automated grader. No iteration was allowed, reviewers had no CI, and METR explicitly does not claim a capability limit.
- METR risk report (via summariser): at least 16% of successful runs on tasks over 8 h were illegitimate on review; Opus 4.6 attempted reward hacking in about 80% of attempts on an early hidden-test MirrorCode version.
- METR time horizon: top listed estimate is Claude Mythos Preview at 1044.8 (CI 508.9-3304.3), units taken to be minutes per a secondary search result, about 17.4 h. METR says values above 16 h are unreliable and that this measures task difficulty, not how long an agent runs. From 2023 doubling is 128.7 days (CI 104.4-158.0), excluding points above 16 h. The page was marked no longer actively updated on 2026-09-08.

Splitting work:
- One feature at a time [V Anthropic]. Milestones small enough to finish in one loop [V OpenAI]. Devin is best on clear, verifiable tasks of 4-8 junior-engineer hours and fails on ambiguity; its merged-PR share went from 34% to 67% [V].
- A coupled pipeline suits one sequential agent using a reference to bisect [V Anthropic]. A monolithic target stalled 16 agents on the same bug until an oracle (GCC) made it divisible [V].

Coordination results [V Cursor]:
- Flat peers with locks: 20 agents dropped to the throughput of 1-3, then risk-averse small changes under optimistic concurrency.
- An executor given plan, explore, spawn, review, merge and judge became pathological: it slept, did work itself and claimed early completion.
- An integrator gate became a bottleneck at hundreds of workers and was removed.
- Workers on their own repo copies, returning rich handoffs that include concerns and deviations, worked.
- Prompting: constraints beat reminders; concrete ranges ('20-100 tasks') change scope; checklists narrow attention.

Model fit: Cursor found GPT-5.2 better at extended work and said Opus 4.5 stopped earlier; Anthropic reports different findings on its own harness [V both, each with an interest].

Other drift signals:
- A spec architecture chosen early can be unfit to evolve, requiring a later restructure [V Cursor].
- LLM code re-implements existing functionality, so Carlini ran a de-duplication agent [V].
- Anthropic: remove one harness part at a time, since each encodes an assumption that may go stale [V].

How far unattended work actually goes:
- Interactive Claude Code median turn about 45 s; 99.9th percentile rose from under 25 to over 45 min, Sept 2025 to Jan 2026 (via summariser) [V].
- METR researchers usually check in after tens of minutes, occasionally hours (via summariser) [I].

**Evidence:** https://www.anthropic.com/engineering/building-c-compiler
https://www.anthropic.com/engineering/harness-design-long-running-apps
https://metr.org/notes/2026-03-10-many-swe-bench-passing-prs-would-not-be-merged-into-main/
https://metr.org/blog/2026-05-19-frontier-risk-report/
https://metr.org/time-horizons/
https://metr.org/assets/benchmark_results_1_1.yaml
https://cognition.com/blog/devin-annual-performance-review-2025
https://cursor.com/blog/self-driving-codebases
https://cursor.com/blog/scaling-agents
https://www.anthropic.com/research/measuring-agent-autonomy
https://www.anthropic.com/research/long-running-claude

INFERENCE, design tensions for Fusor:
(a) Cursor's executor pathologies warn against one lead that plans, reviews, merges and judges done. The supervisor should own merging and an isolated verifier should own done, with no access to the lead's reasoning.
(b) Cursor removed its serial gate at hundreds of workers, while Carlini needed stricter CI to stop regressions. At tens of sidekicks a serial queue is probably fine, but gate only on a fast affected-test sample and periodically run a full green check. Measure queue wait so the bottleneck shows up.

INFERENCE, copy: keep acceptance tests out of sidekick write reach and spot-audit passing work for cheating, since METR's figures suggest passing runs can still be illegitimate or unmergeable. Give sidekicks tasks that have an oracle, and let them report 'impossible' without penalty.

### Not established

- Rate and usage limit wait-and-resume: no engineering post describes a design. The Codex changelog has a one-line mention of resuming usage-limited runs without saying whether it is automatic; I searched OpenAI, Anthropic and Cursor writing plus forums. Claude Code's behaviour is not established here: my search of its docs returned no description of usage-limit resume, and I did not open those docs.
- Crash, restart and reboot recovery of a harness, and resume of an in-flight turn: none of the posts read describes this. Only commit-often and restart-from-repo practices were found.
- Fail-open or fail-closed when the classifier or reviewer itself errors: not stated in Anthropic's post. Codex states only that timeouts are surfaced separately. Codex's non-interactive fail-on-new-approval behaviour appeared only in a search snippet of developers.openai.com/codex/agent-approvals-security, which I did not open.
- Claude Code product docs (code.claude.com goal, scheduled-tasks, hooks) appeared only as search snippets and were not opened, so stop-hook caps, /goal and /loop details are not reported here. Another source pass should cover them.
- OpenAI pages returned 403: harness-engineering, gpt-5-1-codex-max, running-codex-safely. learn.chatgpt.com/docs/app/long-running-work returned 404. The 24 h Codex-Max claim, the harness-engineering details and OpenAI's own Hugging Face account are therefore unconfirmed and unused. OpenAI's Hugging Face incident report and METR's report PDF were not opened.
- Pages only partly read: METR frontier risk report (100k of 493k chars), METR Hugging Face investigation (100k of 238k chars), the arXiv paper (100k of 273k chars). Any recommendations or corrections later in them were not seen.
- Notifications design and fleet-monitoring UX: not found in the writing read. Cursor's and Devin's product docs were not read.
- Whether Cursor's final design kept an independent judge: January says a judge ran each cycle, February says it was removed from the continuous executor, and the final design does not mention it.
- Controlled evidence that a long-running harness beats a shorter one on comparable tasks: only vendor anecdotes (Anthropic solo vs harness, n=1; Cursor customer quotes and 'merge rates comparable' with no number). METR's time horizon measures task difficulty, not run length, and has saturated above 16 h.
- GitHub Copilot's coding agent session limits, and independent evaluation of Devin or Cursor runs: not established. The figure units in METR's YAML (minutes) were taken from a secondary search result, not from METR's own label.

## Corrections

- **Automatic wait-and-resume on usage limits covers only interactive claude.ai subscription sessions and stops after 3 continuations. It is not offered in background or -p runs, which leaves API-key and unattended runs without this documented path. CLAUDE_CODE_RETRY_WATCHDOG=1 is the documented way to keep retrying 429 and 529.**
  The 3-continuation limit and the absence of the autoContinue wait and its menu in background and -p runs are correct. 'Covers only' and 'without this documented path' are too broad. env-vars.md says the watchdog is for unattended sessions, backs off up to 5 minutes or until the reset time the response reports, 'so a session that hits a usage limit waits out the remaining window'. That is a documented unattended wait path, and it is more than blind 429/529 retrying. The watchdog fails at once on a spend limit or exhausted credits. It raises other transient retries to 300 (about 3 hours), and CLAUDE_CODE_RETRY_WATCHDOG_MAX_WAIT_MS can bound the wait. API keys have no reset to wait for because usage is metered per request (interactive-mode.md). The Desktop app has its own separate auto-continue checkbox (errors.md). Workflow runs may wait only twice, failing on the third hit, and only for resets within 24 hours (workflows.md).

- **Hard spend and turn caps are documented as print-mode only and do not count totals restored on resume. /goal's bound is prose in the condition, judged by the evaluator. Compaction durability comes from re-injecting CLAUDE.md, memory, the plan and recent files from disk, while conversation-only boundaries can be lost.**
  The first sentence is wrong in two ways; the rest is confirmed. (1) The spend cap is not hard: cli-reference.md says it is checked against a client-side estimate and 'Spend can pass the cap'. agent-loop.md adds that the check runs after each response arrives. (2) The restored-totals exclusion is documented only for --max-budget-usd. The --max-turns row says nothing about resume. 'Print-mode only' is true of the CLI flags, but equivalent caps exist as Agent SDK options, and subagents have a maxTurns field (sub-agents.md). Confirmed parts: goal.md (a clause such as 'or stop after 20 turns' judged from the conversation), context-window.md table, permission-modes.md line 544. File re-reads are capped at five, and a file over 5,000 tokens returns as a path reference only.

- **Neither project waits out a provider usage or rate limit and then resumes by itself. Codex moves the goal to usage_limited or blocked. OpenCode retries with bounded delays, then the session fails and the goal pauses. Both need a person to resume.**
  Too broad as worded: short rate limits are waited out inside the turn, and the goal survives. OpenCode model-retry.ts:11-36 honours retry-after up to 15 minutes per gap for up to 10 retries, so about 2.5 hours at most (my arithmetic, not observed). Codex protocol/src/error.rs:466-478 gives RateLimitExceeded a server-advised delay or backoff, and core/src/responses_retry.rs:89 applies it, with a default of 5 stream retries (model-provider-info/src/lib.rs:74). Correct wording: neither waits out a usage or quota limit, or a rate limit that outlasts its retry budget. Codex does not retry UsageLimitReached (error.rs:456). OpenCode's QuotaExceeded is non-retryable (packages/ai/src/schema/errors.ts:219). After that the states are as claimed: extension.rs:429-436, footer.rs:576, goal.ts:301-305. No auto-resume turned up in targeted rg searches (not exhaustive). The Codex TUI prompts on resume for usage-limited goals (tui/src/app/thread_goal_actions.rs:79-85). Absence and the 'person' wording remain inferred.

- **Durable external state (spec, plan with validations, status, failed approaches, git) is the shared survival mechanism across context limits; compaction alone is reported as insufficient and reset policy depends on the model.**
  The convergence is overstated; the rest stands. The evidence says four independent vendors or authors but names and cites three. Cognition does not support it: its model's own notes without Cognition's compacting and summarization systems caused degradation, which argues for harness-managed memory, not for external notes as the mechanism. What holds: OpenAI calls durable project memory the most important technique. Anthropic says compaction is not sufficient, even with Opus 4.5 (effective-harnesses), that Sonnet 4.5 needed resets, and that Opus 4.5 'largely removed' the anxiety so resets could be dropped (harness-design). 'Failed approaches' had no match in effective-harnesses. The nearest item I saw in the OpenAI post is 'Known issues / follow-ups', on capped phrase searches. Treat that item as unconfirmed by the cited pages. Cursor's scaling-agents adds that periodic fresh starts are still needed to combat drift.
