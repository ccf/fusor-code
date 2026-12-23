# Claude Code-format extensions on demand

**Status** Proposed, 2026-12-20. Code references are to `26207cfc`.
Here `config/paths.rs` means `crates/fusor-config/src/paths.rs`, and likewise for other crates.
The links beside each format give the public description as of 2026-12-20.

## What changes

Type `/release Friday` in a trusted project. The lead gets your release notes skill
and can ask for its template. If it needs an issue, it looks up the relevant tool from
your tracker plugin. If it delegates the reference check, only the sidekick gets the
checker's instructions. Until then, all the lead saw was a short index.

Loading everything would spend context on every installed extension for every task.
An unused extension costs at most its share of the index. Using one can take an extra call.

Use one harness in chat and `-p`. The lead can work alone, with either a sidekick or a
[critic][critic], or with both. No extension turns a role on. With no sidekick, keep the
work on the lead. A critic gets its review material alone. Defining a critic as a
subagent could come later.

Today Fusor loads the `CLAUDE.md` hierarchy, imports and rules, adding nested instructions
and matching rules as paths are touched (`config/instructions.rs:1–19,61–129,277–349`).
Keep that behaviour. The chat lists built-in commands (`tui/commands.rs:117–163`).
Fusor drops `enabledPlugins`, `hooks` and `mcpServers` from settings. Only permission
rules and mode stay live in Claude settings after import
(`config/settings.rs:127–134,1437–1439,1509–1513,1556–1564`).

## Where to look

Read files in place. Never write to Claude Code's directories, settings, records or
`~/.claude.json`, even through a link. Use `CLAUDE_CONFIG_DIR` and `FUSOR_HOME` for the
two home directories when set. Use Fusor's managed directory, `/etc/claude-code` on
Linux or `/Library/Application Support/ClaudeCode` on macOS (`config/paths.rs:10–55,175–183`).

In the table, **personal** means `~/.claude/` and `~/.fusor/`. **Project** means
`.claude/` and `.fusor/` under the trusted root, with the extra walk for skills below.
**Managed** uses the same relative directories as personal unless specified. Fusor's
extra locations are optional. No copying or conversion is needed.

| Content | Personal, project and managed | Inside an enabled [plugin][manifest] |
|---|---|---|
| [Skill][skills] | `skills/<name>/SKILL.md` | `skills/<name>/SKILL.md` |
| [Slash command][skills] | `commands/**/*.md` | `commands/` or manifest entries |
| [Subagent][agents] | `agents/**/*.md`, including subdirectories | `agents/` |
| [Plugin][loading] | Personal install records under `plugins/`. Also accept explicitly selected local directories in `plugins/` at each scope | No nested installs |
| [Marketplace][markets] | Only sources added by the person, recorded under `~/.fusor/plugins/`. A project or managed file can suggest one | No additions on load |
| [Hook][hooks] | `hooks` in settings or in skill or agent frontmatter | `hooks/hooks.json`, manifest or frontmatter |
| [MCP server][mcp] | `~/.claude.json` and project root `.mcp.json`. Fusor also accepts `~/.fusor/mcp.json`, `.fusor/mcp.json` and `managed-mcp.json` in the managed directory | `.mcp.json` or manifest |

Walk [skills][skills] from the starting directory up to the root. Discover nested ones
when a read or edit first reaches their directory. Apply `paths` globs relative to the
declaring project. Keep nested entries in their subtree. For a clash use the nearest
applicable directory. Do not cross into another repository.

- Reserve built-in chat commands. Managed definitions come first. For skills and commands
  prefer personal, project, then plugins. A personal command can replace a project's skill.
  For [subagents][agents] prefer project, personal, then plugins. MCP has its own order.
- At equal scope and distance prefer Fusor to Claude, then a skill to a [command][skills].
  Choose a whole definition and show both sources. Reject ties. A disabled or broken
  winner stays unavailable so another program cannot quietly take its place.
- Use the [settings order][settings] for declarations, including managed settings and
  drop-ins, `--settings`, trusted local and shared settings, then personal settings.
  Read `.fusor/settings.local.json` before `.fusor/settings.json` and the corresponding
  `.claude` file just after each (`config/settings.rs:1090–1097,1219–1254`). Honour the
  trusted repository's models, effort, level and rules.
