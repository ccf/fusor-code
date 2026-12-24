# Subagents as sidekick roles

Part 4 of [extensions on demand](../specs/2026-12-20-extensions.md) lets the lead start a
task in a role from a Claude Code [subagent][agents] file. It builds on
[lead skills](2026-12-21-extensions-skills.md), [chat](2026-12-23-extensions-chat.md) and
[skills for sidekicks and scouts](2026-12-23-extensions-sidekicks.md). Plugins, servers and
hooks come later. The code was read at `3ee6691b`, and again at `29dbd96f` for the change to
`allowed-tools` in PR 300.

`crates/fusor-policy` stays frozen. Nothing below needs a change there.

## What a person sees

- Files in `.claude/agents` and `.fusor/agents`, personal, managed and in the project root,
  are roles. "Have check-links look at the release notes" is enough. The lead names the role
  when it starts a task, and the task row shows it beside the model.
- The sidekick gets the file's text with its brief. The lead sees only names and first
  sentences, and no other task sees the text.
- A role can narrow what a task may do, never widen it. A role that can only read answers
  questions. One that can write still needs an acceptance command, a private copy, the
  checks, the lead's review and landing, like any edit.
- A role without a model or effort uses the sidekick's. One that names a model runs on it,
  and the start of the task says which model and which file chose it.
- A role that cannot run as its file says is refused before the task starts, with the reason.
- With no sidekick there are no roles. The lead does the work itself, and `/extensions` says
  why the roles are unavailable.

## Rules

### Files

- A file needs a `name` and a `description`. The name comes from the header, not the path,
  and has no colon. As in Claude Code, a file without a `name` is documentation. It is listed
  as skipped in `/extensions` and is not a launch warning.
- Order is managed, project, personal, and `.fusor` before `.claude` at each level. This
  differs from skills, where personal comes before project. Two files with one name in the
  same place are a tie, and neither is used. A broken or disabled winner keeps its place.
- Roles and skills have separate names, so `docs` can be both.
- Trust, links, excluded paths, size limits, secrets and refresh work as for skills.
- Malformed frontmatter, `hooks`, or a `tools` entry such as `Bash(git *)` withholds the
  role, because the limit could not be kept. A `disallowedTools` entry with such a pattern
  removes the whole tool, as in Claude Code.
- Managed settings can limit agents to plugins with `strictPluginOnlyCustomization.agents`.
  Fusor knows the key but nothing enforces it yet, for skills either. Step 1 honours it for
  roles, after checking its exact meaning in the public settings reference.
- `mcpServers`, `memory`, `omitClaudeMd`, `background`, `initialPrompt`, `color`,
  `Agent(...)` and tools that Fusor does not have are reported and give the role nothing. If
  no listed tool is left, the role is withheld.

### Starting a task

- `Delegate start` takes `role` beside `step` and `brief`. Without it nothing changes.
- The file is read from the live folder first, which tells whether `isolation: worktree`
  asks for a private copy. A private task then takes the project's file from its base
  commit, as it does for skills. A file that Git ignores is refused there.
- The claim records the role's name, source, version and any model it chose. The version
  covers the header and the body. Each attempt reads the file again and runs only if the
  version is the same. If it changed, is gone or was turned off, the task goes to the lead
  with the reason. It never goes on as an ordinary sidekick.
- A claim with a role is store schema 10. An older build would restart the task without its
  limits, so it refuses the store.
- `TaskReview rebrief` and `split` keep the role and take its file as it is then. To drop
  the role, the lead cancels the task and starts another.

### Text

- The body is a block of its own after the brief, before the task's skill list. It is
  redacted, framed like an instruction file, and never expanded, so `$ARGUMENTS` and shell
  substitutions stay as written. The system prompt and tool definitions are those of any
  task of that kind on that model, so roles share its cached prefix.
- The role's `skills` join the names in the brief. Only their list is sent. One that is
  missing is named to the lead and the sidekick, and the task goes on.

### Tools

- The role's list is checked at each call, whatever a skill in use allows. The role's `tools`
  is a limit and grants nothing, unlike the `allowed-tools` of a skill. It holds for the whole
  attempt.
