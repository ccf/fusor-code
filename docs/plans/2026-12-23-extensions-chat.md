# Skills and commands in chat

Part 2 of [extensions on demand](../specs/2026-12-20-extensions.md) lets a
person run local skills and command files by name, and see and switch them. It
builds on [lead skills](2026-12-21-extensions-skills.md). This first half
covers command files, `/name args`, the menu, help and `/extensions`. The
second half adds shell substitutions. Other roles, plugins, servers and hooks
come later.

## What a person sees

- Files in `.claude/commands` and `.fusor/commands`, personal and in the
  project root, are commands. `review/links.md` is `/review:links`. They take
  the header fields of a skill except `name` and `paths`, and share its trust,
  exclusions, limits and listing budget. At one scope and folder a skill comes
  before a command of the same name.
- `/name args` runs one as a new request. What was typed is the message. The
  expanded text follows it once, outside the person's words, with its source
  and version. The same permission check applies as when the lead uses it, so
  without a rule for `Skill` it asks first.
- During a turn it waits like any other message and is checked when the lead
  reaches it. A permission question keeps the keys and the draft waits. Plan
  mode keeps its limits. Restrictions of a skill already in use hold until the
  request ends. A refused one returns to the input line with the reason, and
  nothing of it is sent. It starts no request, lifts no restriction and does not
  count as something the person said. A landing result that was already
  waiting in an idle chat can still reach the lead then.
- Built-in commands always win, and the skill's entry says so. An entry with
  `user-invocable: false` is only for the lead. One that the lead may not call
  can still be run by the person. An unknown name offers the nearest one and
  `/help`. A path or other text after a slash is still refused in chat and still
  sent with `-p`.
- The menu lists built-in commands first, then the others with their arguments
  and description, cut to the width and to the free rows. `/help` gives them
  their own section.
- `/extensions` groups entries by source and shows what is on, off, overridden,
  skipped and why, or left out of the lead's list. Space switches one for this
  person in `~/.fusor/settings.json`. `r` reads new and changed files.
- With `-p`, a prompt that starts with a known name runs it. It needs an allow
  rule for `Skill`. An unknown name is sent as text, as before. On a resume, a
  name added since the session started is refused until a refresh.

## Files

- `fusor-config/src/skills.rs` and `skills/header.rs`: a kind for each entry,
  the command walk, lookup of a typed name, the state of every definition, and
  switches that admit no new file. Saved catalogs of skills keep their format.
- `fusor-agent/src/extensions.rs`: one catalog shared by the session and the
  chat, with redacted text prepared on change, so that no key press reads a
  file. The lead hears of changes with the next message, after the history.
- `fusor-agent/src/session/skills.rs`: typed use. It shares the decision,
  expansion, restrictions and history record with the lead's call. Only text
  from the person is looked at, never events or model output.
- `fusor-tui/src/extensions.rs` and `commands.rs`: the screen, menu and help.
- `fusor-code`: the saved switch, `fusor config` and the reason under `-p`.

## Tests

- Config: `command_files_are_named_by_their_folders_and_read_like_skills`,
  `skills_and_commands_share_one_precedence`,
  `a_built_in_name_wins_and_the_listing_says_so`,
  `command_files_stay_in_their_folder_and_only_at_the_project_root`,
  `a_switch_is_taken_up_without_admitting_new_files`,
  `a_resume_keeps_a_commands_place_and_name`,
  `a_resume_names_what_was_added_since_until_a_refresh`.
- Agent: `a_typed_command_follows_the_message_once_and_keeps_the_prefix`,
  `a_refused_command_sends_nothing_and_the_session_waits`,
  `a_typed_command_asks_like_the_leads_own_call`,
  `only_the_persons_messages_run_commands`,
  `a_refused_message_leaves_the_running_request_and_its_restrictions_alone`,
  `only_an_accepted_command_counts_as_said`,
  `a_typed_command_survives_a_summary_and_a_resume`,
  `an_unattended_prompt_runs_a_known_name_and_sends_an_unknown_one`.
- Chat: `every_built_in_name_is_reserved`,
  `skills_follow_the_built_in_commands_in_the_menu`,
  `the_extensions_screen_switches_and_refreshes`.
- Terminal: `a_skill_and_a_command_run_from_the_menu`, a whole path from the
  files to the request that the model receives.

## Second half: shell substitutions

A body with a substitution is refused until then, before anything is sent.

- A personal body runs its substitutions through the shell tool, with its
  permission check, limits, sandbox and redaction. A project's body first needs
  approval by content hash, kept in the trust store under `SkillCommand`. A
  changed body asks again.
- The question shows the source and the exact commands. A template cannot
  supply its own approval, and arguments never become shell text unquoted.
- Every substitution finishes before the message is sent. If one is refused or
  fails, nothing is sent and the text returns. Unattended runs never ask.
- The saved expansion is replayed on resume and after a summary. No command
  runs twice.