- Add narrow exceptions to the live Claude inputs for [plugin selections][loading],
  [hook declarations][hooks] and [`disableSkillShellExecution`][permissions]. Treat them
  as extension content. Leave the one-time defaults import alone. Keep
  `skills.<name>.enabled` and `plugins.<name>.enabled` personal as in [settings][settings].
  A disabled name vanishes from completion, search and dispatch. A folder cannot override
  a personal disable or supply a person's approval.

Report unsupported fields and components with source and reason. Skip unknown descriptive
keys. If a restriction cannot be enforced, withhold the entry or block the guarded action.

## What goes into context

**At launch.** Read the headers and keep paths, versions and approvals locally. Put one
sorted index after the lead's instruction files. Mark the final system block for caching.
Only these entries go into the index.

- Skill and command names and short descriptions for entries the model can invoke.
- Sidekick role names and short descriptions when delegation is available.
- Tool names grouped by MCP server that passed the checks below.

No plugin manuals, supporting files, hook text, role bodies, server instructions or
per-tool schemas. Keep the same few operations in the same order for the session.
Fusor's prefix includes both system blocks and tool definitions
(`agent/prompt.rs:30–104`, `provider/prefix.rs:44–50`, `tools/registry.rs:15–35`).
Changing either mid-chat would break reuse even if all previous messages stayed the same.

**Proposed limits.** Give the combined listing one percent of the model window, up to
2,000 estimated tokens. Use the cap if the window is unknown. Count escaped text and
framing with `agent/size.rs:7–23`. Start with the first sentence of each description.
Drop descriptions in order of increasing use in this folder, using counts fixed at launch.
Then drop whole names in that order. Break ties by dropping plugin entries first, then
by full name. Reserve room for an omission count and a hint to search. Never split a name.
Keep display order by kind and full name. Search the whole eligible list even when a name
did not fit. `Skill` can list matches for skills and roles without activating them.

**During the session.** Freeze the launch list. A new install waits for the next session
unless the person refreshes in `/extensions`. On refresh, nested discovery or a new
server connection, append only changed rows to history. Allow one listing budget in total
for changes between compactions. Excess entries stay searchable. Leave earlier messages
and the cached prefix byte for byte the same. A new session can have a different prefix.
Block disabled or revoked entries at once.

**On use.** `Skill` reads the selected body. Return its name and append the expanded
instructions once after the results, as for nested files (`agent/session.rs:1795–1842,1960–1977`).
Record the source, version, invocation and redacted expansion separately from the person's
words. A command in a human message can count towards approval of a delegated check
(`supervisor/admit.rs:123–181`).

**After compaction.** Track extensions separately from the instruction files Fusor
reattaches today (`agent/session/compaction.rs:391–470`, `agent/rebuild.rs:252–287,416–430`).
Keep the launch index. Restore changes lost in the summary within the listing budget.
From the summarised part restore active bodies whole, most recently used first, within
two percent of the window up to 4,000 estimated tokens. Use the cap for an unknown window.
Summarise the rest by name. Let `Skill` retrieve saved text by invocation id. Never duplicate
the retained tail. Keep restrictions in force independently. Search again for lost tool
definitions. On resume recheck trust and use the saved redacted records. Never rerun
a command or server call to recover text.

## Skills and slash commands

Read Markdown with YAML frontmatter. [Agent Skills][standard] requires a `name` matching
the directory and a `description`. Accept `allowed-tools` as text or a list, with
patterns. Show `license`, `compatibility` and `metadata` as information. For [Claude
Code skills][skills] also accept missing fields. Use the directory name and first
nonblank line as fallbacks. Fold `when_to_use` into the description. Skip the reserved
`synced` and `anthropic-skills` directories. Reject malformed frontmatter so a lost
restriction cannot enable a skill.

Use [the same fields][skills] for a command except `name` and `paths`. Name it from
the file, so `commands/review/links.md` gives `/review:links`. Map [inline plugin
commands][manifest] from `source` or `content`, `description`, `argumentHint`, `model` and
`allowedTools`. Check files relative to the plugin. Keep inline content out of the listing.

