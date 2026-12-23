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
  and version. Typing the name is the approval, so no question comes for `Skill`
  itself, in `dontAsk` mode either. A deny rule, a switched-off entry and a
  restriction in use still refuse it. An explicit ask rule still asks, and
  `dontAsk` mode then refuses. The lead's own calls ask as before.
- Ask and deny rules also cover the name in the forms `Skill(ship:*)`,
  `Skill(review:*)` for a folder and `Skill(skill:ship)`, which the matcher reads
  as tests of a parameter. If the text before the colon is none of these and no
  parameter or folder has that name, the question comes and names the rule.
- During a turn it waits like any other message and is checked when the lead
  reaches it. A permission question keeps the keys and the draft waits. Plan
  mode keeps its limits. What a skill already in use allows or blocks holds until
  the request ends. A refused one returns to the input line with the reason, and
  nothing of it is sent. It starts no request, ends no skill's use and does not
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
  expansion, tool lists and history record with the lead's call. In a chat the
  decision gets one more allow rule, for `Skill`, which is never kept. Only text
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
  `typing_a_name_is_the_approval_for_it`,
  `an_ask_rule_still_asks_about_a_typed_name`,
  `a_rule_with_a_colon_still_covers_a_typed_name`,
  `only_the_persons_messages_run_commands`,
  `a_refused_message_leaves_the_running_request_and_its_skill_alone`,
  `only_an_accepted_command_counts_as_said`,
  `a_typed_command_survives_a_summary_and_a_resume`,
  `an_unattended_prompt_runs_a_known_name_and_sends_an_unknown_one`.
- Chat: `every_built_in_name_is_reserved`,
  `skills_follow_the_built_in_commands_in_the_menu`,
  `the_extensions_screen_switches_and_refreshes`.
- Terminal: `a_skill_and_a_command_run_from_the_menu`, a whole path from the
  files to the request that the model receives.

## Second half: shell substitutions

### What a person sees

- `` !`git log --oneline -5` `` at the start of a line or after a space, or a
  block that opens with ```` ```! ````, runs before the text is sent. Its
  output takes its place. It works the same for `/name`, `-p` and the lead's
  own call.
- Each command is an ordinary `Bash` call. It shows in the chat, and asks if
  no rule allows it. The question shows the command with its values, the
  folder, and the skill or command and file it comes from.
- A command that the file's own `allowed-tools` covers runs without a question.
- Any other command that a project supplies also needs approval once. The same
  question covers both. Yes approves it until the file changes.
  A script that the command runs is not covered.
- If one is refused, fails, times out or is stopped with Esc, nothing is sent.
  The reason names the command, and the message returns to the input line. For
  the lead the reason is the result of its call.

### Rules

- Only the original body holds substitutions. Arguments, paths and output are
  never read for more. Any exit code but zero is a failure.
- A value enters a command as a quoted word, and `$ARGUMENTS` as one quoted
  word for each of its words. It has to be a separate argument of a command,
  because after an assignment or a redirect its second word would name a program.
  So a loop over `$ARGUMENTS` is refused, and `set -- $ARGUMENTS` before a loop
  over `"$@"` works instead. A missing name adds nothing. The parser behind
  the permission rules has to see each value as text of a plain word.
  Otherwise, as inside quotes or a here-document, the body is refused.
- Plan mode runs none, not even one that only reads.
- Before the first command runs, all of them are checked. A deny, a
  `disallowed-tools` of this or an active skill, a secret in the command or a switch
  that is off stops the whole body. Each one is decided again when its turn
  comes, in the folder the last one left.
- An approval is a hash of the project root, the file's path, header and body,
  and the command as written. Any change to the file asks again. Arguments are
  not part of it, because a new one would ask forever. They can only be quoted
  words, and the permission rules judge the full command each time. Personal
  and managed files need no approval, nor does a command that the file's own
  `allowed-tools` covers, all but parts that only read.
- A run without a person refuses a command that has no rule or no approval, and
  names what is missing. `dontAsk` mode refuses one without an approval too.
- Output is labelled as data and redacted. All outputs of a body share the size
  limit of one result, and the rest can be read with `ReadStored`. The log
  holds the finished text, so a resume, a summary or a recall runs nothing.
- A new request starts before its first command, so a review sees what the
  command changed. If the message is refused, that start stays for the next
  request, whose review then shows what the refused one left behind. A resumed
  review lists the commands too. Two gaps remain: such changes are not reviewed if
  the session ends first, and a resumed review does not list a refused command if
  the lead answered a landing in between.

### Files

- `fusor-agent/src/skill_template.rs`: finds commands and quotes values.
- `fusor-agent/src/session/skill_shell.rs`: checks, asks, runs and records them
  through the lead's `Bash` path in `session.rs`.
- `fusor-config/src/skills.rs`: the hash and the two switches.

### Tests

- Agent: `a_value_where_quoting_is_unclear_is_refused`,
  `the_argument_text_is_refused_where_only_one_word_fits`,
  `commands_fill_in_the_body_before_the_message_is_sent`,
  `a_projects_command_is_approved_once_until_its_file_changes`,
  `a_projects_command_that_its_own_list_covers_runs_without_a_question`,
  `one_question_covers_the_approval_and_the_call`,
  `a_typed_projects_command_asks_one_question_and_runs_nothing_before_it`,
  `a_loop_over_the_words_runs_once_for_each`,
  `each_command_takes_the_ordinary_bash_decision`,
  `later_uses_read_the_log_and_run_nothing`,
  `an_unattended_run_names_the_missing_rule_or_approval`,
  `a_review_sees_what_the_commands_of_a_request_changed`,
  `a_landing_after_a_refused_command_keeps_its_changes_for_the_next_review`,
  `a_resumed_review_lists_the_commands_that_ran_before_the_message`.
- Terminal:
  `a_projects_shell_substitution_asks_once_and_fills_in_the_request`.
