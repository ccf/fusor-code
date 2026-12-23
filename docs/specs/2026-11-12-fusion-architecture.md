# Fusor: Fusion Architecture

Nov 6, 2026 · @Charles Figueiredo

## ADR-001: Lead-owned fusion orchestration

**Decision:** Fusor runs every session under one frontier lead model that owns the conversation, the plan and every merge decision. The lead hands bounded, verifiable sub-tasks to cheap sidekick models through a `delegate` tool. A per-request router that picks one model is not the core design.

**Status:** Accepted, Nov 7, 2026

### Context

Fusor is an open-source coding CLI modeled on Claude Code. The goal is quality close to a frontier-only session (Opus 5.5, Fable 5.1) at a fraction of the cost, by pairing the frontier model with low-cost sidekicks (Haiku 5.5, GPT-6 Luna).

Two commercial designs set the bar:

- [Devin Fusion](https://docs.devin.ai/cli/fusion.md) pairs a lead with a sidekick. The lead plans, reasons and reviews; the sidekick does the mechanical implementation. The user talks to one agent.
- [GitHub Copilot Fusion](https://docs.github.com/en/copilot/concepts/models/copilot-fusion) picks an execution pattern per prompt: one model, a cheap-first cascade, or a critique pass where the drafter revises once. On the [Artificial Analysis Coding Agent Index v2.0](https://artificialanalysis.ai/agents/coding-agents/comparisons/github-copilot-vs-claude-code), GitHub reports Fusion Max at 60 for $5.59 per task, against Claude Code with Opus 5.5 Max at 62 for $11.42. That is a router result, and its 2-point gap hides suite swings of -5, +8 and -9. GitHub does not publish its pool; [Artificial Analysis](https://artificialanalysis.ai/articles/github-copilot-fusion-orchestrates-anthropic-and-openai-models-to-balance-performance-and-cost) names part of it, with nothing below $2/MTok input.

The nearest published lead-sidekick result is [Opus 5.5 Max + GPT-6 Luna High](https://artificialanalysis.ai/agents/coding-agents/comparisons/codex-vs-devin-fusion-cli): 62 for $8.00, a score tie at 30% lower cost than Claude Code with Opus 5.5 Max. Across Cognition's [vendor-reported pairings](https://cognition.com/blog/fusion-in-devin-cli), savings run from 23% to 46%, and some cost quality.

Re-sent input is most of the tokens in a coding agent, but not most of the dollars. On that Claude Code row, about 13.8M cached tokens at $0.20/MTok come to $2.76, or 24% of $11.42 (our inference from the published row). A turn-level model calibrated to that one row puts output and thinking at about 62% of spend. So cost falls mainly when frontier turns, with their thinking and output, move off the frontier model. Real session logs will show the actual split.

### Options considered

| Option | How it works | Quality risk | Cost lever | Verdict |
| --- | --- | --- | --- | --- |
| A. Lead-owned delegation | Lead plans and reviews; sidekicks run the explore-edit-test loop under typed contracts | Unmeasured; rests on gates and lead review | Moves frontier turns, with their thinking and output, to cheap models | **Chosen** |
| B. Per-request router | A classifier sends each prompt to one model | High on hard tasks a cheap model misjudges | Only easy prompts get cheaper | Rejected as core |
| C. Cheap-first cascade only | Sidekick drafts everything; escalate on failed gate | Medium: weak plans pass weak gates | Strong on easy work, poor on design | Folded into A as escalation |
| D. Frontier only | One model does everything | Lowest | Effort level | Baseline for the sample test |
| E. Single mid-tier model | Sonnet 5.5 or similar does everything | Unmeasured | List price half of Opus 5.5; modelled at 62% of Opus cost, 48% with less thinking | Not chosen; the simple fallback |
| F. Tuned frontier | Frontier model with an effort sweep, input cap, caching and context editing; no sidekick | Unmeasured | Modelled at 71% of Opus cost with less thinking | Not chosen; the simple fallback |
| G. Router, cascade and critique | Copilot-style patterns with a mid-tier drafter | Unmeasured; suite swings of -9 to +8 in Copilot's result | 51% lower on Copilot's result | Not chosen |

E and F need no second architecture, and their modelled figures are cost only. They are worth revisiting if delegation disappoints.

### Consequences

- The lead takes fewer turns and its context stays small. Session logs will show lead turns and context size.
- Every sidekick task needs acceptance commands, so repos without tests save less. Fusor must say so in `/stats`.
- A hand-off costs about six lead turns in our model (about $0.46 at 80K lead context), so short steps stay with the lead.
- Prompts must be tuned per lead-sidekick pairing. Pairings become versioned config, open to community contributions.
- Claims must be reproducible. The harness and sample task set ship in the repo, and published results state their sample size.
- A cheap model now runs commands unattended, so option A depends on ADR-002.

## ADR-002: Harness-enforced permissions, with an optional sandbox

**Decision:** The harness decides what a sidekick may do, through a deterministic policy. An OS sandbox is optional and off by default, across the lead, sidekicks, gates and unattended runs, to maximize compatibility and ease of use. No working model can widen the policy or the sandbox through a tool, and that includes the lead. With the sandbox off, a child process tampering with policy files is detected, not prevented. Only a user can, or the separate reviewer in `auto`, which is on by default, can be turned off, and cannot override deny rules.

**Status:** Accepted, Nov 7, 2026

### Context

A sidekick runs commands, and the user cannot answer it. Its code also runs on the host before any gate or review. A git worktree does not contain that, because linked worktrees share the main repo's git directory.

We reproduced this on git 2.54 in a throwaway repo. From a linked worktree:

- A `post-merge` hook written to the shared directory ran when main merged the branch.
- `core.fsmonitor` set in the worktree ran on a plain `git status` in main.
- `git stash clear` emptied main's stash.

The merge diff showed only a one-line file change, so lead review would miss all three. Peer coding agents have shipped this class of bug: [CVE-2025-59536](https://nvd.nist.gov/vuln/detail/CVE-2025-59536), [CVE-2026-21852](https://nvd.nist.gov/vuln/detail/CVE-2026-21852) and [CVE-2025-61260](https://nvd.nist.gov/vuln/detail/CVE-2025-61260).

With the sandbox off, sidekick-written code and gates run with the user's rights before any review. That matches [Claude Code's default](https://code.claude.com/docs/en/sandboxing.md), where the sandbox is also off until turned on. Fusor limits the damage with per-task clones, withheld keys and its permission policy, but those do not contain a determined or injected process. Fusor recommends the sandbox for untrusted repos and long runs.

### Consequences

- The optional sandbox still ships in M1, and `/sandbox` or a setting turns it on. `fusor setup` offers it, and the status line always shows whether it is on.
- Delegation and unattended runs work with or without a sandbox. If the user has turned it on and it cannot start, Fusor stops and says how to fix it, rather than quietly running unsandboxed.
- An action the policy or sandbox refuses comes back to the lead as `Blocked`. Approval prompts add friction, so session logs track the approval rate.
- The Security model section holds the rules.

## ADR-003: Native support for Claude Code-format configs and plugins

**Decision:** Fusor reads `~/.claude`, project `.claude/` directories and CLAUDE.md natively. It uses the same marketplace, plugin, skill, command and subagent structure, with the same command semantics, so an existing setup works without conversion.

**Status:** Accepted, Nov 7, 2026

### Context

Developers have invested in these configs, and switching tools should not mean rebuilding them. The file formats are [publicly documented](https://code.claude.com/docs/llms.txt) in enough detail to parse. A survey of one real setup, with 8 marketplaces and 60 installed plugin IDs, found every frontmatter block parseable, with only a few undocumented keys and bookkeeping files.

Publicly, this is a feature: Fusor supports parsing and importing configs, plugin marketplaces and so on already in Claude Code format. We do not claim compatibility with Claude Code.

### Consequences

- Fusor is built from public docs and behaviour observable as a user, never from leaked source or the shipped bundle. Where the docs are silent, Fusor makes its own choice and records it.
- Fusor uses API keys only. Anthropic's [legal page](https://code.claude.com/docs/en/legal-and-compliance.md) bars third parties from offering Claude subscription login or handling those credentials, so Fusor never reads them.
- The trust rule in ADR-002 is stricter than documented Claude Code behaviour, so a headless script relying on an untrusted repo's hooks needs an explicit trust flag.
- This is a large addition: 248 settings keys, 33 hook events and 46 built-in tools are documented. The rollout phases it in, and anything unsupported is reported rather than silently ignored.
- The formats keep changing, so parsers tolerate unknown fields, and the field reference is refreshed from the docs.

## Design doc: overview

Fusor is a terminal coding agent in which the user talks to one frontier lead model, and a pool of cheap sidekick models does most of the token-heavy work behind it. The goal is quality close to a lead-only session at clearly lower cost. Published pairings saved 23% to 46%, so we expect savings, and a small sample test is the first real check.

### Goals

- Frontier-quality outcomes on real repos.
- Lower cost per attempted task, mainly by moving frontier turns and their thinking and output to cheaper models.
- Model-agnostic: any provider for either role, including local models, within the user's provider allowlist.
- One agent from the user's side. Delegation is visible in `/stats` and the transcript, but needs no manual model switching.
- Reproducible claims: the eval harness, sample task set and pairing configs are in the repo.
- Existing setups keep working: configs, plugin marketplaces, skills, commands and subagents in Claude Code format load without conversion.
- Long unattended work: runs of hours or days through plans, specs and roadmaps, surviving crashes and provider limits.

### Non-goals

- Training or fine-tuning models.
- A hosted service, billing layer or Claude subscription login. Users bring their own API keys.
- IDE plugins in v1. The CLI and a headless SDK come first.
- Beating the lead model's quality. The aim is to match it more cheaply.
- Native Windows in the first release. macOS and Linux come first, with WSL2 as the support matrix allows.

### Stack and TUI

Fusor is written in Rust, with a TypeScript SDK for headless use and extensions. In the terminal it must match Claude Code and Codex in polish.

| Layer | Choice | Why |
| --- | --- | --- |
| Core runtime | Rust, tokio | Many concurrent sidekicks and subprocesses. Ships as a per-platform package, not one static binary: static linking is unsupported on macOS. Measured in the M0 index spike: DuckDB plus 8 grammars adds about 50 MB stripped, 40 to 47 MB of it DuckDB. Static musl builds need mimalloc, because musl's allocator lock stalls multithreaded work |
| TUI | ratatui + crossterm | Widely used and pre-1.0. Codex CLI ships on both, with a patched crossterm fork |
| Code index | grep search in M1; duckdb-rs + tree-sitter deferred (M0 index spike, docs/specs/2026-11-09-index-spike.md) | In-process with one writing process and no server. Optional if it does not help in practice: Codex ships without an index |
| Contracts | serde + schemars + ts-rs | One definition yields JSON Schema for tool calls and TypeScript types for the SDK |
| Sandbox | Optional, off by default: Seatbelt on macOS, bubblewrap + seccomp on Linux | The approach Codex ships on these platforms, and the one Claude Code documents; see Security model |
| SDK and extensions | TypeScript over a versioned JSON-RPC protocol on stdio | Bigger contributor pool for plugins, hooks and MCP. Schemas are committed and fixture-tested |
| Distribution | `fusor-code` on npm (per-platform binaries, no postinstall) and crates.io, plus Homebrew; command `fusor` | The npm path Codex users know; Claude Code now recommends a native installer. Docs always show the full install string, because `fusor` on each registry belongs to someone else |

TUI must-haves:

- Streaming markdown and syntax-highlighted diffs, with inline approve and reject.
- Slash commands, `@` file completion, permission prompts and a full transcript view.
- A live sidekick panel: each worker's task, status, tokens and cost.
- `/stats` with actual cost, wasted spend and a modelled lead-only range.

TUI design, as proposed:

- **Rendering:** one renderer first: inline scrollback with a live bottom region, so terminal search and selection keep working. Resizing replays a bounded tail. Attaching to a daemon run shows a recap plus that tail, with older output in a pager. Frames use synchronized output and a frame cap.
- **Streaming:** only complete lines are committed. Tables are held back until stable, and a two-speed drain catches up after bursts.
- **Input:** Enter queues a message for the next tool boundary, Ctrl+Enter or Ctrl+X Ctrl+S sends now, and Esc interrupts. A separate key detaches from a daemon run.
- **Sidekicks:** an always-visible panel with one row per sidekick, since they outlive turns.
- **Tests:** a vt100 backend and a fake-model rig from the start, with half-typed tables as a named case.

## Architecture

Ten components. The lead loop and the `delegate` contract are the core; the rest keep sidekick work contained, checked and cheap to review.

&#91;embedded content: Fusor architecture · 10 components\]

The developer talks only to the lead, apart from harness approval prompts that show an exact command. Sidekick code returns through the gates and merge queue, and sidekick text reaches the lead marked as untrusted data.

| Component | Responsibility | Key design choice |
| --- | --- | --- |
| Lead loop | Owns the conversation, plan, todo list and final say on every change | Sees review packets and verdicts. Tool output over a size cap goes to the session store, with a pointer left behind |
| Router | Proposes per step: lead or delegate, and which sidekick | Advisory. Path and size rules first, then the lead's judgement, with overrides logged |
| `delegate` tool and supervisor | The lead's path to sidekicks; the `Agent` tool for user-defined subagents uses the same supervisor. The supervisor runs the task state machine, budgets and retries outside any model | Non-blocking `delegate.start`, `delegate.status` and `delegate.cancel`; results arrive as events. Depth 1, with a concurrency cap |
| Sidekick pool | Runs the explore-edit-test loop in its own context | One task directory per worker; fresh context per task |
| Sandbox and policy | Decides what a worker may do, and contains it when the sandbox is on | Deterministic policy evaluated by the harness; the sandbox is off by default; see Security model |
| Verification gates and merge queue | Decide whether a result can merge, then land it | The runtime runs the checks and the lead reviews second. Merges are serial, with gates re-run on the merged tree |
| Pairing profiles | Prompts and thresholds per lead-sidekick pair and effort level | Versioned YAML with a restricted schema. Thresholds change only through a new version |
| Shared code index | Symbol, file and reference lookup for both tiers | Rows keyed by blob hash and resolved per worktree. One writer in the parent process; falls back to grep |
| Session store | Holds full tool output, task states and plan versions | Per-session append-only log and blob store, with a dereference tool, `0600` files and a retention limit that never deletes what a live run references |
| Provider layer | One interface over Anthropic, OpenAI, OpenRouter and local models | Holds the keys and enforces the allowlist. Per-provider caching policy, including TTL; per-model cost accounting; classified errors and retries |

### Task contract

The brief and the result are the most important interfaces in the system. The lead writes the brief, the sidekick writes only a report, and the runtime writes everything the gates and review depend on.

```rust
// All types derive Serialize, Deserialize, JsonSchema and TS.
pub struct TaskBrief {                      // written by the lead
    pub kind: TaskKind,                     // Edit | Query
    pub goal: String,                       // one sentence, outcome not steps
    pub files: Vec<PathBuf>,                // starting points, not a fence
    pub constraints: Vec<String>,           // e.g. "no public API changes"
    pub acceptance: Vec<AcceptanceCommand>, // Edit: at least one; Query: none
    pub may_edit_tests: bool,               // otherwise protected paths are flagged
    pub capabilities: Capabilities,         // narrows the session grant, never widens
    pub budget: Budget,                     // clamped by the runtime
    #[serde(default)]
    pub hints: Vec<String>,                 // added by the lead on retry
}

pub struct AcceptanceCommand { pub command: String, pub timeout_s: u32 }
pub struct Budget { pub usd_cents: u32, pub wall_clock_s: u32 } // per step, all attempts

pub struct TaskEnvelope {                   // written by the runtime, wraps the brief
    pub task_id: TaskId,
    pub base_sha: GitSha,
    pub plan_ref: PlanRef,                  // injected, so the lead never retypes the plan
}

pub struct SidekickReport {                 // written by the model, always untrusted
    pub claimed_status: ClaimedStatus,      // Done | Blocked
    pub findings: Vec<Finding>,             // Query: path, line range, quoted text
    pub open_questions: Vec<String>,
    pub notes: String,                      // under 200 words, for the lead
}

pub struct TaskResult {                     // written by the runtime
    pub task_id: TaskId,
    pub base_sha: GitSha,
    pub head_sha: Option<GitSha>,           // Edit only
    pub plan_ref: PlanRef,
    pub status: Status,                     // Done | Blocked | OverBudget | Failed | Cancelled
    pub review: ReviewPacket,               // diffstat, flagged hunks, pointers
    pub checks: BTreeMap<String, CheckOutcome>, // Pass | Fail | Timeout | Infra | Flaky
    pub flags: Vec<Flag>,                   // protected path, removed test, outside brief
    pub report: SidekickReport,
}
```

- **Edit tasks** need at least one acceptance command. A step with no available gate stays with the lead.
- Query tasks run in a harness-made checkout at `base_sha`, and have no gates or merge. The runtime checks that each citation exists and matches at `base_sha`, and drops those that do not.
- **Confidence is gone.** A confident wrong model would report High. Review depth now follows runtime flags, plus a random sample.
- **The plan is append-only.** Reversals are `supersedes: step_id` entries at the tail, and `plan.retract` revokes a poisoned entry at the price of a cache miss. A result built on a superseded step needs a positive lead decision to merge.

### Routing rules

- **Lead keeps:** exploration that shapes the plan, design choices, ambiguous requirements, debugging without a repro, security-sensitive code, and steps under about six lead turns.
- **Delegate:** lookups with checkable citations (Query tasks), mechanical edits across files, boilerplate and tests to a spec, migrations, running and fixing builds and lint.
- **Effort levels** are Standard and Max, and each profile sets its thresholds per level. Standard delegates aggressively; Max keeps more on the lead and adds a review pass.

Each decision has one owner:

| Decision | Owner | Limit |
| --- | --- | --- |
| Lead or delegate | Lead, on the router's advice | Overrides are logged with a reason, and delegation share appears in `/stats`. Opus 5.5, Fable 5.1 and Sonnet 5.5 reject forced tool choice, so the harness cannot force a delegation |
| Retries and escalation | Supervisor | Follows the State machine table |
| Gate verdict | Runtime | A lead override is a labelled event shown to the user |
| Accept or reject a gate-passing result | Lead | Reviews the runtime's packet, not the sidekick's account |
| Commands outside policy | User through a harness prompt, or the reviewer in `auto` | The lead cannot grant them |
| Landing in the user's working tree | User | Attended, merges land automatically unless they conflict, have a protected-path flag or a gate override. Unattended, the user approves at the end of the run |
| Whether a plan item or run is done | Supervisor, with an independent verifier | The lead only proposes it |

### Sidekick pools and ultraflow

- **Default:** one lead and one sidekick, set by a pairing profile.
- **Pools:** a profile can list several sidekicks from different providers, within the user's allowlist. The profile says which one handles each task type, and that table changes only through a new profile version.
- **Ultraflow (user-chosen):** plain delegation is the default. The user turns on ultraflow with `/ultraflow` or `--ultraflow`. The lead then generates a workflow of agents: a graph of steps with a model chosen per step, parallel branches and gates. Per-step model choice comes from the profile, tuned on observed total session cost per merged step. Ultraflow uses the same supervisor, policy and gate floor: generated gates can add checks, never replace them. The lead never switches modes itself; it may suggest ultraflow when a plan has many independent steps.
- **Sidekick output to the user (read-only):** sidekicks stream progress, findings and details to the sidekick panel, but the user cannot reply to them. All questions, from the user or from a sidekick, go through the lead, so the plan has one owner.
- **Plan visibility:** sidekicks get the full plan as a stable prefix, with their step appended. The bet is better coherence. Caching saves only about a cent per attempt on Luna, so cost is not the reason. Security-sensitive steps are withheld from the prefix.

## Security model

A sidekick is unattended code execution driven by a cheap model. The harness always applies its permission policy, and contains the sidekick when the user turns the sandbox on. The rules below follow ADR-002, and the design follows Codex wherever Codex has an answer.

| Class | Covers | What happens |
| --- | --- | --- |
| Allowed | Reads and edits inside the task directory and toolchains, a built-in set of parsed read-only commands, and commands covered by an allow rule or hash-trusted gate. For sidekicks and gates, a rule matches only if the parser resolves its working directory and paths inside the task directory. Deny and ask rules still come first. With the sandbox on, also any command inside it that is not denied | Runs with no prompt |
| Escalate | Any other command. With the sandbox on, only what must leave it, such as a new network host or a path outside it | In `auto`, the reviewer decides. Otherwise, attended, the harness shows the user the exact command and names the sidekick. Unattended, the task parks, and `-p` denies. A refused action returns to the sidekick, which carries on or reports `Blocked`, using no attempt |
| Denied | `git push`, force operations, credential paths, deploy tools | Never runs from a sidekick, or from the lead in an unattended run, with one exception: at sign-off, the user can let the lead push to a branch they name. Force pushes and the default branch stay denied |

The lead can narrow a sidekick's capabilities, never widen them. Any acceptance command, URL or new dependency that did not come from the user's request or the repo's standard gates needs approval, by the user or, in `auto`, the reviewer. This applies to parsed commands and tool calls. A dependency hidden inside an allowed command is caught later, at lockfile comparison.

| Control | Rule |
| --- | --- |
| Sandbox | Optional and off by default, for the lead, sidekicks, gates and unattended runs; `/sandbox` or a setting turns it on. When on, it covers sidekicks, gates, any command on a sidekick-authored tree, and the attended lead, whose write root is the working tree. Reads are limited to the task directory, toolchains and a read-only dependency cache. Writes go only to the task directory or that write root. If it is on and cannot start, Fusor stops and says how to fix it, and a run moves to Paused. A toggle applies from the next task. A run pins its sandbox state, and turning it off during a run needs acknowledgement. `fusor runs` shows the state |
| Network | Unrestricted by default. With the sandbox on, network is off, a harness-owned proxy enforces a user-set host allowlist, and profiles can only narrow it |
| Git | The integration branch lives in a harness-owned bare repo under \~/.fusor. Task, gate and integration checkouts are clones of it with no remote, and the harness touches the user's repo only at landing. A hook, config change or stash clear inside a task therefore stays there. With the sandbox off, this stops accidents rather than deliberate access by absolute path. For sidekicks, gates and integration checkouts, the harness writes the git state that counts, with hooks off and system, global and repo config ignored. Work returns as a harness-computed patch. Sidekicks get a read-only git tool |
| Environment | Children never get provider keys or secret-named variables. Sidekick and gate children also lose remote-credential variables such as SSH\_AUTH\_SOCK and AWS\_PROFILE by default, with a user-level opt-out for private dependencies. With the sandbox on, the environment is allowlisted. Each task gets its own temp and package-cache directories. Model calls go through the parent. Unlike Codex's default, secret-named variables are always excluded |
| Secrets | Secret paths are denied at the tool layer, and with the sandbox on they are also outside its read set. With it off, a shell command can still read them. Tests use a repo-declared environment with non-production values, never a copied `.env`. A scanner checks every harness-originated outbound payload and persisted artifact; proxied sidekick traffic is limited by host only |
| Protected paths | Tests, snapshots, lint and type config, build scripts, CI, `.fusor/`, `.claude/`, `.gitattributes`, `.gitmodules`, symlinks and mode changes. Gate commands and config come from the base commit, and a change here forces flagged review. Executable config also needs approval before it merges, by the user or, in `auto`, the reviewer. With the sandbox off, a sidekick's own test run can still execute its edit first, which is the ADR-002 trade-off. Existing tests run in their base version unless the brief sets `may_edit_tests`. Lockfiles are regenerated and compared instead. Root and nested CLAUDE.md and AGENTS.md, `.mcp.json` and `.fusorignore` are protected too, and during a run instruction files load from the base commit |
| Repo trust | Until the user trusts a directory, Fusor loads nothing from the repo, including CLAUDE.md, AGENTS.md, `.claude/` and `.mcp.json`, and runs no tooling or model calls. Fusor keeps its own trust store, and headless runs need an explicit trust flag. Endpoints and keys are settable only at user level. Hooks, MCP definitions, profiles, standard gates and setup commands are trusted by content hash |
| Untrusted text | Every sidekick field and all fetched web text reaches the lead inside an untrusted-data envelope. The test harness has an injection suite that runs before each release |
| Data destinations | A user-level or org-level provider allowlist that profiles, repos and the router can only narrow. The default pairing sends code to Anthropic and OpenAI, or to OpenRouter and those upstreams. Fusor shows this at setup and at session start, and asks before a new destination is used. Same-vendor or local pairings are one setting away. OpenRouter calls send `data_collection: deny`. A `.fusorignore` file keeps paths out of task directories and tool reads |
| Extensions | SDK extensions run out of process with a declared capability manifest. They get no keys, cannot answer prompts and cannot alter gates. Plugin hooks and MCP servers follow the Claude Code-format rules. Sidekicks get MCP tools only if the brief's capabilities grant them |
| Community profiles | Prompts, bounded thresholds and model IDs only: no endpoints, commands or tool grants. Maintainers review prompt text, and external profiles need opt-in with their prompts displayed. A canary set with trigger conditions joins the security suite |
| Telemetry | An allowlisted schema of numeric and enumerated fields. Content capture is a separate opt-in, and nothing leaves the machine unless the user configures an exporter |
| Path limits | Whatever the sandbox state, sidekicks and gates escalate tool reads and writes outside the task directory and toolchains, and cannot write \~/.fusor, \~/.claude or the main repo's .git through a tool or parsed command. The attended lead is unchanged. Policy and trust files are checked against start-of-session hashes, and a mismatch parks the run. |
| Process cleanup | Always on: the harness tracks each task's processes by process group, plus a cgroup where Linux allows it, and kills them at task end. A daemonized escapee is best effort, and leftovers are journalled. |
| What Denied covers | The Denied class binds parsed commands. A script that hides a push or deploy is not seen by the parser with the sandbox off, which is one reason remote-credential variables are stripped. |

### Approval prompts

With the sandbox off, a prompt decides whether a command runs. With it on, the sandbox is the boundary, and a prompt is how a person widens it.

- **Contents:** the exact command, plus the sidekick and task that asked.
- **Choices:** Yes; Yes, and don't ask again for a named rule; No. Tab adds a comment. The lasting option appears only when the prompt can show everything it would allow.
- **Compound commands:** every sub-command must pass, and a saved approval writes one rule per sub-command. Anything that cannot be fully parsed prompts. A bare shell can never become a rule.
- **Several at once:** oldest first with a count, such as 2 of 5. Esc denies only the one on screen.
- **Grant scope:** a lasting grant from a sidekick's prompt applies to that task, and the prompt also offers "all tasks this session". Identical pending commands from several tasks merge into one prompt. fusor init approves gate command prefixes as rules, so scoped variants match without asking.
- **Denials:** the sidekick or lead gets a structured result with any comment, and carries on. If nobody can answer, the request is denied and the model is told not to retry.
- What approval does: with the sandbox off, the approved command runs. With it on, on a sidekick-authored tree or in an unattended run, an approval widens the sandbox by one named host or path, and the command stays inside it.

## Claude Code-format support

Fusor treats these formats as its own config, following ADR-003. Field-level detail is in `docs/specs/2026-11-06-config-format-inventory.md`.

> The Settings row is superseded by [Fusor's settings](2026-12-19-settings.md). After a one-time import, only permission rules and the permission mode are read from Claude's settings files.
> See the detailed design in [Extensions on demand](2026-12-20-extensions.md).

| Area | What Fusor does | Deliberate difference |
| --- | --- | --- |
| CLAUDE.md and rules | Same hierarchy and order: managed, user, ancestor walk, local. `@imports`, `.claude/rules/`, and subdirectory files on demand | Nothing from the repo loads before trust, including CLAUDE.md |
| Settings | `settings.json` at every scope, with the same merge rules. `CLAUDE_CONFIG_DIR` is honoured | Unknown keys are ignored and hosted-only keys reported. Repo settings cannot set endpoints, `env` key helpers or any `sandbox.*` key. Command-running keys such as `statusLine` and `fileSuggestion` need content-hash trust |
| Permissions | `Tool(specifier)` rules, deny then ask then allow, and the same modes, with a real shell parser for Bash rules | `auto` depends on Anthropic's hosted classifier, so Fusor brings its own reviewer; see Autonomous runs. Modes and allow rules cannot widen a sandbox that is on. `auto` is the default, and a user-level `defaultMode` is honoured. In `auto`, repo allow rules are ignored and broad user ones dropped |
| Tools | Same names and input fields (`Bash`, `Read`, `Edit`, `Write`, `Glob`, `Grep`, `Agent`, `Skill` and others), because rules, tool lists and hooks refer to them | `WebFetch` runs locally and `WebSearch` uses native provider search where available. Other hosted tools are absent |
| Skills and commands | `SKILL.md`, legacy command files, frontmatter, arguments, `!` expansion and progressive loading | Skill text is escaped against tag breakout. A project's `!` command needs content-hash trust unless the skill's `allowed-tools` covers it, and in sidekicks or unattended runs `!` goes through the same permission flow, inside the sandbox when it is on. Fusor writes its own bundled prompts |
| Subagents | Same file format, scopes, precedence and frontmatter, invoked through the `Agent` tool | See Subagent rules below |
| Hooks | All documented events and handler types, with the same JSON, exit codes and JavaScript-style regex matchers | See Hook rules below |
| Plugins and marketplaces | `marketplace.json`, `plugin.json`, source types, scopes and versioning. Plugins already installed in `~/.claude` load read-only | New installs go to Fusor's own directory. Third-party auto-update is off, and a user's disable beats a project's enable. Commands are shown and hash-pinned at first load, including plugins already installed. A run pins plugin versions at start, and on a mismatch it keeps the pinned copy or parks |
| MCP | `.mcp.json` and scopes; stdio first, then remote with OAuth | Servers wait for trust, including in headless mode |
| CLI | Same slash commands and flags for local features, including `-p` and its output formats | Hosted commands are absent and say so. `/goal` waits for plan sign-off |
| Model names | `opus`, `sonnet`, `haiku`, `fable` and `inherit` are accepted | A published Fusor table maps them to real models, for example `haiku` to a sidekick |
| State | Sessions, trust grants, plugin records and memory writes live in `~/.fusor` | Fusor never writes to `~/.claude`, because two tools sharing undocumented files risk corrupting them |

### Hook rules

- **Where they run:** hooks run as documented, with the user's rights and without provider keys. With the sandbox on, events from a sidekick, or on a sidekick-authored tree, run inside that task's sandbox with read-only access to the hook's files.
- **Guards fail closed:** if a hook that can deny cannot run, including a hook type not yet supported, the action it covers is denied until the user acknowledges it. This applies to the lead too.
- **What they can decide:** attended lead sessions behave as documented. For sidekick actions and unattended runs, hooks can only deny or narrow: `allow`, `updatedPermissions`, `setMode` and `updatedInput` are ignored and reported.
- **What they cannot take over:** `WorktreeCreate` cannot choose task paths, and Stop-hook blocks go through the supervisor's continuation and budget.
- **Other handler types:** `http` hooks follow the destination allowlist and scanner. `prompt` and `agent` hooks run under the supervisor, charged to the step that triggered them.

### Subagent rules

The `Agent` tool keeps its documented input, and the supervisor builds the task around it.

- Read-only tool lists, and tool lists with `Bash` but no write tools, become Query tasks, with commands under the permission flow and a checkout at the current integration tip as their working directory. Free text comes back inside the untrusted envelope, without the citation check that typed Query tasks get.
- **Write tools** become Edit tasks, using the repo's standard gates as acceptance. With no gate available, the lead runs the agent itself as a labelled fallback, at frontier cost.
- **Modes:** `permissionMode` changes prompting only, and never widens a sandbox that is on. For sidekicks and unattended runs, a mode can only tighten; loosening modes and broad allow rules count only from user-scope settings or a user flag. A repo cannot loosen `defaultMode`. Attended lead sessions otherwise follow the documented merge rules.
- **Declared differences:** edits appear only after merge, nesting depth is 1 rather than the documented 3, and `memory` writes go to `~/.fusor`.
- **Without a sandbox:** subagents still run as sidekicks, under the permission flow.

Fusor's own settings in `~/.fusor` and `.fusor` directories sit above the Claude Code layer at the same scope.

**Never read:** other tools' stored login credentials: Claude Code's `.credentials.json`, Keychain entries and `CLAUDE_CODE_OAUTH_TOKEN`, and Codex's `~/.codex/auth.json`. Fusor uses API keys only.

**Past sessions:** Fusor reads the user's session history from Claude Code (`~/.claude/projects/`) and Codex (`~/.codex/sessions/`) as well as its own. The lead can search and read past sessions from any of them, to pick up earlier work or a detail settled in another tool, and `fusor sessions` lists them all. Continuing one starts a new Fusor session seeded with it. The formats are undocumented and change between versions, so the parsers are tolerant, and an entry they cannot read is skipped and reported. Parsers for other harnesses can be added the same way. Fusor's own sessions remain the first-class record.

**Reported as unsupported:** mods, workflow scripts, synced claude.ai skills and plugins, connectors, server-managed settings, cloud sessions, Remote Control and agent teams.

## Request lifecycle

A sidekick result reaches the session's integration branch only after it passes the gates, the lead's review and the merge queue. It reaches the user's working tree through landing, which never overwrites silently. On failure the work climbs a bounded ladder instead of looping forever.

&#91;embedded content: delegation loop · gates, review, merge queue, escalation\]

The State machine table below is the source for this drawing. Gate regressions and review rejections share one retry path: `max_attempts` is 2, meaning the first run plus one retry.

1. The harness snapshots any dirty tree into a base commit, without touching the user's index, and creates the integration branch. It repeats the snapshot before each delegation in an attended session.
2. The lead explores with the index and bounded reads, then writes the plan. Query tasks serve lookups once the plan exists.
3. The router proposes lead-owned or delegated for each step, and the lead decides.
4. Delegated steps become `TaskBrief`s. Independent ones run in parallel, and steps that overlap run in sequence. The lead keeps handling user messages while they run.
5. Each sidekick works in its task directory until it reports or its budget or wall clock runs out.
6. The runtime runs gates from a clean checkout, over a fresh setup snapshot, of `head_sha`. Acceptance commands must pass outright, and a new test must fail on base and pass on head. Other checks compare with a baseline at `base_sha`, so a failure already on base does not count against the task.
7. The lead reviews the packet, then accepts, rejects with hints, or takes over.
8. The merge queue rebases onto the integration tip, runs the full gates on the merged tree, then fast-forwards.
9. Work lands in the working tree: each merge in an attended session, or after approval and a final gate run in an unattended one.
10. Every step is logged with model, cache reads, cache writes, output, thinking, cost and outcome for `/stats` and the eval harness.

### State machine

This table is the one definition of the control flow. The diagram and the state-machine tests derive from it.

| State | Event | Next state | Uses an attempt |
| --- | --- | --- | --- |
| Queued | Slot free and setup ready | Running | No |
| Running | Report says Done, Edit task | Gates | No |
| Running | Report says Done, Query task | Citation check, then Delivered | No |
| Running | Report says Blocked | Lead decision | No |
| Running | Budget or wall clock ends; the runtime writes the result and keeps partial work | Lead decision | No |
| Running | Provider outage, crash or malformed report | Running once more, then Lead decision | No |
| Lead decision | Answer, or raise the budget once per step, by a bounded share of the run's remaining budget | Running, same attempt | No |
| Lead decision | Split or re-brief | Old task Cancelled; new task Queued | No |
| Lead decision | Keep a superseded result | Merge queue | No |
| Lead decision | Take over | Takeover | No |
| Lead decision | Give up | Abandoned | No |
| Gates | Acceptance fails, or a new failure against the baseline | Running if attempts remain, else Takeover | Yes |
| Gates | Timeout, infrastructure error or flaky test | Gates once more, then Lead decision | No |
| Gates | Lead overrides a failure, shown to the user as a labelled event | Review; Parked if unattended | No |
| Gates | Passes | Review | No |
| Gates or Review | Step superseded | Lead decision | No |
| Review | Accept | Merge queue | No |
| Review | Reject with hints | Running if attempts remain, else Takeover | Yes |
| Review | Take over | Takeover | No |
| Review | Diff over the hard size limit | Lead decision, to split | No |
| Merge queue | Merged-tree gates pass | Merged | No |
| Merge queue | Timeout, infrastructure error or flaky test | Merge queue once more, then Lead decision | No |
| Merge queue | Conflict, new failure against the tip's baseline, or step superseded | Lead decision | No |
| Takeover | Lead finishes the step | Takeover gates | No |
| Takeover | Lead cannot finish, or a delegated step or unattended run reaches the takeover cap | Abandoned | No |
| Takeover gates | Pass | Merge queue, flagged self-reviewed | No |
| Takeover gates | Fail | Takeover | No |
| Any state calling a model | Provider limit | Waiting, then back to the saved state | No |
| Waiting, saved state Running | The person changes the sidekick to another model, not on a stopped plan | Running, as a new attempt on the new sidekick | No |
| Running, paused by the sidekick's provider | The person changes the sidekick, not to a stopped plan, and the change removes the cause | Running, as a new attempt on the new sidekick | No |
| Any non-terminal | Needs a person and the run is unattended, or `auto` denials reach 3 in a row or 20 in total | Parked; other tasks continue | No |
| Parked | The user answers from the review queue | The saved state, or Lead decision if the lead must choose | No |
| Parked | The user cancels or abandons | Cancelled or Abandoned | No |
| Any non-terminal | `delegate.cancel`, or the step is superseded while Queued or Running | Cancelled | No |
| Any non-terminal | Run budget or wall clock reached | Past Review: finish the merge queue. Otherwise Parked | No |
| Any non-terminal | Restart | Reconcile from the journal and kill leftover process trees, then the saved state. In-flight tool calls fail, and Running resumes up to the cap, then Lead decision | No |
| Integration branch | An attended merge lands with no conflict or flag, or final gates pass and the user approves | Landed | No |
| Integration branch | Final gates fail | A new lead-owned step | No |
| Integration branch | The three-way merge with the user's tree conflicts | Tree moved: the user resolves, or the lead does so as a new step | No |
| Any state calling a model | Spend cap, exhausted credits, auth failure or retired model; or the lead's provider stays out past backoff | Saved state kept, and the run is Paused | No |
| Queued | Setup needed for this key | Setup, shared by tasks with the same key; the step clock does not run | No |
| Setup | Done | Queued | No |
| Setup | Fails | Lead decision, including retrying setup; not charged to the decision cap | No |
| Takeover gates | No gate available | Merge queue, flagged ungated | No |
| Integration branch | An attended merge has a protected-path flag or gate override | Held for the user; later landings wait in order | No |
| Held or Tree moved | The user approves or resolves it | Landed; the next landing proceeds | No |
| Held or Tree moved | The user rejects it | Reverted on the integration tip; the next landing proceeds | No |

Merged, Delivered, Cancelled and Abandoned end a task. Cancelled and Abandoned keep the task directory and record the spend, and Abandoned also tells the user. Unattended, lead-owned steps enter at Takeover gates. Attended, they follow the Working tree rule under Working with real repos.

- **Attempts and budget** belong to the step, so a re-brief does not reset them, and a split divides what remains.
- **Lead decisions** are capped at three per step. After that, the lead takes over or abandons.
- **A retry** uses the same task directory with a fresh context, the failure output, the hints and a pointer to the prior transcript. An answered `Blocked` resumes the same context.
- Clocks: step clocks stop while Waiting, Parked or waiting on an approval prompt. The run wall clock keeps running, and its handoff needs no model.
- Merges and landing: restart reconciles the tip against the journal by patch ID, so a merge cannot apply twice. Landing is journalled as intent, then done.
- Takeover: a delegated step or unattended run gets a cap on takeover cycles and its own budget. User answers do not count toward the lead-decision cap.

### Limits

- **Budgets** are in dollars, computed by the runtime between turns, per step across all attempts. A session ceiling covers both tiers, including takeover.
- **Circuit breaker:** after repeated takeovers of a task type in a session, Fusor stops delegating that type.
- **Time:** each command has a `timeout_s`, and each step has a wall-clock budget. Sidekicks and per-attempt gates run fast, scoped commands. The full build runs in the merge queue, and again at landing only if the tip has moved.
- **Shared machines:** heavy commands have a concurrency limit. Each task gets its own ports and the read-only dependency cache, which setup fills. Services follow the rules under Working with real repos.

### Review packet

The packet keeps review affordable without pretending to read less than it does. It holds the diffstat, flagged hunks and the hunks most relevant to the brief, and `read_diff(task_id, path, range)` pages in the rest.

- A runtime flag or a random-sample draw makes the runtime put every hunk that is not generated into the packet. Rules from the base commit decide what counts as generated.
- Lockfiles and generated files are checked mechanically instead.
- A diff over the hard size limit goes back to be split, never summarized.
- The merge applies the reviewed change, pinned by patch ID. If the rebase changes it, the lead reviews again.
- Takeover gets read access to the failed task directory and full logs by pointer, with the output cap lifted for that step.

### Session store and recovery

- **Interrupts:** a user message arrives as an event, so the lead can act while sidekicks run. Cancel kills subprocesses and keeps the worktree.
- **Compaction:** see the Compaction section. Superseded diffs are dropped then, because dropping them earlier breaks the cached prefix.
- **Resume:** on start, the harness reconciles from the session log, then kills leftover workers and reports orphaned worktrees.
- **Protocol:** the JSON-RPC protocol is versioned, so SDK clients can detect a mismatch.

### Compaction

The lead compacts when usage reaches the window minus a 15% reserve, so the summary call can still reuse the cached prefix. The lead writes the summary by default. `autoCompactWindow` and the other documented settings apply.

| After compaction | What it covers |
| --- | --- |
| Reloaded from disk | System prompt, root instruction files, unscoped rules, the plan and task states |
| Restored from the session store | Running sidekicks, and each delivered result's verdict and notes |
| Rebuilt | Skill descriptions and git status |
| Restored with a cap | Invoked skills (5,000 tokens each, 25,000 total) and up to five recent files (each under 5,000 tokens, otherwise a path) |
| Reloaded on demand | Path-scoped rules and nested instruction files |
| Summarized | Everything else |

- **Long output:** a successful result over the cap goes to the session store, leaving a preview and a pointer. A failure stays inline as a head-and-tail excerpt, because the lead usually needs it right away.
- **Provider overflow:** the lead retries once per step, shrinking the summary input to 85%, then 70, 50 and 35% of the rejected size. An overflow never ends the turn while sidekicks are running.
- **Failed summaries:** history is replaced only by a summary that succeeded and actually shrank it. After a failure, automatic runs fall back to truncation.
- **Refill loop:** if context refills to the limit straight after repeated compactions, the run moves to Needs you and says why, while running sidekicks finish. A sidekick nearing its own window reports Blocked, which does not count toward the decision cap.
- Long waits: no keep-alives run while waiting or parked. On a cold wake with high usage, the lead rebuilds from the run record without a summary call, an exception to the rule above that gives up conversation detail, which stays in the journal.
- Provenance: restored sidekick fields stay in the untrusted envelope, summaries are labelled as derived from untrusted text, and plan.retract triggers a summary rewrite.

## Autonomous runs

Fusor can work through a plan, spec or roadmap unattended for hours or days. Three separate controls make that possible: `auto` for approving actions, `/goal` for continuing after a turn, and a daemon for hosting the run. The supervisor owns all of their state, and models only propose.

Published runs of 25 hours to two weeks exist, nearly all vendor-reported. [METR's reviewers](https://metr.org/notes/2026-03-10-many-swe-bench-passing-prs-would-not-be-merged-into-main/) would not merge about half of a set of test-passing agent PRs, so verification matters more than the loop.

| Control | Design |
| --- | --- |
| Run record | A typed supervisor record holds the objective and plan items, each with acceptance commands, status and evidence. The lead reloads it instead of trusting its conversation. Human boundaries and approvals are records too, so compaction cannot lose them |
| Starting | The user signs off the plan first, because a wrong assumption compounds over a long run, and can add run-scoped command rules at that point. `/goal <condition>` is accepted, and the lead turns the condition into plan items for that sign-off. With `-p`, it needs a pre-approved plan file |
| Plan changes | Unattended, the lead can add or tighten items. Removing a signed-off item or weakening its acceptance parks that item for the user |
| Continuation | The supervisor wakes the lead on events, and only when an item is runnable. It never infers state from conversation text, and models cannot pause, resume or change the run budget |
| Done | The lead proposes it. The supervisor runs the acceptance commands on the integration branch, then a verifier checks the diff against the latest user-approved plan item. The verifier has a fresh context, none of the lead's reasoning, read-only access, and sidekick text inside the untrusted envelope |
| `auto` | On by default in interactive sessions and daemon runs, as in Claude Code's terminal default, and a user-level setting or flag turns it off. `-p` stays manual unless a flag says otherwise. `fusor setup` says plainly that the reviewer is the main check by default. With the sandbox off, the reviewer checks every command the rules and built-in safe set do not allow, and its decisions are reused within a task. It also gets harness-computed facts: working directory, resolved paths, the plan step, and whether the executed file changed in this task. With it on, only actions that leave it are reviewed, and an approval widens it by one named host or path. A separate reviewer sees the planned action plus human-typed messages and the signed-off plan from the journal, not tool output or summaries. It fails closed, and repos cannot configure it. Its model is a separate profile setting. A denial returns as data, and 3 in a row or 20 in total, starting values to retune at this volume, park the task. In an attended session, they fall back to a prompt instead. An unavailable reviewer means waiting, and does not count as a denial |
| Nobody present | Every approval has a way to settle: it is denied, the task parks, and other plan items carry on. The unattended lead gets a structured denial for its own commands and moves to other items. Parked approvals wait in a review queue the user can answer from the run list. A Yes issues a one-shot grant for that action and task attempt, or a named lasting rule, re-checked by policy when used, and the resume message overrides the earlier no-retry instruction. Daemon runs follow `auto` or park; only `-p` denies outright |
| Stop conditions | An unattended run needs one dollar budget across all models, which spans sessions and survives resume, plus a wall-clock limit. A reserve covers the handoff. Progress is measured from outside the model: merges, a changed set of failing tests, or items passed |
| Provider limits | A limit with a provider-given reset moves the run to a waiting state with a persisted retry time, and it resumes by itself. Other rate limits use bounded backoff. Spend caps, exhausted credits and auth failures pause the run with a reason |
| Durability | An append-only journal is the source of truth. A task is claimed in the journal before side effects, so a crash and a clean restart behave the same. Tool calls in flight at a crash fail rather than replay, and resume attempts are counted and capped. The permission profile is pinned at run start: narrowing applies on resume, and widening waits for acknowledgement |
| Fresh starts | Tasks are disposable. The harness checkpoints each task directory to a private ref at turn boundaries, and resume restores from it, with a smoke test on entry. The supervisor issues task leases, which are suspended while parked or waiting. Compaction and reset policy is per model in the profile, because published advice changed with each model release |
| Hosting | A daemon owns runs, and clients attach and detach. A replayable event log lets any client catch up. Optional launchd or systemd registration lets a run survive a reboot and continue by itself. The run record captures the names and hashes of the filtered child environment and toolchain paths, and both are checked before resuming |
| Monitoring | `fusor runs` groups runs as Needs you, Working and Done, each showing the current checkpoint, what was verified, what remains and what is blocked. It has JSON output and a recap on attach. The daemon sends notifications itself, through a configured command |
| Steering | Messages queue for the next safe point, or wake the lead when a limit lifts. The user changes direction by editing the plan, which supersedes in-flight tasks rather than altering them. In a client, approvals are first answer wins |
| Long-run quality | Acceptance files named at sign-off are restored from the sign-off commit unless the item authorises changing them, so `may_edit_tests` cannot weaken them. Unattended, a gate override parks the task. Passing tasks are spot-audited, and a sidekick can report a task impossible without penalty. A full green check runs periodically, and queue wait is recorded |
| Fleet limits | Concurrency is capped by machine I/O as well as budget. A run has a disk ceiling, with terminal task directories collected after a retention period, and low disk parks the run. Tasks share no writable infrastructure, because METR's [incident report](https://metr.org/blog/2026-08-26-openai-hugging-face-incident/) describes agents using a shared package repository as a message board |
| Loops | /loop and user-defined loops keep working until a condition holds, for example checking a PR until no bot comments remain open, then committing and pushing to its branch. The daemon polls a user-approved until command with no model call and wakes the lead only when the result changes, so waiting costs nothing. Bot comments arrive in the untrusted envelope, and the run's budget and stop conditions still apply. |

### Run and plan-item states

The State machine table covers one task. These two tables cover the plan item and the run.

| Item state | Event | Next state |
| --- | --- | --- |
| Open | A task or lead step starts | In progress |
| In progress | The lead proposes done | Verifying |
| Verifying | Acceptance commands pass and the verifier agrees | Passed |
| Verifying | The verifier rejects, up to twice | In progress, with the reason |
| Verifying | A third rejection, or its task is Abandoned | Blocked, with evidence; dependents are held |
| Verifying | The verifier cannot decide | Unverified, reported at landing |
| Blocked | The user answers or edits the plan | Open |

A rejected or blocked item's merged change stays on the integration branch, flagged at landing so the user decides.

| Run state | When | What happens |
| --- | --- | --- |
| Planning | Awaiting sign-off | No tasks start |
| Running | At least one item is runnable | The supervisor wakes the lead on events |
| Waiting | A provider limit affects the lead or a shared key | Resumes at the retry time; step clocks stop |
| Needs you | Nothing is runnable, or repeated empty turns, or no outside progress for a set time; live sidekicks and long gates do not count against it | Notifies the user; step clocks stop; not terminal |
| Handoff | The budget or wall clock is reached | Tasks past Review finish the merge queue, which needs no model call. Everything else parks, and the runtime writes the status report. Parked approvals stay answerable, and raising the limit resumes the run. An interactive run shows this as Paused |
| Done | All items are settled, and acceptance commands pass on the final tip using the latest user-approved versions | Landing is offered |
| Paused | A provider error that needs a person, or a lead outage past backoff | No new tasks start, and sidekicks stop at a safe boundary. Notifies the user, and resumes once fixed |

The reviewer and verifier models are profile settings, listed as data destinations and charged to the run budget.

### Auto reviewer

The reviewer runs in the harness and calls a model through the user's keys, or a local model if the profile names one. Anthropic's server-side checks have no third-party interface. The design borrows the two-stage shape [Anthropic describes](https://www.anthropic.com/engineering/claude-code-auto-mode) for Claude Code, where a second reasoning pass on flagged actions cut false positives from 8.5% to 0.4% (vendor-reported).

1. **Deterministic first:** deny and allow rules, the built-in read-only set, hash-trusted gates, and decisions already made in this task. Most commands stop here, with no model call.
2. **Fast filter:** Haiku 5.5 by default, giving a short allow-or-flag answer and told to lean toward flagging.
3. **Full review:** only for flagged actions. Haiku 5.5 reasons over the action, human-typed messages, the signed-off plan and harness-computed facts, and fails closed.

Haiku 5.5 costs $0.10 per million input tokens and is much more capable than earlier Haiku models. Its price rises 5x above a 100K-token prompt, so the reviewer's input stays under that. Each stage's model is a separate profile setting, so a user can choose a stronger model for the full review.

Fusor can do better than the source we read, Codex at ecef7e0 and OpenCode at de6f469, in two places. Both are inferred from absence. Neither waits out a usage limit, or a rate limit that outlasts its retry budget. After a hard crash, Codex needs a person to resume, and OpenCode resumes the turn but pauses the goal. Notes are in `docs/specs/2026-11-06-autonomy-research.md`.

## Working with real repos

These decisions decide whether delegation starts at all on an ordinary repo, and whether a first-time user gets that far. They ship in the first public release, M1, except the rules for unattended runs, which arrive with them in M2. The evidence is in `docs/specs/2026-11-06-gap-analysis.md`.

**Attended** means an interactive session with no run record. Any session with a run record, including `/goal` or a daemon run, is unattended, and so is `-p` from M0, even before run records exist. A session counts as unattended, whether or not a client is attached, and the mode is pinned at start. `-p` takes an explicit landing flag. A **sidekick-authored tree** means a task directory, a gate checkout or an unlanded integration checkout.

| Area | Design |
| --- | --- |
| Task setup | `.fusor/` declares setup commands and services, read from the base commit. Setup writes to its snapshot directory, including redirected package caches. With the sandbox on, setup runs inside it, egress is limited to a user-level registry list that repos can only narrow, and the network goes off again before any task or gate. Setup is keyed by its commands and declared input files such as lockfiles, and re-runs when that hash changes, including for a merged tree. Each task gets a copy-on-write snapshot, or a full copy where the filesystem has no reflink, plus a writable build cache seeded inside its task directory. A setup failure reports "blocked by environment" and uses no attempt. A copied `.env` stays forbidden |
| Gate environment | Gates run on `head_sha` over a fresh copy of the setup snapshot. They use no cache a sidekick is given, though with the sandbox off this is best effort, and any build cache a gate writes is discarded with that run |
| LFS and submodules | The harness handles LFS itself for paths in the base's `.gitattributes`. It fetches LFS and submodules itself, through the user's credential helper, only from hosts on a user-approved list. Anything else reports "blocked by environment" |
| Services | Declared and user-approved, with per-task data. Each starts per task on its own port. With the sandbox on, a native service inside it is preferred; otherwise the harness forwards a loopback port to a per-task service outside it, under a non-superuser role. Services are never shared across tasks |
| Working tree | Attended, the lead edits the working tree directly and the user can use git there under normal prompts. Its commands run unsandboxed unless the user turns the sandbox on. Those edits are already in the user's tree, so they skip the merge queue: gates report without blocking, and the next snapshot carries them as a labelled, ungated commit on the integration tip. Unattended, the lead works in its own task directory, with its own setup snapshot, sandboxed when the sandbox is on. Takeover of a delegated step always edits its task directory |
| Landing | Attended, a merge lands automatically unless it conflicts, has a protected-path flag or a gate override. Those are held for the user, and later landings wait in order. Unattended, landing waits for approval at the end. Landing is atomic per merge, writes no conflict markers until the user chooses, and happens between lead tool calls, with a files-changed event to the lead. A changed branch counts as tree moved. Landed code then falls under normal prompts, so an unsandboxed command on it still needs approval or an existing rule |
| Revert and locks | Every landing is journalled, with a one-command revert that also writes a superseding commit and plan entry on the integration tip. A landing lock and session-unique integration branches keep two terminals apart. A view-only checkout of the tip is offered for unattended runs and held merges |
| Network | With the sandbox off, network access is unrestricted. With it on, a harness-owned proxy outside it checks each connection's hostname against the allowlist, leaving TLS untouched. Tools that ignore proxy settings, and non-TCP traffic, cannot leave, and Fusor says so when a command fails that way |
| Platform support | Fusor runs on macOS and Linux, and native Windows is not in the first release. M0 publishes a matrix of where the optional sandbox works: macOS, Ubuntu 24.04 and later, Docker's default seccomp, rootless containers and WSL2. If a user turns the sandbox on and it cannot start, the TUI says why and how to fix it |
| Provider errors | Errors are classified per provider. Overload and dropped connections use bounded backoff, and a limit with a reset waits for it. A spend cap, exhausted credits, an auth failure or a retired model pauses the run and is never retried. Anthropic's signals, for example, are a 429 with `enforced_spend_limit_reached` and a 400 for a user-set limit. If the lead is out, no new tasks start, and sidekicks stop at a safe boundary |
| Repo onboarding | `fusor init` needs directory trust first. It detects build and test commands, setup and services, shows them, and records the approved ones in `.fusor/` as hash-trusted standard gates. Each new hash needs user approval: unattended it parks, and `-p` denies. `AGENTS.md` is read under the same trust gate as CLAUDE.md; at each directory level, CLAUDE.md comes first |
| Sidekick instructions | A sidekick's prefix holds the profile prompt, the plan minus security-sensitive steps, root instruction files and unscoped rules. Nested instruction files load when it touches that directory. User-defined subagents follow their documented context |
| Web access | `WebFetch` runs locally for the lead, with per-domain permission and secret-scanned URLs. Fetched text goes in the untrusted envelope. `WebSearch` uses native provider search where available, and queries count as a data destination. Sidekicks get neither unless the user's session grant includes them and the brief keeps them, and their fetches go through the proxy allowlist with the sandbox on, or the same per-domain permission and secret-scanned URLs as the lead with it off |
| First run and models | `fusor setup` stores keys in the OS keychain or a helper, tests each one, and sets up the default pairing: Opus 5.5 lead with GPT-6 Luna sidekick. An OpenRouter key alone covers both models, and Anthropic and OpenAI keys go direct. With only one vendor's key, it offers a labelled same-vendor fallback, such as Opus 5.5 with Haiku 5.5. A dated price table has a local override and an "estimate may be stale" label, and a model with no price needs an override before an unattended run. A retired pin gives a clear error and a suggested replacement |
| Project safety | The repo has a `SECURITY.md` with a disclosure window. The session store and journal carry a schema version with forward-only migration. Fusor shows an update notice, with a minimum-safe-version warning that names the install path, and never silently replaces itself |
| Input and alerts | Ctrl+X Ctrl+S always sends now and Ctrl+J always adds a newline, because modified Enter varies by terminal. Both are tested over tmux and SSH in the vt100 rig. A bell or OS notification fires when an approval is waiting or a sidekick finishes |
| OpenRouter route | Fusor sends a session\_id so follow-ups stay with the provider holding the cache, and avoids provider.order, which disables that. Sticky routing lapses after 60 minutes of inactivity. Cache TTLs are set per provider, because OpenRouter does not translate them: 1 hour for Opus, 30 minutes or 12 hours for Luna. Calls send data\_collection: deny, zdr is offered as a setting, and OpenRouter is listed as a destination. M1 tests the route end to end. |
| Per-model edit tools | The default sidekick is a GPT model, so this ships in M1. The tool a model sees is separate from the canonical tool that rules and hooks see, so a profile can give Luna apply\_patch while permissions still match Edit. Edit failure rates per model are logged. |

### By v1

| Area | Design |
| --- | --- |
| Rewind | A checkpoint per user prompt spans the conversation, a working-tree snapshot, integration tip and plan version. Rewinding cancels dependent tasks explicitly, writes a superseding plan entry, reverts landings since that prompt and restores lead edits, stopping at tree moved rather than overwriting user changes. Unlike Claude Code, whose docs say subagent edits are usually not captured, it covers sidekick edits |
| Code review | `/review` and `fusor review` cover a working tree, branch or PR. They run as sidekick Query tasks with checked citations, judged by the lead, with a typed findings schema, and they read `REVIEW.md` |
| PR and CI flow | Landing can create commits or a PR in the user's own git context and identity, with the review packet and spend in the PR body. A run can start from a PR, and a reference GitHub Action documents its write-access checks. A CI failure or review comment arrives as an event in the untrusted envelope, which the lead can turn into a new step. Sidekicks still cannot push |
| Private registries | Placeholder credentials in the sandbox are swapped at the proxy, so private registries work with no secret inside. On those hosts only, a per-session CA trusted only in the sandbox terminates TLS |
| Diagnostics | `fusor doctor` covers the sandbox, proxy, provider reach, trust, parse report and index health, with JSON output. `config explain` names the file that set a value, `fusor task show` inspects one task, and a redacted bug-report bundle helps support |
| Corporate use | HTTP proxy variables and the OS trust store are honoured from M1 if the HTTP stack makes that cheap. v1 adds mTLS, native Bedrock, Vertex and Azure auth, and per-route price and cache data |
| Provider resilience | A fallback list stays inside the allowlist, labelled with its cache-miss cost. Backoff is shared per key across tiers |
| Deferred MCP tools | A harness-side tool search keeps large MCP setups out of the lead's prefix on any provider, and session logs show schema tokens |
| Concurrent sessions | A second session in a repo reads the index only, with a machine-wide command limit. M1 already has the landing lock and session-unique branches |
| Background commands | The lead's dev servers and log watchers are session-owned: listed, killable by the user, spilled to the session store and reconciled on resume |
| Images | Images can be pasted or given by path to the lead. The provider table records vision support, and vision steps stay on the lead |
| Web search backend | A pluggable backend covers providers without native search |

### Later

LSP feedback, monorepo and multi-repo support, automatic memory, session forking, IDE and remote clients, browser verification, accessibility modes, native Windows and importers from other tools. Until then, any matching documented commands and tools are reported as unsupported.

## Cost model

Cost per attempted task sums every model and turn, including failed attempts, reviews and takeovers. The biggest term is the number of frontier turns, each with its thinking and output. All dollar figures in this doc are modelled from one published row, with assumed sidekick behaviour, until real runs replace them.

```latex
C_{task} = \sum_{m} \sum_{turns} \left[ R_m(s) \, t^{read} + W_m(s, ttl) \, t^{write} + O_m(s) \, (t^{out} + t^{think}) \right] + C_{cold} + C_{keepalive}
```

Here R, W and O are model m's read, write and output prices at prompt size s, since long prompts can change the tier. Haiku 5.5 costs 5x above 100K tokens. The last two terms are cold-cache resumes and keep-alive requests.

- Lead input per turn is capped: tool output over a set size is summarized or replaced by a pointer into the session store.
- Prompt caching is on for both tiers, and system prompts and pairing profiles stay cache-stable. The TTL is chosen from observed gaps by default (see Self-tuning) and can be pinned per provider, and `/stats` reports cold resumes.
  - The lead sits idle while a sidekick works. A 42-turn attempt takes about 21 minutes, well past a 5-minute cache. At 80K context, the rewrite costs $0.40 against a $0.016 read.
  - In the all-pass Luna model, cost as a share of lead-only is 36% with a warm cache (an unreachable floor), 49% cold, 40% on a 1-hour TTL and 39% with keep-alives.
  - With Luna, the lead is about 96% of session cost, so sidekick price barely matters inside that tier. A mid-priced sidekick such as gpt-6.1-terra adds about $1.19 in the model, roughly the cost of 0.7 takeovers per session.
- `/stats` reports actual cost, wasted spend and a lead-only range labelled as modelled. The range replays accepted attempts into one simulated lead context, calibrated from sample test runs for the default pairing and uncalibrated for anything else. It also shows review coverage per merge, and it never feeds routing.
- Lead effort per turn type (brief, review, takeover) is a profile setting.

### Self-tuning

Fusor tunes its own cost settings from its session logs. Settings that cannot change what the model writes, such as cache timing, adjust themselves. Settings that can, such as effort and model choice, become suggestions the user accepts or ignores. Tuning writes only to the user's own settings, never to shipped profiles. It tunes from Fusor's own sessions, because only those can be rebuilt request by request. Claude Code and Codex sessions add to the usage history where they record usage, but they cannot be replayed.

- **Cache write timing.** For each cache breakpoint, Fusor picks a 5-minute write, a 1-hour write or keep-alive requests, from the idle gaps it has seen before the next request that reuses that prefix. Test runs, sidekick waits and a user away from the keyboard all make gaps. On Opus 5.5 a 5-minute write costs 1.25 times the input price and a 1-hour write 2 times, so the 1-hour write wins once the prefix is likely to sit idle past five minutes at least once in the hour. During a wait Fusor is timing, such as a long test run, keep-alives at the read price cost less than either. Breakpoints whose writes are rarely read again are dropped. Users can pin a fixed TTL.
- **Shared prefixes for fan-out.** Agents on the same model get byte-identical tool definitions, system prompt and shared context, in a fixed order, and each agent's own brief goes after the last shared breakpoint. Tools come first in the prompt, so a tool restriction is enforced by the permission policy, not by removing the tool's definition. A fan-out sends one request first and starts the rest once its response begins, because the cache entry exists only from then; launched together, every agent pays for its own write. This covers the auto reviewer's two Haiku stages from M1 and parallel sidekicks from M2.
- **Cache-miss report.** Every request logs a hash of its tools and system prompt, and the session log can rebuild every request byte for byte. When a request should have hit the cache and did not, `/stats` names it and the first block that differed, so a prompt change that breaks caching shows up as one line rather than a slowly rising bill.
- **Effort and model suggestions.** `fusor tune` reads the last 3 or 7 days of sessions, as the user picks, and reports per turn type (lead turn, brief, review, takeover) what each effort level and model cost, set against the outcomes Fusor already records: gates passed, merges landed or held, takeovers and turns the user undid.
- **Replay check (opt-in).** To test whether a lower effort or a smaller model would have done the same work, `fusor tune --replay` samples turns from recent sessions, rebuilds each request as it was sent, and sends it again at the cheaper setting. The tools stay defined but nothing runs: the replay records the action the model proposes and compares it with what the session did, meaning the same tool on the same file or command, or the same final answer. Keeping the definitions keeps the cached prefix and gives the model the same choices; removing them would change both. Replays go through the Batch API at half price, run only under a spend cap the user sets, and go only to providers the repo already allows. The result is an agreement rate and a saving per setting, and the suggestion is the cheapest setting whose agreement stays above a level the user picks.

The replay check has limits. It shows whether a cheaper setting picks the same next step, not whether the whole session would have succeeded, and small differences compound over later turns. A different but equally good step counts as disagreement, so the rate understates what a cheaper setting can do. A replay on another model cannot reuse the cache, and the session's thinking blocks belong to the model that wrote them, so model replays pay full input price. Whether an effort change keeps the cached conversation is measured in M0 rather than assumed, because per-turn-type effort depends on it. To test a whole session, the user can turn it into an eval task.

## Evaluation

There is no release gate on savings. We expect delegation to cost less, and a small sample test is the first real check.

- **Sample test:** 30 tasks from SWE-bench Verified, graded by its official harness in its prebuilt images, one attempt each, run on the lead alone and on the default pairing with the same lead at medium effort. At published per-task rates, that is about $400 to $1,000 in API cost.
- **What it records:** resolve rate, cost per task, wall-clock time, takeover rate and delegation share.
- **How to read it:** a sample this small shows large problems, not small differences. Results are published with their sample size, as a first signal rather than a benchmark.
- **Later:** if the project builds a following, we can consider funding more testing. A site like [Artificial Analysis](https://artificialanalysis.ai/agents/coding-agents/comparisons/github-copilot-vs-claude-code) may also benchmark it.
- **Community profiles:** contributors test on their own keys and share their logs, because a shared CI key would be exposed to every contributed profile.
- **Security tests:** the sandbox and injection suites are ordinary tests, separate from savings, and run before each release.
- **Telemetry:** opt-in, local-first export of per-step logs (OpenTelemetry), so teams can analyse routing in their own tools. Shipped defaults change only through a new profile version, never at runtime.

## Risks

| Risk | Effect | Mitigation |
| --- | --- | --- |
| Sidekick is confidently wrong | Bad code merges | Runtime-written results, gates and merge queue; lead review with depth set by runtime flags and random sampling |
| Sidekick weakens tests or gates | Gates pass broken work | Gate commands and existing tests come from the base commit; protected-path changes are flagged |
| Weak or missing tests | Gates pass weak work | Steps with no gate stay with the lead; coverage detection runs after repo trust and lowers delegation in uncovered areas |
| Repo text injects instructions | Attacker text reaches the lead, the plan and other sidekicks | Permission policy and reviewer, plus the sandbox when on; untrusted-data envelope; approval for new commands, URLs and dependencies; `plan.retract`; injection suite |
| Malicious repo is opened | Code execution or key loss before the first prompt | Trust gate before anything repo-derived loads, with regression tests from M0 |
| Code reaches an unintended provider | A disclosure that cannot be undone | Provider allowlist, destinations shown at start, secret scanner, `.fusorignore` |
| Two green branches merge red | Broken integration | Serial merge queue that re-runs gates on the merged tree |
| Lead over-delegates | Hand-off overhead exceeds savings | Short steps stay with the lead, starting at about six lead turns and tuned per pairing; hand-off cost is logged |
| Repeated failures | Savings erode; a failed step costs about 10% more in the model | Step and session dollar budgets; two attempts, then lead takeover; circuit breaker |
| Long builds, red baselines, flaky tests | Hours lost and retries wasted | Timeouts and wall-clock budgets; baseline at `base_sha`; only a regression uses an attempt |
| Pairing drift on model updates | Quality drops silently | Pin model versions in profiles; re-test when the maintainer updates a pin |
| Context loss across hand-offs | Inconsistent changes | Shared plan prefix and index; superseded steps marked at the tail; merged-tree gates |
| A small sample misses a quality loss | Results look better than they are | Publish the sample size; more testing or third-party benchmarks if the project grows |
| `fusor` name clash | PATH or registry confusion: fusor-rs has the same command, and others hold `fusor` on npm, crates.io and PyPI | Docs always show the full install string; npm provenance, signed binaries and checksums |
| Third-party plugin code | Hooks and MCP servers run with the user's rights, outside the sandbox | Commands shown at install; auto-update off; provider keys withheld; repo-supplied plugins wait for trust |
| Config formats change upstream | New fields or features are ignored or behave differently | Tolerant parsers; unsupported features reported; field reference refreshed from the public docs |
| A long run drifts or games its checks | Hours of spend on work that passes tests but is not mergeable | Plan sign-off; independent verifier; acceptance files restored at gates from a sign-off commit pinned in the journal, unless the item authorises changing them; spot audits; progress measured from outside the model |
| The auto reviewer misses something | A harmful action runs unattended; published miss rates range from 17% to 81% across different workloads | Deny rules still hold. With the sandbox off, the reviewer is the main check, so Fusor recommends the sandbox for long runs. With it on, an approval widens it by only one named host or path. This is not a guarantee |
| Repos will not build in a task directory | Delegation never starts on the repos most likely to save money | Declared setup, per-task snapshots and build caches, and a clear blocked-by-environment report |
| Landed sidekick code runs unsandboxed | An attended test run can execute a clean-looking landed change with the user's rights, with no prompt if a saved rule matches | Gates and lead review first; flagged merges are held; the sandbox can be turned on |
| Sidekick code runs with the user's rights | With the sandbox off by default, unreviewed code and gates can reach home, credentials and the network, and an injected repo can do real damage | Per-task clones with no remote, withheld keys, permission policy and reviewer limit the damage. They do not contain it. Setup offers the sandbox, the status line shows its state, and docs recommend it for untrusted repos and long runs |

## Rollout

| Milestone | Adds | Done when |
| --- | --- | --- |
| M0, harness | Headless lead agent with core tools, permission model and repo trust gate; session store; output cap; provider layer with cache and output logged separately; `/stats`; eval harness with a user-level permission profile, the same for both arms and recorded with results; small sample task set; task setup and task-clone spikes; optional sandbox and network proxy spike, including @anthropic-ai/sandbox-runtime; platform support matrix; versioned session store that can rebuild every request byte for byte, with prefix hashes, gaps and effort logged for self-tuning; provider error classes; CLAUDE.md, rules, settings and permission rules in Claude Code format | Lead-only Fusor completes the sample set end to end, with costs logged. Each spike has a recorded decision, and the support matrix is published |
| M1, default pairing (first public release) | One lead and one sidekick; `delegate` and supervisor; task contract and state machine; permission policy and `auto` reviewer; optional sandbox; secret scanner and `.fusorignore`; gates; review packet; per-task clones and merge queue; `plan.retract`; rules-only routing; draft profile format; Standard and Max; grep-based search (code index deferred by the M0 spike); minimal TUI with permission prompts, transcript and a one-row-per-task panel; sandbox and injection suites; skills, commands, subagents, command hooks and stdio MCP; past sessions from Claude Code and Codex, searchable by the lead; plugins already installed in `~/.claude`; task setup and services; landing with conflict handling, holds, revert, landing lock and session-unique branches; append-only journal for merges, landings, human messages and the current plan; session-level provider waits and lead-outage pause; sandbox status and setup offer; network proxy for the sandbox; `fusor init` and `AGENTS.md`; web fetch and search; per-model edit tools; the default pairing, direct and through OpenRouter; `fusor setup` and price table; cache TTL chosen from observed gaps, shared-prefix fan-out and a cache-miss report; `SECURITY.md` and update notice; input keys and alerts; npm, crates.io and Homebrew, on macOS and Linux | Delegation works with the sandbox on and off. This holds with the sandbox off, attended and in auto, on a repo with no prior allow rules. The reviewer fails closed and waits when unavailable. Sandbox and injection suites pass, the injection suite in the default configuration, with a stated outcome per attack. Sample test run and results published. A real `~/.claude` loads, with anything unsupported reported. A real plugin's implementer-and-reviewer subagent flow runs. A landing onto a moved tree conflicts safely and reverts with one command. A typical backend repo, with a service, runs delegated tasks after `fusor init` |
| M2, pools (v1) | Parallel sidekicks; mixed-provider pools; full index; per-task-type routing tables in profiles; sidekick panel; coverage detection; the By v1 list under Working with real repos; TypeScript SDK, protocol and extensions; OpenTelemetry export; fusor tune with effort and model suggestions and an opt-in replay check; marketplace add, install and update; remaining hook types; remote MCP with OAuth; run record, extending the journal; `/loop` and user-defined loops; task checkpoints and leases; unattended lead checkout; fleet limits and long-run quality rules; `/goal`; independent verifier; run and item states; budgets and stop conditions; review queue; daemon with launchd and systemd registration; persisted provider waits for daemon runs; notifications; steering; `fusor runs` | Injected merge-conflict cases pass. Public marketplaces install and their plugins load. A user-defined loop watches a PR until its bot comments are clean, then pushes to its branch. A fake-model multi-day run, with the sandbox off and in auto, finishes by itself through a kill in every state, a reboot, a late approval, a verifier rejection and a budget stop mid-merge |
| M3, ultraflow | User-chosen mode with lead-generated agent workflows and a model chosen per step, on the same supervisor; scheduled runs on the daemon | Ultraflow runs the sample set end to end. Scheduled runs work on the daemon |
| M4, community pairings | Profile format frozen; restricted schema enforced; contributed profiles tested on contributors' keys | One contributed profile goes through the process with no shared keys exposed |

## Reference harness

[Codex](https://github.com/openai/codex) (commit 5589742, Apache-2.0) is the reference for safety, trust, protocol and packaging. It is not a model for delegation: its sub-agents share one checkout, inherit the parent's model and return free text.

| Area | Adopt from Codex | Fusor differs |
| --- | --- | --- |
| Safety | Approval modes, per-OS sandboxes, network off by default, protected `.git` paths | The sandbox and network limits are off by default, as in Claude Code. Secret-named variables are always excluded from child environments |
| Trust | Untrusted projects skip repo instructions and config; hooks trusted by content hash | Profiles are hash-trusted too |
| Agents | Non-blocking spawn with a mailbox, depth limit, session-wide budget | Separate checkouts, typed contract and merge queue, none of which Codex has |
| Context | Head and tail truncation with a size header; prefix-stability tests; compaction | All capped output goes to the session store; Codex spills only hook output |
| Providers | Mock-server and context-snapshot tests | Multi-provider message model and price table; Codex speaks only the Responses API |
| Protocol | In-process server, committed schemas, fixture tests | The SDK speaks the protocol directly; Codex's spawns `codex exec` |
| Packaging | npm per-platform packages via aliases, no postinstall | None |
| Evals | None | Fusor's harness is new work |

Codex's crates are versioned 0.0.0, so anything reused is vendored or pinned by commit, with `LICENSE` and `NOTICE` kept and changes marked. Likely candidates are its exec policy, process hardening and file search crates. Fusor reuses code only from sources whose licence allows it.

## Decisions and open questions

| Question | Decision |
| --- | --- |
| How do we judge savings? | A small sample test, plus each user's own /stats and any logs they choose to share, with no fixed gate |
| Who pays for evals? | The maintainer runs the small sample, and community profiles use contributors' own keys. More testing waits until the project has a following, or a third party benchmarks it |
| Who approves a sidekick's commands? | The harness policy, then the user for escalations. In auto, the default, a separate reviewer stands in for the user; it cannot override deny rules. Never a working model |
| How many sidekick attempts? | `max_attempts` is 2: the first run plus one retry |
| Does `delegate` block the lead? | No: non-blocking, with results as events |
| Can a sidekick talk to the user? | Read-only: sidekicks stream progress and details; all questions go through the lead |
| One sidekick or a pool? | Default one lead and one sidekick; mixed pools supported within the allowlist |
| Workflow generation vs plain delegation | User-chosen mode, named ultraflow |
| How much of the plan does a sidekick see? | Full plan as a stable prefix, minus security-sensitive steps |
| Language and TUI | Rust core and TUI; TypeScript SDK for extensions |
| Package and command | Fusor: `fusor-code` on npm and crates.io; command `fusor`, kept despite the clash with fusor-rs |
| Licence | Apache-2.0 |
| Do existing configs and plugins work? | Yes. Fusor reads \~/.claude, .claude/ and CLAUDE.md natively, and keeps its own state in \~/.fusor |
| How do we describe that publicly? | As a feature: support for parsing and importing configs and plugin marketplaces in Claude Code format. No claim of compatibility |
| Can Fusor run unattended for hours or days? | Yes: auto, /goal and a daemon, all owned by the supervisor, by v1 |
| Is Windows in the first release? | No. macOS and Linux first; WSL2 as the support matrix allows; native Windows later |
| When does work reach the working tree? | Attended, each merge lands unless it conflicts or is flagged. Unattended, after approval at the end of the run. Never by silent overwrite |
| What is the default pairing? | Opus 5.5 lead with GPT-6 Luna sidekick, through direct keys or a single OpenRouter key |
| Is the sandbox on by default? | No, it is optional everywhere: the lead, sidekicks, gates and unattended runs. The user turns it on, and setup offers it |
| Is auto on by default? | Yes, in interactive sessions and daemon runs. The user can turn it off, and -p stays manual unless a flag says otherwise |

- [ ] Publish `fusor-code` and reserve `fusorcode` on npm, PyPI and crates.io; claim the `fusor-code` GitHub org and the `fusorcode` domain.
- [ ] Set up npm provenance, crates.io trusted publishing, signed binaries and checksums.
- [ ] M0 spike: confirm per-task clones perform on large repos, and publish the optional sandbox's support matrix.
- [ ] Legal check on shipping bubblewrap (LGPL) as a separate executable, and on the provenance of Codex's Seatbelt policies.
- [x] Spike DuckDB and tree-sitter on musl, and keep the index only if it helps in practice.
- [ ] Check the licence of @anthropic-ai/sandbox-runtime, and whether it can power the optional sandbox.
- [ ] Decide whether to offer Anthropic's official marketplace by default; for now it is added only by the user.
- [ ] Read Anthropic's commercial terms on competing products before launch.
- [ ] Confirm the first renderer: inline scrollback (proposed) or alternate screen.
- [ ] M0 reviewer spike: measure Haiku 5.5 on real commands for both stages, and try a low-latency decision model such as Jev, or a local model, for the fast filter. OpenRouter currently lists only a Jev router, so a direct, priced Jev model needs confirming first.

## Sources

- [Devin CLI: Fusion](https://docs.devin.ai/cli/fusion.md)
- [Cognition: Fusion in Devin CLI](https://cognition.com/blog/fusion-in-devin-cli) (vendor-reported)
- [GitHub Docs: Copilot Fusion](https://docs.github.com/en/copilot/concepts/models/copilot-fusion)
- [GitHub: Project HydraFusion](https://github.blog/ai-and-ml/github-copilot/project-hydrafusion-frontier-quality-via-multi-model-orchestration/)
- [The New Stack: GitHub debuts Copilot Fusion](https://thenewstack.io/github-copilot-fusion/)
- [Artificial Analysis: Copilot vs Claude Code](https://artificialanalysis.ai/agents/coding-agents/comparisons/github-copilot-vs-claude-code)
- [Artificial Analysis: Copilot Fusion's model pool](https://artificialanalysis.ai/articles/github-copilot-fusion-orchestrates-anthropic-and-openai-models-to-balance-performance-and-cost)
- [Artificial Analysis: Codex vs Devin Fusion](https://artificialanalysis.ai/agents/coding-agents/comparisons/codex-vs-devin-fusion-cli)
- [Anthropic pricing](https://platform.claude.com/docs/en/about-claude/pricing) and [OpenAI pricing](https://developers.openai.com/api/docs/pricing)
- [DuckDB: concurrency](https://duckdb.org/docs/2.0/connect/concurrency.html)
- [OpenAI Codex](https://github.com/openai/codex)
- [fusor-rs](https://github.com/fusor-rs/fusor)
- [Claude Code docs index](https://code.claude.com/docs/llms.txt)
- [Claude Code: plugin marketplaces](https://code.claude.com/docs/en/plugins/marketplace-reference.md)
- [Claude Code: permissions](https://code.claude.com/docs/en/permissions.md)
- [Claude Code: legal and compliance](https://code.claude.com/docs/en/legal-and-compliance.md)
- [Agent Skills specification](https://agentskills.io/specification.md)
- Local notes: `docs/specs/2026-11-06-harness-comparison.md`
- [Anthropic: effective harnesses for long-running agents](https://www.anthropic.com/engineering/effective-harnesses-for-long-running-agents)
- [Anthropic: Claude Code auto mode](https://www.anthropic.com/engineering/claude-code-auto-mode)
- [OpenAI: Codex auto-review](https://alignment.openai.com/auto-review/)
- [Cursor: self-driving codebases](https://cursor.com/blog/self-driving-codebases)
- [Claude Code: goal](https://code.claude.com/docs/en/goal.md)
- [AmPermBench](https://arxiv.org/html/2604.04978v1)
- [Cursor: worktrees](https://cursor.com/docs/configuration/worktrees)
- [Claude Code: worktrees](https://code.claude.com/docs/en/worktrees.md)
- [Claude Code: sandboxing](https://code.claude.com/docs/en/sandboxing.md)
- [Claude Code: terminal configuration](https://code.claude.com/docs/en/terminal-config.md)
- [Codex: sandboxing](https://learn.chatgpt.com/docs/sandboxing)
- [AGENTS.md](https://agents.md/)
- Local notes: `docs/specs/2026-11-06-gap-analysis.md` and `docs/specs/2026-11-06-design-review.md`
- [OpenRouter: prompt caching](https://openrouter.ai/docs/features/prompt-caching)
- [OpenRouter: provider routing](https://openrouter.ai/docs/features/provider-routing)
- [OpenRouter: zero data retention](https://openrouter.ai/docs/features/zdr)