| [Field][skills] | What Fusor does |
|---|---|
| `disable-model-invocation: true` | Exclude from the model's index and searches. Refuse model calls even by exact name |
| `user-invocable: false` | Hide from the chat menu and refuse direct invocation. If both routes are closed, say so |
| `argument-hint`, `arguments` | Show the hint in `/help` and completion. Bind argument names in declaration order |
| `allowed-tools`, `disallowed-tools` | The first lists allow rules that hold while the skill is in use, for the rest of the request or attempt and for the skill's own commands. Lists of several skills add up. Unlisted tools follow the ordinary rules. An entry that Fusor cannot use grants nothing and is named to the person. A skill turned off meanwhile grants nothing more. A recall of an earlier use grants only what the file lists then, and only if the model may use it. With `allowManagedPermissionRulesOnly` in managed settings only managed files grant anything. The second blocks what it lists in the same span |
| `model`, `effort` | Keep the caller's choices so an inline skill cannot switch models or change spending |
| `context: fork`, `agent`, `background` | Report an unused agent choice. Defer forks and background skills until they have a task brief and budget |
| `hooks`, `shell` | Scope hooks to the invocation. Run only supported Bash substitutions. Reject other shells instead of guessing their meaning |

The model calls `Skill` with a name and optional arguments. In chat `/name args` takes
the same route, but typing the name is the approval for `Skill`. Ask and deny rules
still apply, and `-p` still needs an allow rule. Only the literal request counts as
human input. Never run a slash command from model or extension text. For an unknown or ambiguous name offer `/help`.

For [substitutions][skills], `$ARGUMENTS` gives the original argument text. Split quoted
words without evaluating them. Use zero-based `$ARGUMENTS[N]` and `$N` and substitute
`$name` for a declared argument. Supply the current skill directory, Fusor session id
and project root for `${CLAUDE_SKILL_DIR}`, `${CLAUDE_SESSION_ID}` and `${CLAUDE_PROJECT_DIR}`.
Append unused argument text when the template has no argument placeholders. For example,
`/release Friday` turns `Draft notes since $0` into `Draft notes since Friday`.

Recognise [shell substitutions][skills] like `` !`cmd` `` only in the original template.
Quote all substituted values, including paths, as literal words. Refuse ambiguous quoting.
Check the command before running it. Insert bounded, redacted output as labelled data.
Never expand again. Stop and explain any refusal, failure or timeout.
Resolve requested [references and assets][standard] from the skill directory. Check each
read. Reject escapes. Listing a `scripts/` directory never runs a script.

## A subagent is a sidekick role

For a [subagent][agents] require a name without a colon and a description. For example,
the lead can start the active step with `role` set to `check-links` beside `step` and
`brief` in `Delegate start`. Omission gives the ordinary sidekick. Resolve the definition
before admission and pin it for the attempt. Give only that sidekick the Markdown body
as role instructions alongside its usual instructions and the brief. No parent history.

This uses the existing lead-only delegation route in place of the separate `Agent`
operation in the [architecture][architecture]. Keep routing advice, the active-step and
sensitive-work checks, acceptance checks, denials and time and spending limits
(`supervisor/tools.rs:315–420`, `supervisor/admit.rs:40–119`, `protocol/task.rs:186–249`).

| [Field][agents] | What Fusor does |
|---|---|
| `model` | Missing or `inherit` takes the configured sidekick. Resolve an alias or full id for this attempt under the usual provider, access, price and account rules. Show the choice and source before sending. Refuse an unavailable choice or a conflict with a forced model |
| `effort`, `maxTurns` | Use the role's requested effort within the model's range, otherwise the sidekick's. A turn limit can only shorten the task |
| `tools`, `disallowedTools` | Accept comma or YAML lists. Inherit the task's tools, intersect with any list, subtract exclusions. Check `apply_patch` creates as `Write` and updates and deletes as `Edit` (`tools/apply_patch.rs:72–82`) |
| `permissionMode` | At every call take the stricter of the current decision and one with the requested mode. Combine `plan` and `dontAsk` this way too. No bypass or new grants |
| `skills`, `mcpServers`, `hooks` | Select eligible skills and servers by name for the task. Never preload bodies or start inline servers. Apply agent hooks only to that attempt |
| `isolation: worktree` | Require a private copy even for a query. Decline if none is available |
| `Agent(...)`, `background`, `initialPrompt`, `color` | No nested delegation. The supervisor schedules work, the brief supplies the task and chat identifies the role |
| `memory`, `omitClaudeMd` | No separate persistent memory here. Keep the normal instruction hierarchy in force |

