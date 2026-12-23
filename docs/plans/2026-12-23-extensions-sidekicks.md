# Skills for sidekicks and scouts

Part 3 of [extensions on demand](../specs/2026-12-20-extensions.md) lets a task use
skills and commands. It builds on [lead skills](2026-12-21-extensions-skills.md) and
[chat](2026-12-23-extensions-chat.md). Named roles, agent files, plugins, servers and
hooks come later.

## What a person sees

- The lead can name skills and commands in a task's brief. A sidekick or scout sees a
  short list of them, and of the skills whose `paths` match the brief's files. It loads
  one with `Skill` when it needs it. It cannot see, search or load any other.
- A name that does not exist, is off, or is kept for the person is refused with the
  reason before the task starts.
- Loading one in a task follows the same rules as the lead's own use. Without an allow
  rule for `Skill` it asks, as a task's question, and with `-p` it is refused.
- A query or scout is not offered one that needs a shell command. Naming it is refused.
- If a named one is gone when an attempt starts, the brief says which and why, and asks
  for it in the report.
- There is no new screen. `/extensions` switches apply to the next use in a task too.

## Rules

- `TaskBrief.skills` is a list of names, empty by default. The lead's tools describe it
  only in a session that began with skills the lead can use, so other prefixes stay as
  they were. A resume takes the choice from the session's logged prefix. A lead without
  the field in its tools hears of it with the first new skills.
- A claim with names is written as store schema 9. An older build would restart such a
  task without them, so it refuses the store.
- A name means the definition nearest to the brief's files, in their order, then to the
  project root. A skill of a folder that no file is in is refused by name.
- The list has a quarter of the usual budget for the model that reads it. Named entries
  are dropped last. It is a block of its own after the brief in the first message, so
  the system prompt never holds it. With nothing on the list there is no `Skill` tool
  either, and the request is what it was. Tasks with a list share one longer prefix.
- A private task reads the project's files from its base commit, as it does for
  `CLAUDE.md`, never from its checkout or the live folder. That text belongs to the
  code it works on, and neither the sidekick nor a later edit can change it under the
  task. A scout reads the live folder. Personal and managed files are read in place.
  A skill that Git ignores or that is a link is missing from the base, so naming it for
  a private task is refused.
- The files are read as they are when an attempt starts. One that is new since the
  session looked in its folder waits for a refresh or a new session, as for the lead.
  A task that restarts while a session is being resumed sees the files of that moment.
- Two Git processes read all the skills of a base: their sizes, then those that fit.
- Reading a personal or managed file for its owner's skill is not a read outside the
  task directory. `Read` rules and secret names still apply.
- The approval of a project's shell command is by content under the live project's
  name. The same text in a task's base needs no second yes. Other text does.
- What a skill allows or blocks holds until the sidekick's session ends, through an
  answer, a raised budget and a rate limit. A new attempt starts without it, and it never
  reaches the lead or another task. `Report` always works.
- Scouts, queries and plan mode run no shell substitutions. An edit task runs them in
  its checkout under its own `Bash` decision, and what they change is in its patch.
- Nothing a lead or sidekick writes is read as a typed command.

## Files

- `fusor-protocol/src/task.rs`, `fusor-store/src/{journal,schema}.rs`: the field and its
  version.
- `fusor-config/src/skills.rs`: `SkillCatalog::for_task`, which picks the entries and
  gives a reason for each name it cannot, and the approval under the live name.
- `fusor-agent/src/task_skills.rs`: what one attempt can use. The session's
  `skills.rs` and `skill_shell.rs` serve both roles.
- `fusor-supervisor/src/skills.rs` and `base_fs.rs`: the checks before a claim, and the
  files of an attempt. `admit.rs`, `review.rs` and `supervisor.rs` call them.
- `fusor-code/src/{launch,headless}.rs`: finds the skills before the supervisor starts
  and shares them with it.

## Tests

- Protocol and store: `skills_are_an_optional_list_on_the_brief`,
  `a_claim_that_names_skills_needs_a_newer_reader`.
- Config: `a_task_gets_the_named_entries_and_those_for_its_files`,
  `a_name_a_task_cannot_use_says_why`,
  `a_name_means_the_definition_nearest_to_the_briefs_files`,
  `an_approval_covers_the_same_text_in_a_copy_and_no_other`,
  `a_file_the_session_has_not_taken_up_waits_in_a_task_too`.
- Agent: `a_task_listing_takes_a_quarter_and_keeps_named_entries`,
  `a_task_loads_from_its_own_list_only`, `an_exclusion_leaves_report_alone`,
  `a_brief_is_never_a_typed_command`, `a_query_runs_no_command_of_a_skill`,
  `without_a_list_a_task_has_no_skill_tool`.
- Supervisor: `a_named_skill_reaches_one_task_and_no_other`,
  `without_skills_the_requests_and_tools_stay_the_same`,
  `a_bad_name_is_refused_before_anything_starts`,
  `a_private_task_reads_its_base_and_a_scout_the_live_folder`,
  `a_personal_skill_loads_without_a_read_question`,
  `an_edit_task_runs_substitutions_and_a_query_none`,
  `an_approval_for_the_live_file_covers_only_the_same_text`,
  `the_tools_of_a_skill_last_through_an_answer_and_end_with_the_attempt`,
  `unattended_tasks_ask_nothing_and_plan_mode_runs_nothing`,
  `a_name_that_is_not_the_tasks_is_no_question`,
  `a_restarted_task_keeps_its_named_skills`,
  `a_restarted_task_says_which_skill_is_gone`,
  `a_resume_keeps_the_prefix_whatever_became_of_the_skills`,
  `a_query_is_not_offered_a_skill_that_needs_a_command`,
  `the_skills_of_a_base_are_read_together_within_their_limits`.
- Terminal: `a_sidekick_loads_the_skill_its_brief_names`, the whole path from the files
  to the requests of two tasks.
