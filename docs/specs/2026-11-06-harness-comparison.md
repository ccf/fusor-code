# Harness comparison: compaction, permission UX and streaming TUI

Reference notes from reading source and public docs on 2026-11-06. Nothing was built or run. Items marked INFERENCE are judgement. File references are relative to each project's repo. Of the 30 strongest claims re-checked independently, 26 were confirmed and 4 were corrected; the corrections are at the end and override the text above them.

## Codex at commit cf39544 (Apache-2.0)

### Compaction

ANSWER: Compaction has two backends. A local path has the same model write a handoff summary. A remote path (OpenAI/Azure only) returns one opaque compaction item. Both keep recent user messages verbatim and re-render system context fresh. Tool output is capped when recorded, with no spill-to-disk or retrieval tool.

TRIGGERS
- Backend selection: `RemoteCompactionSupport::V2` for OpenAI and Azure Responses, otherwise local (model-provider/src/capabilities.rs:36-42). A provider override exists (capabilities.rs:50-52).
- Automatic limit: min(configured or catalog limit, 90% of the context window) (protocol/src/openai_models.rs:579-590).
- Hard cap: 95% of the window by default (openai_models.rs:413, core/src/session/context_window.rs:84-86).
- Fires when usage >= limit (context_window.rs:105-110). For a 272,000 window (core/… models-manager/models.json) that is 244,800 tokens, my arithmetic; the bundled entries I sampled set no `auto_compact_token_limit`.
- Config: `model_auto_compact_token_limit` (models-manager/src/model_info.rs:29-31) and a scope of `total` or `body_after_prefix` (protocol/src/config_types.rs:49-55).
- When it is checked: before sampling (core/src/session/turn.rs:1548-1578), and after sampling when follow-up is needed (turn.rs:745-749, 762-772).
- A comment admits there is no explicit loop guard on the mid-turn path (turn.rs:761).
- Model switch: compacts with the previous model on a compatibility-hash change or a downshift to a smaller window (turn.rs:1592-1674).
- Turn-end threshold: `model_post_turn_compact_threshold_percent` defaults to 0, meaning off (core/src/config/mod.rs:674-675, 4623-4625).
- Background compaction: `async_compaction` is under development and off by default, with a 65% threshold (features/src/lib.rs:2361-2366, config/mod.rs:238). A speculative result installs at a later checkpoint (core/src/session/async_compaction.rs:1-3, 155-174).
- Token-budget mode (feature-gated): skips summarizing and starts a new window (core/src/compact_token_budget.rs:15-19). Whether it is on by default was not checked.
- Manual: `/compact` (tui/src/slash_command.rs:99, core/src/tasks/compact.rs).
- Overflow recovery: an ordinary provider ContextWindowExceeded does NOT auto-recover in the same turn. It marks usage full and returns the error (turn.rs:2028-2031). The in-turn compaction retry applies only when Guardian's exhausted-review-budget state is set, once per model step (turn.rs:917-947). Otherwise the turn ends with an error event (turn.rs:975-1007), text at protocol/src/error.rs:128-131. INFERENCE: the next user turn compacts, because usage now reads full (protocol/src/protocol.rs:2597-2605, turn.rs:1561).

WHAT IS SUMMARIZED, KEPT, RE-INJECTED
- Local input: the full history plus a synthesized summarization prompt (core/src/compact.rs:275-282, prompts/templates/compact/prompt.md).
- Local kept verbatim: real user messages, newest first, up to 20,000 tokens, with the oldest selected one truncated (compact.rs:64, 745-836). The summary follows, prefixed with SUMMARY_PREFIX (compact.rs:410). Assistant items and tool outputs are not retained.
- Remote: history plus a `CompactionTrigger` item (core/src/compact_remote_v2_attempt.rs:228). The response must contain exactly one compaction item (core/src/compact_remote_v2.rs:478-482).
- Remote kept: user messages, hook prompts and non-final, non-descendant-progress agent messages (each at most 10,000 tokens) (compact_remote_v2.rs:565-614) under a 64,000-token budget (:93). Client-authored developer messages and tool outputs need feature flags (:569, 609).
- Undelivered agent mail is retained in both paths, up to 10,000 tokens per message (core/src/compact_pending_input.rs:10-30).
- Re-injected: freshly rendered initial context, including developer instructions (core/src/session/mod.rs:5062-5089) and world-state sections such as AGENTS.md, environment, permissions, collaboration mode and tools (core/src/context/world_state/mod.rs:1-21). It goes before the last real user message, with the summary or compaction item last (compact.rs:671-730).
- Plans: `update_plan` only answers "Plan updated" (core/src/tools/handlers/plan.rs:22-34), and no plan section exists in the world state. INFERENCE: plans survive only through the summary.
- Recently read files: not re-injected; a grep of world_state and compact*.rs found nothing.

SUMMARIZING MODEL
- The turn's own model and settings (compact.rs:865-877). On a switch, the previous model summarizes, with a fallback to the current one (turn.rs:1658-1662, core/src/compact_model_fallback.rs:9-33).
- There is no separate compaction-model setting (grep for compact(ion)_model and summar(y|ization)_model in core/src/config, config/src, config_types.rs found none).
- The prompt is configurable: `compact_prompt`, `experimental_compact_prompt_file` (config/mod.rs:4284, 4387-4394).
- Pre and PostCompact hooks can abort it (compact.rs:198-237).

TOOL OUTPUT, SEPARATE FROM SUMMARIZING
- Applied when recorded to live history: catalog default is 10,000 tokens (models.json); fallback is 10,000 bytes (model_info.rs:127). Both get a 1.2x serialization allowance (utils/output-truncation/src/lib.rs:18-22, core/src/context_manager/history.rs:669-678). `tool_output_token_limit` overrides it (model_info.rs:32-44).
- The header reports the original token count and line count (output-truncation/src/lib.rs:38-42).
- Exec collection is capped at 1 MiB in a head/tail buffer (core/src/unified_exec/mod.rs:75, utils/head-tail-buffer/src/lib.rs:6-15). The default per-call return is 10,000 tokens (unified_exec/mod.rs:74), adjustable with a `max_output_tokens` argument (tools/handlers/shell_spec.rs:56).
- The session store keeps more: truncation applies only to live history, "preserving full rollout payloads" (history.rs:617).
- Before a remote request: if over the window, tool outputs are rewritten newest-first to "Output exceeded the available model context and was truncated", stopping at the first non-output item (core/src/compact_remote_history.rs:19-20, 77-147, 204-209).
- Retrieval: no spill file or fetch tool found (grep for spill, overflow_file, truncated_output_path, full_output and output_path across tools, unified_exec, session and context_manager). INFERENCE: the model's options are re-running or polling a live process.

PROMPT CACHING
- Local overflow trims from the front "to preserve cache (prefix-based)" (compact.rs:365-374).
- `prompt_cache_ttl` is carried on compaction requests (compact.rs:326, compact_remote_v2_attempt.rs:196). Cached and cache-write tokens are reported in analytics (compact.rs:496-497).
- The cache key derives from the session, not the window (core/src/client.rs:721-741). INFERENCE: compaction does not rotate the key.
- `body_after_prefix` excludes the carried prefix from the limit (context_window.rs:68-80). The window prefix is placed first in the replacement history (compact.rs:102-116).

WHAT THE USER SEES AND FAILURES
- During: status header "Compacting context" with its own timer (tui/src/chatwidget/compaction.rs:6, 16-31).
- After: "Context compacted · {elapsed}" (compaction.rs:42-56).
- Retries: "Reconnecting... n/m" locally (compact.rs:378-393); remote stream retries are capped at 2 (compact_remote_v2.rs:96, 331-335).
- Compaction itself overflowing: local removes the oldest item and retries until one item is left, then marks usage full and errors (compact.rs:365-377). Remote does its output rewrite first; I saw no equivalent removal loop.
- Pre-turn failure: the incoming prompt is preserved and the error is sent after (turn.rs:275-305, snapshot test core/tests/suite/compact.rs:5901).
- Mid-turn failure: ends the turn (turn.rs:789-800).
- Post-turn failure: keeps the completed turn and logs a warning (turn.rs:910).

SUB-AGENTS
- Spawn context: v2 `fork_turns` defaults to "all" (full history) and "none" gives a fresh child; old turn counts are accepted but still fork everything (core/src/tools/handlers/multi_agents_v2/spawn.rs:221-238).
- Forking filters agent messages and rebuildable instructions unless `preserve_fork_prefix` is on (core/src/agent/history.rs:266-340).
- Limits: 6 threads, depth 1 by default (config/mod.rs:268, 278).
- Model: inherited by default, with an optional override (tools/handlers/multi_agents_spec.rs:17-18).
- Report back: terminal result goes to the parent as a `Message Type: FINAL_ANSWER` message, delivered best effort (core/src/agent/control/completion.rs:1-4, 26-48; core/src/context/inter_agent_completion_message.rs:42-46). `wait` returns a summary of who has updates, not the content (multi_agents_spec.rs:306).
- A delivered final answer is not retained by remote compaction (compact_remote_v2.rs:589-596).
- Feature state: v2 is Stable but default off; v1 `multi_agent` is Deprecated but default on (features/src/lib.rs:1636-1646).

INFERENCE, COPY: Keep user messages verbatim, re-render context fresh, and cap tool output at record time. Add what Codex lacks: a retrieval tool over Fusor's session store, so a capped result stays recoverable.
INFERENCE, AVOID: Do not let a provider overflow end the lead's turn, because background sidekick results may be arriving. Recover in-turn with a one-retry guard. Also make sure a delivered sidekick result survives compaction in some durable form, since Codex drops it.

### Permission UX

ANSWER: Codex layers an approval policy over an OS sandbox. Ordinary commands run sandboxed without a prompt. Prompts cover escalation, policy rules and dangerous commands. "Always" means an allow prefix rule on disk. "Session" means an exact key held in memory.

MODES AND DEFAULT
- Approval policies: `untrusted` (internal), `on-request` (default), `granular`, `never` (protocol/src/protocol.rs:1167-1190). A public `approval_policy="untrusted"` is rejected (core/src/config/mod.rs:4013-4018).
- UI presets: Read Only, Default, Full Access (utils/approval-presets/src/lib.rs:28-61).
- Defaults: trusted folder gets OnRequest, untrusted gets UnlessTrusted, otherwise the default (config/mod.rs:4021-4031).
- Sandbox default: ReadOnly, or WorkspaceWrite once a folder has a trust decision (config/src/config_toml.rs:876-882, protocol/src/config_types.rs:104-107).

PROMPT CONTENTS AND CHOICES (tui/src/bottom_pane/approval_overlay.rs)
- Shows optional Thread, Environment, Reason and Permission rule, then `$ <command>` highlighted, with the shell wrapper stripped by `strip_bash_lc_and_escape` (:721-766).
- Clipped headers offer a full view: "[… 34 lines] ⌃g view all" (approval_overlay/clipping_tests.rs and its snapshot).
- Exec, plain default: "Yes, proceed" (y), "Yes, and don't ask again for commands that start with `X`" (p, only if an amendment was proposed), "No, and tell Codex what to do differently" (esc) (:869-889, :938-941; snapshot chatwidget/snapshots/…approval_modal_exec.snap).
- Session option: the label "Yes, and don't ask again for this command in this session" exists (:903), but default exec decisions omit it (protocol/src/approvals.rs:404-411).
- "No, continue without running it" (:934) appears only if the request lists it, as human-required prompts do (core/src/tools/approvals.rs:836-840).
- Network: just this once, allow host for this conversation, allow host in future, no and block (:869-919).
- Patch: proceed; "don't ask again for these files" (a); No (:1042-1058).
- Permissions: grant for turn; for turn with strict auto review; for session; no (:1062-1090).
- No inline free-text deny: the "tell Codex" option aborts the turn, and I found no feedback field in the prompt, so INFERENCE: the user types their next message instead.

WHAT AN APPROVAL MATCHES, AND WHERE IT PERSISTS
- Always: an allow prefix rule appended to `<codex_home>/rules/default.rules` (core/src/exec_policy.rs:56-58, 511-557, 925-927; execpolicy/src/amend.rs:65).
- The prefix comes from the model's `prefix_rule` argument, valid only with `require_escalated` (tools/handlers/shell_spec.rs:254-256), or from a heuristic match on the command (exec_policy.rs:986-1005).
- Bare shells like `/bin/bash -c` are banned as prefixes (:59-64, 1040-1048). A proposal must approve every parsed command (:1056-1090).
- Session: in-memory `ApprovalStore` keyed on environment, executable, canonicalized argv, cwd, tty and permissions (core/src/tools/approvals.rs:282-300, core/src/tools/runtimes/unified_exec.rs:88-97, core/src/tools/sandboxing.rs:41-64). Exact, not prefix.
- Patches key per file, and all files must be approved to skip the prompt (sandboxing.rs:66-71, approvals.rs:305-318).
- MCP tool calls can amend policy across sessions; network rules persist per host (protocol.rs:4547-4555).

COMPOUND SHELL COMMANDS
- tree-sitter parses `bash -lc` scripts into sub-commands only if all are plain words joined by `&&`, `||`, `;`, `|`. Redirects, substitutions, parentheses and control flow are rejected (shell-command/src/bash.rs:25-98).
- On rejection, the whole argv is matched as one opaque command (exec_policy.rs:938-963).
- Each segment is evaluated and the strictest decision wins (execpolicy/src/policy.rs:368-379, 585-586; decision.rs:9-19).
- Sandbox bypass needs every segment explicitly allowed (exec_policy.rs:487-501).
- A separate literal parser finds dangerous words in complex scripts and "must not be used to prove" safety (bash.rs:129-135).

OS SANDBOX
- Backends: Seatbelt, bubblewrap plus Landlock, and Windows (sandboxing/src/{seatbelt,bwrap,landlock,windows}.rs).
- OnRequest in a restricted sandbox: non-dangerous, non-escalated commands run with no prompt (exec_policy.rs:878-897).
- Escalation is requested by the model through `sandbox_permissions` and `justification` (shell_spec.rs:241-250).
- Sandbox denial: under OnRequest or Never, the denial returns to the model rather than prompting a retry, except for network prompts (core/src/tools/orchestrator.rs:446-470; sandboxing.rs:349-356).
- Where retry prompts occur: `untrusted` or granular with sandbox_approval, with reason "command failed; retry without sandbox?" (orchestrator.rs:661-664).

HEADLESS
- `codex exec` defaults to `never` unless the reviewer is auto-review (exec/src/lib.rs:595-597, 795-811).
- Approval requests are rejected (:2193-2210) and elicitations auto-cancelled (:2176-2190).
- It refuses outside a trusted directory or git repo unless `--skip-git-repo-check` is passed (:1020-1024).
- Under Never: dangerous commands are forbidden, others run under the sandbox (exec_policy.rs:857-871).

AUTOMATIC APPROVAL
- Reviewer defaults to `user`; `auto_review` uses a prompted sub-agent (protocol/src/config_types.rs:180-190). The `guardian_approval` feature is Stable and default on (features/src/lib.rs:2098-2102). INFERENCE: the feature gates availability while the reviewer setting selects it.
- Default review model id is `codex-auto-review` (core/src/guardian/reviewer_config.rs:103).
- Timeout is 90 seconds (ext/guardian-reviewer/src/lib.rs:89).
- A failed review worker denies: "automatic approval review could not complete" (approvals.rs:745-749).
- `prompt-user` rules bypass the reviewer (approvals.rs:691-692, decision.rs:14-16).
- Escalating a sandboxed attempt needs a fresh review (orchestrator.rs:2-3, 491-501).
- PermissionRequest hooks can also resolve an approval (approvals.rs:12, 502).

WHAT THE MODEL IS TOLD
- Plain deny: "exec command rejected by user" or "patch rejected by user" as the tool result (core/src/tools/events.rs:454-467).
- Policy conflict: reason text such as "approval required by policy, but AskForApproval is set to Never" (exec_policy.rs:50-55, 205-207 in orchestrator.rs).
- Auto review: "This action was rejected due to unacceptable risk.\nReason: …" (prompts/src/guardian_instructions.rs:171).
- Abort (Esc): TurnAborted, not a tool result (approvals.rs:517), with a `<turn_aborted>` guidance fragment defined at core/src/context/turn_aborted.rs:12.
- A source TODO notes that some non-user failures also read as rejected (events.rs:445-453).