Keep `Report` outside extension tool lists so the sidekick can finish. Ordinary rules
still apply. A read-only list, including Bash without write tools, makes a query. Use the
[live scout][sidekick] or a private query for a proposed change. Check citations and
discard query edits. Never upgrade a question to an edit. Edits need write tools, a
private copy and an admitted acceptance command. Otherwise the lead keeps the edit.
Keep the lead's review, checks, merge queue, holds and landing
(`supervisor/supervisor.rs:2275–2335`, `supervisor/queue.rs:1–24`, `supervisor/landing.rs:1–22`).

**Each attempt gets its own index.** Today the supervisor reads the base tree, sets one
sidekick model and effort and turns compaction off (`supervisor/supervisor.rs:1914–2026`).
Use that base for private tasks and the trusted live root for scouts. Add optional
`skills` and `mcpTools` name lists to the brief, empty by default. Include eligible
skills and commands named in the brief or role and skills matching the brief's paths.
Offer only permitted MCP tools named in the brief and allowed by the role. Hide other roles.
Keep search within this set. Allow a quarter of the usual listing budget. In the first task
message keep the index and role body separate from the typed brief (`agent/session.rs:1237–1246`).
Load skills as for the lead. Apply the same replay rule if tasks gain compaction.

Apply the scout's read-only checks to all queries and whenever `plan` applies, including
on the lead. Allow text skills and permitted reads. Exclude shell substitutions, plugin
programs and MCP. Generic tool rules cannot tell whether an MCP call writes. A guard
that cannot pass the read-only checks blocks its action.

## Plugins and marketplaces

**Already installed.** Read [install and marketplace records][loading] in
`~/.claude/plugins/installed_plugins.json` and `~/.claude/plugins/known_marketplaces.json`.
Resolve `name@marketplace` to the recorded install for this scope under
`cache/<marketplace>/<plugin>/<version>/`. Check identity, version and containment.
Use only records that can be resolved unambiguously. Report an unfamiliar record or a
missing copy. Never guess the newest directory, repair the records or fetch on launch.
Prefer the same id installed in `~/.fusor/plugins/`.

Read [`enabledPlugins`][loading] booleans by id. A personal `plugins.<name>.enabled`
overrides the Claude choice. Prefer a full id to a short name. A short enable needs a
unique match. Honour managed restrictions and personal disables. Leave unselected
plugins off. If two enabled ids claim one prefix, keep both inactive until the person
picks one in `/extensions`. Use [`plugin:component`][manifest] throughout, for example
`/docs:release` and `docs:check-links`.

**Contents.** Read the optional [`.claude-plugin/plugin.json`][manifest]. Require its
`name` when present, otherwise take the installed name and standard layout. Accept
kebab-case names without path separators, `@` or `:`. Show version, display name,
description, author, licence and links. Load skills, commands and agents first. Defer
MCP to part 7 and hooks to part 8. Block guarded actions even before hooks are supported.
Require paths starting with `./` that stay inside the plugin even after resolving links.
Add `skills` to the default, replace `commands` and `agents` when specified, and merge
`hooks` and `mcpServers` with the defaults.
Ignore a root `CLAUDE.md`. Installing a plugin must never add instructions to every turn.

Resolve [`${CLAUDE_PLUGIN_ROOT}`][manifest] to the pinned copy. Point
`${CLAUDE_PLUGIN_DATA}` to `~/.fusor/plugins/data/<id>/`. Leave `userConfig` and
`${user_config.KEY}` unavailable until Fusor can collect private values. Skip components
requiring them. Report `engines` for Claude Code without claiming a compatible version.
Ignore `defaultEnabled` and `network` as grants. Leave channels, language servers, output
styles, workflows and experimental components off. They need facilities outside this design.

