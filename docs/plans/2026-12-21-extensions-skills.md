# Lead skills

Part 1 of [extensions on demand](../specs/2026-12-20-extensions.md) adds local
skills to the lead in interactive and unattended sessions. A skill costs only
its listing until the lead selects it. Existing instruction files keep their
order and loading rules. Direct chat invocation, command files, shell execution
and other roles come later.

## Readers and selection

- Add `skills.rs` and `skills/header.rs` under `fusor-config/src`. The
  `SkillCatalog` owns the configured roots, trust boundary, visited directories, candidates and
  diagnostics. A candidate records its source, version, scope, directory,
  description, path filters, visibility, argument declarations, restrictions
  and informational metadata. Keep a failed candidate's place in precedence.
  Store no body or supporting file in the catalog.
- Read bounded regular Markdown files in place. Parse YAML strictly, including
  both list and space-separated permissions. Accept the standard directory
  name and description, and the compatible format's missing fields. Fall back
  to the directory and first nonblank line and fold usage guidance into the
  description. Reject malformed headers, mismatched names and unsupported
  guards. Report the source and reason. Skip reserved directories and reserve
  built-in commands.
- Use the existing home overrides and managed directory. After folder trust,
  walk from the starting directory to the project root. Discover descendants
  on the first successful file access there. Match globs relative to the
  declaration, confine nested entries to their subtree and stop at repository
  boundaries. Prefer managed, personal, then project definitions, nearest
  applicable directory first within a scope, then the native directory.
  Report both sources. Reject ties and keep disabled or broken winners from
  exposing a lower definition.
- Keep personal disables outside project control. Apply them immediately.
  Protect untrusted projects even via personal links. Respect excluded paths,
  login and secret protections, and reject escapes. Never write to the source
  directories. Wire discovery and redacted counts and diagnostics through the
  common launch path in `fusor-code/src/launch.rs`. Share the reader in
  `launch/skills.rs` with offline reporting in `config_cmd/skills.rs`.

## Fixed listing and on-demand access

- Add `fusor-agent/src/skill_index.rs`. Keep eligible names and redacted
  descriptions in a sorted map. Keep the budget and folder usage counts in
  `SkillIndex`. Append a single system block after the instruction
  files, with one escaped name and first sentence per row, sorted by full name.
  Move the cache marker to the last block. Use a fixed operation schema and
  position for the entire session, independent of installed names.
- Count serialized bytes including escaping and framing, rounding up at three
  bytes per token. Allow one percent of the window, capped at 2,000 tokens.
  Use the cap for an unknown window. Drop descriptions, then whole names, in
  increasing order of use in this folder, breaking ties by full name. Freeze
  counts at launch. Reserve space for the omission count and search hint.
  Search the entire eligible map without activating matches.
- Add `session/skills.rs` for search, invocation by name with optional
  arguments, relative supporting-file reads and retrieval by invocation id. Apply the
  current policy to every call and the ordinary file-read decision to every
  selected file. Keep named asks and denials, warn on generic matcher limits
  and never promote a named allow. Active `allowed-tools` add allow rules and
  `disallowed-tools` block, for the rest of the request, including later calls
  in the same reply. No field can change the caller's execution choices.
- Read and validate the selected body only on use. Expand plain text once
  in `skill_template.rs`. Return the skill's name, then place
  the redacted expansion once after all results, outside human text. Attach
  typed source, version and invocation metadata. Resolve references under the
  selected directory and check each one separately. Return bounded redacted
  data. Never execute scripts. Refuse shell substitutions before expansion in
  this part. Repository programs will still require separate approval by
  content hash when execution is introduced.

## History and recovery

Keep the launch listing and schema byte-stable. Explicit refresh and nested
discovery append only changes to history, spending at most one more listing
budget between compactions. Keep overflow searchable. New installs wait for
refresh or a new session.
Part 1 exposes refresh through the session API only. Part 2 adds the user-facing
refresh control.

Record a local snapshot of trust, source and version pairs, visited paths
and usage counts when discovery changes. Link it from the history record
without exposing it as a readable result. Track typed `SkillPlacement`
records separately from ordinary files in `skill_history.rs`, `rebuild.rs`
and `session/compaction.rs`. Restore lost changes within budget. Restore
whole expansions newest first within two percent of the window, capped at
4,000 tokens or the cap when unknown. Identify the rest by name and
invocation id. Never repeat the retained tail. The tool lists of active
skills survive compaction independently and end with a resume. On resume
check current trust and disables, recover the original listing and replay
saved redacted text. Recovery never executes a command or reads a body to
recreate an invocation. A recall adds allow rules only from the current
file, if its header is unchanged and the model may use it.

## Acceptance

Use local fixtures and scripted replies. Test both formats, malformed and
restricted headers, trust and link escapes, disabled and conflicting sources,
nested path changes and repository boundaries. Exercise overflow, search for
omitted names, permission refusal, activation, supporting reads and denied
substitutions. Compare serialized prefix bytes through use, refresh, summary
and resume. Inspect requests and logs for premature bodies, secrets, duplicated
tail entries, false human attribution and repeated execution.