SUB-AGENT AND BACKGROUND APPROVALS
- Children inherit the parent's approval policy and permissions (core/src/agent/child_config.rs:202-218). Internal one-shot delegates must use `never` (core/src/codex_delegate.rs:67-76).
- Requests are per-thread. For an inactive thread the TUI surfaces the overlay in the active view with a "Thread: name [role]" line and an `o` key to open that thread (tui/src/app/thread_routing.rs:1392-1428; overlay :566-575; snapshot …approval_overlay_cross_thread_prompt.snap).
- A widget lists up to three "Approval needed in <thread>" lines, then "/subagents to review requests" (tui/src/bottom_pane/pending_thread_approvals.rs:46-65).
- Several at once: the overlay holds a Vec and pops from the end, so the newest queued is shown next (LIFO) (:186-187, 222-224, 507-513).
- Esc or Ctrl+C answers only the current request and clears the rest of the queue (:515-551, test `ctrl_c_aborts_and_clears_queue`). INFERENCE: cleared requests stay pending in thread stores.
- On the active thread, prompts are deferred FIFO until assistant streams finish (tui/src/chatwidget/interrupts.rs:1-3, 33-35).

TRUST
- A first-run screen offers trust or quit; the choice is saved in config under projects (tui/src/onboarding/trust_directory.rs:66-97; config/mod.rs:2504-2569). "Open restricted" applies to folders already marked untrusted.
- Untrusted folders have project config, hooks and exec policies "loaded but disabled"; skills still load (config/src/loader/mod.rs:133-135, 1148; trust_directory.rs:66-68).

INFERENCE, COPY: The fail-closed parser model: plain sub-commands only, otherwise treat as opaque; a suggested prefix must cover every segment; bare shells can never be a prefix. Pair that with sidekicks in `never`-style sandboxes so a human only sees real escalations.
INFERENCE, AVOID: LIFO order and queue-clearing Esc would be wrong for many parallel sidekicks, because one Esc can drop a batch. Use FIFO, always label the source sidekick, and make Esc apply to one request. Also separate "deny and continue" from "abort the turn", since aborting the lead for one sidekick's request would stall the rest.

### Streaming TUI

ANSWER: ratatui 0.30.2 with a forked crossterm. Default is an app-owned alternate-screen transcript, with inline scrollback as a selectable mode. Frames are buffer-diffed inside synchronized updates. Markdown streams through a newline gate into a stable region plus a mutable tail, drained by an adaptive two-speed queue.

FRAMEWORK AND RENDERING MODEL
- Dependencies: Cargo.toml:386, 459, 680. A custom Terminal is derived from ratatui's (tui/src/custom_terminal.rs:1-23).
- Fullscreen transcript defaults to true (config/src/types.rs:936-939), and applies only when the alternate screen is enabled (tui/src/transcript_mode.rs:13-19).
- Alt-screen `auto` is on except Terminal.app over SSH; `--no-alt-screen` or `never` disables it (tui/src/lib.rs:2358-2376).
- Owned mode keeps retained cells with its own scrolling, selection and search (tui/src/transcript_view.rs:1-6).
- Scrollback mode writes finished history into native scrollback with escape sequences, plus an inline viewport (tui/src/insert_history.rs:1-5).
- A picker chooses the mode for the next launch (tui/src/chatwidget/tui_mode_picker.rs:11-20).
- Incremental: frames are computed by `diff_buffers` (custom_terminal.rs:431, 634).
- Redraws are coalesced by a scheduler actor and capped at 120 FPS, about 8.33 ms (tui/src/tui/frame_requester.rs:1-13; tui/src/tui/frame_rate_limiter.rs:4, 13).

STREAMING MARKDOWN
- Source is collected and only completed lines are committed; the full source is re-rendered, so width changes stay correct (tui/src/markdown_stream.rs:1-9, 20-28).
- Two regions: a stable region drained to history, and a mutable tail shown in the active cell (tui/src/streaming/controller.rs:3-10).
- Tables are held back from the header onward until their top-level block is stable (controller.rs:13-21; tui/src/streaming/table_holdback.rs:1-11).
- Transformable fences (markdown, Mermaid) stay mutable while last (controller.rs:23-26).
- An open tagged code fence has an append-only highlight fast path (tui/src/streaming/code_fence.rs:1, 12).
- An unterminated line gets a disposable preview capped at 8 KiB that never enters scrollback, and it withholds unfinished links (tui/src/streaming/prose_preview.rs:1-5, 17).
- On finish, stream rows consolidate into a source-backed cell (controller.rs:30-34, tui/src/app/resize_reflow.rs:309-315).
- Drain policy: Smooth drains one line per tick. CatchUp drains everything queued (tui/src/streaming/chunking.rs:3-7).
- Thresholds: enter at 8 lines or 120 ms oldest age; exit at 2 lines and 40 ms, held for 250 ms; re-entry hold 250 ms; severe bypass at 64 lines or 300 ms (chunking.rs:85-116).
- Tick interval equals the frame interval (tui/src/app.rs:472, tui/src/tui.rs:102, tui/src/app/event_dispatch.rs:1172-1180).

DIFFS, TOOL CALLS, COLLAPSING
- Unified diffs have line numbers, gutter signs, per-hunk syntax highlighting and theme-aware backgrounds with fallbacks for 256 and 16 colors (tui/src/diff_render.rs:1-30, history_cell/patches.rs:47-59).
- Exec cells: tool output previews capped at 5 lines, user shell commands at 50 (tui/src/exec_cell/render.rs:43-44).
- Omitted output reads "… +N lines (⌃t to view transcript)" (render.rs:311, 783, 1015).
- Owned mode: 3-line previews with local disclosure keeping full output (history_cell/activity_preview.rs:7, 11-15; exec_cell/compact.rs:1, 19-38).
- Live output is bounded: all output up to 1 MiB, then the first and last 50 lines, with long lines clipped (exec_cell/live_output.rs:5-17).
- Adjacent activity is grouped (history_cell/activity_group.rs:1-14).

INPUT DURING STREAMING
- Esc (configurable) or Ctrl+C interrupts (tui/src/chatwidget/interaction.rs:331-344, 655-717).
- Enter while a turn runs submits a steer (tui/src/chatwidget/input_flow.rs:63-87), protocol `TurnSteerParams` (app-server-protocol/src/protocol/v2/turn.rs:321).
- The preview says "Messages to be submitted after next tool call", and Esc means interrupt and send immediately (tui/src/bottom_pane/pending_input_preview.rs:14-22, 98-104; interaction.rs:331-344).
- Tab queues a follow-up for the end of the turn; with no task running it submits like Enter (tui/src/bottom_pane/chat_composer.rs:135-136, 860).
- Queued inputs drain one at a time when idle (tui/src/chatwidget/input_submission.rs:249-269).
- Shift+Left pops queued input back to the composer (pending_input_preview.rs:47).
- Steers rejected by a non-regular turn are retried first at turn end (tui/src/chatwidget/input_queue.rs:38-39; preview :128).

RESIZE, SCROLLBACK, FLICKER
- Width resize treats in-memory cells as truth, clears Codex-owned history and re-emits it; debounce is 75 ms (tui/src/transcript_reflow.rs:3-18).
- A resize during streaming forces one final reflow after consolidation (transcript_reflow.rs:11-13).
- Scrollback mode clears scrollback and screen for this; owned mode does not clear (resize_reflow.rs:292-300).
- Replay row caps: VS Code 1,000, Windows Terminal 9,001, WezTerm 3,500, Alacritty 10,000 (tui/src/resize_reflow_cap.rs:19-22).
- tmux: a 500 ms worker recovers lost resize notifications (tui/src/tui/size_monitor.rs:1-19).
- Per-terminal scrollback strategy: Standard, Zellij, FullScreen (tui/src/tui/scrollback.rs:19-37).
- Flicker: all draws run in `sync_update` (tui.rs:1370); cursor queries run before it to avoid racing the event reader (tui.rs:1364-1366); a fresh fullscreen launch waits for its first frame (tui.rs:839); unchanged history tails append only (tui/src/tui/history_tail.rs:1-2); the status indicator returns only once streams are idle (tui/src/chatwidget/streaming.rs:185-191); the first fast character is held to detect pastes (tui/src/bottom_pane/paste_burst.rs:9, 16).

PARALLEL AGENTS
- I found no live multi-pane view in the chat surface. INFERENCE from the modules read; a command center exists (`/agents`) and I did not read its layout.
- Each sub-agent is a thread. The transcript shows "Started/Interacted with/Interrupted/Completed <path>" rows (tui/src/multi_agents.rs:326-331).
- Previews are capped at 160 to 240 graphemes (multi_agents.rs:30-32).
- Picker: `/subagents`, entries with running and closed state (multi_agents.rs:35-47; slash_command.rs:145). Alt+Left and Alt+Right switch threads (multi_agents.rs:106-112).
- Background terminals: a summary footer plus `/ps` and `/stop` (tui/src/bottom_pane/unified_exec_footer.rs:1-5; slash_command.rs:131-132).

TESTING
- 1,493 `.snap` files under tui (`find tui -name '*.snap' | wc -l`) and 1,317 snapshot-assert lines (`grep -rn 'insta::assert_snapshot\|assert_snapshot!' tui/src tui/tests | wc -l`).
- `VT100Backend` feeds real escape output through a vt100 parser, with scrollback support (tui/src/test_backend.rs:13-42).
- Integration suites: vt100_history, vt100_live_commit, and tmux-driven resize tests against the real binary (tui/tests/suite/mod.rs; resize_reflow.rs:19-311).
- Pure policy units are tested in isolation (frame_rate_limiter.rs:1-7).
- Request shapes are snapshotted in core (core/tests/suite/compact.rs:5966).

INFERENCE, COPY: The newline gate, stable-plus-tail split, table holdback and two-speed drain port directly to ratatui, and source-backed cells make resize tractable. Copy the vt100 backend early, since scrollback bugs are invisible to plain buffer snapshots.
INFERENCE, AVOID: Do not make users switch threads to follow sidekicks: Codex's model suits a few agents, while Fusor's lead-and-sidekick shape needs one always-visible, compact status region. Also pick one transcript owner early. Codex carries two renderers and terminal-specific scrollback repair, which is a large cost to take on by default.

### Not established

- Server-side remote compaction: what the provider's opaque item contains and how it summarizes. Only the client side is in this repo (searched compact_remote_v2*.rs).
- Whether untrusted folders suppress AGENTS.md. agents_md_manager.rs keys its cache on trust level (core/src/agents_md_manager.rs:48, 87-91), but I did not trace the gating.
- Whether session approval stores are shared between parent and child sessions. ApprovalStore is built at core/src/session/session.rs:2020; the sub-agent path was not traced.
- Exact fate of queued approvals cleared by Esc. They look pending in thread stores (inference from thread_routing.rs:1403-1432); this was not run.
- Layout of the `/agents` command center, including whether it shows parallel agents live. Only the slash description and the picker code were read.
- Whether long diffs in history are collapsed by a line limit. No such cap was found in diff_render.rs or patches.rs by grep, and neither file was read in full.
- Which token-budget and auto-review defaults apply to hosted models at runtime, since the model catalog can be refreshed remotely. Only the bundled models.json was checked, and only its first 12 entries were printed.
- The cited docs/tui-stream-chunking-*.md files are referenced in chunking.rs:75-77 but are not in this tree (`find .. -name 'tui-stream-chunking*'` found nothing). docs/execpolicy.md and docs/sandbox.md only link to the external site, which I did not fetch.

## Gemini CLI at commit d6c8367 (Apache-2.0)

### Compaction

The project calls this "compression". Two systems coexist. The default is ChatCompressionService. An experimental context manager is off by default.

TRIGGERS
- Automatic: checked before each send (core/core/client.ts:732). It fires when the token count is at least threshold x model limit (core/context/chatCompressionService.ts:584-588).
  - The threshold default is 0.5 (chatCompressionService.ts:45; cli/config/settingsSchema.ts:1116; setting `model.compressionThreshold`, docs/cli/settings.md:107). A remote experiment flag can also supply it when the local value is unset (core/config/config.ts:3461-3475).
  - The Gemini limit is 1,048,576 tokens (core/core/tokenLimits.ts:20,35). Gemma 4 is 256,000. 0.5 of 1,048,576 is about 524k tokens (my arithmetic).
  - The count is the provider-reported last prompt count, or a local estimate if that is 0 (chatCompressionService.ts:576-580).
- Manual: `/compress`, with aliases `/summarize` and `/compact` (cli/ui/commands/compressCommand.ts). It passes force=true.
- Provider-error overflow recovery: not found. There is a pre-flight guard instead. If the estimated request exceeds the remaining tokens, the client emits ContextWindowWillOverflow and returns without sending (client.ts:746-758). The UI cancels and prints an info line, suggesting `/compress` only when more than 25% of the window is used (cli/ui/hooks/useGeminiStream.ts:1545-1565). A grep of core/core, utils, fallback and agents for phrases such as "too long", "exceeds the maximum" and "context_length" found no retry path that compresses. MAX_TOKENS finish reasons only produce a suggestion text (core/utils/constants.ts:21-26).

WHAT IS SUMMARIZED AND KEPT
- Split: the oldest ~70% by JSON character count is summarized and the newest ~30% is kept (COMPRESSION_PRESERVE_THRESHOLD = 0.3, chatCompressionService.ts:350,638-644). The split falls only on a user message that is not a function response, so call/response pairs stay intact (:379-387).
- The summarizer normally gets the original history, or the budget-truncated version if the original is at or above the model limit (:663-666).
- The kept tail is verbatim, except that tool responses are subject to a 50,000-token reverse budget. Walking newest to oldest, responses over budget are spilled to a file and replaced with a head-and-tail excerpt (:355,445-545). The function's comment says "last 30 lines", but the code uses formatTruncatedToolOutput, which keeps 20% head and 80% tail of the character threshold (core/utils/fileUtils.ts:814-833).
- Output is a structured XML `<state_snapshot>` with overall_goal, active_constraints, key_knowledge, artifact_trail, file_system_state, recent_actions and task_state (core/prompts/snippets.ts:898ff). The prompt tells the model to treat history as raw data and ignore embedded instructions. A prior snapshot must be merged into the new one (chatCompressionService.ts:672-674).
- Two LLM calls per compression: a summary, then a "probe" turn asking the model to critique it and emit an improved final version (:699-726).
- New history is [snapshot as user, "Got it" as model, ...kept tail] (:746-756).

RE-INJECTED AFTERWARDS (client.ts:1305, :417-433)
- A new chat is started, which rebuilds the system prompt with system instruction memory (getSystemInstructionMemory), environment context, and full IDE context on the next send (forceFullIdeContext).
- Plan: there is no file re-injection. If an approved plan exists, the compression prompt requires its path and per-step status in the snapshot (snippets.ts:899-906).
- Todos and recently read files: I found no re-injection of either in this path. Todo and task state survive only through task_state (inferred from reading the path, not from an exhaustive search).

MODEL
- A per-model alias maps to a compression model, usually same family (chatCompressionService.ts:405-430). chat-compression-default is gemini-3-pro-preview and 3-flash maps to a flash model (core/config/defaultModelConfigs.ts:292-326).
- Aliases are overridable through model config settings (docs/reference/configuration.md:854-884). There is no dedicated "compression model" setting.

TOOL OUTPUT HANDLING, SEPARATE FROM SUMMARIZING
1. Spill at execution: shell string output above min(40,000 chars, 4 x remaining tokens) goes to `<projectTemp>/tool-outputs/session-<id>/` (core/config/config.ts:487,3855-3862; core/scheduler/tool-executor.ts:228-250). There is also a 64 KB stored cap (core/utils/constants.ts:18).
2. Masking, every send (client.ts:742,1326): the newest 50k tool tokens are protected and the latest turn is skipped. Masking runs only when at least 30k prunable tokens exist. Each prunable output is written to a file and replaced by a `<tool_output_masked>` preview plus path (core/context/toolOutputMaskingService.ts:25-27,54-65,150-154,369-376). ask_user, activate_skill and plan tools are exempt (:36-41).
3. Collapse: at a history of 256 KB or more, responses older than the last 3 tool turns are cut to 2 KB and binary is dropped. Retrieval tools such as read_file and grep are exempt within a 64 KB budget (chatCompressionService.ts:50-100,160-344; client.ts:1334-1338).
- Retrieval: the message gives a path and the model reads it with normal file tools. config.isPathAllowed permits the project temp dir (config.ts:3362-3365). There is no dedicated retrieval tool.