**New installs.** The person adds a [marketplace][markets] by path, repository or HTTPS
URL. Read [`.claude-plugin/marketplace.json`][marketref] as data. Require `name`,
`owner.name` and `plugins` with a `name` and `source` per entry. Resolve local sources
under `metadata.pluginRoot` when supplied. Show descriptions, tags, categories and versions.
Never follow `extraKnownMarketplaces` automatically. Ignore ranking, renames and removal
requests. Only the person can change the installed set.

Start with relative directories, then `github`, Git `url`, `git-subdir` and `archive`
sources from the [marketplace format][marketref]. Honour a ref and verify any pinned
commit or archive digest. Require a digest for archives. Check paths before extraction.
Refuse `command`, `npm` and header helpers because installation could run code. Defer
private headers and `strict: false` entries needing component definitions from the
catalogue. Require declared dependencies to be installed and enabled explicitly.
Never add another marketplace to satisfy one.

Use [manifest version, then entry version, then commit or archive digest][marketref].
Record the exact source and content digest too. Stage and validate under `~/.fusor/plugins/`.
Only update on request and when the version changes. Keep the old copy on failure.
Pin each session to one version. If it disappears or the bytes change, stop using it
until reviewed. For Claude installs offer a separate Fusor install of that id.

## MCP servers

Read [`mcpServers`][mcp] by name. After managed entries use the current project's local
entry in `~/.claude.json`, project `.mcp.json`, personal `~/.claude.json`, then plugin
entries. At each scope prefer Fusor's `mcp.json`. Accept a project map in the personal
file keyed by full path. Read only server declarations from Claude's file. Ignore
[trust records][permissions] and hosted connectors. Never reuse another application's login.

**Local first.** For stdio servers accept [`command`, literal `args` and `env`][mcp].
Reject changes that restore secrets or redirect program lookup. Check every start.
Only repository servers need [per-server approval][permissions] before launch or discovery.
Show source, command, arguments, directory and environment names. Give each task its own
connection and directory. Stop at task or session end, cancellation or revocation.

**Remote next.** Start with [`type: "http"`, `url` and `headers`][mcp] over HTTPS. Defer
`sse` and `ws`. Check destination and account before connecting. Bind repository approvals
to both. Refuse redirects elsewhere. For all servers reject embedded secrets and expand
[`${VAR}` and `${VAR:-default}`][mcp] only for permitted non-secret variables. Only the person
can bind credentials to a server. Supply them privately at connection, with separate OAuth
sign-in for remote access. Keep them out of arguments, other programs, prompts, logs and config output.

**Search before use.** Get names from connected servers for the launch index. If a listing
also returns definitions, keep those outside the prompt. [Tool search][mcp] is always on.
Ignore `alwaysLoad` and `anthropic/alwaysLoad` to preserve the index budget.

1. `ToolSearch` accepts a server, name or words. Search eligible names, fetch the matching
   descriptions and input schemas and return only the matches that fit. Offer more by
   page. Include relevant server instructions only with a match. Never truncate a schema
   into a different one.
2. Use a fixed `McpCall` with the chosen name and arguments. Accept only offers made to
   this role in this session. Check the server identity, schema and arguments again.
   Expire offers on disconnect, changed definitions or removal from context. Require a
   fresh search. This gives the model the selected tools without changing the fixed list.
3. Resolve `McpCall` in the session before checking, displaying and recording the actual
   `mcp__server__tool` and arguments. A search or wrapper grant never authorises a call.
   The registry and its permission aliases take static names (`tools/lib.rs:443–455`,
   `agent/session.rs:2015–2070`). Use simple names directly. Encode qualified plugin
   servers reversibly with a reserved prefix and hex digits. Show the exact rule.
   Reject collisions, wildcards and embedded `__` in names.
4. Bound the response before decoding. Use the 64 MiB command output storage limit and
   `output.capChars` for text. Mark omissions and offer `ReadStored` for retained overflow.
   Refuse oversized messages and unsupported binary content. Keep returned data in
   untrusted-data envelopes (`tools/cap.rs:15–31`, `agent/session.rs:2115–2160`).
   Time out within the task deadline. Never repeat a call of uncertain outcome.

