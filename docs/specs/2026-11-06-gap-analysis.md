# Harness gap analysis

What the Fusor design lacked on 2026-11-06, judged against current CLIs and a professional's daily work. Two readers found candidates, and a skeptic merged them and tried to refute each. Coverage of other products was mostly by searching their docs, and no product was installed or run. Suggestions and rankings are judgement. Autonomous runs and eval gates were out of scope.

## Needed by the first public release

### Task directories have no provisioning: dependencies, build caches, generated code, env files, services, and LFS or submodule content

**Kind:** design-hole. **Effort:** large.

**Verdict:** Not refuted. The doc has only a read-only dependency cache and one clause on a repo-declared test environment (lines 246-250, 360). Without a setup step, gates fail or cold-build on typical repos, so delegation may never start (line 205).

**Why it matters:** Verified in the doc: gates run from a clean checkout (307), network is off (247), and reads are limited to the task dir, toolchains and a read-only cache (246). Nothing says how node_modules, a Rust target dir, generated code or a Postgres container get there. LFS and submodules get only protected-path treatment (251). Judgement: on a backend repo, each sidekick cold-builds inside its wall-clock budget or fails its gate as Infra. A step with no usable gate stays with the lead (205), so the repos most likely to save money may save nothing.

**Who has it:** Re-verified: Cursor runs setup commands per worktree from .cursor/worktrees.json, including in the CLI, and advises against symlinking dependencies (https://cursor.com/docs/configuration/worktrees). Claude Code: 'A worktree is a fresh checkout, so initialize your development environment', plus .worktreeinclude, WorktreeCreate hooks, and LFS pointer files because repo-config filter drivers are skipped (https://code.claude.com/docs/en/worktrees.md). Claude Code: 'docker is incompatible with the sandbox', and tools that ignore proxy variables, including most database drivers, cannot connect (https://code.claude.com/docs/en/sandboxing.md). Reader-reported, not re-checked: worktree.symlinkDirectories (https://code.claude.com/docs/en/large-codebases.md); Amp orb customisation, index description only (https://ampcode.com/docs/markdown/orbs/customizing).

**Suggestion:** Judgement: add to the M0 layout spike and ship in M1. Use a trusted, base-commit setup section, approved like executable config and run once per base under the registry allowlist. Add a copy-on-write snapshot per task, a writable per-task build cache, and user-approved services outside the sandbox on per-task ports. Report setup failure as 'blocked by environment', using no attempt. State the LFS and submodule rule. Do not copy Claude Code's .worktreeinclude for .env: line 250 forbids a copied .env.

### The user's working tree has no defined relationship to the integration branch

**Kind:** design-hole. **Effort:** medium.

**Verdict:** Partly covered: per-merge landing exists (224), and landing needs final gates (310). Still missing are any state for the tree having moved, and where lead edits live. Overwriting a user's work would be the worst daily failure.

**Why it matters:** Verified in the doc: step 1 snapshots a dirty tree (302) and step 9 lands 'in the working tree' (310). The state table has only 'final gates pass and user approves' and 'final gates fail' (346-347), with no event for the user editing the same files after the snapshot. The doc never says where lead-owned edits physically happen; line 349 only says they enter at Takeover gates. Judgement: a developer who keeps editing, or wants to see a change in their dev server before landing, has no defined behaviour.

**Who has it:** No product found with this exact model. Nearest: aider commits pre-existing dirty changes first, then edits in place (https://aider.chat/docs/git.html, reader-reported). Re-verified: Claude Code says manual changes outside it are normally not captured by checkpoints (https://code.claude.com/docs/en/checkpointing.md).

**Suggestion:** Judgement: decide before M1. State where lead edits live, and give a read-only view of the integration tip. Land as a three-way merge against the current tree, with a 'tree moved' state and conflict UI, and record a one-command revert of the landing. Never overwrite silently.

### The egress allowlist has no enforcement mechanism, and sandboxed work has no credential route to private registries

**Kind:** design-hole. **Effort:** large.

**Verdict:** The doc promises a per-host allowlist (247, 240) but names no mechanism, and both products checked use a local proxy. The proxy is M1, because the doc's own control depends on it. The credential broker is only KEEP-V1.

**Why it matters:** Bubblewrap and Seatbelt do not filter by hostname on their own (judgement, consistent with the proxies below, not tested). The proxy also has known limits that affect test suites: Claude Code documents that non-proxy-aware tools and non-TCP traffic cannot leave. Children get no remote credentials (249), so a private npm or pip registry fails inside the sandbox and burns delegation (inferred).

**Who has it:** Re-verified: Claude Code runs a proxy outside the sandbox that checks each connection's hostname, without inspecting TLS by default (https://code.claude.com/docs/en/sandboxing.md). Codex's codex-network-proxy has allow/deny policy and a limited mode, and a credential_broker module exists (scratchpad refs/codex/src/codex-rs/network-proxy/README.md:3-12; network-proxy/src/credential_broker/). Reader-reported, not re-checked: Copilot CLI credential proxy (https://raw.githubusercontent.com/github/copilot-cli/main/changelog.md lines 1363, 1514); Amp secrets guidance (https://ampcode.com/docs/markdown/orbs/handling-secrets).

**Suggestion:** Judgement: M0 spike, M1 ship a harness-owned proxy with per-host policy, and consider Codex's crate under the doc's vendoring rule. Add placeholder credentials swapped at the proxy by v1, so private registries work with no secret in the sandbox.

### The sandbox is unavailable on common setups, and the only answer is 'do not delegate'

**Kind:** table-stakes. **Effort:** large.

**Verdict:** The doc's spike covers only bubblewrap in containers (489). Stock Ubuntu 24.04 and WSL are unaddressed, and the Windows row is stale. The defining feature can switch off for many users.

**Why it matters:** Verified in the doc: no sandbox means no delegation (67, 246), and WSL never appears. Line 120 says 'restricted token' is 'the approach Codex ships', but Codex's docs now call the restricted-token mode a legacy fallback with weaker network isolation. Inferred: Ubuntu 24.04 users and unprivileged containers could lose delegation unless told how to fix it. CI and Codespaces were not tested.

**Who has it:** Re-verified: Codex on Ubuntu 24.04 'may still warn that it can't create the needed user namespace' after installing bubblewrap, fixed with the bwrap-userns-restrict AppArmor profile (https://learn.chatgpt.com/docs/sandboxing). Codex Windows: MXC recommended, elevated the preferred legacy fallback, unelevated a legacy fallback using a restricted token (https://learn.chatgpt.com/docs/windows/windows-sandbox). Claude Code: bubblewrap fails in unprivileged containers, enableWeakerNestedSandbox only when the outer container is the boundary, failIfUnavailable, WSL2 only, native Windows unsandboxed (https://code.claude.com/docs/en/sandboxing.md).

**Suggestion:** Judgement: the M0 spike outputs a support matrix for Ubuntu 24.04 and later, Docker default seccomp, rootless containers, WSL2 and Windows. In M1, add a named opt-in 'outer container is the boundary' mode, an always-visible 'delegation off because X, fix with Y', and a recorded Windows decision, including whether Windows is out of the first release.

### No lead-outage states and no provider error taxonomy: rate limit, spend cap, overload, auth and retired model are not distinguished

**Kind:** table-stakes. **Effort:** medium.

**Verdict:** The state machine is declared 'the one definition of the control flow' (315) yet has no lead failure row, and a spend cap cannot be retried. The taxonomy and pause states are M1. A fallback chain and a shared scheduler are only KEEP-V1.

**Why it matters:** Verified in the doc: only a sidekick outage is handled (323), 'rate limit' and '429' never appear, and the provider layer just lists 'retries' (157). Retrying the spend-cap 429 fails until the next month, and a user-set spend limit returns a different error, HTTP 400. Correction to the readers: the rate-limit risk is smaller than implied on Anthropic. Start tier gives Opus 5.5 4,000 RPM and 2M ITPM, cached reads do not count toward ITPM, and each model row has its own limit, so lead and sidekick do not share a bucket there. The spend cap is organisation-wide and is the sharper case: $500 a month on Start tier, against the doc's $400 to $1,000 sample test (416).

**Who has it:** Re-verified: Claude Code fallback chains cap at three models, trigger on overload, unavailability or other non-retryable server errors, never on rate limits, and show a notice (https://code.claude.com/docs/en/model-config.md). Anthropic spend cap: HTTP 429, no retry-after, error_code enforced_spend_limit_reached; user-set limit: HTTP 400 invalid_request_error (https://platform.claude.com/docs/en/api/rate-limits). Reader-reported, not re-checked: Gemini CLI fallback (https://geminicli.com/llms.txt line 271); Amp ordered provider connections (https://ampcode.com/docs/markdown/customize/model-routing line 18); Copilot CLI fallback on retry (changelog line 500); Codex request_max_retries and stream_max_retries (https://learn.chatgpt.com/docs/config-file/config-reference).

**Suggestion:** Judgement: in M1, add lead-outage states that pause sidekicks at a safe boundary, and classified errors with spend cap surfaced as a stop, not a retry. By v1, add a fallback list inside the allowlist, labelled with its cache-miss cost, and a per-key backoff shared across tiers.

### Repo onboarding is undefined: AGENTS.md is not read, there is no init flow, 'standard gates' has no definition, and sidekick instructions are unspecified

**Kind:** table-stakes. **Effort:** small.

**Verdict:** Not refuted: grep finds 0 AGENTS.md in the doc. Line 243 relies on 'the repo's standard gates' without defining them, so a first run gets a prompt storm or no delegation. The effort is small. Importers from other tools are not needed yet.

**Why it matters:** ADR-003 protects Claude Code setups only, so a repo standardised on AGENTS.md gives the lead and sidekicks no instructions. Line 232 says sidekicks get the plan, but nothing says whether CLAUDE.md and rules reach them. Line 384 covers only the lead after compaction. /init is implied by the 'same slash commands' line (284) but is unscheduled.

**Who has it:** Re-verified: agents.md says over 60k open-source projects, stewarded by the Agentic AI Foundation under the Linux Foundation, closest file wins, and lists Codex, Jules, Aider, Cursor, VS Code and Copilot's coding agent among others (https://agents.md/). Codex /init creates AGENTS.md and /import pulls setup from Claude Code (scratchpad refs/codex/src/codex-rs/tui/src/slash_command.rs:98,118). Reader-reported, not re-checked: Claude Code (https://code.claude.com/docs/en/memory.md line 11), Cursor (https://cursor.com/docs/rules.md line 19), Amp with CLAUDE.md fallback (https://ampcode.com/docs/markdown/customize/agents-md), OpenCode (refs/opencode docs/rules.mdx:6) and .agents/skills (skills.mdx:20-21), Gemini CLI by configured fileName (https://geminicli.com/llms.txt line 5883).

**Suggestion:** Judgement: in M1, read AGENTS.md under the same trust gate, with a documented order against CLAUDE.md. Add fusor init, which detects build and test commands, shows them, and records approved gates in .fusor/ as hash-trusted. Specify exactly which instructions enter a sidekick's prefix. Leave importers for later.

### Web access has no design: 'Hosted tools are absent' removes search, fetch is unspecified, and web text has no injection rule

**Kind:** table-stakes. **Effort:** medium.

**Verdict:** The MCP workaround weakens the feature case but not the design hole: line 278 leaves WebSearch undefined, while imported rules and tool lists may name it, and the untrusted envelope names only sidekick fields (253). Local fetch plus native search is cheap. A pluggable backend is only KEEP-V1.

**Why it matters:** A lead that cannot check current library docs or an error message is visibly behind peers. A lead-level fetch also runs outside the sidekick sandbox rules (247) and is an injection and exfiltration route. Line 243 requires approval only for URLs that did not come from the user's request or standard gates.

**Who has it:** Re-verified: Claude Code WebFetch and WebSearch, and 'Amazon Bedrock doesn't expose the server-side web search tool', so native search varies by provider (https://code.claude.com/docs/en/tools-reference.md). The local inventory has WebFetch(domain:) rules (docs/specs/2026-11-06-config-format-inventory.md:708,818). Reader-reported, not re-checked: Codex --search and cached mode (refs/codex/src/codex-rs/tui/src/cli.rs:73-75; https://learn.chatgpt.com/docs/codex-manual.md line 11809), OpenCode search through Exa or Parallel (docs/tools.mdx:255-259), Gemini CLI web_fetch with confirmation (https://geminicli.com/llms.txt line 6660).

**Suggestion:** Judgement: in M1, add a lead-only local WebFetch with per-domain permission, secret-scanned URLs and fetched text in the untrusted envelope, plus provider-native search where available. Query text is a listed data destination, and web is off for sidekicks unless the brief grants it. Add a pluggable backend by v1.

### First run and model lifecycle: key storage, one-key users, price-table freshness, retired pins

**Kind:** table-stakes. **Effort:** medium.

**Verdict:** Partly covered: a price table (462), pins (437) and a same-vendor default (254) exist. But there is no setup flow, and dollar budgets (357) and /stats go wrong when prices change or a custom model has no price. A first-run failure loses the user before any savings are seen.

**Why it matters:** Verified in the doc: Keychain appears only under 'never read' (290), and nothing says where Fusor's own keys live. A user with one provider's key has no stated default pairing, and the published evidence is for Opus plus Luna, which is two vendors (20). A retired pin is not handled; line 437 only covers re-testing.

**Who has it:** Reader-reported, not re-checked: OpenCode uses Models.dev (https://opencode.ai/docs/providers/); Claude Code auth status (https://code.claude.com/docs/en/cli-reference); Codex /model (https://learn.chatgpt.com/docs/cli/slash-commands). Re-verified: Claude Code's first-run connectivity check is mentioned in https://code.claude.com/docs/en/network-config.md, and its fallback covers an unavailable model (https://code.claude.com/docs/en/model-config.md).

**Suggestion:** Judgement: in M1, add fusor setup, which stores keys in the OS keychain or a helper, tests each key, and works from one key with a labelled default pairing. Ship a dated price table with local override and 'estimate may be stale' labelling, and a clear error with a suggested replacement for a retired pin.

### Minimum project safety operations: no security disclosure path, no session store versioning, no way to learn of a sandbox fix

**Kind:** table-stakes. **Effort:** small.

**Verdict:** Narrowed to three small items, since a sandbox product without them will not be trusted and store versioning is hard to retrofit. Release channels and self-update are LATER. Governance documents are padding for a new project.

**Why it matters:** Verified in the doc: only the JSON-RPC protocol is versioned (377). Nothing covers on-disk store versions or resume across an upgrade with live sidekicks. npm, crates.io and Homebrew installs do not self-update, and the doc's update mention covers plugins only (282, 449). A sandbox-escape fix therefore reaches no one until they reinstall (inferred).

**Who has it:** Re-verified: Codex 'We do not accept external code contributions or pull requests', so an open contribution path is a possible differentiator but not a gap (https://raw.githubusercontent.com/openai/codex/main/docs/contributing.md). Reader-reported, not re-checked: Claude Code autoUpdatesChannel and minimum version (https://code.claude.com/docs/en/setup.md lines 198, 228), Codex codex update (main.rs:184-185), Cursor CLI /update (slash-commands.md line 12), Copilot CLI channels (changelog line 427), Gemini CLI channels (llms.txt line 2639).

**Suggestion:** Judgement: in M1, ship SECURITY.md with a disclosure window, a schema version with forward-only migration on the store, and an update notice with a minimum-safe-version warning that names the install path. Fusor must not silently replace itself.

### Fragile core input keys and no attention signal: Ctrl+Enter may not be distinguishable, no newline key is stated, and nothing alerts on a waiting approval

**Kind:** design-hole. **Effort:** small.

**Verdict:** Narrowed to a design bug, not a feature list. 'Send now' can silently become 'queue' (135), and an unseen approval stalls paid sidekick time. The fix is one fallback key and a bell.

**Why it matters:** Inferred from documented Shift+Enter behaviour, since Ctrl+Enter itself was not tested: modified Enter varies by terminal and under tmux, so Ctrl+Enter may read as plain Enter and queue the message. Approval prompts wait while sidekicks run (266), so a user who switches away needs to hear about them. Doc grep: tmux 0, SSH 0.

**Who has it:** Re-verified: Claude Code's per-terminal table for modified Enter, 'Not available' on gnome-terminal and JetBrains, Ctrl+J working everywhere, tmux needing extended-keys, and bell or desktop notifications on permission prompts (https://code.claude.com/docs/en/terminal-config.md). Reader-reported, not re-checked: Cursor CLI /setup-terminal (https://cursor.com/docs/cli/reference/slash-commands.md line 26); Codex notify (https://learn.chatgpt.com/docs/config-file/config-reference).

**Suggestion:** Judgement: in M1, add a send-now key and a newline key that work everywhere, tested over tmux and SSH in the vt100 rig (137), plus a bell or OS notification on approval needed and sidekick finished.

## Needed by v1

### No rewind or undo design across conversation, lead edits, sidekick merges and landing

**Kind:** competitive. **Effort:** medium.

**Verdict:** Demoted from first release. Codex has no /rewind in its slash command list (grep only). Fusor's main risk is also smaller, because nothing reaches the user's tree until landing (296), so the integration branch can be discarded. The landing revert moves to the working-tree gap. Rewind is still implied by line 284, with no design.

**Why it matters:** Verified in the doc: 'rewind' and 'checkpoint' do not appear, the plan is append-only (208), and the blanket 'same slash commands' (284) leaves undefined what happens to a running sidekick whose step is rewound. The local inventory rates /rewind high difficulty (docs/specs/2026-11-06-config-format-inventory.md:393). Differentiator: sidekick work is already git commits.

**Who has it:** Re-verified: Claude Code /rewind restores code, conversation or both, but subagent edits are usually not captured and Bash-only changes are not tracked (https://code.claude.com/docs/en/checkpointing.md). Codex: no rewind or undo in refs/codex/src/codex-rs/tui/src/slash_command.rs (grep only). Reader-reported, not re-checked: Gemini CLI /rewind and /restore (https://geminicli.com/llms.txt lines 279, 4338; https://geminicli.com/docs/cli/checkpointing/); Cursor CLI /rewind (slash-commands.md line 19); Copilot CLI /undo and /rewind (changelog lines 3601, 1949); OpenCode /undo and /redo (tui.mdx:202,259); Aider /undo (https://aider.chat/docs/git.html).

**Suggestion:** Judgement: add a checkpoint per user prompt spanning conversation position, integration tip and plan version. Rewind cancels or orphans dependent tasks explicitly and writes a superseding plan entry. Market it as covering sidekick edits.

### No doctor command, config explanation or per-task diagnostics

**Kind:** table-stakes. **Effort:** medium.

**Verdict:** Partly covered. Unsupported config is already reported (88, 448), and the sandbox-state message is in the sandbox gap. /doctor is implied by line 284 but unscheduled. A single command is worth having by v1, when support load appears.

**Why it matters:** Judgement: 'why did my rule, hook, plugin or sandbox path not apply?' will be a main support load for a tool reading another tool's config through stacked layers (276, 288). Sandbox-denied failures can look like test failures.

**Who has it:** Re-verified: codex doctor exists (refs/codex/src/codex-rs/cli/src/main.rs:187-188). Claude Code exposes /status rows for proxy and certificates (https://code.claude.com/docs/en/network-config.md). Reader-reported, not re-checked: Claude Code /doctor, /debug and --safe-mode (https://code.claude.com/docs/en/commands.md lines 31, 87; https://code.claude.com/docs/en/debug-your-config.md); Codex /debug-config (slash_command.rs:126), /warnings and /feedback (https://learn.chatgpt.com/docs/cli/slash-commands).

**Suggestion:** Judgement: add fusor doctor with JSON output, covering sandbox, proxy, provider reach, trust, parse report and index health. Add config explain naming the file that set a value, fusor task show for one task, and a redacted bug-report bundle.

### Cloud platforms and corporate networks: no Bedrock, Vertex or Azure, no HTTP proxy, custom CA or mTLS

**Kind:** table-stakes. **Effort:** medium.

**Verdict:** Partly covered: user-level endpoints are allowed (252), and local models and OpenRouter imply configurable routes. Native cloud auth can wait for v1. Proxy and CA support should arrive early if it is cheap. Team policy keys are LATER, since server-managed settings are already reported as unsupported (292).

**Why it matters:** Doc grep: Bedrock, Vertex, Azure and proxy all 0; line 157 names Anthropic, OpenAI, OpenRouter and local. Judgement: a company that allows models only through a cloud account or gateway cannot adopt Fusor, and the data-destination allowlist is a strong reason for such a company to want it. A custom route also has no price data, which breaks /stats.

**Who has it:** Re-verified: Claude Code proxy, custom CA, mTLS, and Bedrock and gateway routing (https://code.claude.com/docs/en/network-config.md). Codex Amazon Bedrock provider and certs (refs/codex/src/codex-rs/network-proxy/src/certs.rs exists; model-provider-info line reader-reported). Reader-reported, not re-checked: OpenCode 75+ providers (docs/providers.mdx:9,195; https://opencode.ai/docs/providers/); Cursor CLI /bedrock (slash-commands.md line 40); Amp gateways (https://ampcode.com/docs/markdown/customize/model-routing lines 9, 44); Copilot CLI Azure OpenAI (https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-llm-models); Codex requirements.toml (https://learn.chatgpt.com/docs/windows/windows-sandbox).

**Suggestion:** Judgement: honour proxy variables and the OS trust store from M1 if the HTTP stack makes it cheap. By v1, add mTLS, native Bedrock, Vertex and Azure auth, and per-route price and cache metadata. Delegation policy keys and audit export come later.

### No deferred MCP tool loading

**Kind:** competitive. **Effort:** medium.

**Verdict:** Partly covered: sidekicks get MCP tools only if granted (255), so the problem is mainly the lead's prefix. The cost argument is also weaker than the readers stated, since cached input is about 24% of dollars in the doc's own row (22). It is still needed by v1 for real setups. Code mode is dropped as speculative.

**Why it matters:** A real ~/.claude with many MCP servers puts every tool schema in the lead's prefix, and a server connecting late would change it, working against the doc's cache-stability rule (405). ToolSearch is in the doc's inherited tool names (docs/specs/2026-11-06-config-format-inventory.md:816), but the design is silent.

**Who has it:** Re-verified: Claude Code tool search 'on by default' (https://code.claude.com/docs/en/mcp.md; the page's dedicated section was not reached in the fetch). Codex tool_search always enabled and MCP tools always deferred where available (refs/codex/src/codex-rs/features/src/lib.rs:299-302). Reader-reported, not re-checked: OpenCode codemode (refs/opencode/src/packages/codemode/README.md:3-12); Copilot CLI deferred tool definitions (changelog line 1375).

**Suggestion:** Judgement: add tool search on a harness-side index so it works on any provider, and have the session logs show schema tokens in the prefix.

### No user-facing code review command or repo-declared review rules

**Kind:** competitive. **Effort:** medium.

**Verdict:** Strong fit and low risk. It reuses the Query citation check (206) and is a natural first use. /review is arguably implied by line 284, but no design runs it through sidekicks. Delegation must work first, so it is not first release.

**Why it matters:** Fusor's review covers only sidekick diffs. A user cannot ask 'review this branch or PR', which is a low-risk way for a team to try a new tool (judgement). Fork-PR text reaching a headless agent is also an unexamined injection path.

**Who has it:** Re-verified: Codex /review (refs/codex/src/codex-rs/tui/src/slash_command.rs:101). The local inventory lists /review as an alias of /code-review (docs/specs/2026-11-06-config-format-inventory.md:387). Reader-reported, not re-checked: Claude Code /code-review and REVIEW.md (https://code.claude.com/docs/en/commands.md line 71; https://code.claude.com/docs/en/code-review-customize.md line 7; https://code.claude.com/docs/en/code-review-local.md); codex review (cli/src/main.rs:157); Copilot CLI /review and /security-review (changelog line 1085); Amp oracle (https://ampcode.com/docs/markdown/models-and-subagents lines 78-79).

**Suggestion:** Judgement: add /review and fusor review for a working tree, branch or PR, run as sidekick Query tasks with citations checked and judged by the lead, with a typed findings schema. Read REVIEW.md.

### The flow stops at landing: no commit identity or signing, repo hooks, PR step, CI-failure loop or packaged CI runner

**Kind:** competitive. **Effort:** large.

**Verdict:** Partly refuted for the first release. Landing is a patch in the working tree (248, 310), so the user commits with their own identity, signing and hooks. These problems arise only once Fusor creates commits or PRs. Needed by v1 for team adoption.

**Why it matters:** Doc grep: 'pull request', 'LFS' and 'signing' are all 0. The route from 'landed' to 'PR open' to 'CI red' to 'review comment addressed' has no owner. Headless mode and the trust flag exist, but each team would have to write its own workflow (judgement).

**Who has it:** Re-verified: Claude Code --worktree '#1234' starts from a PR or MR (https://code.claude.com/docs/en/worktrees.md). Reader-reported, not re-checked: Claude Code GitHub Action, GitLab CI and --from-pr (https://code.claude.com/docs/en/github-actions.md line 9; https://code.claude.com/docs/en/gitlab-ci-cd.md; cli-reference.md line 96); OpenCode github install and action (docs/github.mdx:23,68; gitlab.mdx); Gemini CLI run-gemini-cli (llms.txt line 10035); Copilot CLI /pr and Actions (changelog lines 567, 702); Cursor Origin CLI (https://cursor.com/docs/origin/cli/reference/stacks.md); codex exec and codex-action (https://developers.openai.com/codex/noninteractive; https://developers.openai.com/codex/github-action).

**Suggestion:** Judgement: add a land-as-commits or land-as-PR option done in the user's own git context, using their gh auth, with the review packet and spend in the PR body. Add start-from-PR and a reference GitHub Action with documented write-access checks. Denying git push to sidekicks stays.

### Concurrent sessions on one machine or repo are undefined

**Kind:** competitive. **Effort:** medium.

**Verdict:** Partly covered: the index is optional and falls back to grep (118, 155), and landing collisions belong to the working-tree gap. Rules for branch names and machine-wide limits are needed by v1, when parallel sidekicks arrive. fusor ps or an agents view is LATER.

**Why it matters:** Verified in the doc: one index writer (118, 155), with session ceilings per session (357) and an unspecified scope for the heavy-command limit (360). Judgement: two terminals in one repo is ordinary, and it leaves integration branch naming, command limits and approvals across sessions unanswered.

**Who has it:** Re-verified: Claude Code per-user supervisor hosting background sessions (https://code.claude.com/docs/en/network-config.md) and --worktree (https://code.claude.com/docs/en/worktrees.md). Reader-reported, not re-checked: claude agents view (https://code.claude.com/docs/en/agent-view.md lines 9, 37); Codex /agents, /worktree and codex queue (slash_command.rs:108,144; main.rs:207-208); Cursor CLI --worktree (https://cursor.com/docs/cli/reference/parameters.md line 28).

**Suggestion:** Judgement: state a per-repo lock with the second session read-only on the index, session-unique branch names, a machine-wide command limit and a landing lock.

### No image or document input

**Kind:** table-stakes. **Effort:** small.

**Verdict:** Not refuted, and five or more peers have it, but no core delegation path depends on it. Lead-only paste is small. Needed by v1 at the latest; it could ship in M1 if cheap.

**Why it matters:** Doc grep: image, screenshot and vision all 0. Users cannot paste a screenshot of a UI bug. Nothing says how a TaskBrief carries an attachment, or what happens when a cheap sidekick lacks vision.

**Who has it:** Reader-reported, not re-checked: Claude Code clipboard paste (https://code.claude.com/docs/en/interactive-mode.md line 28); Codex --image (refs/codex/src/codex-rs/exec/src/cli.rs:190-198; https://developers.openai.com/codex/cli/reference); OpenCode drag and drop (docs/index.mdx:266-273); Copilot CLI --attachment (changelog lines 127, 195); Gemini CLI clipboard images (llms.txt line 3290); Amp attachments, index description only (https://ampcode.com/docs/markdown/orbs/files-and-attachments).

**Suggestion:** Judgement: add image paste and path input to the lead, per-model vision data in the provider table, and routing that keeps vision steps on the lead. Attachment pointers in TaskBrief come only if needed.

### One tool surface for all models, though models are trained on specific edit formats

**Kind:** competitive. **Effort:** medium.

**Verdict:** Evidence is solid, and it becomes necessary once a pairing crosses vendors. For M1 it matters only if the default sidekick is a GPT model. Line 254's same-vendor default needs no wire split, but the published Luna pairing (20) does. Decide when choosing the default pairing.

**Why it matters:** Verified in the doc: Fusor keeps Claude Code tool names and input fields (278), and profiles version prompts and thresholds, not tools (154, 256). Judgement: edit failures on the cheap tier become retries and takeovers, which is the named cost risk (435). Notebook edits and merges also have no stated handling.

**Who has it:** Re-verified: OpenAI: 'We strongly recommend using our exact apply_patch implementation' because 'the model has been trained to excel at this diff format' (https://developers.openai.com/cookbook/examples/gpt-5/codex_prompting_guide). Reader-reported, not re-checked: Aider picks an edit format per model family (https://aider.chat/docs/more/edit-formats.html). Unconfirmed: whether OpenCode swaps tools per model.

**Suggestion:** Judgement: separate the wire tool a model sees from the canonical tool that rules and hooks see, so a profile can pick apply_patch or string replace while permissions still match Edit. Log per-model edit failure rate from M1, as part of normal session logging.

### Lifecycle of the lead's background and long-running commands: dev servers and log watching

**Kind:** competitive. **Effort:** medium.

**Verdict:** Partly covered. 'Same names and input fields' (278) implies Bash run_in_background and a Monitor tool (docs/specs/2026-11-06-config-format-inventory.md:816,819). What is missing is ownership and cleanup outside the sandbox path. PTY support is LATER.

**Why it matters:** Verified in the doc: commands have timeout_s and the process tree dies at task end (246, 359), which suits sidekicks. Nothing covers a lead's server across turns. Judgement: routing keeps 'debugging without a repro' on the lead (212), and that work needs these tools.

**Who has it:** Re-verified: Claude Code Monitor feeds each output line back to Claude (https://code.claude.com/docs/en/tools-reference.md). Reader-reported, not re-checked: Codex /ps and /stop (https://learn.chatgpt.com/docs/cli/slash-commands).

**Suggestion:** Judgement: add session-owned background shells that are listed, killable by the user, spilled to the session store and reconciled on resume.

## Later

### No language-server feedback or format-on-edit

**Kind:** competitive. **Effort:** large.

**Verdict:** Refuted as table-stakes. OpenCode's own docs say LSP is 'not always a net positive' and suggest running CLI diagnostics instead, which sidekicks and gates already do. Claude Code keeps the tool inactive until a plugin is installed. Imported LSP plugins are covered by 'unsupported is reported' (88).

**Why it matters:** Doc grep: LSP 0, though the inventory catalogues .lsp.json (docs/specs/2026-11-06-config-format-inventory.md:535). Type errors reach a sidekick only when it runs a check, so an unmeasured number of attempts may be wasted. Unformatted output adds review noise.

**Who has it:** Re-verified: Claude Code LSP tool reports type errors after each edit, inactive until a code intelligence plugin is installed (https://code.claude.com/docs/en/tools-reference.md). OpenCode diagnostics as agent feedback, with the caveat that servers drift, use memory and slow workflows (https://docs.opencode.ai/docs/lsp/). Reader-reported, not re-checked: Copilot CLI (https://docs.github.com/en/copilot/how-tos/copilot-cli/set-up-copilot-cli/add-lsp-servers); OpenCode formatters off by default (formatters.mdx:6).

**Suggestion:** Judgement: have the sample test log failed attempts caused by type errors, and decide from that. Consider it together with the optional index, since LSP may replace part of it.

### Repo shapes and monorepo throughput: sparse checkouts, multi-root, multi-repo, non-git VCS, affected-target gates

**Kind:** design-hole. **Effort:** large.

**Verdict:** Partly covered as a risk (436, with timeouts and wall-clock budgets). Large monorepos are not the first-year audience (judgement), and per-task cost is unmeasured. --add-dir is implied by line 284. LFS and submodules moved to provisioning. Add one sentence now: non-git directories are lead-only, reported clearly.

**Why it matters:** Verified in the doc: serial merges with full gates (153, 309), one base_sha per task (182), and no match for sparse, submodule, monorepo or non-git behaviour. Judgement: with a 30-minute build, five steps mean hours of queue.

**Who has it:** Re-verified: Claude Code WorktreeCreate hooks for non-git VCS, partial clone errors (https://code.claude.com/docs/en/worktrees.md). Reader-reported, not re-checked: worktree.sparsePaths (https://code.claude.com/docs/en/large-codebases.md lines 27, 212); --add-dir in Claude Code (cli-reference.md line 62), Codex (refs/codex/src/codex-rs/utils/cli/src/shared_options.rs:75) and Copilot CLI (cli-command-reference); Gemini CLI --include-directories (llms.txt line 4689); nested AGENTS.md (https://agents.md/).

**Suggestion:** Judgement: revisit with real repo reports. Then add sparse task dirs from brief.files plus gate needs, repo-declared affected-target gates, and merge-queue batching. Decide multi-repo explicitly as out of scope.

### No automatic memory design

**Kind:** competitive. **Effort:** medium.

**Verdict:** Three peers have it, but CLAUDE.md and rules already carry repo facts, and the savings are unmeasured. Memory also adds an injection persistence route. Needs a design only after real session logs show repeated relearning.

**Why it matters:** The doc only says memory writes live in ~/.fusor (286). Judgement: without learned notes, sessions relearn repo facts and repeat failed approaches, and a poisoned note would outlive plan.retract.

**Who has it:** Reader-reported, not re-checked: Claude Code auto memory (https://code.claude.com/docs/en/memory.md line 12); Codex memory pipeline and /memories (refs/codex/src/codex-rs/memories/README.md:1-15; slash_command.rs:27); Gemini CLI Auto Memory (llms.txt line 4149).

**Suggestion:** Judgement: only the lead writes memory, from runtime-verified facts such as gate commands and repeat failure causes, with user review. No sidekick text becomes memory without lead promotion.

### Session fork, side questions, and export around live sidekicks

**Kind:** competitive. **Effort:** medium.

**Verdict:** Largely covered as a promise by line 284 (/fork, /branch, /btw, /export), and convenience rather than need. Only their semantics with live sidekicks are undefined, which can follow once the single-session flow works.

**Why it matters:** Forking a session with live sidekicks and an integration branch is undefined. Users cannot ask a quick aside without spending lead context, or hand a colleague a transcript.

**Who has it:** Reader-reported, not re-checked: Claude Code /branch, --fork-session and /btw (https://code.claude.com/docs/en/sessions.md line 192; interactive-mode.md line 677); Codex /side and /btw (slash_command.rs:146); Cursor CLI /fork (slash-commands.md line 17); Copilot CLI /fork, /btw and /share (changelog lines 1622, 65, 308); OpenCode export and import (cli.mdx:480,498); Gemini CLI /chat share (llms.txt line 3755); Amp shared threads (https://ampcode.com/docs/markdown/threads line 164). Re-verified: Codex /fork (refs/codex/src/codex-rs/tui/src/slash_command.rs:37,107).

**Suggestion:** Judgement: a fork copies the plan and integration tip and leaves running sidekicks with the parent. /btw is a one-shot call outside the log. Export goes to a local file through the secret scanner, with no hosted link.

### No editor or remote client path: ACP adapter, attachable local server

**Kind:** competitive. **Effort:** medium.

**Verdict:** IDE plugins are an explicit v1 non-goal (108), and Remote Control is reported as unsupported (292). An ACP adapter is a plausible cheap add over the JSON-RPC protocol, which itself arrives only at M2.

**Why it matters:** Users have no route into Zed, JetBrains or similar editors, and cannot answer a running session's approval prompt from another machine. None of this needs a hosted service.

**Who has it:** Reader-reported, not re-checked: ACP in OpenCode (docs/acp.mdx), Gemini CLI (llms.txt lines 4021-4032), Cursor CLI (https://cursor.com/docs/cli/acp.md line 5) and Copilot CLI (https://docs.github.com/en/copilot/reference/copilot-cli-reference/acp-server); self-hosted server in OpenCode (docs/server.mdx; web.mdx:15,86; cli.mdx:99-113) and Codex app-server (cli/src/main.rs:172-175); vendor-relayed remote in Claude Code (https://code.claude.com/docs/en/remote-control.md), Copilot CLI (https://docs.github.com/en/copilot/how-tos/copilot-cli/use-copilot-cli/steer-remotely) and Amp (https://ampcode.com/docs/markdown/cli/remote-control).

**Suggestion:** Judgement: add an ACP adapter after M2's protocol lands, then an authenticated loopback server. Approval prompts stay harness-rendered with the exact command.

### No browser verification for UI work

**Kind:** differentiator. **Effort:** large.

**Verdict:** Large effort, and no first-year need: UI steps stay on the lead (205), and browser MCP is available through plugins. Worth keeping as a future differentiator, because Claude Code's Chrome integration does not serve API-key users.

**Why it matters:** Doc grep: browser 0. An Edit task needs an acceptance command, and frontend work often lacks one that proves the UI is right. A fix can pass unit tests with the page still broken (judgement).

**Who has it:** Re-verified: Claude Code Chrome reads console and DOM, is kept off with an API key, and is unavailable on Bedrock, Agent Platform, Foundry and WSL (https://code.claude.com/docs/en/chrome.md). Reader-reported, not re-checked: Gemini CLI browser agent, off by default (llms.txt lines 10615-10626); Copilot CLI browser-use plugin (changelog line 1400); Codex Browser docs, index description only (https://learn.chatgpt.com/docs/browser.md). OpenCode not counted: its plugin-browser package directory is empty in this snapshot. No product found using it as a merge gate (not exhaustively searched).

**Suggestion:** Judgement: a sandboxed headless browser with a throwaway profile on loopback only, as a gate type attaching screenshots and console logs to the review packet.

### No accessibility mode: screen reader, reduced motion, colourblind themes

**Kind:** competitive. **Effort:** medium.

**Verdict:** Real but not first-year critical (judgement). The inline scrollback renderer (133) also leaves plain output paths more feasible. The one early step is cheap: keep the sidekick panel fed by an event stream that could render as lines.

**Why it matters:** Doc grep: accessibility and screen reader 0. An always-visible redrawing panel (136) is the hard case for screen readers, and retrofitting is harder later (judgement).

**Who has it:** Re-verified: Claude Code screen reader mode renders plain scrolling text (https://code.claude.com/docs/en/terminal-config.md). Reader-reported, not re-checked: https://code.claude.com/docs/en/accessibility.md; Gemini CLI --screen-reader (https://geminicli.com/docs/cli/cli-reference/).

**Suggestion:** Judgement: add a plain linear mode replacing the panel with labelled event lines and numbered approval menus, plus reduced motion and colourblind themes.

## Dropped

### TUI customisation: keybindings, vim mode, themes, status line

**Kind:** table-stakes. **Effort:** small.

**Verdict:** Feature-list padding for a first year, and already nominally promised by 'same slash commands' (284). The two parts that matter, the send-now key and notifications, moved to the terminal input gap. Add them when users ask.

**Why it matters:** The doc asks for polish matching Claude Code and Codex (113), but the absence of these options does not stop anyone from getting work done (judgement).

**Who has it:** Re-verified: Claude Code themes, vim mode and status line (https://code.claude.com/docs/en/terminal-config.md). Reader-reported, not re-checked: Claude Code keybindings (https://code.claude.com/docs/en/keybindings.md line 9); Codex /keymap, /vim, /statusline, /title and /theme (slash_command.rs:20-21,64-66); Cursor CLI /vim (slash-commands.md line 20); Gemini CLI (llms.txt lines 7818, 9683); OpenCode (docs/themes.mdx, keybinds.mdx); Amp (https://ampcode.com/docs/markdown/cli/keybindings).

**Suggestion:** None now. One general fix to the doc instead: line 284 promises every local slash command and flag, but the rollout table schedules none of them, so list which ones ship at each milestone.