PROMPT CACHING
- docs/cli/token-caching.md says caching applies automatically for API-key and Vertex auth, not OAuth/Code Assist.
- The code passes a cachedContent field through and reports cachedContentTokenCount (core/code_assist/converter.ts:170,325). No caches.create call was found.
- The only code consideration found: retry nudges are appended to contents rather than the system instruction, explicitly to preserve the prefix cache (core/core/geminiChat.ts:1122-1124).
- Compression's cache effect is not addressed in code or in that doc.

USER-VISIBLE
- Auto: a line "Context compressed from X% to Y%." with secondary text "Change threshold in /settings." (useGeminiStream.ts:1502-1530).
- Manual: a spinner "Compressing chat history", then token counts or a status message (cli/ui/components/messages/CompressionMessage.tsx). A second `/compress` during a run gets an error line (compressCommand.ts). Prompts submitted during compression are queued (cli/ui/AppContainer.tsx:1670; cli/ui/hooks/useMessageQueue.ts).
- Hook: a PreCompress hook fires with trigger manual or auto (chatCompressionService.ts:571-574).

FAILURE HANDLING
- Status enum: core/core/turn.ts:183-200.
- Inflated result (new count above original): history is unchanged and hasFailedCompressionAttempt is set for auto runs (client.ts:1283-1288).
- After that flag, auto runs skip the LLM entirely and apply budget truncation only, with status CONTENT_TRUNCATED, while a manual force can still summarize (chatCompressionService.ts:611-636).
- Empty summary: returns COMPRESSION_FAILED_EMPTY_SUMMARY with no history change (:728-744). This does not set the failure flag in client.ts.
- Summarizer overflow: guarded by sending truncated history at or above the model limit. A retry on a summarizer error was not found. Manual exceptions are caught and displayed (compressCommand.ts).

SUB-AGENTS
- Each runs in its own chat loop with a system prompt, environment context, session memory plus query; defaults are 30 turns and 10 minutes (core/agents/types.ts:51,56; core/agents/local-executor.ts:664-680).
- They do not see the parent's history by default (inferred from createChatObject and docs/core/subagents.md:385-395).
- They compress before each turn with the same service, with collapse first (local-executor.ts:352,918-990).
- They must call `complete_task`; on stopping without it or hitting a limit they get one 60-second grace turn (:109,375-384,450-530).
- The parent receives one tool result: "Subagent 'x' finished. Termination Reason... Result..." (core/agents/local-invocation.ts:315-320). Sub-agents cannot call sub-agents (docs/core/subagents.md:393).

EXPERIMENTAL CONTEXT MANAGER (off: settingsSchema.ts:2461-2468; config.ts:1212)
- When on, it replaces tryCompressChat (client.ts:683-731).
- It is a processor pipeline: truncation, masking, distillation, blob degradation, sync and async state snapshot, rolling summary (core/context/initializer.ts; core/context/config/profiles.ts:92-160).
- The tool distillation model alias is gemini-3-flash-preview (defaultModelConfigs.ts:327-330; core/context/toolDistillationService.ts:275).
- I read only its configuration and wiring, not its behaviour in depth.

INFERENCE, COPY: The three-tier layering of spill at execution, masking with a protected newest window, and summarizing as a last resort maps directly onto Fusor's capped output plus session store. Add a dedicated retrieve tool rather than a raw temp path. The failure latch that stops repeat summarization is also worth copying.
INFERENCE, AVOID: A reactive provider-overflow path is absent here, and a pre-flight estimate plus "try /compress" leaves the user to recover. Fusor should auto-recover, and should run the summary on a sidekick model only with the same injection rule and a check that the result actually shrank.

### Permission UX

MODES AND DEFAULT
- ApprovalMode is default, autoEdit, yolo or plan (core/policy/types.ts:48-53). The default is `default` (cli/config/settingsSchema.ts:228-238).
- YOLO can only be enabled from the command line per that setting's description, and yolo.toml still keeps ask_user interactive (core/policy/policies/yolo.toml).
- Underneath is a TOML policy engine with allow, deny and ask_user decisions, plus tiers Admin > User > Workspace > Extension > Default (core/policy/policies/write.toml:1-15).
- No matching rule means ASK_USER interactively and DENY non-interactively (core/policy/policy-engine.ts:300-302).

PROMPT AND CHOICES (cli/ui/components/messages/ToolConfirmationMessage.tsx:290-435)
- Shell: command text, with a security warning for untrusted flags or modified build files.
- Choices, shell (exec): "Allow once"; "Allow for this session"; "Allow this command for all future sessions"; "No, suggest changes (esc)".
- Edit: shows a diff with "Apply this change?" and "Allow once"; "Allow for this session"; "Allow for this file in all future sessions"; "Modify with external editor"; "No, suggest changes (esc)".
- MCP adds "Allow tool for this session" and "Allow all server tools for this session".
- sandbox_expansion and info have analogous lists.
- Hidden options: session and permanent options are removed in untrusted folders or when disableAlwaysAllow is set (:165-166). They are also removed for shell commands with untrusted flags or modified build files (:364), and for edits to build files (:297).
- Permanent options require `security.enablePermanentToolApproval`, default false (settingsSchema.ts:1864-1869). So out of the box there is no "always" choice.
- Deny with feedback: "suggest changes" returns plain Cancel. The outcome enum has no feedback payload (core/tools/tools.ts:1109-1117). I found no text field in the dialog; the user just types a new prompt.
- "Allow for this session" on an edit tool switches the whole session to AUTO_EDIT mode (core/scheduler/policy.ts, isAutoEditTransition).

WHAT AN APPROVAL MATCHES AND WHERE IT PERSISTS
- Shell: the deduplicated root commands of the parsed command (core/tools/shell.ts:330-340), stored as a command prefix. It compiles to a regex on the JSON args, requiring a boundary after the prefix (core/policy/utils.ts:56-83). So approving a command approves that root for any arguments (my reading of how `getCommandRoots` output is used; I did not run it).
- Approval also sets allowRedirection or allowCommandSubstitution if the approved command had them (shell.ts:331-334).
- Edit: file-path args pattern (scheduler/policy.ts). Rules are limited to the current mode and more permissive modes (same file).
- Persist: `auto-saved.toml` in the workspace policies dir if trusted and enabled, otherwise the user policies dir, via a sequential write queue (core/config/storage.ts:28,240-248; core/policy/config.ts:722,802-809). Session rules are in memory.
- Tools requiring narrowing without a prefix are refused (policy/config.ts:739-741).

COMPOUND COMMANDS (core/policy/policy-engine.ts:473-725)
- Commands are parsed; a parse failure falls to the default decision, or DENY for restricted rules (:493-524).
- Each sub-command is checked recursively, and wrappers such as bash -c are unwrapped. Any DENY denies and any ASK makes the aggregate ASK (:590-670).
- Redirection and command substitution downgrade ALLOW to ASK unless the rule permits them (:546-573).
- A compound command can be upgraded to ALLOW only if every part explicitly matches a pattern rule, is inside the workspace, is not untrusted git and is not dangerous (:701-721).
- Heuristics (:391-470): a dangerous command forces ASK, and a known-safe command turns ASK into ALLOW.

OS SANDBOX
- Two layers. The legacy full-process sandbox: Seatbelt, Docker, Podman, runsc, lxc (docs/cli/sandbox.md); `tools.sandbox` default undefined (settingsSchema.ts:1557-1562).
- Tool-level sandboxing: `security.toolSandboxing`, default false (settingsSchema.ts:1835-1841), despite the docs having a "how to turn off" section (docs/cli/sandbox.md:293). Managers exist for Linux bubblewrap, macOS Seatbelt and Windows (core/services/sandboxManagerFactory.ts:31-42; core/sandbox/).
- Per-mode defaults: network off; plan is read-only; approved tool lists (core/policy/policies/sandbox-default.toml).
- Interaction: shell parses denials from the failed result and offers a `sandbox_expansion` prompt for read, write and network, with once, session or persistent scope (shell.ts:532-552,1082-1142). It can also proactively ask for node-ecosystem tools (:380-400,461).

HEADLESS
- ASK_USER becomes DENY (policy-engine.ts:1059-1060; policies/non-interactive.toml). scheduler/policy.ts also throws "requires user confirmation, which is not supported in non-interactive mode" (:97).
- An untrusted folder with trust enabled raises FatalUntrustedWorkspaceError, bypassed by `--skip-trust` or GEMINI_CLI_TRUST_WORKSPACE=true (docs/cli/trusted-folders.md, Headless section).

AUTOMATIC APPROVAL BY MODEL
- Conseca is an optional safety checker, `security.enableConseca`, default false (settingsSchema.ts:2007-2012).
- It generates a per-prompt security policy with a Flash model and enforces it per tool call, returning allow, ask or deny (core/safety/conseca/conseca.ts:58-110; policy-generator.ts:105; policy-enforcer.ts:58). It can tighten decisions through the checker path (policy-engine.ts:1009-1043).
- If no policy exists it falls back to ALLOW (conseca.ts:97-101). I found no path where it upgrades ASK to ALLOW.
- The non-model heuristic isKnownSafeCommand is the auto-approval path that does upgrade.

AFTER A DENIAL
- Lead agent: if all declinable tools in the batch are cancelled, nothing is sent. The UI prints "Request cancelled.", the unanswered function-call turn is discarded from history, and the agent stops (cli/ui/hooks/useGeminiStream.ts:2270-2303). The model never learns of the denial as a tool result.
- Cancel also cancels the rest of the queued batch (core/scheduler/scheduler.ts:766-775). A generic cancelled result is `[Operation Cancelled] Reason: ...` (core/scheduler/state-manager.ts:514-530).
- Sub-agent: soft rejection returns a functionResponse error instructing it to acknowledge and rethink, and the agent continues (core/agents/local-executor.ts:1340-1364), with a matching system-prompt rule (:1493). Ctrl+C is a hard abort (:1367-1375).
- Policy deny: "Tool execution denied by policy." plus an optional rule denyMessage (scheduler/policy.ts:43).

SUB-AGENT AND BACKGROUND APPROVALS
- Each sub-agent has its own Scheduler, tagged with schedulerId, subagent and parentCallId, and publishes on the shared message bus (core/agents/agent-scheduler.ts). The CLI groups calls by schedulerId (cli/ui/hooks/useToolScheduler.ts:84,143-173).
- Concurrency: the UI shows a single head-of-queue prompt with "index of total" (cli/ui/utils/confirmingTool.ts; cli/ui/components/ToolConfirmationQueue.tsx). A grep of ToolConfirmationQueue.tsx and historyUtils.ts for "subagent" found nothing, so the prompt does not visibly name the requesting agent there. Whether a sub-agent name reaches the prompt by another route is unconfirmed.
- The sub-agent deadline timer pauses while waiting (local-executor.ts:603-605).
- invoke_agent itself is allowed without a prompt, on the stated basis that sub-agents handle their own confirmations (core/policy/policies/agents.toml). Rules can target a subagent by name (core/policy/types.ts:130).
- Non-edit tool calls run in parallel by default unless they set wait_for_previous (core/utils/tool-utils.ts:29-41).

FOLDER TRUST
- Code default is enabled: `folderTrust?.enabled ?? true` (cli/config/trustedFolders.ts:33; settingsSchema.ts:1915-1920). docs/cli/trusted-folders.md still says disabled by default; the docs are stale on this point.
- Dialog choices: trust folder, trust parent, don't trust, stored in `~/.gemini/trustedFolders.json`.
- A discovery phase lists commands, MCP servers, hooks, skills and setting overrides, plus security warnings, before the user decides (core/services/FolderTrustDiscoveryService.ts; docs).
- Untrusted mode ignores workspace settings, .env, memory and custom commands, and restricts tool auto-acceptance (docs/cli/trusted-folders.md).

INFERENCE, COPY: Parse compound commands and aggregate worst-decision per sub-command, with parse failure treated as ask. Also copy the sandbox-denial-to-exact-expansion prompt, and refusing the "always" option when flags look tainted. These suit an exact-command prompt from sidekicks.
INFERENCE, AVOID: Do not auto-widen a session approval to a bare root command or a mode change on one edit, and do not silently drop the denied call. A lead needs a structured denial result with optional user feedback. Prompts from parallel sidekicks must name the sidekick and task, which this queue component does not appear to do.

### Streaming TUI

FRAMEWORK AND RENDERING MODEL
- React 19 on Ink, using a fork pinned as npm:@jrichman/ink@6.6.9 (packages/cli/package.json:52,61).
- Default is inline: `ui.useAlternateBuffer` default false (cli/config/settingsSchema.ts:798-805), and it is skipped for screen readers (core/utils/terminal.ts:76-81).
- Inline mode uses Ink `<Static>` for finished history, written once to native scrollback, plus a live region re-rendered by React (cli/ui/components/MainContent.tsx:448-466).
- Alternate buffer, or the new `ui.terminalBuffer` (default false, settingsSchema.ts:817-823), uses a ScrollableList and VirtualizedList with mouse events (MainContent.tsx:401-417; cli/interactiveCli.tsx:78).
- Incremental rendering is only active in alternate or terminal-buffer modes, and off under shpool (interactiveCli.tsx:172-175). Its setting describes reduced flicker with possible artifacts (settingsSchema.ts:835-842).
- A separate render process requires the terminal buffer (interactiveCli.tsx:170-171).