## Hooks

Start with synchronous [command hooks][hooks]. Read `hooks` by event, then each group's
`matcher` and `hooks` list. Use settings order, then plugin, role and active skill order.
Run `type: "command"` entries in file order with `command` and any literal `args`.
An absent matcher applies to all. Start with exact tool names and alternatives such
as `Bash|Edit`. A hook's own check and execution cannot trigger another hook.

Map [events][hooks] to the current loop (`agent/session.rs:1178–1240,1600–1646,1896–2150`).
Treat a hook that can block an action as a guard. Only notices may fail and let work continue.

| Event | When it runs and what a block does |
|---|---|
| `SessionStart`, `SessionEnd` | After trust and before the first request, and once at shutdown. A failed start guard stops launch. An end hook cannot keep a session open |
| `UserPromptSubmit` | Before accepting a person's message, including steering. Return a refused prompt to the person |
| `PreToolUse` | Before the final permission decision. Return a blocked call as a tool error |
| `PermissionRequest`, `PermissionDenied` | Before an approval question, or for notice after a refusal. A hook can deny the request. It cannot answer for the person |
| `PostToolUse`, `PostToolUseFailure` | Before showing results or registering pointers for `ReadStored`. Withhold both on a block. Explain that the action already ran |
| `Stop` | Hold the draft even without a critic. Check before review or release. Return a block reason to the lead within turn and spending limits. Stop on a repeated block |

Run [`PreSkillShellCommand`, `SubagentStart` and `SubagentStop`][hooks] before a
substitution, before a sidekick starts and before accepting its report respectively.
Defer other events, including worktree management, until their timing and effects can be
matched. Skip `http`, `mcp_tool`, `prompt`, `agent`, `async`, conditional `if`, other
shells and custom `onFailure` handling. These need separate access, scheduling or failure
rules. Treat an unsupported matcher or handler on a guard as a failed guard.

Send [JSON on standard input][hooks] with `session_id`, `cwd`, `permission_mode` and
`hook_event_name`. Leave `transcript_path` empty to keep private history out. Add the
redacted prompt for submission or `tool_name`, `tool_input`, `tool_use_id` and any
available result or error for a tool event. Keep standard error separate. The ordinary
command runner closes input and joins the output streams (`tools/bash.rs:581–583`).
Hooks and local servers need separate pipes with the same permission checks.

- On [exit 0][hooks] read a JSON object if supplied. Exit 2 blocks with the redacted
  error text. Report other exits as errors. Honour `continue: false` and `stopReason`
  by stopping work. Show `systemMessage` and respect `suppressOutput` for routine text.
  `decision: "block"` uses `reason` for submission, a result or stopping.
- In [`hookSpecificOutput`][hooks] require the matching `hookEventName`. Take
  `permissionDecision` and `permissionDecisionReason`, or `decision.behavior` for a
  permission request. Deny wins. An ask requires a person. Defer and allow leave the
  normal check in force. Ignore and report `updatedInput`, mode and permission rewrites.
  Cap `additionalContext` at `output.capChars` and label it as instructions for the lead.
  For workers and `-p` accept only restrictions.
- Honour [`timeout` in seconds][hooks] up to 600 seconds and the remaining task time.
  Use the same ceiling if omitted. Give all end hooks together 1.5 seconds. Stop the
  group on cancellation or timeout. An unavailable, malformed, refused, failed or timed
  out guard blocks its action until the person resolves it. A notice only reports failure.

## Trust and permissions

Before Fusor trusts the folder, load no project extensions and run no extension programs
there, including through a personal link, plugin, flag or local entry in a home file.
The trust question can still inspect permission changes. Apply this to `-p`, resume and
`fusor config` too. Keep the checks for changed rules, excluded paths, secret files
and stored logins (`config/accepted.rs:41–74`, `config/fs.rs:1–15`, `code/config_cmd.rs:26–80`,
`policy/evaluate.rs:4090–4177`). Bound reads to regular files under the declared roots.
Supporting-file reads check that the resolved file is inside the skill's directory but
do not try to stay consistent if another process running as the same user replaces
files with links during the read.