- A skill's `allowed-tools` still lets a call run without a question in a role, as an allow
  rule in settings does. It cannot bring back a tool that the role leaves out, for the
  skill's own commands either, or allow an edit in `plan`. A skill's `disallowed-tools` still
  blocks.
- `Report` always works. So does `ReadStored`, which only reads the task's own cut output,
  unless the role excludes it. A role with `skills` can use `Skill`. If a role excludes
  `Skill` and the brief names some, the start is refused.
- `apply_patch` counts as `Write` when it creates a file and as `Edit` when it updates or
  deletes one. A list with `Edit` alone therefore updates files and creates none.
- `restrict_skill` in `agent/session/skills.rs` checks a patch as those calls and also under
  its own name. That is right for exclusions, so `disallowedTools: apply_patch` works. A
  role's `tools` must be checked only against those calls, or an OpenAI sidekick could not
  edit in a role that lists `Write` and `Edit`.
- A sidekick has no tool to delegate with, whatever its role says. A made-up call is denied.

### Modes

- At each call the decision is the stricter of the one in force and the same policy with the
  role's mode. `bypassPermissions` and `acceptEdits` therefore add nothing. `manual` means
  `default`. With no `permissionMode` there is one decision, as now.
- This holds for tools, `Skill`, the commands in a skill, and what `Grep` and `Glob` may
  return. All of them have to use one helper.
- A role with `default` in a session that bypasses questions asks again, and with `-p` it is
  refused. Claude Code lets the session's mode win there. The spec's rule is stricter.
- A mode switch in chat reaches private tasks that start later, as now. Running ones keep the
  mode they were claimed with, and the role's is applied on top of it in both cases.

### Questions and edits

- The brief's `kind` decides, and a role never changes it. An edit in a role that has neither
  `Write` nor `Edit`, or that has `permissionMode: plan`, is refused. A question in a role
  that can write stays a question.
- A question in a role gets the scout's read-only checks in a private copy too. Citations are
  checked and edits discarded as now.

### Model, effort and turns

- `inherit` or nothing takes the sidekick in use when the attempt starts. An alias or full id
  goes through the same resolver as `--sidekick-model`, with its environment overrides,
  prices, keys and plan checks. It is resolved once, for the claim.
- A plan stop refuses a role by the role's own provider, not the sidekick's.
- A change of the sidekick does not restart a waiting task whose role chose its model. It
  does not count as one that the change would free. None still closes delegation to all.
- `effort` is clamped to the model's range, as any effort is. `/effort` changes only roles
  that name none.
- `maxTurns` ends the attempt as a used-up budget, with what was done so far, and goes to the
  lead. Today the supervisor would treat that outcome as a crash and start over. An answer
  goes on with the same count, a new attempt starts a new one.

### What the lead is told

- Roles join the launch index after skills and commands, in the same budget. `Skill` search
  finds them and says to use `Delegate`. Asking `Skill` to load one is refused.
- The index and the `role` field are there only if the session began with a role and a
  sidekick. That choice holds for the session and its resumes. Roles found later are told in
  history with a hint, as skills are. A session without roles sends the same bytes as today.

## What `allowed-tools` changed

PR 300 landed on 2026-12-23, so nothing blocks these steps now. A skill's `allowed-tools` used
to be a limit. Now it adds allow rules while the skill is in use. For roles this means:

- `Limits` is gone. `Active` in `agent/session/skills.rs` holds a skill's allow rules and
  exclusions, and none of it limits a session to a list. Step 3 adds that for roles.
- `config/skills/header.rs` has two parsers. `rules` keeps a pattern such as `Bash(git *)` in
  one piece, and `names` refuses the whole field. Step 1 splits `tools` and `disallowedTools`
  with `rules`, then judges each entry as described under Files.

## Steps

Each is one pull request. The lead learns of roles in step 7, so nothing is offered before it
works. Paths are short: `config/roles.rs` is `crates/fusor-config/src/roles.rs`.

### 1. Read role files