STREAMING MARKDOWN
- Text accumulates in a pending history item. On each chunk findLastSafeSplitPoint picks the split: before an open ``` fence if the end is inside one, otherwise after the last `\n\n` outside a code block, otherwise no split (cli/ui/utils/markdownUtilities.ts:93-125).
- The part before the split is committed to history (and so Static in inline mode) and the rest stays pending (cli/ui/hooks/useGeminiStream.ts:1253-1280). The comments state this is a performance and flicker fix.
- While pending and inline, an over-tall code block is clipped to terminal height (cli/ui/utils/MarkdownDisplay.tsx:340-352).
- Throttling: a grep for throttle, debounce, maxFps and startTransition in useGeminiStream, useAgentStream, interactiveCli, MainContent, GeminiMessage and useTerminalSize found nothing. No maxFps is passed at render (interactiveCli.tsx:145-178). Any frame cap inside the Ink fork is UNKNOWN, since the fork source is not in this repo.

DIFFS, TOOL CALLS, COLLAPSE
- Tool batches render as bordered groups (ToolGroupMessage), with status indicators and compact mode via `ui.compactToolOutput`, default true (settingsSchema.ts:636-641).
- Diffs are parsed with line numbers and rendered by DiffRenderer with gap handling (cli/ui/components/messages/DiffRenderer.tsx:25,289). Output can be Markdown, ANSI or diff (ToolResultDisplay.tsx:134-188).
- Long output: MaxSizedBox shows "... N hidden (key) ..." at top or bottom (cli/ui/components/shared/MaxSizedBox.tsx:146-171). Ctrl+O expands by toggling constrainHeight (cli/ui/AppContainer.tsx around 2253-2304; cli/ui/components/ShowMoreLines.tsx:44).
- Caps are 15 lines each for active shell, completed shell, sub-agent and compact subview (cli/ui/constants.ts:48-67).

INPUT DURING STREAMING
- Interrupt: Esc cancels the current focus or request and Ctrl+C cancels the request or quits on empty input (docs/reference/keyboard-shortcuts.md:14-15). On cancel, cancelled function responses are synthesized and recorded so history stays valid (useGeminiStream.ts:892-977).
- Queue: messages typed while busy are appended, then joined with blank lines and submitted as one message on idle, also waiting for compression and MCP readiness (cli/ui/hooks/useMessageQueue.ts:32-85; AppContainer.tsx:1707).
- Steering (`experimental.modelSteering`, disabled by default, docs/cli/model-steering.md): typed text becomes a hint via injectionService, rendered distinctly, and inserted at the next model turn (AppContainer.tsx:1615-1630,1661-1664; useGeminiStream.ts:2345-2352). In sub-agents, hints are prepended before the next turn (core/agents/local-executor.ts:725-735), and a code comment says hints are broadcast to all currently running ones (:650).

RESIZE, SCROLLBACK, FLICKER
- On width change, stdout is corked, pending writes are discarded, and history is reprinted after a 300 ms debounce, with a 1000 ms safety timer (AppContainer.tsx:254-255,2020-2075).
- Refresh uses DEC synchronized output and clears only the viewport with cursor-home plus erase-down. It avoids `\x1b[3J` and `\x1b[2J` because they destroy scrollback or leave stale frames in VTE terminals (:230-241,807-835).
- Auto-wrap can be disabled (core/utils/terminal.ts:83ff).
- Flicker is measured rather than only prevented: useFlickerDetector checks each render whether the root exceeds terminal height while constrained, and records telemetry and emits an event (cli/ui/hooks/useFlickerDetector.ts). Slow renders are also recorded (interactiveCli.tsx:159-163). integration-tests/flicker.test.ts exists.

PARALLEL AND BACKGROUND AGENTS
- Sub-agents appear as a tool group, SubagentGroupDisplay, with a header such as "Running N Agents..." or "N Agents (x running, y completed)" and "ctrl+o to expand" (cli/ui/components/messages/SubagentGroupDisplay.tsx:88-108).
- Collapsed rows show a status glyph. Expanded view (SubagentProgressDisplay) lists recent thoughts and tool calls with running, completed and cancelled symbols, truncating args at 60 chars (SubagentProgressDisplay.tsx:90-150).
- These are foreground tool calls. I found no user-facing background sub-agent (memory and skill extraction are internal: core/agents/skill-extraction-agent.ts, core/services/memoryService.ts).
- Background shells do exist: `is_background` (core/tools/shell.ts:103), a BackgroundTaskDisplay with a list, toggle key bindings (docs/reference/keyboard-shortcuts.md:124-127), and completion behaviour of inject, notify or silent (core/services/executionLifecycleService.ts:88-90).

TESTING
- Tests run under Vitest with renderWithProviders into a real headless xterm (@xterm/headless). Test-utils render uses a 100-column default and 1000 rows (cli/test-utils/render.tsx:396-418).
- Text `.snap` snapshots plus SVG snapshots via toMatchSvgSnapshot (cli/test-utils/customMatchers.ts:20-50; cli/test-utils/svg.ts). Under cli/ui I counted 110 .snap files, 94 .svg and 209 .test.tsx (find, this commit).
- AppRig drives the full app with fake model response files and helpers such as type, pressKey, waitForOutput and resolveTool (cli/test-utils/AppRig.tsx:161-723).
- Integration tests replay `.responses` files, for example context-compress-interactive and flicker. perf-tests has baselines.json.

INFERENCE, COPY: The safe-split commit rule ports directly to ratatui with Terminal::insert_before scrolling committed blocks into native scrollback and a small live viewport. Also copy synchronized output, viewport-only clearing, cork and debounce on resize, a flicker metric, and headless-terminal snapshot tests with a fake-model rig.
INFERENCE, AVOID: Ink's `<Static>` forces a full history reprint on resize and the project is migrating away (the code comment says "while we migrate" in cli/ui/hooks/useAlternateBuffer.ts:9-14). In Fusor, keep a pinned status panel for background sidekicks rather than modelling them as tool rows in a turn, since they outlive turns here; add an explicit render cap, because none is visible at this layer.

### Not established

- Provider-error overflow recovery: searched core/core, utils, fallback and agents for phrases such as 'too long', 'exceeds the maximum', 'context_length', 'token exceed'. None found, but a differently worded path cannot be excluded.
- Frame rate or throttling inside the Ink fork @jrichman/ink: source is not in the repo and node_modules is absent. No throttle was found in the stream hooks and render call that I grepped.
- Compression's effect on prompt caching: searched for cachedContent, prefix cache, cacheControl and read docs/cli/token-caching.md. Neither addresses compression. How the docs' 'automatic' caching works with no caches.create call in this repo is unexplained (possibly server side; unverified).
- Whether a sub-agent's name reaches the approval prompt by a route other than ToolConfirmationQueue.tsx and historyUtils.ts: grep of those two files only.
- Experimental context manager behaviour: only configuration and wiring were read, not processor logic or the sync and async snapshot details.
- Todo and recently read file re-injection after compression: not seen in client.startChat or the compression path, not exhaustively searched elsewhere.
- Whether the exact command prefix semantics allow a root such as 'git' to match every git subcommand was read from code, not run. Nothing was executed, per the read-only rule.
- Whether a summarizer API error during auto compression has a dedicated handler above the client.ts call site: no handler seen in tryCompressChat, callers not fully traced.
- Scratch: I created no files. The source clone in the scratchpad was left in place because it was provided as input.

## OpenCode at commit de6f469 (MIT)

### Compaction

**Answer:** a rolling, structured summary replaces older history, and a verbatim tail of about 15k tokens is kept beside it as text. The full transcript stays durable.

**Triggers**
- **Automatic:** checked before every step (`core/src/session/runner/llm.ts:244-251`).
  - Ceiling = window - max(15% of window, 16,000), and the 16,000 floor applies only when the window is at least 32,000 (`core/src/session/compaction.ts:129,135,1160-1168`). By arithmetic, 200k gives 170k and 64k gives 48k.
  - Window = min(input limit, context limit) (`:1182`). An unknown window never auto-triggers (`:1163`).
  - Configurable with `compaction.auto`, `compaction.buffer` (percent or tokens) and `compaction.keep.tokens` (`schema/src/config/compaction.ts`).
  - Size = the last provider-reported usage plus a character estimate of what came after it (`compaction.ts:1129-1153`).
- **Manual:** `/compact` (`tui/src/routes/session/index.tsx:1097-1100`), `<leader>c` (`tui/src/config/keybind.ts:130`), and `POST /api/session/:sessionID/compact` (`protocol/src/groups/session.ts:439`). It runs as a durable inbox control item (`specs/v2/session.md:23`, `llm.ts:130-170`).
- **Overflow recovery:** one attempt per step, and only if no output has started (`runner/step.ts:158-167`, `llm.ts:307-313,370-372`). The first attempt aims at 85% of the rejected size and sends history as text (`compaction.ts:314-317,541`). With auto off, overflow is terminal (`:303`, `specs/v2/session.md:104`).
- **Background pre-summary:** off unless the experimental `background_compaction` flag is enabled. It starts 60k tokens before the ceiling and is held until compaction is due (`compaction.ts:158,269,348-404`, `schema/src/config/flag.ts:13`, `core/src/config/plugin/compaction.ts:18`).

**What is summarized and kept**
- The model receives the conversation plus a template: Objective, Requirements, Decisions, Work State, Next Move, up to 15 Relevant Files, Important Context (`compaction.ts:173-212`). Updates merge into the earlier checkpoint (`:228-244`).
- The newest 15k tokens by default stay verbatim, starting at a user-message boundary so tool calls and results stay together (`:269,1031-1053`). They are stored by reference (`keepID`) and rebuilt as text (`session/history.ts:237-274`). In that tail, reasoning is dropped (`session/recent-text.ts:45`) and tool output is cut to 1,250 characters (`:5,72-88`).
- Later requests open with one `<conversation-checkpoint>` user message, labelled as history and not as new instructions (`session/runner/to-llm-message.ts:273-292`).

**What is re-injected**
- **Instructions:** excluded from the summary (`compaction.ts:216`) and rebuilt with the system prompt. The instruction epoch moves at compaction end (`specs/v2/session.md:96`).
- **Plan-mode reminder:** reconciled on each request, appended near the tail (`core/src/plugin/plan.ts:55-56`).
- **Todos:** no re-injection found. The todo tool is flag-gated (`flag.ts:12`) and `todo.ts` has no hook or compaction reference.
- **Recently read files:** not re-read. Only the summary's Relevant Files list carries them forward.
- **Skills:** survive only as text in the tail (`recent-text.ts`).

**Summarizing model**
- A hidden `compaction` agent with no default model, so it falls back to the session model (`core/src/plugin/agent.ts:96-100`, `compaction.ts:283-289`, `core/test/agent.test.ts:194`).
- Agent config supports `model` (`core/src/config/plugin/agent.ts:85`). I infer this also applies to `agents.compaction`.
- A plugin hook can supply the summary with no model call (`compaction.ts:632,869-882`).
- A provider setting `compaction: {type: "native"}` uses provider compaction with an encrypted window, skips the agent model, and replays only on the model that made it (`schema/src/provider.ts:38-41`, `compaction.ts:283,311,550-600`).

**Tool output, separate from summarizing**
- The runner bounds every result to 2,000 lines or 50 KiB, keeping the head. The full text goes to `<global data>/tool-output/tool_*`, with 7-day retention and an hourly cleanup (`core/src/tool-output.ts:13-16,70-125,140-146`, `runner/step.ts:124`).
- Shell keeps the tail instead, and its notice gives the backing file path (`core/src/shell.ts:245-259`). Limits are configurable through `tool_output` (`:245-247`).
- The marker gives the model the path, e.g. `[showing lines 1-N of M; full output saved to <file>]`. Retrieval uses ordinary tools. Default agents may read that directory (`core/test/agent.test.ts:201`), and reads page by offset and limit, capped at 2,000 lines (`core/src/tool/read-filesystem.ts:14-15,178`).
- There is no pruning pass. Config `prune` and `tail_turns` are reported as unsupported (`core/src/config/normalize.ts:353-354`), although `web/src/content/docs/config.mdx:742` still documents `prune`. Replayed images are dropped in cut steps (`session/model-request.ts:226-236`).
- When a summary request itself must shrink, exchanges degrade oldest first: tool outputs clipped, then removed, then user text only, then omitted. The newest exchange is never omitted (`compaction.ts:141-150,717-785`).

**Prompt caching (addressed explicitly)**
- The summary request keeps the normal prefix so it reuses the cache. The 15% reserve exists so the whole conversation can still go out unchanged (`compaction.ts:130-135,452-455,522-526`).
- A background summary is held rather than applied, because swapping early would rewrite the prefix and lose the cache (`:339-343`). It does not start after a model switch or when the cache is near expiry, using a 5-minute default TTL and 30-second margin (`:159-162,381-386`).
- The text fallback has no tools and no shared prefix (`:709`).
- Caching is on by default at the request layer (`ai/README.md:1449`), with `promptCacheKey` per session (`model-request.ts:327`). A keep-alive plugin exists, with 4-minute and 30-minute defaults (`core/src/plugin/warming.ts:14-18`).

**What the user sees**
- A horizontal rule labelled "Compaction" with a spinner, and the summary streaming as markdown. When finished it shows tokens in and out, or "Provider compaction" for native (`tui/src/routes/session/index.tsx:2172-2237`).
- "Compaction queued" appears for a pending request (`:2240-2247`). The inline frontend has equivalent handling (`tui/src/mini/stream-v2.transport.ts:1107-1136`).
- Calls are billed even if they fail (`compaction.ts:884-887`).

**Failure handling**
- A reply that misses the template gets one nudge, then `compaction.failed` (`:502-518`). Hitting the output limit also fails (`:827-831`).
- A "too long" rejection retries at 85%, 70%, 50% and 35% of the first rejected size, then gives up (`:127,680-689`). A "payload too large" on the unchanged request resends it as text without counting as a step (`:675-678`). Other errors follow the session retry policy (`:692-701`).
- Failed auto compaction fails the step (`llm.ts:246`). Failed or cancelled compaction shows an error or "cancelled" in the transcript. Orphans left by a process death are settled as interrupted (`llm.ts:382-407`).

**Sub-agents**
- A `subagent` tool creates a child session with `parentID` and fresh context. The parent's prompt is the only handoff, prefixed "You are a subagent spawned by another session." (`core/src/tool/plugin/subagent.ts:58,184-210`).
- Model order: explicit override, then agent model, then parent model (`:184`). Default nesting depth is 1 (`:135-138`).
- Foreground blocks and returns the final text in a `<subagent>` envelope (`:234,262`). Background returns immediately and later delivers a synthetic parent message (`:230`, `session/subagent-completion.ts:23-44`). The sessionID allows follow-ups (`:173`).
- Inferred: children compact on their own, since they use the same per-session runner.

**INFERENCE, copy:** the checkpoint plus by-reference tail, the "last usage + estimate" size, and the shrink ladder. A sidekick maps well onto a fresh child session that returns only final text in an envelope.
**INFERENCE, avoid:** deriving retrieval from a TTL'd file path, as Fusor's session store can back the same marker contract without expiry. Also keep the 15% reserve out of any "fill to the limit" policy, because it is what preserves the cache on the summary call.

### Permission UX

**Answer:** a rule engine that defaults to allow-all, with a one-prompt-at-a-time UI and a detailed shell parser. It has no sandbox, no trust gate and no classifier.

**Modes and default**
- Effects are allow, ask and deny; the last matching rule wins, and no match means ask (`core/src/permission.ts:94-104`).
- Every agent starts with `*` allow, plus `read *.env` and `read *.env.*` ask, and `read *.env.example` allow (`schema/src/agent.ts:46-51`). So shell, edit and external directories do not prompt by default (`core/test/agent.test.ts:205` expects `/outside/*` to be allow).
- **Docs disagree:** `web/src/content/docs/permissions.mdx:177` says `external_directory` and `doom_loop` default to ask. I found `doom_loop` only in the v1 config migration, TUI display and demo code, with no runtime check.
- Built-in agents: `build` is the default (`core/src/agent.ts:13`). `explore` is deny-all with an allowlist that includes shell (`core/src/plugin/agent.ts:74-92`). `general` denies question and subagent (`:63-70`). Plan limits edits to its directory (`core/src/plugin/plan.ts:40`).
- `--auto`, plus the hidden `--yolo` and `--dangerously-skip-permissions`, map to the same behaviour (`cli/src/commands/commands.ts:38-43`, `cli/src/commands/handlers/default.ts:119`). The TUI's autoaccept is a client-side "once" reply (`tui/src/routes/session/index.tsx:268-285`). Denies still hold because they never reach ask.

**Prompt and choices**
- Replies are `once`, `always` and `reject` (`schema/src/permission.ts`), labelled Allow once, Always allow, Reject (`tui/src/util/permission.ts:162-167`).
- Always appears only if the tool offered save patterns (`tui/src/routes/session/permission.tsx:233`). Esc rejects (`:241`).
- The body shows `$ <full command>` for shell, a diff with file for edit, and patterns for external directories (`tui/src/util/permission.ts:24-160`, `permission.tsx:167-200`). Highlighting Always switches the body to the patterns to be saved (`util/permission.ts:154-160`).
- There is no session-scope choice. Feedback-on-reject appears in the full TUI only for child-session requests; a root request rejects plainly (`permission.tsx:249-253`). The inline frontend always offers a feedback stage and adds a confirm stage for Always (`tui/src/mini/footer.permission.tsx:5-8`, `mini/permission.shared.ts:133-138`).

**What an approval matches**
- Action plus a wildcard on the resource. A trailing ` *` also matches the bare command (`core/src/util/wildcard.ts`).
- Shell save patterns come from an arity table: `git status` saves `git status *`, and `npm run test -- --watch` saves `npm run test *` (`core/src/shell/parse.ts:21-158,603-609`, `core/test/shell-parse.test.ts:8-19`).
- By the same table, `rm` has arity 1, so Always on one `rm` saves `rm *`. This is inferred from the table and `prefix()`; I did not find a test for `rm`.
- File reads save `*` (`core/src/file-access.ts:149-153`). Saved rules persist per project in SQLite and are allow-only (`permission.ts:159-167,340-346`, `core/src/permission/saved.ts`). The UI says "for this project" (`util/permission.ts:154-160`), while `permissions.mdx:200` says the rest of the session, which contradicts the code.

**Compound shell commands**
- A hand-written scanner handles bash, zsh, posix and PowerShell (`core/src/shell/scan.ts:227,1818`), splitting a call into sub-commands. Nested ones are surfaced too (`core/test/shell-scan/bash-safety.test.ts:5-18`).
- One tool call produces one request listing all sub-commands: any deny blocks it, any ask prompts once (`permission.ts:176-189`, `core/src/tool/plugin/shell.ts` `prepare`).
- If the scanner cannot analyze a command (reasons at `scan.ts:3-12`), the tool fails with `Portable shell scanner cannot analyze command: <reason>` (`parse.ts:169-170`, `core/test/shell-parse.test.ts:23-33`). The scan runs before the permission check, so I infer this also applies under allow rules and `--auto`.
- `cd` targets are resolved and checked as external directories (`parse.ts`, `shell.ts` `prepare`).

**Sandbox, headless and classifier**
- No OS sandbox: `SECURITY.md` "No Sandbox" says the permission system is a UX feature, and to use Docker or a VM for isolation. Searching `sandbox|seatbelt|bubblewrap|landlock|bwrap` found only unrelated uses (e.g. `core/src/config/discovery.ts:89`, `cli/src/server-process.ts:62`).
- `opencode run` auto-rejects with feedback telling the model it cannot ask, or replies "once" with `--auto` (`cli/src/run/noninteractive.ts:57-58,97-109`).
- Scheduled work uses an `Unattended` ruleset, and anything unresolved is denied with a "nobody is present" message (`permission.ts:59-65,199-209`, `core/src/schedule/check.ts:285`).
- No model or classifier approval found (searched `classifier`, `decision model`, `auto.?approv`, `yolo`). The `decision` model type is unrelated to approvals. Plugins can change the effect through the `permission.evaluate` hook (`permission.ts:190-198`).

**What the model is told after denial**
- **Reject with feedback:** a typed failure carrying the feedback text, and the model continues (`permission.ts:69-75,276-277,317-321`).
- **Plain reject:** the tool fails with "The user declined this tool call" and the step is interrupted, so the model does not continue on its own (`session/runner/step.ts:218-225,283-286`).
- **Rule deny:** `Permission denied: <action>` or the hook's reason (`permission.ts:77-86`). Tools may wrap it (`subagent.ts`: `Subagent denied: <id>`).

**Sub-agent approvals and concurrency**
- A child asks under its own session. The root view gathers its own and all descendants' requests and shows only the first (`tui/src/routes/session/index.tsx:203-213,1616-1621`). The inline frontend does the same (`tui/src/mini/stream-v2.transport.ts:647`).
- A child's own view shows no prompt (`index.tsx:208,1615`). The composer is disabled while any prompt is open (`:239`). The prompt code I read shows no label for which child is asking.
- Reject applies to all pending requests in that session, with the same feedback (`permission.ts:323-336`). Always re-evaluates pending requests across all sessions and clears those now allowed (`:351-363`).
- A child's rules are its own agent's plus its own session's; saved rules are project-wide (`permission.ts:169-174,187`).

**Repo trust:** none found (searched `\btrust(ed)?\b`). Config discovery walks up for `.claude`, `.agents`, `.opencode` and `opencode.json[c]` with no gate (`core/src/config/discovery.ts:81-82`). `SECURITY.md` puts malicious config out of scope.

**INFERENCE, copy:** per-sub-command resources with fail-closed parsing, the request-batch model, and re-evaluating pending requests after Always. Add a sidekick name to the prompt, which this code lacks.
**INFERENCE, avoid:** allow-all as a default, arity-1 grants like `rm *`, and session-wide batch rejection across independent sidekicks. In Fusor, make the sandbox the safety boundary and treat the prompt as UX.

### Streaming TUI

**Answer:** two frontends share one engine: a default alternate-screen app, and an inline `opencode mini` that commits only stable content to native scrollback. The inline one is the closer model for a ratatui design.

**Framework and rendering**
- OpenTUI 0.8.1 with SolidJS, a retained renderable tree (`packages/tui/package.json`, root `package.json:55-57`).
- **Full app:** no `screenMode` set, so OpenTUI's `alternate-screen` default applies, at `targetFps: 60` (`tui/src/app.tsx:251-262`; OpenTUI v0.8.1 `packages/core/src/renderer.ts:230,410`).
- **`mini`:** `screenMode: "split-footer"`, 30 target and 60 max fps, no mouse, stdout captured, no clear on shutdown (`tui/src/mini/runtime.lifecycle.ts:161-176`). Scrollback is append-only and only the footer can repaint (`tui/src/mini/footer.ts:3-5`).
- OpenTUI can wrap each frame in DEC mode 2026 synchronized output, default "auto" (v0.8.1 `renderer.ts:168-172`). Its native cell-level diffing is UNKNOWN.

**Streaming markdown**
- Each delta is appended to the part's text in the client store (`client/src/solid/data.ts:1049-1051`). The full text goes to `<markdown streaming={not completed}>` (`tui/src/routes/session/message-parts.tsx:186-190`).
- OpenTUI parses incrementally and treats the last 2 tokens as unstable while streaming (v0.8.1 `packages/core/src/renderables/Markdown.ts:97-107,2114-2115`).
- Completion and final content are applied in one Solid batch, in either order, so the closing fence is kept (`tui/test/markdown-streaming.test.tsx:21-41`).
- **In `mini`:** only blocks up to `_stableBlockCount` are committed to scrollback, after `surface.settle()` waits for highlighting (`tui/src/mini/scrollback.surface.ts:318-335`). Non-markdown text holds back the last row until done (`:273,297`). Commits coalesce per microtask (`footer.ts:169,598`). Images wait for loading before entering scrollback (`scrollback.surface.ts:1-5,395`).
- **Throttling:** none found specific to deltas in the TUI's delta handlers or `footer.ts`, beyond the renderer frame rate and microtask coalescing.

**Diffs and tool calls**
- `PatchDiff` shows side by side above 120 columns, else unified, overridable with `diffs.view` (`tui/src/routes/session/index.tsx:3456-3500`, `permission.tsx:32-37`).
- Read, Grep and similar tools are single-line `InlineTool` rows; others are `BlockTool` (`index.tsx:2805,2899,3209,3247`).
- Shell collapses to 10 lines with a character budget and click-to-expand (`index.tsx:3096-3111`, `tui/src/util/collapse-tool-output.ts:4,26`).
- Exploration, activity, reasoning and instruction parts group into collapsible headers (`routes/session/grouping/session.ts:21`, `index.tsx:249`).
- Only about 40 tail entries mount at first, with older ones added in chunks of 60 as the reader approaches (`index.tsx:145-147`, `routes/session/mount-budget.ts`).

**Input during streaming**
- The composer stays live, and Enter steers by default (`tui/src/component/prompt/index.tsx:1099`). Steers deliver at the next safe step boundary, not mid-stream (`specs/v2/session.md:18`).
- `<leader>return` queues (`config/keybind.ts:200`, `specs/v2/session.md:19`), and queued items appear in a menu (`index.tsx:794-809`). Shell and slash prompts cannot be queued (`prompt/index.tsx:1142-1143`).
- Interrupt is Esc pressed twice, with a 5-second reset (`keybind.ts:128`, `prompt/index.tsx:517-528`). Ctrl+B backgrounds blocking tools (`keybind.ts:129`). `mini` uses a two-press pattern too (`footer.ts:24-26`).

**Resize, scrollback and flicker**
- **Full app:** its own `scrollbox` with sticky bottom (`index.tsx:1525,1542-1543`), and layout reads terminal dimensions reactively.
- **`mini`:** footer height is recomputed on resize (`footer.ts:738-768`). A 250 ms debounce then clears saved lines and replays the transcript (`runtime.ts:163,834-858`, `mini/runtime.lifecycle.ts:370-381`), when replay is enabled.
- Flicker mitigation seen: synchronized output, stable-block commits, and the debounced replay.

**Parallel and background agents**
- **Full app:** an inline row with spinner and "Background" badge, and clicking opens the child session (`index.tsx:3293-3330`). A composer tab lists children with an active filter, Enter navigates and Ctrl+D interrupts (`routes/session/composer/subagents-tab.tsx:64`, `keybind.ts:249-252`).
- **`mini`:** one footer tab per child plus a detail transcript rebuilt from the same event stream, with per-child interrupt (`tui/src/mini/stream-v2.subagent.ts:1-17`, `mini/footer.subagent.tsx`).

**Testing** (counts from `grep -rl` and `find` in `packages/tui/test`; suites not run)
- 194 test files. 83 use the test-render or snapshot APIs, 63 assert on `captureCharFrame`, and only 1 uses `toMatchSnapshot` (`test/cli/tui/inline-tool-wrap-snapshot.test.tsx`).
- `packages/simulation` provides a real `CliRenderer` on an in-memory screen with recording (`simulation/src/frontend/renderer.ts:1-25`), driven by `OPENCODE_DRIVE` (`tui/src/app.tsx:275`).
- Components expose semantic nodes (`tui/src/simulation/semantics.ts`, used in `permission.tsx`). Fixture-driven stories render real components (root `AGENTS.md`, TUI Stories).

**INFERENCE, copy:** the split-footer model: commit only stable blocks to native scrollback, repaint only a bottom region. It should map onto a ratatui inline viewport, and it keeps terminal selection and scrollback. Copy the steer-versus-queue split too, delivered at step boundaries.
**INFERENCE, avoid:** maintaining two frontends, as this repo does. Also plan for replay-on-resize, since committed scrollback does not reflow to the new width by itself. Prefer frame-text assertions (ratatui `TestBackend`) over large snapshot files.

### Not established

- UNKNOWN: OpenTUI's native frame diffing (cell-level or not). `packages/core/src/zig/renderer.zig` at v0.8.1 returned nothing through `gh api`, and no `node_modules` exists locally.
- UNKNOWN: which catalog models set `compaction: {type: "native"}`. In-repo grep found the schema and a reader (`core/src/model-resolver.ts:212`), and the ChatGPT provider sets `summary`; catalog data was not checked.
- UNKNOWN: the default value of the TUI's `session.permissions` setting. The options are `prompt` and `autoaccept` (`tui/src/context/permission.tsx:14`, `tui/src/config/index.tsx:183`), but I did not confirm where its default is set.
- UNKNOWN: the exact text the model sees for a shell-wrapped rule deny. `ToolFailure` wraps it as `Unable to execute command: ...` with a cause; the full `to-session-error.ts` mapping was not traced.
- UNKNOWN: what the parent sees end to end after a plain reject inside a foreground child. `subagent.ts` shows a `Subagent cancelled` path and `publish-llm-event.ts:359` handles aborted subagent tools, but the sequence was not traced.
- UNKNOWN: whether project-level plugins execute automatically from discovered config. Discovery has no trust gate, but plugin loading was not traced.
- NOT READ: the `session-tabs.tsx` and `diff-viewer.tsx` internals, and `specs/v2/provider-policy.md`, whose README entry says Console-managed statements have final authority over permission checks.
- NOT RUN: no test suite was executed, so test citations show intended behaviour only. The no-delta-throttle finding comes from grep over `tui/src/context/{data.tsx,event.ts,client.tsx}`, `tui/src/mini/` delta paths and `client/src/solid/data.ts`, and is not proof of absence.
- SCRATCH: `scratchpad/otr.ts` was created and removed during the run; nothing of mine remains. The ` D packages/desktop/script/beta-notes.test.ts` entry in the checkout is unexplained and left as found.

## Aider at commit 5dc9490 (Apache-2.0), last commit 2026-05-22

### Compaction

ANSWER: aider only summarizes old conversation history, in a background thread, once history exceeds a small token budget. There is no /compact and no overflow recovery. Files, the repo map and the system prompt sit outside the history, so they are rebuilt every request rather than "re-injected".

TRIGGERS
- Automatic threshold: history tokens > max_chat_history_tokens (history.py:15-18). The value is min(max(max_input_tokens/16, 1024), 8192) (models.py:355-358), described as a "soft limit" and overridable with --max-chat-history-tokens (args.py:221-227, main.py:949-952).
- The threshold measures done_messages only, not the whole prompt.
- When it runs: summarize_start has three call sites: after a turn that edited files (base_coder.py:1594 -> 1036-1038), after an architect hand-off (architect_coder.py:46), and at startup after --restore-chat-history (base_coder.py:519-523; flag default False, args.py:290-294).
- Inference: turns with no edits stay in cur_messages (only cleared at base_coder.py:1046, commands.py:437 and gui.py:254), so long /ask sessions are not summarized until an edit lands.
- Manual: no /compact or /summarize command exists (cmd_ list, commands.py). The nearest are /clear (411-415), /reset (439-443), /drop and /tokens. Switching edit format via /chat-mode to a format other than code or ask calls summarize_all (base_coder.py:160-168, commands.py:191-203).
- Overflow recovery: none. Before sending, check_tokens prints advice and asks "Try to proceed anyway?" when the estimate reaches max_input_tokens (base_coder.py:1396-1417).
- On ContextWindowExceededError, aider does not retry or summarize. It appends an assistant marker ("FinishReasonLength exception: you sent too many tokens"), prints a token table and advice, and offers a URL (base_coder.py:1464-1466, 1536-1547, 1628-1679).
- Output-limit hits with a prefill-capable model continue by prefilling the assistant reply (base_coder.py:1492-1505; docs more/infinite-output.md). Otherwise they count as exhausted (1494-1496).

WHAT IS SUMMARIZED OR KEPT
- A tail of recent messages worth under half the budget is kept verbatim. The head is cut to end on an assistant message and is summarized (history.py:46-67, 87-93). If the result is still too big it recurses, up to depth 3, then summarizes everything (history.py:43-44, 95-96).
- With 4 or fewer messages, or a split index of 4 or lower, it summarizes everything (history.py:42-44, 63-64).
- The head fed to the summarizer is capped at the model's max_input_tokens minus 512 (history.py:73-84). Messages past that cap are dropped from the summary input (history.py:80-87).
- Only USER and ASSISTANT text is flattened into the input (history.py:100-107).
- The prompt requires function, library, package and file names, forbids fenced code, and is written as the user in first person (prompts.py:46-59). The result is one user message with a fixed prefix (history.py:118-119, prompts.py:61), plus "Ok." if the last role is not assistant (history.py:29-30).
- Rebuilt on each request, never summarized: system prompt, examples, read-only files, repo map, full current content of in-chat files (format_chat_chunks, base_coder.py:1226-1331, 750-815). A reminder is added if room remains (1314-1329).
- There are no plan or todo objects. Conventions are just read-only files in this path (docs usage/conventions.md listed, not read in detail).

SUMMARIZING MODEL
- The list is [weak_model, main_model], tried in order (main.py:949-951, base_coder.py:510-513, history.py:114-121; fallback tested at tests/basic/test_history.py:83).
- Configurable with --weak-model (args.py:185-191), /weak-model (commands.py:126-136) and the model setting weak_model_name (models.py:132, 603-620). With no weak model configured it uses the main model (models.py:608-610).
- Inference: /weak-model may not reach the summarizer, because main.py:994 passes summarizer as a kwarg, it is kept in original_kwargs (base_coder.py:154, 193), and the constructor prefers it (base_coder.py:510).

TOOL OUTPUT HANDLING
- There is no tool output pipeline: no truncation, pruning, spill or retrieval tool. grep for truncat/trim in commands.py, linter.py, base_coder.py, utils.py, run_cmd.py and scrape.py found none applied to output.
- Shell output enters the chat only after a user yes, uncapped, as a user message (base_coder.py:2479-2485, 1609-1614). For /run the prompt shows the size: "Add {k}k tokens of command output to the chat?" (commands.py:1022-1044). /test adds output automatically on non-zero exit (commands.py:1026-1027, 993-1006).
- The repo map is the one budgeted input, default 1024 tokens (base_coder.py:311, models.py:783-788).
- The full transcript is appended to a markdown history file (io.py:1117). It is not reread unless --restore-chat-history is set. The model has no way to fetch it. To see a file, it mentions the filename and the user approves adding it (base_coder.py:1761-1781).

PROMPT CACHING
- Off by default (args.py:233-237). Order: system, examples, readonly, repo, done, chat_files, cur, reminder (chat_chunks.py:16-26).
- Breakpoints on examples or system, repo or readonly, and chat_files (chat_chunks.py:28-41); docs agree (usage/caching.md:15-20).
- Optional keepalive: up to N pings about every 295s with max_tokens=1, sending only the prefix through the last breakpoint (base_coder.py:1340-1392, chat_chunks.py:57-64, args.py:239-243).
- The code and the caching doc do not address the effect of summarization on the cache.
- Inference: done sits before the chat_files breakpoint, so any history change, including a summary swap, invalidates that last breakpoint but not the two before it.
- The docs say cache stats are unavailable while streaming (caching.md:30-32).

WHAT THE USER SEES AND FAILURE HANDLING
- Normally nothing. "Starting/Finished to summarize chat history" prints only with --verbose (base_coder.py:1008-1009, 1021-1022). The worker is a thread, joined before the next request is built (base_coder.py:1011-1012, 1278, 1024-1034).
- Failure: per-model errors are printed and the next model is tried. If all fail, ValueError is raised (history.py:114-123) and shown as a warning (base_coder.py:1018-1019).
- As read, a likely bug: after that failure summarized_done_messages is still [], and summarize_end assigns it to done_messages when the snapshot matches (base_coder.py:1031-1032), so history would be wiped. grep found no test of summarize_worker or summarize_end in tests/ (only fixture text).
- Inference: a race in the other direction. move_back_cur_messages appends to done_messages after starting the worker (base_coder.py:1037-1044), so if the worker snapshots first (1015) the equality check fails and the summary is discarded, keeping full history.
- On the format-switch path a failure keeps full history with a warning (base_coder.py:162-168).
- Summarizer overflow: the head cap above is the only guard.

SUB-AGENTS
- None and no parallelism. Closest is architect mode: after the planner replies and approval passes (auto-accept default True, args.py:179-183), it synchronously creates an editor Coder with an empty history, the same files via from_coder, no repo map, no shell suggestions, no caching, and the planner's reply as its only message (architect_coder.py:17-44).
- The editor reports back with nothing but a fixed line, "I made those changes to the files.", plus cost and commit hashes (architect_coder.py:46-48).
- /ask, /code, /architect and /context with args run a one-shot coder on the shared history, without summarizing, then switch back (commands.py:1208-1229).
- Commit messages also use the weak model (models.py:622-623).

COPY OR AVOID (inference)
- Copy: keep files, instructions and plan state outside the summarized region and rebuild them every request, and try cheap summarizer first with lead as fallback.
- Avoid: replace history only after a successful result (never fall through to an empty value), and add real overflow recovery, since the lead cannot stop to ask a user to /drop while sidekicks run. Aider's uncapped output path is the opposite of Fusor's capped-output and store design and should not be a model.

### Permission UX

ANSWER: aider has one y/n helper, InputOutput.confirm_ask, called at specific points. There are no modes, allow rules, sandbox or classifier. Its main safety net for edits is git: auto-commit and /undo.

MODES AND DEFAULT
- No permission modes. Default is to prompt at each gated point. The only global switch is --yes-always (default None, args.py:760-764).
- Chat modes (code, ask, architect, help, context) change edit format, not permissions.
- --dry-run prevents file writes (args.py:509-513, base_coder.py:2211, 2331-2332).
- Not gated by any prompt: edits to files already in the chat (base_coder.py:2198-2200).
- Gated: creating a file (2206-2209), editing a repo file not in the chat (2226-2231), running shell suggestions (2456-2463), adding output to the chat (2479), adding mentioned files and URLs (1772, 976), lint and test fix loops (1604, 1620), some startup actions.
- Gitignored paths are refused without a prompt (2202-2204).

WHAT A PROMPT SHOWS AND THE CHOICES
- The subject is printed bold/reversed: the file path, URL, or the whole command block (io.py:848-857, 995-1009). Then the question and options (io.py:831-846).
- Single shell block: "Run shell command? (Y)es/(N)o/(D)on't ask again [Yes]: ". Several blocks in a turn add "(S)kip all" (All is hidden because explicit_yes_required=True) (io.py:833-838, base_coder.py:2456-2462).
- Other grouped prompts: (Y)es/(N)o/(A)ll/(S)kip all/(D)on't ask again.
- Enter accepts the default, which is Yes everywhere in these calls, including shell (io.py:810, 889-891, 908-909).
- "Don't ask again" means deny and never ask again. There is no allow-always and no deny with feedback; the user's only feedback path is typing the next message.

WHAT AN APPROVAL MATCHES AND PERSISTENCE
- Nothing is stored as an allow. The never-ask entry is the exact pair (question, subject) in an in-memory set (io.py:269, 821-824, 902-903; tests/basic/test_io.py:304-328).
- It is not persisted to disk, only logged to the chat history file (io.py:904-905).
- (A)ll and (S)kip all live on a ConfirmGroup for that one batch (io.py:82-89, 916-920).
- Prefix, parsed-command and path-pattern matching do not exist.
- For files, approval adds the path to the chat, so later edits to it need no prompt (base_coder.py:2236, 2198).

COMPOUND SHELL COMMANDS
- No parsing. Sources are ```bash-style fenced blocks in the reply, via EditBlockCoder only (editblock_coder.py:33, 439-475). That is the only assignment to shell_commands found; the prompts in udiff and patch formats ask for suggestions but nothing there collects them.
- One approval covers the whole block. Then each non-comment line runs separately (base_coder.py:2451-2454, 2466-2477).
- A line with && or | goes whole to the shell: `$SHELL -i -c <cmd>` under pexpect when stdin is a tty, otherwise subprocess shell=True (run_cmd.py:11-16, 62-67, 116, 121).

SANDBOX, HEADLESS, CLASSIFIER
- OS sandbox: none. A case-insensitive grep for sandbox/landlock/seatbelt/bubblewrap over aider/*.py, aider/coders/*.py, website docs and docker/ returned nothing. A Docker image exists but the docs present it as an install method (website/docs/install/docker.md:24), with the project mounted.
- Commands run in the user's interactive shell, cwd at the project root, with the user's env.
- Headless: --message and --message-file run one turn and exit (main.py:1126-1151). The prompts remain unless --yes-always is set.
- With --yes-always, prompts answer yes but explicit_yes_required prompts answer no, so model-suggested shell commands do not run (io.py:866-867; test_io.py:180-184). The help text "Always say yes to every confirmation" (args.py:762) is wider than the code.
- As read, not executed: EOF on the prompt maps to the default (io.py:884-887), which is "y", and that default passes the explicit-yes check at io.py:908-909. So Ctrl-D or closed stdin would approve a shell block when --yes-always is not set.
- return_coder scripting forces yes_always on (main.py:546-547).
- Automatic model or classifier approval: none found.

WHAT THE MODEL IS TOLD AFTER A DENIAL
- Shell denial: nothing; the handler returns None with no message appended (base_coder.py:2456-2463).
- Output not shared: nothing (2479-2485).
- Edit denial: the user sees "Skipping edits to X" and the edit is dropped (2207-2209, 2226-2231, 2288-2289). Inference: the model is not told, since no message is appended there.
- File mention denial: added to ignore_mentions, model not told (1777-1778).
- Interrupt: the model is told via "^C KeyboardInterrupt" and a canned assistant line (1575-1582).
- Malformed edits go back to the model as error text, up to 3 reflections (2306-2316, 101, 939-941).

SUB-AGENT AND BACKGROUND APPROVALS
- None and no concurrency. Prompts are serial and block the main thread. The architect's editor shares the same io (architect_coder.py:34), so its prompts appear inline.
- ConfirmGroup is the only multi-item mechanism. Background threads (summarizer, cache warmer, file watcher) never prompt in the code read (base_coder.py:1014-1022, 1357-1388). The watcher only interrupts the input prompt (watch.py:135-143).

TRUST
- No repo or folder trust gate. .aider.conf.yml from cwd, git root and home is parsed before anything else (main.py:464-498). .env files load with override=True (main.py:361-381).
- Inference: since these are ordinary option sources, a cloned repo's config could set options such as --test-cmd and --auto-test. /test runs without a prompt when auto-test fires (base_coder.py:1616-1617, commands.py:1013-1029; auto-test default False, args.py:554-558).
- Startup prompts cover other things: create a git repo (main.py:122-126), add to .gitignore (main.py:190-191), analytics (main.py:649). A warning fires when run from the home dir (main.py:117-121).

COPY OR AVOID (inference)
- Copy: show the exact command block as the prompt subject, and fail closed on model-proposed shell commands under an auto-yes flag.
- Avoid: default-Yes on Enter and EOF for shell, silent denials the lead cannot react to, and session-less exact-string memory. Fusor's lead needs an explicit denial result, and approvals from parallel sidekicks need a queue, which aider offers no model for.

### Streaming TUI

ANSWER: no TUI framework or full-screen app. Output is ordinary scrollback printed by rich, with a small rich Live region at the bottom for the unstable tail of the current reply. Input is prompt_toolkit, which runs only between turns.

RENDERING MODEL
- Inline scrollback. A grep for alternate/full_screen/screen= in aider/*.py found no alternate screen (the only "alternate" hits were in sendchat.py about message roles).
- Live is created with no screen option (mdstream.py:168).
- Each update re-renders the entire accumulated reply to ANSI lines in a throwaway Console (mdstream.py:131-139, 180).
- --stream defaults on (args.py:323-327), --pretty defaults on (args.py:317-321).
- Pretty is off for NO_COLOR, dumb terminals, redirected output, or non-backtick fences (io.py:279-281, 305-306, 341-343; base_coder.py:579-587). Without pretty, raw text goes to stdout (base_coder.py:1960-1972).
- A streamlit GUI also exists (gui.py:7) and was not studied.

STREAMING MARKDOWN
- Commit rule is by rendered line count, not by markdown block: all lines except the last 6 are "stable" (live_window = 6) and printed once above the Live area; the last 6 repaint (mdstream.py:103, 186-191, 203-223). The docstring gives the reason: live output does not sit well with scrollback (mdstream.py:163-164).
- Throttle: starts at 20fps (mdstream.py:102), adapts to min(max(render_time*10, 0.05), 2) seconds (mdstream.py:184), with early return between frames (mdstream.py:174-175). Final updates bypass the throttle.
- Spinner stops on first content (base_coder.py:1954-1955).
- As read: once any stable lines exist, an update with no newly stable line returns before live.update (mdstream.py:199-201), so the window does not repaint until a new line stabilizes.
- Inference: already-printed lines are immutable, so a later fence change that reflows earlier rendered lines cannot be corrected in scrollback.
- Reasoning is shown between ► THINKING and ► ANSWER markers (reasoning_tags.py:10-11, base_coder.py:1980) and stripped from stored content (base_coder.py:1522).

DIFFS AND TOOL CALLS
- No tool-call widgets; there is no tool-call loop. Actions appear as plain lines such as "Applied edit to X", "Running cmd", commit outcome (base_coder.py:2334, 2472).
- Edit-block replies render as the markdown the model wrote.
- WholeFile formats override the renderer to stream a partial diff with a progress bar (wholefile_coder.py:16-18, 136; diffs.py:26-30, 43; wholefile_func_coder.py:101).
- /diff shells out to git diff when pretty, otherwise prints diff_commits (commands.py:685-695). --show-diffs does the same after commits (base_coder.py:2402-2403, default False at args.py:396-400).
- Collapse: none found. Shell output passes straight to the terminal (run_cmd.py:80, 124).

INPUT DURING STREAMING
- Interrupt is Ctrl-C only. It raises KeyboardInterrupt, the partial reply is kept, and interrupt markers go in the history (base_coder.py:1489-1491, 1534, 1575-1582; docs usage/commands.md:79-81).
- A second ^C within 2 seconds exits; the first prints "^C again to exit" (base_coder.py:986-1000).
- Queued messages and steering: none. The prompt is called only between turns (base_coder.py:886-887, io.py:656), and the stream loop runs on the same thread (base_coder.py:1457-1459, 1903-1959). Inference: keystrokes during streaming are not read by aider.
- Watch mode (AI! / AI? comments) works only while at the prompt: the watcher starts with it and stops in finally (io.py:647-651, 688-690). It interrupts the prompt and saves typed text as a placeholder (io.py:516-521, 643; watch.py:135-143, 181-216).

RESIZE, SCROLLBACK, FLICKER
- No resize handling in aider: grep for SIGWINCH and signal.signal in aider/**/*.py found nothing; anything here is left to rich and prompt_toolkit (not read).
- Scrollback safety comes from committing stable lines early. Flicker mitigation amounts to the small 6-line window, lazy Live start (mdstream.py:118-120, 167-170) and the adaptive throttle. These purposes are partly my inference; only the throttle and scrollback reasons are stated in comments.
- Final cleanup empties Live and stops it (mdstream.py:213-216), with a __del__ safety stop (141-147).

PARALLEL OR BACKGROUND AGENTS
- Not applicable, none exist. The architect's editor streams in the same inline flow. Background threads print ordinary lines, for example cache warming errors (base_coder.py:1380).
- WaitingSpinner is one thread-based spinner (waiting.py:3-14).

TESTING
- No snapshot tests: grep for "snapshot" under tests/, pyproject.toml and pytest.ini found none. No test targets MarkdownStream directly; its one reference in tests mocks it (tests/basic/test_reasoning.py:81-82, 145-152).
- Tests use prompt_toolkit DummyInput/DummyOutput (tests/basic/test_main.py:11-12, 49), patched builtins.input for prompts (tests/basic/test_io.py:177-197, 304-328), and a mocked Coder.send (tests/basic/test_scripting.py:11-12).
- mdstream.py has a manual demo main (231-243).

COPY OR AVOID (inference)
- Copy: the split between a repaintable tail and a write-once scrollback, with an adaptive throttle driven by measured render cost. It maps directly onto ratatui Viewport::Inline plus insert_before.
- Avoid: re-rendering the whole reply per frame and committing by line count. Commit at markdown block boundaries with an incremental parser, and run input on its own task, because Fusor needs Ctrl-C, queued messages and approval prompts to work while sidekicks and the lead stream. Add snapshot tests with ratatui's TestBackend, a gap aider leaves open.

### Not established

- UNKNOWN: runtime behaviour. Nothing was executed, per the read-only rule, so the history-wipe path, the summary race, the EOF-approves path, the 6-line window not repainting, and actual frame rates are from reading only.
- UNKNOWN: resize and flicker behaviour inside rich Live and prompt_toolkit. Searched aider/ for SIGWINCH and signal.signal with no match; library source was not read.
- UNKNOWN: summary quality or any measured compaction ratio. No such data in the repo was searched beyond test_history.py and the docs listed.
- UNKNOWN: whether conventions or instruction files have special handling beyond read-only files. usage/conventions.md was listed but not read; no special injection appears in format_chat_chunks.
- UNKNOWN: the streamlit GUI's (aider/gui.py) rendering and approval behaviour, beyond its imports and the cur_messages reset at line 254.
- UNKNOWN: which default weak model applies per provider. It lives in aider/resources model settings, which were not read.
- Not checked: path-escape safety for edits outside the repo root, in abs_root_path and the edit appliers.
- Scratch removed: none. No files were created. The persisted tool output at a saved copy of the page was written by the harness and left in place.

## Claude Code, public documentation only, fetched 2026-11-06

### Compaction

TRIGGERS
- Automatic: the default depends on the model.
  - With no window set, it compacts at the model's context limit, with these exceptions.
  - Native 1M-window models (Fable, Sonnet 5+, Haiku 5.5, Opus 4.7+) compact at "about 967K tokens".
  - Sonnet 4.6 and Opus 4.6 without extended context, and sessions with CLAUDE_CODE_DISABLE_1M_CONTEXT=1, compact "at the 200K boundary".
  - Cloud sessions compact "as the conversation approaches" the limit.
  - Unrecognized model IDs compact at the assumed window, which is 200K (docs: model-config.md#default-auto-compact-thresholds).
  - Exact offset below 200K is UNKNOWN. settings-reference says such a conversation compacts "before it reaches 200,000", with no number.
- Configuration: /autocompact <tokens|auto>, autoCompactWindow, modelSettings, --autocompact, CLAUDE_CODE_AUTO_COMPACT_WINDOW (100k to 1M) and CLAUDE_AUTOCOMPACT_PCT_OVERRIDE, which can only lower the threshold. Off switches: autoCompactEnabled=false, DISABLE_AUTO_COMPACT, and DISABLE_COMPACT, which also removes /compact (docs: model-config.md#set-the-auto-compact-window, env-vars.md).
- Manual:
  - /compact [focus].
  - /rewind "Summarize from here" and "Summarize up to here" (docs: checkpointing.md#rewind-and-summarize).
  - A "Compact Instructions" section in CLAUDE.md (docs: how-claude-code-works.md).
  - PreCompact hook stdout is used as summary instructions, capped at 10,000 characters per hook. The hook can also block compaction (docs: hooks.md#precompact).
- Idle: on by default for 200K+ conversations on the 1-hour cache. It compacts shortly before the cache expires. Changelog 2.1.299 says "about 54 minutes". Threshold is CLAUDE_CODE_IDLE_COMPACT_MIN_TOKENS (docs: settings-reference.md#idlecompaction).
- Overflow recovery:
  - Gateway headers name three trigger kinds: auto, manual and reactive, the last "when the API rejected a request as too long" (docs: llm-gateway-protocol.md).
  - On input + max_tokens overflow, it retries with reduced max_tokens, and compacts when no reduction fits (docs: errors.md, retry section).
  - On "Prompt is too long", it normally summarizes the oldest exchanges and keeps the newest.
  - Last resort: it keeps the newest prompt verbatim and summarizes the rest, or summarizes the whole conversation if the conversation doesn't end with a prompt.
  - It skips recovery when what would carry forward holds no model reply and less than about 1,000 tokens of user text (docs: errors.md#prompt-is-too-long).

WHAT IS KEPT (docs: context-window.md#what-survives-compaction)
- History is replaced by a structured summary. The summary keeps requests and key snippets, but early instructions may be lost (docs: how-claude-code-works.md).
- Still applies: system prompt and output style.
- Re-injected from disk: root CLAUDE.md, unscoped rules, auto memory, and the plan-mode plan.
- Rebuilt: skill descriptions (v2.1.304+), and a fresh git status if the session started with one.
- Reload on demand only: path-scoped rules and nested CLAUDE.md.
- Files: up to five read or edited files come back, most recently modified first. A file over 5,000 tokens returns as a path reference only.
- Invoked skill bodies: capped at 5,000 tokens each and 25,000 total, truncated from the end, oldest dropped first.
- Background commands and subagents keep running, and the model is reminded of them.
- Earlier hook context is summarized. SessionStart hooks with the compact source re-run.
- Tasks persist across compactions (docs: interactive-mode.md#task-list).
- Partial summarizing: "Summarize up to here" keeps later messages intact (docs: checkpointing.md).
- Originals stay in the transcript, and Claude can be asked to look details up there (docs: fullscreen.md#scroll-the-conversation).
- Auto-mode "boundaries you state in conversation" are not stored, so compaction can lose them (docs: permission-modes.md#boundaries-you-state-in-conversation).

SUMMARIZER MODEL
- Claude Code: which model summarizes is not stated outright, and I found no setting that selects it. UNKNOWN (not documented).
- What is documented: compaction sends a separate request repeating the conversation's system prompt, tools and history, ending in a summarization instruction (docs: prompt-caching.md#compacting-the-conversation). The session's thinking setting is inherited as of v2.1.198 (docs: context-window.md). The fallback chain covers compaction but refuses a model with a smaller window (docs: model-config.md).
- API, server-side threshold compaction: "There is no option to use a different (for example, cheaper) model" (api: compaction-threshold#current-limitations). Default trigger 150,000 input tokens, minimum 50,000.
- API, on-demand compaction: uses the request's model, system, tools, thinking and max_tokens (api: compaction-on-demand).
- API, client-side SDK tool_runner compaction: a different summary model is allowed (api: context-editing, "Using a different model for summaries").
- Whether Claude Code uses server-side compaction or its own summarization call: UNKNOWN. The docs describe a client-sent request, and the context_management body field is sent, per docs: errors.md.

TOOL OUTPUT, SEPARATE FROM SUMMARIZING
- Bash (docs: tools-reference.md#output-limits):
  - Output streams to a working file, and the command is killed past 5 GB.
  - A valid result is inline up to about 30,000 characters. Past that the model gets a file path (saved file truncated past 64 MiB) plus a preview of up to 2,000 characters, and reads or searches the file for the rest.
  - A failure is inline up to about 10,000 characters. Past that it gets a head-and-tail excerpt and no file path.
  - BASH_MAX_OUTPUT_LENGTH sets the read-back window (ceiling 150,000). bashOutputMaxChars goes up to 128,000.
- MCP (docs: mcp.md#mcp-output-limits-and-warnings): warning at 10,000 tokens, default limit 25,000 tokens. An over-limit result with no images is saved under the session's tool-results directory and replaced by a path message.
- Hook output over the limit is also spilled to a file plus a preview (docs: hooks.md).
- Read: 25,000 tokens per call, whole-file refusal over 256 KB, paging with offset/limit, or allow_large (docs: tools-reference.md).
- Glob caps at 100 files with a truncation flag (docs: tools-reference.md).
- Background task output is read with Read from its output file (docs: env-vars.md, TASK_MAX_OUTPUT_LENGTH entry).
- Pruning: Claude Code clears "old tool results from context" and counts it as an expected cache rebuild (docs: costs.md, statusline.md). Thresholds and policy: UNKNOWN (not documented).
- API equivalent (api: context-editing): clear_tool_uses defaults are trigger 100,000 input tokens and keep 3 tool uses, with clear_at_least, exclude_tools and clear_tool_inputs options. Cleared results become placeholders.

PROMPT CACHING
- Compaction invalidates the conversation layer by design. The system prompt and project layers can stay cached. While the cache is warm, the summarization call reads the shared prefix, so it costs a fraction of the context size. After expiry it reprocesses the history uncached (docs: prompt-caching.md#compacting-the-conversation).
- Docs advise running /compact at natural breaks, and using /rewind to reuse an already cached prefix.
- API: put a cache_control breakpoint at the end of the system prompt and on the compaction block (api: compaction-threshold#prompt-caching).
- API: tool result clearing invalidates cached prefixes, and clear_at_least exists so the break is worth it (api: context-editing#context-editing-and-prompt-caching).

WHAT THE USER SEES
- A compaction spinner with a timer that counts the summary's tokens as they stream (changelog 2.1.283).
- A "Conversation compacted" row (docs: fullscreen.md).
- A "Summarized conversation" marker for rewind summaries (docs: checkpointing.md).
- The notice "Compacted while idle, before the prompt cache expired" (docs: settings-reference.md#idlecompaction).
- /context for a breakdown, and "/cost" prompt-cache lines naming expected rebuilds (docs: costs.md).
- In fullscreen, pre-compaction history stays scrollable in-session (changelog 2.1.224). After a resume, scrolling stops at the compacted row (docs: fullscreen.md).

FAILURE HANDLING
- "Prompt is too long · automatic compaction failed: <underlying error>". A single-exchange form explains what fills the request. "Not enough messages to compact." appears for /compact (docs: errors.md#prompt-is-too-long, troubleshooting.md).
- Thrashing: after several immediate refills, it stops and shows "Autocompact is thrashing: the context refilled to the limit..." (docs: troubleshooting.md). The exact count is UNKNOWN; the docs say "a few attempts" and "several times".
- If the model's reply has no summary, it usually asks once more before replacing the conversation (changelog 2.1.311).
- If a PreCompact hook blocks a proactive compaction, the conversation continues uncompacted (docs: hooks.md#precompact). The reactive case text was cut off in my read, so I do not report it.
- API: a missing summary returns 200 with empty content, so check stop_reason (max_tokens, model_context_window_exceeded, tool_use, refusal, end_turn). A 529 with compaction_unavailable means retry (api: compaction-on-demand#when-no-summary-comes-back).

SUB-AGENTS (docs: sub-agents.md#manage-subagent-context)
- A non-fork subagent starts in a fresh context: its own system prompt plus environment details, the delegation message Claude writes, the CLAUDE.md hierarchy (except Explore, Plan and omitClaudeMd), a git status snapshot, preloaded skills, and a sibling roster when it has SendMessage.
- It does not get the conversation history, output style or auto memory. Its window is sized by its own model.
- A fork inherits the whole conversation and shares the parent's cache (docs: prompt-caching.md).
- Only the final report returns.
- Background results arrive as a completion notification in a later turn. The report is marked as subagent output carrying no authority and is scanned for instruction-shaped text (docs: sub-agents.md#subagent-output-scanning).
- Failures: a background subagent is marked failed, and the message names the API error and includes its last output. A foreground one returns partial output with a cut-off note (docs: sub-agents.md#api-errors-in-subagents).
- Subagents auto-compact on their own, logged as compact_boundary with preTokens. Parent compaction does not touch their transcripts.
- Default limit is 20 concurrent subagents. Spawning past it fails with an error telling Claude not to retry (docs: sub-agents.md#concurrent-subagent-limit).

INFERENCE FOR FUSOR
- Copy: make re-injection a declared per-source table (from disk, on demand, capped, dropped), and spill to the session store with a path plus preview. Give failures a head-and-tail excerpt rather than a path, since failure text is what the lead usually needs right away.
- Copy: a thrashing breaker with a user-readable error. Avoid: letting stated user boundaries live only in compactable history; any safety-relevant instruction should persist as a rule.

### Permission UX

MODES AND DEFAULT (docs: permission-modes.md)
- Modes:
  - default, labelled Manual: asks for most actions; reads run without asking.
  - acceptEdits: also edits and common filesystem commands in working directories.
  - plan: reads, plus classifier-approved commands when auto mode is available; edits blocked until a plan is approved.
  - auto: classifier reviews instead of the user.
  - dontAsk: anything that would prompt is denied.
  - bypassPermissions: skips prompts except a fixed list.
- Default:
  - auto for interactive terminal and VS Code sessions on v2.1.283+.
  - default for claude -p and the Agent SDK.
  - default when disableAutoMode is set.
  - It falls back to Manual when auto mode is unavailable.
- Precedence: flag, then permissions.defaultMode, then built-in. "auto" and "bypassPermissions" do not take effect from project or local settings.
- Shift+Tab cycles modes; dontAsk is never in the cycle.
- No mode auto-approves: ask rules, requiresUserInteraction MCP tools and AskUserQuestion, recognized rm/rmdir critical-path removals, org-set connector ask, and cross-session messaging safeguards. In bypassPermissions the critical-path prompt can be turned off.

WHAT A PROMPT SHOWS AND THE CHOICES (docs: permissions.md#permission-system)
- A Bash prompt per the doc's screenshot alt text: title "Bash command", a description, the command, "This command requires approval", "Do you want to proceed?".
- Options on that Bash prompt: Yes; Yes, and don't ask again for: npm test *; Yes, and switch to auto mode (conditional); No. Footer: Esc to cancel, Tab to amend.
- Options are honest about scope: "don't ask again" and session options appear only when the prompt can show everything they would allow. Otherwise only one-time approval is offered.
- Duration of "don't ask again" varies by tool: Bash permanent per repo and command; file edits until session end; WebFetch permanent per repo and domain; WebSearch permanent per repo.
- Feedback: Tab on Yes or No opens a comment field on most prompts, but not WebFetch or browser prompts, and not session or rule options. A Yes comment is sent after the result. A No comment is the denial reason and Claude continues.
- Plan approval: Yes and use auto mode; Yes, manually approve edits; No, keep planning; Ctrl+G edits the plan (docs: permission-modes.md#review-and-approve-a-plan).
- Workflow launch: Yes, run it; Yes, and don't ask again for <name> in <path>; further options not captured in my read (docs: workflows.md#approve-the-plan-before-it-runs).
- A "Bash command (unsandboxed)" prompt exists for retries outside the sandbox (docs: sandboxing.md).

WHAT AN APPROVAL MATCHES AND WHERE IT PERSISTS (docs: permissions.md)
- Rule form: Tool or Tool(specifier). Order is deny, then ask, then allow; first match wins and specificity is irrelevant. A bare deny removes the tool from the model's context.
- Bash: whole-text match with * wildcards; a trailing " *" also matches the bare command. The dialog writes the space-separated prefix form.
- Path rules for Read and Edit; WebFetch(domain:x); MCP names with globs; Agent(Name); Tool(param:value) for deny and ask rules only. Matching on the primary content field is refused because a compound command would bypass it.
- Saved rules go to .claude/settings.local.json at the git repo root, resolved through worktrees to the main checkout.
- A Bash rule is not a boundary: /usr/bin/curl, sh -c and git -C . push escape deny rules, and the docs point to the sandbox or a PreToolUse hook instead.
- Wrappers: timeout, time, nice, nohup, stdbuf, command, builtin and noglob are stripped, as are known-safe env assignments and bare xargs. watch, setsid, ionice, flock and find -exec/-delete cannot be approved by a prefix rule.
- Redirect targets and tee destinations are checked against file rules.

COMPOUND COMMANDS (docs: permissions.md#compound-commands)
- Separators recognized: &&, ||, ;, |, |&, &, newline. Every subcommand must be allowed.
- Deny and ask match any subcommand, including inside subshells, command substitutions and control-flow bodies.
- Approving a compound command saves one rule per subcommand needing approval, up to 5. A cd outside the working directories generates a Read rule.
- Dangling && or || is treated as unparseable. Commands that can't be fully analyzed prompt, and an allow rule for part of a command does not skip that (docs: security.md#additional-safeguards).

SANDBOX (docs: sandboxing.md)
- Seatbelt on macOS, bubblewrap on Linux and WSL2. Applies to Bash, PowerShell and Monitor commands and their children; the docs say it is complementary to permission rules.
- Auto-allow mode (autoAllowBashIfSandboxed defaults to true): sandboxed commands run without a prompt, even under a bare Bash ask rule. Deny rules, content-scoped ask rules and critical-path rm still apply. Commands like FOO=bar npm test, make CC=clang and eval go through the regular flow.
- Regular mode: every command goes through normal permissions, even when sandboxed.
- Plan mode skips the substitution.
- Unsandboxed retry: the model can set dangerouslyDisableSandbox after a failure. By mode: bypass runs it, Manual and acceptEdits prompt, auto goes to the classifier, dontAsk denies.
- A matching allow rule also approves the retry, so the command runs outside the sandbox with no prompt.
- Ask rule Bash(dangerouslyDisableSandbox:true) forces a prompt. Strict mode removes the retry.
- An unallowed host: the command stays in the sandbox and waits. Bypass allows, Manual and acceptEdits prompt, auto refuses unless listed and approved, dontAsk refuses.

HEADLESS (docs: headless.md, permission-modes.md)
- claude -p starts in Manual and denies what needs approval, unless an allow rule, hook, canUseTool or --permission-prompt-tool approves it.
- Claude is told nobody can approve and not to retry, under the flag described in docs: headless.md near its line on not consulting the host. In a -p run with no host the docs say requests are denied either way.
- stream-json emits permission_denied messages and lists permission_denials in the result.
- Repeated auto-mode blocks do not stop a -p run.

CLASSIFIER (docs: permission-modes.md#how-auto-mode-evaluates-actions)
- Decision order: rules first; then read-only actions and working-directory edits are auto-approved; everything else goes to the classifier.
- Default classifier model is Sonnet 5, or server-side review on a direct API connection when /status shows it enabled.
- Input in Claude Code's own classifier requests: user messages, tool calls other than read-only lookups, CLAUDE.md. Tool results are stripped.
- Broad allow rules (Bash(*), wildcard interpreters, package-manager run commands, Agent, Monitor) are dropped on entering auto mode and restored on leaving.
- Blocks: 3 in a row or 20 in total pause auto mode and resume prompting; not configurable.
- No verdict means the action is blocked. A refused or failed classifier request fails closed. Too long a transcript: the action "was not reviewed and did not run" and compaction is attempted.
- A stated approval must name the action and its specifics; "you can force-push" clears nothing.
- A separate PermissionDenied hook can return retry: true (docs: hooks.md).

WHAT THE MODEL IS TOLD AFTER A DENIAL
- No with a comment: the comment is the reason and Claude continues.
- No without a comment on a main-conversation prompt: Claude Code stops the turn (docs: permissions.md).
- Esc on a background subagent's prompt: that one tool call is denied without stopping the subagent (docs: sub-agents.md).
- Classifier block: Claude receives the reason, usually a rule name such as [Data Exfiltration] rather than prose.
- Hook: permissionDecisionReason, or PermissionRequest's message; interrupt: true stops Claude (docs: hooks.md).
- Exact wording of a plain denial tool result: UNKNOWN (not documented).

SUB-AGENT AND BACKGROUND APPROVALS
- Background subagents surface every prompt in the main session, naming the subagent. A grant lasting beyond the one call applies to the whole session, including the main conversation (docs: sub-agents.md#tools-permissions-and-results-of-background-subagents).
- Teammate prompts appear in the lead session. A teammate's plan is auto-approved unless you put that teammate in plan mode by hand. A teammate cannot approve on the user's behalf or relay a denied action to another teammate (docs: agent-teams.md#permissions).
- Subagent mode: inherits unless permissionMode is set, and it is ignored under bypass, acceptEdits or auto parent modes. In auto mode the classifier checks the task at spawn, each action, and the final report. A flagged report is still delivered with a warning (docs: sub-agents.md#permission-modes, permission-modes.md).
- Workflows pause only for agent permission prompts and usage-limit waits, and there is no other mid-run user input (docs: workflows.md).
- Script-computed agent() prompts do not count as user requests to the classifier (docs: workflows.md).
- Several at once: changelog 2.1.286 adds a count such as "2 of 5" when several permission requests stack up. Ordering, grouping and batch approval: UNKNOWN (searched sub-agents, agent-teams, workflows, permissions, sandboxing, changelog).
- Background sessions in agent view: a "Needs input" group with a waiting count such as "← 2 agents". A reply from the peek panel does not answer a permission dialog; the reply queues and you must attach with → (docs: agent-view.md).

TRUST (docs: permissions.md#project-allow-rules-and-workspace-trust, security.md)
- An interactive dialog appears in an untrusted folder, listing the rules and directories the folder would grant.
- Keyed on the git root, or the main checkout's root for a worktree. Nested repos need their own trust. Started in the home directory, trust is session-only and never saved.
- Project permissions.allow and additionalDirectories apply only after acceptance. deny and ask always apply since they only restrict. A tracked settings.local.json or a symlinked .claude is treated as repository-supplied.
- Project .mcp.json servers have a separate approval. --bg in a script exits with "Workspace not trusted".
- claude -p and the SDK never show the dialog. Project settings hooks, env and helpers are used, and .mcp.json servers connect without asking; allow rules are not used and a warning goes to stderr. The docs list mitigations: --setting-sources user, --bare, and disableAllHooks via --settings.

INFERENCE FOR FUSOR
- Copy: split compound commands at parse time, save per-subcommand rules, and offer a persistent option only when the prompt can show everything it would allow. This fits a harness prompt showing an exact command. Keep Claude Code's statement that text rules are not a boundary, and let the sandbox be the actual enforcement.
- Avoid: session-wide grants from a sidekick prompt by default. Claude Code applies them to the main conversation too, which widens a cheap sidekick's request to the lead. Scope to the sidekick or task unless the user opts wider, and show which sidekick asks plus a stacked "2 of 5" counter. Also fail closed when no human can answer: deny and tell the sidekick not to retry.

### Streaming TUI

FRAMEWORK AND RENDERING MODEL
- Framework: the docs do not state it. Changelog entries mention "Ink output" (2.1.110) and "React Compiler" for UI rendering (2.1.69), which points to Ink and React. That is inferred from release notes, not a documented architecture statement.
- Two renderers (docs: fullscreen.md, settings-reference.md#tui):
  - Classic: main-screen, with the conversation in native scrollback, so Cmd+f and tmux copy mode work.
  - Fullscreen: alt-screen with virtualized scrollback, a research preview. Only visible messages stay in the render tree, so memory stays flat. The input box stays fixed at the bottom.
- Who gets which: new users since May 6, 2026 on sessions that fetch feature flags start fullscreen. Others get a table of rules, and a startup dialog may offer the switch. /tui fullscreen relaunches with the conversation intact.
- Fallbacks: iTerm2 tmux -CC and SSH to Windows get classic. Screen reader mode gets classic, except attached background sessions, which are always fullscreen. After 2 failed fullscreen starts, it stays classic until an update or /tui fullscreen; a start counts as successful after the first frame plus 10 seconds, or a clean exit.
- Diffing: fullscreen "sends only the cells that changed between frames". CLAUDE_CODE_ALT_SCREEN_FULL_REPAINT=1 repaints every cell because ConPTY-backed hosts coalesce positioned writes wrongly, and it is on automatically for Windows background sessions and agent view (docs: fullscreen.md#stale-or-misplaced-text-on-screen).

STREAMING MARKDOWN
- How partial blocks are held or committed: UNKNOWN (not documented).
- Frame rate or throttle: UNKNOWN (searched fullscreen, terminal-config, interactive-mode, troubleshooting, env-vars, settings-reference, accessibility, keybindings and changelog for fps, throttle, debounce, frame).
- Only indirect changelog evidence:
  - Tables stopped "jumping between grid and stacked layouts on half-typed rows while streaming" (2.1.314).
  - Wide tables once left a stale bordered render in scrollback.
  - Per-frame work is skipped for no-op subtree walks during streaming, and keystrokes no longer wait a frame behind streaming repaints.
- Display cap: a table over 200 rows shows 200 plus "… N more rows not shown"; /copy still copies all rows (docs: troubleshooting.md).

DIFFS, TOOL CALLS AND LONG OUTPUT
- Tool calls collapse to a short summary, such as the command and a line count (docs: settings-reference.md#verbose).
- Ctrl+O toggles a transcript view that shows detail, timestamps and the model per message, and expands lines such as "Called slack 3 times" (docs: interactive-mode.md).
- verbose or viewMode show everything inline. /focus shows only the last prompt, one-line tool summaries with diffstats, and the final response. In fullscreen, a click expands a collapsed tool result; the call and result expand together.
- Thinking is collapsed by default (docs: model-config.md).
- /diff (docs: interactive-mode.md#review-changes-with-diff):
  - Fullscreen gets a live side panel needing 110+ columns. It opens on its own at 144+ columns once Claude edits. It refreshes on each edit or shell command, and closing it sticks.
  - It offers file list, per-turn views (T1, T2), test and generated files hidden behind a count line, a comparison base cycled with Ctrl+X B, and an "ask" button that attaches a file's diff to the next prompt.
  - Classic gets a bordered dialog above the prompt.
- Turn views come from Claude's file edits, so a change made by a shell command appears only under Current.

INPUT DURING STREAMING (docs: interactive-mode.md#queue-messages-while-claude-works)
- Enter while working queues the message; queued entries are listed in gray until Claude starts on them.
- Messages are delivered as soon as running tool calls finish, within the same turn. Otherwise they go out in order when the turn ends.
- Commands and ! shell commands wait for the end of the turn. Some, such as /model, /effort, /fast and /status, run at once.
- Ctrl+Enter or Ctrl+X Ctrl+S sends now: backgroundable work moves to the background and keeps running, and Claude reads the message in the same turn. If Claude is only writing, the turn is interrupted.
- Esc interrupts, keeps the work so far, and sends queued messages.
- Up takes queued text back into the input. Ctrl+B backgrounds Bash and agents.
- /btw asks a side question outside the history.
- Steering a subagent: open its transcript from the panel with Enter, and messages go to that agent. Ctrl+Enter makes it read the message before its awaited work finishes (docs: sub-agents.md#observe-and-steer-running-forks).

RESIZE, SCROLLBACK AND FLICKER
- Synchronized output: DEC 2026 is probed at startup and used when reported. tmux through 3.6 lacks it per docs: fullscreen.md, so expect more flicker there. CLAUDE_CODE_FORCE_SYNC_OUTPUT=1 forces it and has no effect under tmux (docs: env-vars.md). Note that changelog 2.1.200 says a tmux 3.4+ flicker fix enabled synchronized output, so the docs and changelog do not read the same; I report both and did not test it.
- Fullscreen scrolling: PgUp, PgDn, Ctrl+Home, Ctrl+End and wheel. Scrolling up pauses auto-follow and shows a floating "Jump to bottom" button with "3 new messages". Permission prompts scroll into view even with auto-scroll off. A dim header row shows the most recent prompt scrolled above the view.
- Scrollback handoff: Ctrl+O then [ writes the expanded conversation to native scrollback; v opens it in $EDITOR; / searches. Mouse capture can be disabled, and native selection works with a modifier key.
- Recovery: Ctrl+L forces a redraw.
- Resize behaviour as a mechanism: UNKNOWN (not documented). Changelog fixes only: scrollback duplication in inline mode on resize or bursts (2.1.116), a missed resize now self-heals on the next frame (2.1.144), and scrollback resets reduced from once per turn to once per about 50 messages (2.1.83). These suggest the classic renderer rewrites scrollback at times, which is my inference.
- prefersReducedMotion reduces animations (docs: settings-reference.md).

PARALLEL AND BACKGROUND AGENTS
- A panel below the prompt shows one row for main and one for each subagent, fork or in-process teammate. Keys: arrows, Enter opens the transcript, x stops or dismisses (docs: sub-agents.md, agent-teams.md).
- Nested subagents show as a tree with a (+N) count. More than three idle teammates collapse into one row.
- A successful subagent's row goes immediately, with a /tasks hint for 30 seconds. A failed or stopped one stays 30 seconds.
- /tasks lists shells and subagents. Ctrl+T toggles the task checklist. /workflows opens a progress view with a per-agent detail.
- Teammates may instead use tmux or iTerm2 split panes; the default is in-process (docs: agent-teams.md#choose-a-display-mode).
- Agent view (claude agents, or ←): one screen of background sessions grouped as Needs input, Working and Completed, with a peek panel, a waiting count refreshing about every ten seconds, and the count in the terminal title (docs: agent-view.md).

TESTING
- How Claude Code's own TUI is tested: UNKNOWN (not documented; searched for snapshot across the fetched pages).
- Only a mod test kit is documented: claude plugin test, using claude-code/testing, fires events, stubs answers and presses buttons with no session, sign-in or network (docs: plugins/mods/test.md). Whether it tests rendering: I read only its introduction.

INFERENCE FOR FUSOR
- Copy: render by virtualizing visible messages against a transcript model, keep a fixed input, and keep auto-follow pausing with a jump button. Offer a scrollback dump, because alt-screen breaks native search. Ratatui's cell-buffer diff already resembles the fullscreen model; keep a full-repaint escape for ConPTY hosts and a recorded fallback after failed starts.
- Copy: queue-by-default with delivery at tool boundaries and a send-now that backgrounds work, which maps well onto sidekicks. Avoid: treating the docs as a design for streaming markdown. They are silent there, so Fusor needs its own commit rule and tests, with half-typed tables as a named case given the changelog's fix.

### Not established

- Which model Claude Code uses to summarize, and whether it is configurable: not stated. Searched model-config, context-window, prompt-caching, costs, env-vars, settings-reference, changelog. Documented only: request repeats system prompt, tools and history; thinking inherited; fallback chain covers compaction.
- Whether Claude Code uses the API's server-side compaction or only its own summarization request: not documented.
- Exact offset below 200K for the auto-compact trigger, and the exact number of refills before the thrashing error ('a few attempts', 'several times').
- Thresholds and policy for Claude Code's clearing of old tool results: documented only as existing (costs.md, statusline.md).
- Exact wording the model receives for a plain denial tool result.
- Ordering, grouping or batch approval when several permission prompts arrive at once; only the 2 of 5 counter in changelog 2.1.286 was found.
- How partial markdown blocks are held or committed, and any frame rate or throttling: not documented. Only indirect changelog fixes.
- TUI framework is not stated in docs; Ink and React come only from changelog mentions, so that is an inference.
- Resize mechanism and reflow: not documented beyond changelog fixes.
- How Claude Code's own TUI is tested: not documented. Only a mod test kit is documented, and I read just its introduction.
- Not fully read: agent-view.md, workflows.md, hooks.md and errors.md were read by targeted search, so an item there could have been missed. The screenshots and the interactive context-window simulation were not viewed; prompt layout comes from image alt text. The reactive-compaction PreCompact block effect and the full workflow launch options were cut off in my output and are not reported.
- Docs versus changelog disagree on synchronized output under tmux: fullscreen.md says releases through 3.6 lack it; changelog 2.1.200 says a tmux 3.4+ flicker fix enabled it. Not tested.
- Scope note: the relayed request says compare across them, but this step covered Claude Code alone, from docs, so no cross-project comparison is here. Scratch: I removed my downloaded docs directory from the session scratchpad; a refs directory there is not mine and was left in place.

## Corrections

- **OpenAI Codex CLI: Persistent approval is a prefix rule, and it must cover every parsed sub-command. Compounds parse only when plain words joined by && || ; |, otherwise the command is treated as one opaque argv. The session grant is exact and in memory.**
  'Must cover every parsed sub-command' holds only for the model-requested prefix rule (exec_policy.rs:1056-1090). When that is absent or rejected, exec_policy.rs:475-481 falls back to try_derive_execpolicy_amendment_for_prompt_rules (:986-1005), which returns the first heuristic Prompt match with no coverage check. Its doc comment and the test at exec_policy_tests.rs:1881 (`cat && apple` proposes [apple]) show this. A compound with two prompting sub-commands would be amended for only the first (inferred from that code, not run). The rest is correct: the word-only parser (bash.rs:25-98) falling back to one argv (exec_policy.rs:961-964), with a Windows PowerShell parser as an added case at :947-958. The session key is the canonicalized command plus cwd, tty and permissions, held in a HashMap (approvals.rs:282-300, sandboxing.rs:41-64).

- **OpenAI Codex CLI: When several approvals queue, the overlay shows the newest next (LIFO), and Esc or Ctrl+C answers only the current one and clears the rest of the queue.**
  LIFO is true only for requests arriving while the overlay is open (try_consume_approval_request to enqueue_request, then Vec pop). Approvals held back while the user types are promoted oldest first: bottom_pane/mod.rs:835-850 pop_front, then pop_back into the queue, with the comment 'preserve FIFO display order'. The typing-idle delay is 1s (mod.rs:250). The cancel half is confirmed: approval_overlay.rs:515-551 sends one Cancel or Deny, then queue.clear(); Esc is the default list cancel (keymap.rs:2027/2054 region), Ctrl+C at :611, test at :1337. Cleared requests get no decision sent by this function.

- **Gemini CLI: When a user denies the lead agent's tools, the model gets no denial result: the unanswered call turn is discarded and the turn ends. Sub-agents do get an error result and continue.**
  True only when every declinable tool in the batch is cancelled (useGeminiStream.ts:2270-2303). In a mixed batch, for example one tool already finished and one denied, that check fails and responseParts are sent (:2306-2308). The denied call's part is a functionResponse with error '[Operation Cancelled] Reason: ...' (scheduler/state-manager.ts:514, 522-528). Cancel records 'User denied execution.' and cancels queued calls (scheduler.ts:767-775). Reachability of mixed batches is inferred from the code, not run. The sub-agent half is confirmed for soft rejection only (local-executor.ts:1340-1364); Ctrl+C aborts.

- **OpenCode: Automatic compaction triggers at window minus max(15% of window, 16,000 tokens), so a 200k window compacts at about 170k, with a 15k-token verbatim tail by default.**
  Trigger and 15k default are correct (compaction.ts:1160-1168, :269, due at :445, llm.ts:244-251). The 16k floor applies only when window >= 32,000, and a configured buffer overrides it. 'Verbatim' is wrong: the tail is re-serialized as text in a recent-context block (compaction.ts:460-466); reasoning is dropped and tool output is cut to 1,250 characters with '[truncated]' (recent-text.ts:6, 39-71). 15k is an allowance, not a guaranteed size: if everything fits, only the latest exchange is kept (compaction.ts:1046-1048).