Tell the person at trust time and in `/extensions` that **extension instructions guide
the model just as `CLAUDE.md` does**. They cannot override the person's request or the
permission rules (`crates/fusor-agent/prompts/lead.md`). Escape names, tags and controls.
Separate instructions from command output, server results and reports. Scan and redact
metadata, bodies, supporting files, schemas, substitutions and results before display,
storage or sending, including across output chunks. Refuse a command or schema if redaction
would change its meaning. Keep the final scan for known secrets on every model request
(`agent/scanning.rs:19–91`, `agent/session.rs:2215–2227,2264–2296`).

**Running programs.** The personal switches `extensions.skillShell`, `extensions.hooks`,
`extensions.mcp` and `extensions.pluginBin` default to `true`. A `false` value prevents
execution. Honour [`disableSkillShellExecution`][permissions] too. On every substitution,
hook, local MCP start or plugin command, apply the acting role's ordinary `Bash` permission
check to the actual expanded command and directory.

| Source of the extension or plugin selection | Separate approval |
|---|---|
| Personal or managed extensions and plugins the person installed or enabled themselves | None. Treat them like the person's own commands |
| Commands in a skill or command that its own `allowed-tools` covers | None after folder trust, as in Claude Code |
| Other programs of project `.claude` and `.fusor` skills, commands, agents and hooks, project MCP servers including `.mcp.json`, and plugins the repository enables or suggests, even from a personal cache | After folder trust, approve each program by content hash on first use |

For repository programs show the source, program, directory and purpose. Hash the root,
source, version, effective declaration and executable content. Reuse `Hook`, `McpServer`
and `SkillCommand` with distinct hashes for substitutions and plugin helpers
(`config/trust.rs:133–156,451–476`). Recheck on use. Changes require fresh approval. In
`-p` refuse repository programs that need approval and lack it, and explain which
approval is missing.

Append each enabled plugin's [`bin/`][manifest] to the end of the shell's `PATH` so existing
commands always win. Record the directories added in order. For repository plugins resolve
names in that order and expose only approved helpers in the session's `bin/`. Check explicit paths too.

Keep cancellation and the filtered environment without provider keys (`tools/env.rs:47–72`).
Deny unanswered questions in `-p`. Programs run with the person's rights and can change files.
Refuse runs that require the unavailable sandbox (`code/launch.rs:789–805`).

**Keep `fusor-policy` frozen.** Check `Skill` and `ToolSearch` like other tools, including
chat activations. Check file access as `Read`. Apply deny, ask, allow and the ordinary
mode on each call. With no matching rule a new tool normally asks. A `/name` that a
person types in chat counts as an allow rule for `Skill` in that one decision. MCP
rules already take an exact name, `mcp__server` or `mcp__server__*`. Broad `mcp__*` works for ask and
deny only (`policy/evaluate.rs:1039–1090,4725–4751`, `policy/rule.rs:110–138`).

The generic matcher cannot grant [`Skill(name)` or `Skill(name *)`][skills]. A plain
name in an ask or deny matches every skill. A colon can turn the name into a parameter
test. Warn about both, keep existing asks and denials and enforce named restrictions
too. Never turn a named allow into a bare `Skill` grant. Exact native support needs a
`Skill` case in `policy/evaluate.rs` and name and argument matching in `policy/rule.rs:366–388`.
Hooks and named roles require no policy change.

## What the person sees

Show counts and failures at launch in chat and on standard error in `-p`. For example,

    Found 6 skills, 2 subagents, 1 plugin and 2 MCP servers.
    .claude/agents/links.md skipped. Missing description.
    issues from .mcp.json needs approval before it can start.

`/help` lists commands and argument hints. `/extensions` shows versions, sources, overrides,
omissions, failures, pending approvals and added directories by kind. Offer refresh, disable
and revoke. `fusor config` and its JSON explain choices offline without starting programs.

    skills.release.enabled      true      ~/.fusor/settings.json
    plugins.docs.enabled        true      ~/.claude/settings.json (enabledPlugins)
    extensions.pluginBin        true      built-in default
    mcp.issues                  pending   .mcp.json