`config/roles.rs` and `config/roles/header.rs`: `RoleCatalog`, with `Role` holding name,
source, scope, description, version, limits, mode, model, effort, turns, skills and
isolation. Share the YAML, list, link and trust helpers with `skills.rs`, not copies of them.
Add `agents.<name>.enabled` to the personal settings and to the keys that a repository may
not set in `config/settings.rs`. `fusor config` and its JSON list roles.

- Config, in `tests/roles.rs`: `roles_are_named_by_their_header_in_any_subfolder`,
  `a_projects_role_comes_before_a_personal_one`, `two_files_with_one_name_are_a_tie`,
  `a_broken_or_disabled_winner_exposes_no_other`,
  `a_limit_that_cannot_be_kept_withholds_the_role`,
  `a_denied_pattern_removes_the_whole_tool`,
  `an_untrusted_folder_supplies_no_role_even_through_a_personal_link`,
  `a_repository_cannot_switch_a_role`, `a_managed_limit_to_plugins_turns_roles_off`.
- Code: `config_lists_roles_and_why_some_are_skipped`.

### 2. Record the role of a task

`protocol/journal.rs`: an optional `role` on `TaskClaimed`, left out when empty.
`store/{journal,schema}.rs`: schema 10. `supervisor/{task,resume}.rs` keep it. Nothing writes
it yet.

- Protocol and store: `a_claim_without_a_role_reads_and_writes_as_before`,
  `a_claim_with_a_role_needs_a_newer_reader`.

### 3. Apply a role inside a session

`agent/task_role.rs`: `TaskRole`, given to a child session beside its `TaskSkills`, with the
role's list and exclusions. `agent/session.rs`: the body block, and one helper for the decision
of a call. The helper adds the skills' rules, takes the stricter of the two modes, then applies
the role's list and the skills' exclusions. `session/skills.rs` and `session/skill_shell.rs`
use it in place of their own calls to `with_skill_rules` and `restrict_skill`.

- Agent, in `session/tests/task_role.rs`: `the_body_follows_the_brief_and_not_the_prefix`,
  `a_task_without_a_role_sends_the_same_request`,
  `a_patch_is_judged_as_the_write_or_edit_it_is`,
  `a_skills_allowed_tools_never_bring_back_what_a_role_leaves_out`, for calls and for the
  skill's own commands, `a_skills_allowed_tools_skip_a_question_in_a_role_but_not_plan`,
  `a_skills_exclusions_hold_in_a_role`, `a_roles_tools_grant_nothing`,
  `report_and_stored_output_stay_available`,
  `the_stricter_mode_wins_for_every_pair_of_modes`,
  `a_roles_mode_covers_skills_their_commands_and_searches`,
  `a_role_cannot_delegate`, `the_turn_limit_ends_the_session`.

### 4. Questions in a role

`supervisor/roles.rs` resolves and checks a role. `tools.rs` accepts `role`, still without
describing it. `supervisor.rs` claims with it and loads it for each attempt, and `review.rs`
keeps it. An edit with a role is refused until step 5.

- Supervisor, in `tests/roles.rs`: `a_role_reaches_one_task_and_no_other`,
  `a_role_without_a_model_follows_the_sidekick`,
  `a_scout_reads_the_live_role_and_a_private_query_its_base`,
  `isolation_gives_a_question_a_private_copy_or_refuses_it`,
  `a_question_in_a_role_that_writes_changes_nothing`,
  `a_roles_citations_are_checked_live_and_at_the_base`,
  `a_changed_or_missing_role_goes_to_the_lead`,
  `a_resumed_task_keeps_its_role_and_limits`, `a_rebrief_and_a_split_keep_the_role`,
  `a_mode_switch_never_loosens_a_role`, `a_used_up_turn_limit_is_not_a_crash`,
  `no_sidekick_refuses_every_role`.

### 5. Edits in a role

`supervisor/roles.rs` and `admit.rs`: allow an edit whose role can write. The path after the
report does not change. The tests show that a role cannot step around it.