Use `fusor plugin marketplace add <source>`, `list` and `remove <name>` to manage sources.
Use `fusor plugin install <name>@<marketplace>`, `list`, `validate`, `enable`, `disable`,
`update` and `uninstall` for plugins. Show origin, version and proposed changes before
install or update. Save switches and records only in Fusor's home.

## Build order and tests

1. **Lead skills.** Test both formats, trust, collisions, nested paths, malformed headers,
   overflow, `Skill`, supporting reads and denied substitutions. Check identical prefix bytes
   through use, refresh, compaction and resume. No early bodies, secrets or repeated commands.
2. **Chat.** Add commands and direct skill invocation. Test `/help`, personal overrides,
   both visibility switches, quoting, substitutions, refused calls and fake approval text.
3. **Sidekicks and scouts.** Check task filtering, private and live roots, read-only limits,
   separate histories, retries and a query with no matching skills.
4. **Named roles.** Test inheritance, explicit model and effort, mode changes, patch limits,
   denied nesting, citations, checks, review, landing and a lead working alone.
5. **Installed plugins.** Test selections, namespaces, path rules, ambiguous records and
   a read-only Claude home. Compare launch and config sources. Check recorded `PATH` order,
   an existing command winning and a repository enabling a plugin from a personal cache.
6. **Install and update.** Start with a local marketplace. Test remote sources separately,
   bad digests, path escapes, missing dependencies, interrupted updates and session pins.
7. **MCP.** Test local cleanup, search, schemas, rule names, output cuts and prefix stability.
   Then test remote accounts, redirects, credentials and revocation. Check that repository
   servers cannot connect before approval.
8. **Hooks.** Test event order, inputs, conflicts, exits, timeouts, unavailable guards,
   recursion, cancellation and Stop limits. Repeat refusals unattended and on a sidekick.

Test all four features on by default and off individually, plus `disableSkillShellExecution`.
Expect only ordinary checks for personal and managed sources and personally chosen plugins.
Test repository approval, reuse, changed content and an explained `-p` refusal. Test launch
and every run in all role combinations, including a denial after approval.

Alongside the [critic][critic] and [sidekick work][sidekick], use separate files and tests
for readers and indexing in 1, arguments in 2, filtering and roles in 3–4, plugins in 5–6,
transports in 7 and event translation in 8. Coordinate `config/settings.rs` and
`code/{launch,headless}.rs` with both, and chat, prompts and history with the critic.
Join 3–4 to `protocol/task.rs` and `supervisor/supervisor.rs` after critic and scout changes.
Share command lifetime handling with the sidekick work before connecting 7–8 to the loop.

## Open decisions for the owner

1. **Should folder trust alone suffice for repository programs?** Yes for commands that
   a skill's `allowed-tools` covers. Keep approval by content hash for the
   rest. A later checkout can change what runs in an already trusted folder.
2. **Lift the policy freeze for named skill rules?** Keep the freeze. Revisit exact
   matching if people need unattended access to just one skill.
3. **Refresh automatically on installation?** Keep refresh explicit so a running session
   sees new instructions only when requested.
4. **How much room for the index?** Start with the proposed one percent. Compare missed
   matches and extra searches with a larger listing before raising it.

[standard]: https://agentskills.io/specification
[skills]: https://code.claude.com/docs/en/skills
[agents]: https://code.claude.com/docs/en/sub-agents
[manifest]: https://code.claude.com/docs/en/plugins-reference
[loading]: https://code.claude.com/docs/en/plugins/loading.md
[markets]: https://code.claude.com/docs/en/plugin-marketplaces
[marketref]: https://code.claude.com/docs/en/plugins/marketplace-reference.md
[hooks]: https://code.claude.com/docs/en/hooks
[mcp]: https://code.claude.com/docs/en/mcp
[permissions]: https://code.claude.com/docs/en/permissions
[settings]: 2026-12-19-settings.md
[architecture]: 2026-11-12-fusion-architecture.md#claude-code-format-support
[critic]: ../plans/2026-12-19-critic.md
[sidekick]: 2026-12-19-sidekick-everywhere.md