- Supervisor: `an_edit_in_a_role_that_cannot_write_is_refused`,
  `an_edit_in_a_role_needs_an_admitted_acceptance_command`,
  `a_role_edits_with_write_and_edit_or_with_patches`,
  `a_failed_check_starts_the_role_again_with_the_same_limits`,
  `the_lead_and_the_critic_review_an_edit_in_a_role`,
  `an_accepted_edit_in_a_role_is_merged_checked_and_landed`,
  `a_held_landing_waits_for_the_person_in_a_role_too`,
  `a_takeover_leaves_the_roles_limits_behind`.

### 6. A role's own model and effort

`code/launch.rs` gives the supervisor a resolver for a role's model, with the lead and
sidekick in use. `supervisor/{roles,sidekick,plan_access}.rs` use its answer. The result of
`Delegate start` and the task row name the model and its source. Until this step, a role
that names a model is refused.

- Supervisor: `a_role_runs_on_its_own_model_and_effort`,
  `an_unavailable_or_unpriced_model_is_refused_before_a_claim`,
  `a_role_sends_nothing_to_a_new_destination`,
  `a_forced_sidekick_refuses_another_model`,
  `a_sidekick_change_leaves_a_roles_own_model_alone`,
  `a_plan_stop_is_judged_by_the_roles_provider`,
  `an_effort_change_reaches_only_roles_without_one`.
- Code: `an_alias_in_a_role_resolves_like_the_sidekick_flag`.

### 7. Tell the lead

`agent/skill_index.rs` and `extensions.rs`: role rows, search and changes. `tools.rs`: the
`role` field, fixed for the session like the brief's `skills`. `rebuild.rs`: read both back on
resume. `prompts/delegation.md` stays as it is, so that a session without roles does too.

- Agent: `roles_share_the_listing_budget_and_overflow_to_search`,
  `loading_a_role_as_a_skill_says_to_delegate`,
  `a_refresh_appends_roles_and_keeps_the_prefix`,
  `a_resume_keeps_the_role_field_it_began_with`.
- Supervisor: `without_roles_the_lead_tools_stay_the_same`.
- Code: `a_lead_alone_hears_of_no_roles`, in chat and with `-p`.

### 8. Chat and the guide

`tui/extensions.rs`: roles by source with the switch and refresh, and the role in the task
row. `code/defaults.rs`: the saved switch. Launch counts roles. Update `docs/setup.md`,
`docs/roadmap.md` and `CHANGELOG.md`, with the new store schema.

- Chat: `the_extensions_screen_lists_and_switches_roles`,
  `a_task_row_names_its_role_and_model`.
- Terminal: `a_scout_and_an_edit_run_in_the_roles_the_lead_names`, from the files to the
  requests, the review and the changed file in the folder.

## Coverage of the spec's test list

| Spec, part 4 | Steps |
|---|---|
| Inheritance | 3, 4 |
| Explicit model and effort | 6 |
| Mode changes | 3, 4 |
| Patch limits | 3, 5 |
| Denied nesting | 3 |
| Citations | 4 |
| Checks, review and landing | 5 |
| A lead working alone | 4, 7 |

## Decisions

Settled by the owner on 2026-12-23.

1. **A role's model sends code only to destinations already in use**, those of the lead and
   the sidekick. Others are refused with the reason. A project file could otherwise choose
   where your code goes. Asking once in chat could come later, but `-p` would still refuse.
2. **A role that names a model you cannot run is refused.** Files with `model: sonnet` do not
   run on an OpenAI-only setup. The lead can start the task without the role.
3. **Managed policy and `--sidekick-model` force the sidekick model**, and a role that names
   another is refused. A model from settings or `/model` is a default that a role may replace.
4. **`rebrief` and `split` keep the role**, so limits are not lost by accident.
5. **A private question in a role is read-only.** It cannot run a test suite in its copy.
   Private questions without a role can still run commands there.
6. **The switch is `agents.<name>.enabled`**, in personal settings only.
7. **Within a project, only the `agents` folders in its root are read.** Claude Code reads each
   one from the working directory up to the root. Add the others if someone needs them.

[agents]: https://code.claude.com/docs/en/sub-agents
