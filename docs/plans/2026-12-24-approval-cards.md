# Approval cards and the terminal background

## Goal

Make the chat readable on dark and light terminals from its first frame.
When Fusor needs a decision, show what would happen, why it asks and exactly
what each answer allows. Part A covers the terminal, diffs and shortened text.
Part B changes the questions.

## Rulings

The approved pictures give the rows, styled runs and fills. These rulings win
where they differ, in particular for `n`. Leave the status rows, task rows
and start banner as they are apart from the shared styling and shortening.
The [status and cost plan](2026-12-24-status-rows.md) covers the reports.
Its checks for missing records and current delegation settings are for
display only. They must leave questions, answers and journal writes alone.
Keep `crates/fusor-policy` frozen. What it allows, asks or denies cannot
change. Keep the grants, project trust and journal entries unchanged too.
Never skip, ignore or weaken a test. Update an existing expectation only
where it pins wording, layout or a key transition changed here. Add a
dependency only if needed.

### Part A

1. **Ask once.** In raw mode, before the first frame of whichever comes first,
   chat or the first model screen, and before both the reader thread and
   first cursor query, expect a reply and write OSC 11 (`ESC ] 11 ; ? BEL`,
   or ST). A failed write or flush can still leave the query buffered.
   Give polling 200 ms, once per process. Skip this with colours off, either stdin or
   stdout off a terminal, a false `ask::can_ask(TERM)` or `TERM=linux`.
   Read only with crossterm's `event::poll` and `event::read` on that same
   thread. Keep every other event in order for the first reader through
   `Input`, just as if its thread had read it.

   Check the installed crossterm 0.29 source. It has no OSC parser. Expect
   `Alt+]` or Esc then `]`, followed by `11;rgb:hhhh/hhhh/hhhh`, then Ctrl+G,
   `Alt+\` or Esc then `\`. Accept one to four hex digits per channel and
   `rgba:` too. Drop late answers without recolouring.

   The terminal answers in order. Its first successful cursor reply after
   OSC 11 puts an end to the wait for a background reply. The Unix parser
   preserves byte order across reads. Crossterm's cursor filter puts all
   earlier key events back in the shared queue before returning the cursor.
   Immediately drain that queue through `Reports` with zero-time polls and
   reads, treating it as one batch with no `HOLD` expiry, including any
   prefix held before the cursor query. Keep ordinary typing in order.
   Finish before starting the reader or handing off to another screen,
   a hidden key prompt or another program. Release Escape at once from
   then on unless a cursor retry is still owed.

   If the cursor query times out, keep filtering until a cursor reply is
   seen or the existing cursor retry window ends. Complete cursor replies
   outside a cursor query are private to crossterm. Give back an ambiguous
   start after `HOLD`. Once `]11;` matches, never replay that prefix. Only
   consume a possible colour body. Return the first impossible key,
   including Ctrl+C, Enter or an Escape that does not begin ST. End an
   unfinished body after 500 ms without another byte. During cursor
   fallback keep the parser and its deadline across a change of screen,
   even for a prefix queued behind the last key of the old screen.
   Discard old typing, including held keys that might otherwise be
   replayed if the prefix turns out to be ordinary input. A resize
   passes through immediately. Keep the person's Escape, Alt+], pastes and
   cursor reports working even when both reports are due.

   Never change descriptor flags shared with the shell and stdout.
   An incomplete key can block inside crossterm, as it can in the
   cursor query that follows. The polling budget still limits which
   answers may set the palette.

   Use relative luminance for Dark or Light. An answer overrides `COLORFGBG`.
   Without an answer the background is Unknown. Keep the existing light
   accents if `COLORFGBG` suggests light, otherwise use dark accents.
   Unknown always uses the terminal's own dim and has no tints.
2. **Dim.** With true colour and a known background use grey `#8b949e` on
   dark or `#59636e` on light without the DIM modifier. Elsewhere keep
   `Modifier::DIM` and preserve the colours-off behaviour. Route all dim
   text through `Palette`, including rows kept before drawing.
3. **Diffs.** Remove the `└` corner. Start the right-aligned dim number
   field at column 2. Follow it with one space, a green `+`, red `-` or
   blank context sign, then the code immediately. Removed code is all red.
   Highlight added and context code. Preserve the source indentation,
   including on the first narrow row. Wrap under the first token where
   possible. Give up hanging indentation and then the margin if a whole
   grapheme needs the room. Measure wrapping, tint edges and padding by
   the cells Ratatui draws for each grapheme, across styled spans.
   Only true colour with a known background gets tints. Use `#12281d`
   for additions and `#331a1d` for removals on dark, `#dafbe1` and
   `#ffebe9` on light. Tint from the number through one cell past the
   longest drawn line of that diff, at most the window width, with one
   common edge. Leave context untinted. Follow the 03b edit at 100 columns
   and its 60-column and light variants.
4. **Shortening.** In `models::shorten`, `models::fit` and `tool_rows::fit`,
   end shortened text with one `…` at a word end, no preceding space.
   Cut inside a word only when the first word cannot fit. Measure by
   grapheme, keep span styles and check callers that supply a mark too.
   Keep the duration or unfinished suffix when a tool name has just one
   cell left. A mark alone in a name field keeps the field separator.
   A model or extension whose name has no room borrows a cell of the
   gap for its mark. Keep the extension type and status at 21 columns.
   A cut task id already marks the omitted title.
   Measure a path's tail and its final fit the same way so a leading
   mark never forces a second cut.

### Part B

1. **Card.** Follow the 03a command, 03b edit, 03c project command, 03d
   sidekick and follow-up views. On every row put a `▌` in `need` at
   column 0. Title bold in `need` at 2, command bold at 4, dim labels
   (Task, Why, From, As, Folder) at 2 with values and their continuations
   at 10. Answer keys bold in `act` at 2, text and continuations at 7.
   Separate title, command, facts and answers with blank barred rows.
   Leave a blank unbarred row above and below. With several questions put
   a dim `1 of 3` at the right of the title. Omit it for one question.
   Keep the bar, bold and underline without colour. Measure each styled
   grapheme as ratatui draws it throughout the card and its copy above.
   Make controls and bidirectional marks harmless in all supplied text.
2. **Height.** Ask for the needed rows through `wanted_height` as `/model`
   does. In a short window drop outside blanks, then inside blanks, then
   pack answers with one space after each key and a dim ` · ` between
   answers. Break only between answers, as in
   `y yes, once · a yes, and allow this ./deploy.sh all session · n no · Tab no, and why`.
   If still too tall, write the full card above and point to it from the
   compact card as today. Use the first nonblank command row there so
   indentation alone never takes its place. Insert the complete rows in
   chunks, including diffs and commands beyond 65,535 wrapped rows. Write one full copy
   for one resize, including when it would coincide with a history replay.
   When a notice does not fit, keep its beginning in view and include the
   whole notice in a fresh copy above.
3. **Command.** Break after top-level `&&` only where `split_commands`
   on both halves gives the same commands as on the whole. Otherwise
   keep the written command. Keep the command bold. Only in a chain,
   underline the part that caused the question when its location is
   certain. This also applies in the refusal and scope views and on the
   compact card. In Why, keep the short name (`git push`, `make`) bold
   and underlined even for a single command.
   Use the same name in Why and named coverage, except for the exact
   saved commands in ruling 8. Keep subcommands
   such as `git lfs push` and skip global options so `git -C . push`
   reads as `git push`. Skip known `git subtree` options and their values.
   Use the next word only if it is `add`, `merge`, `split`, `pull` or
   `push`. Show `git subtree push` for `git subtree -P src push` and
   just `git subtree` for `git subtree -qP crates push`.
   If the policy identifies a Git push but a wrapper
   or executable path hides the Git command in the short name, use
   `git push`.
   Build the explanation and the range of its name together. Keep
   newlines as separate rows.
4. **Keys.** Keep the guard against answering before drawing or while
   typing, for every key. Like Esc, `n` refuses immediately. No marked No
   or Enter step. Show `n    No`, packed as `n no`. Tab hides facts and
   answers and shows bold `No, because: ` with the field, a blank row and
   `Enter sends it · Esc goes back`. For a sidekick, `a` opens
   `Stop asking about this command`, then `❯ in t1 only` and
   `everywhere in this session`, a blank row and
   `Tab switches · Enter says yes · Esc goes back`. When Tab switches
   scopes, discard keys and pastes read before the redraw, even if
   delivered later. When only the session can benefit, say so in both
   answers and show only `❯ everywhere in this session`. Enter or a second `a` can
   confirm a scope only after the whole selected label has appeared in
   the live card. This includes the first task selection and any resize.
   While the label is clipped, show only Esc to go back and, if there
   are two scopes, Tab to switch. For the session alone, only Enter
   confirms. For the lead `a` answers immediately.
   Shorten the comment label until the field has space for a two-column
   character and the cursor. Follow the editor's
   character position even within `ｶﾞ`.

   Only plain or Shift-modified keys can answer a card, confirm a scope
   or send a reason. Ctrl+C keeps its usual effect throughout.

   Timestamp each key and paste as its read returns. Events drained during a
   cursor query keep the drain's timestamp. During a viewport rebuild, use
   the cursor drain from Part A to deliver queued input in order as
   typing before the frame finished. A newly visible card with no typing
   takes an answer immediately. Preserve typing and pastes read before
   the first card. While the answer choices wait for a pause, letters,
   Backspace and pastes keep editing the draft unless a picker or warning
   covers it. Enter cannot submit it. This lets the person finish a
   sentence even if another question takes the first one's place.
   A paste on a settled question also goes to the draft and leaves the
   answer keys active.

   When a card is withdrawn or answered, discard keys and pastes read
   from its first frame through the wait for the next drawable frame.
   This includes input from its reason field and scope picker. It cannot
   edit or send the draft or act on a dialog, menu, warning or popup
   underneath. Keep the interval even if the next queued card disappears
   before its first draw. Discarded input restarts the replacement
   question's pause whether or not it has been drawn. A reason field
   accepts typing and pastes as soon as it returns after a resize.

   Join only equal tool, input, folder, reason and details. When a caller
   joins or leaves, keep an open comment and its editing keys. On Esc
   from that comment, redraw the new choices and require the usual
   pause before accepting an answer. Return from the scope picker to
   the answers. Where keys change meaning,
   wait for both a redraw and the usual pause before rearming them.
5. **Command questions.** Use `The lead wants to run a command`,
   `The sidekick on t1 wants to run a command` or
   `The {name} skill wants to run a command`. A sidekick has a Task
   row with bold `t1` then ` · model · title`, taking the title from
   the panel's tasks when known. Shorten home in Folder (`~/src/orbit`),
   or say `Fusor's private copy for t1` in its own task folder.

   Offer `y` as `Yes, once` or, for several parts,
   `Yes, run the whole line once`. For the lead use `a` with
   `Yes, and stop asking about this command this session`, or for partial
   coverage, `Yes, and stop asking about this ./deploy.sh command this session. git push still asks.`
   For a sidekick with both scopes use `Yes, and stop asking about this command. You choose where.`
   Apply ruling 8 in both scopes. For unnamed coverage use
   `Yes, and allow each command on this line from now on this session. Some may still ask.`
   If both scopes help, let the person choose where. Keep the warning
   about omitted words and the caveat in the scope picker and packed
   answers. When a session grant stops the lead's question but the task
   still asks and cannot benefit on its own, offer only the session.
   Use `Yes, and stop asking the lead about this command in the project root this session. t1 will still ask.`
   Keep both effects in the packed answer, picker and transcript note.
   Tab says `No, and say why`.
6. **File edits.** In chat put only `src/retry.rs  +2 -1` (bold path,
   green and red counts) and the diff. Omit the question and any note
   about the change being above. In the live card use
   `The lead wants to change src/retry.rs`, Why
   `It edits a file in your folder. The change is above.`, Folder,
   `y Yes, make this change`, n and Tab. No `a`. Give the true cause
   for protected paths, paths outside the folder and other cases. Adapt
   the wording for new files and `apply_patch`. Take the preview at the
   first draw, after any cursor wait. Omit counts for an unavailable
   preview. Say “in your folder” only when the changed entry is inside
   it. For deletion resolve the parent directory because deleting a
   symlink removes the link itself. In the approval preview show the
   link and its destination without the target's lines or counts. Use
   the link's location for task deletions too. In doubt use the policy's
   sentence.
7. **Project commands.** Why says `This command comes from this project, and it is new or changed. Its output becomes part of the skill.`
   From gives the file. As gives the command as written only if it differs
   from what runs. Project approval covers the written command until
   its file changes. Policy checks each actual expansion independently.
   Never sample other argument values to predict a later decision.
   Judge the current expansion against the settings now in force,
   including reloads during the chat. Exclude task and session grants,
   including those inherited from the lead. A Bash rule from a settings
   file passed by flag directly under `/` looks like an exact grant.
   Exclude it too.

   Only for the lead, outside any task or takeover, when the settings
   alone allow this expansion, use
   `y Yes, and don't ask again until that file changes`. With placeholders,
   use `y Yes, and don't ask again until that file changes. Other values of $0 may still ask.`
   Name each placeholder once in first-use order, including in the
   packed answer. For a task, a takeover or any reliance on temporary
   permissions, use
   `Yes, and approve this project's command until that file changes.`
   Follow it with the same warning about named placeholders, or
   `It may still ask next time.` for a literal command. Keep the lifetime
   and warning together in the packed answer, even at 60 columns and 14
   rows, as in `y approve until file changes. Other $0, $1 values may ask.`
   No `a` for project approval alone. If policy also asks for any reason,
   Why gives both causes and `y` says `Yes, once` since the question can
   recur. Offer `a` where a lasting grant can help. When no
   project approval is needed, use the ordinary command question under
   the skill's title. Use “command” in place of “skill” for a command file.
8. **Reason and coverage.** Keep `ApprovalRequest.reason` unchanged for
   the reviewer, logs and headless output. Add structured data for cause,
   responsible command part and class, the skill's name, kind, file,
   written command and whether yes lasts, and the coverage of a lasting
   yes (nothing, all, named partial or unnamed). Keep these details
   informational. They may describe or hide a lasting choice but never
   decide whether to ask or grant. Redact all display strings together
   with the session scanner at the handoff to the approver. Cover the rule,
   command name, both lists of parts, skill name, file, written command,
   placeholders and policy reason for ordinary calls and skills alike.
   Redact the full explanation after the supervisor adds the live
   scout label, even if the label holds the only value to redact.
   Leave `home` intact. It is the path prefix used to shorten Folder.

   Derive it in `fusor-agent` with public policy functions and the exact
   policy that made the decision, including skill rules and overlay. Use
   `split_commands`, `denied_class`, matches in `policy.ask`, `is_read_only`
   and `policy.allow`. Cross-check against the policy reason. On disagreement
   or an unknown class use the policy's own sentence. Never attribute a
   cause it did not give. Give every class returned by `denied_class` one
   plain sentence. Use the specific push sentence only for plain pushes
   without options or refspecs starting with `:` or `+`. Otherwise say
   `git push always asks first. It can change a remote.` The examples are
   `git push always asks first. It sends your commits to a remote.`,
   `No rule of yours covers make, so Fusor asks you.` and
   `Your rule Bash(make *) asks about make.`

   Count the parts first. Above 256, hide `a` and build no overlay.
   Through 256, try `add_exact` on a throwaway `PolicyOverlay`. Hide `a`
   if it fails. Split the accepted line outside quoted words, keeping
   descriptor redirects intact. Check each part before and after the
   trial, even above the 32-part limit for names. A match alone cannot
   show that a question stops. Apply these rules to ordinary Bash calls
   and commands inside skills. Never change the real overlay.

   A. Offer `a` if the trial stops at least one question in either scope.
   Omit a scope that adds nothing or stops no question. Compare the
   session against `overlay.apply(&policy, None)`, without task grants
   or temporary skill rules. Check the task with its own grants too,
   even with identical allow lists. Use the more cautious wording of
   the two scopes. A new task rule can omit words even when the same
   rule already applies to the session.
   A rule already in this overlay with the same scope adds nothing,
   whether its part asks or runs. Compare the whole rule and scope with
   `overlay.grants()`. A settings rule can look identical, even down to
   its origin, and still disappear on reload.

   B. Name commands only when every part is identified on the displayed
   line, the saved rules keep all wrappers, redirects and prefix assignments,
   all names are distinct, both modes agree and no takeover folder gives
   temporary rights. Name a covered part only for Ask → Allow. Say
   “still asks” only for a Denied class or a person's ask rule that also
   holds for the lead. Check the whole line before promising all questions
   stop. Use unnamed coverage if a newly saved rule covers a part
   allowed only by settings. A part that is read-only on its own does
   not count.

   C. For one command or a line where every question stops, the card
   may name the exact saved command even when a rule drops words, such
   as `make lint` for `timeout 10 make lint`. Include every newly saved
   rule that differs from its part. Try the saved command as displayed
   on its own. Require Ask → Allow there too. If removing quotes changes
   the command or two names describe the same rule, use the warning in D.
   Keep the limits on distinct names, mode agreement and temporary rights.

   D. Otherwise keep the useful choice unnamed with `Some may still ask.`
   When a new rule drops something, say so in full and packed answers
   and in the picker, for example `Rules omit wrappers, redirects or assignments.`

   The supervisor's acceptance question in
   `admit.rs` treats it as a plain yes and must omit it. If any of this
   requires changing `fusor-policy`, stop and say exactly what requires it.
   Merge questions in `queue.rs` and other tools keep their content and
   answers in the new form. Their redesign is separate work.
9. **Task roles.** Explain the reason the session selected, including
   when only the role's permission mode raised the question. If the
   role excludes the tool, the call is refused without a card. Keep the
   full scrubbed list of extra permissions offered by a skill, including
   on the copy written above a compact card.

   For both Bash paths try the grant under the session and role modes.
   A repeat stops asking only if both allow it. Compare both decisions
   before and after the trial, even for unnamed parts. A session grant
   also reaches the lead without the role. Try it separately in the
   project root with the lead's current policy and session grants.
   Only promise that the lead stops asking while the task still asks
   when the whole line changes from Ask to Allow for the lead and
   still gives Ask in the task. Keep takeover grants unnamed.

   Project approval can outlast the task and apply to the lead and
   later tasks. Use the cautious wording in ruling 7 for every task.
   Even without a role override, a task can still have an older mode.

## Files

- Part A in `crates/fusor-tui/src` uses `lib.rs`, `tty.rs`, `background.rs`,
  `cursor.rs`, `ask.rs`, `models/first.rs` and `app.rs` for startup and
  input. Terminal setup needs only the `termios` feature of `rustix`.
- Check `palette.rs`, `render.rs`, `status.rs`, `diff.rs`, `tool_rows.rs`,
  `panel.rs`, `markdown.rs`, `banner.rs`, `highlight.rs`, `transcript.rs`
  and every other use of DIM or `.dim()`. Follow shortening through
  `models.rs`, `models/board.rs`, `models/menu.rs` and `extensions.rs`.
- Part B uses `fusor-agent/src/approval.rs`, `session.rs` and
  `session/skill_shell.rs`, `fusor-supervisor/src/admit.rs`, `approvals.rs`
  and `queue.rs`, and the TUI's approvals, app, panel, render and transcript code.
- Both parts have unit tests beside the code and real terminal cases in
  `crates/fusor-tui/tests/terminal.rs`. Extend related entries under
  Unreleased in `CHANGELOG.md` in the file's own voice as each part lands.

## Work in order

For each step write the failing tests first, see them fail, make the
smallest change that passes them and rerun the surrounding suite.

### Part A

1. Pin crossterm key sequences, split points, expiry, replay order and
   cursor interleaving. Extend `Reports` and test parsing and luminance.
2. Test the clock, skip conditions, both first screens and handoff to
   `Input` with scripted events and a real terminal. Add the once-only
   probe and carry its result and remaining input into the first reader.
   Test the cursor drain, delayed and failed cursor queries, failed writes
   and flushes, incomplete bodies and the handoff to a hidden key prompt.
3. Pin accent precedence, both greys and all fallbacks on stored and
   freshly drawn rows. Construct the palette before building styled rows
   and route every dim site through it.
4. Assert diff columns, wraps, highlighting and filled cells at both widths
   and in all colour modes. Lay out the code before measuring the common
   right edge and filling changed rows.
5. Test short widths, styled words across spans, wide and joined graphemes
   and callers that already elide. Share the cutting rule, check callers
   and update the changelog.

### Part B

1. Pin the original reason and decision for each class, rule, fallback
   and project cause. Add structured facts at the decision site. Test
   coverage with unchanged overlays, partial commands, both supervisor
   paths and grants that cannot last before wiring the callers.
2. Test top-level and quoted separators, ambiguous splits, newlines and
   controls. Build the safe command rows and corresponding Why emphasis.
3. Pin each role's title, facts, project variants and true choices, then
   build them from the facts. Test file edits in history and live before
   separating the diff from the question.
4. Test barred rows, columns, wraps, counts, no colour and every stage of
   height reduction. Implement full and compact cards for all questions.
5. Test every key before and after drawing and during typing. Implement
   immediate refusal, comment and scope views, then exercise the real
   terminal paths and update the changelog.

## Acceptance tests

- In unit and terminal tests answer dark and light, use BEL and ST, split
  after Esc, inside the prefix and inside the body, withhold the answer
  and send it late. Check the 200 ms limit, one query before cursor
  traffic, no leaked keys or late recolouring and ordered typing before
  and during the wait. Send the background reply before the cursor reply,
  even when split or late. Check that Enter and Escape typed together
  cancel the pending trust answer. Check Escape, Alt+], paste, resize,
  interrupted replies and cursor reports.
- Compare 100 and 60 columns, known dark and light, unknown with and
  without a hint, 16 colours and colours off. Check exact dim and diff
  cells, hanging wraps and a single word-end ellipsis. Cover a four-space
  indentation change at 13 columns, wide and joined characters, tool
  suffixes at 10 and 20 columns and names with no room on either screen.
- For Part B exercise single and queued questions at both widths and
  14 rows, then smaller. Check packed and overflow views, immediate No,
  both subviews, lead and sidekick grants, project files with and without
  placeholders, combined causes, edits, merges and other tools. Verify
  each promise against what actually asks again and compare reviewer,
  log and headless reasons byte for byte.
- Check a session that bypasses questions paired with a role that asks,
  and the reverse. Repeat a granted call and check the lead's permission
  without the role. Exercise a protected path that still asks, a line
  on which only some questions stop and a skill with a long offer.
- Check widened task grants, expired skill permissions, a semicolon
  list, both sides of the 32 and 256 part limits, a failed trial on a
  long line, stripped wrappers, repeated fetches, temporary permissions,
  Bash exceptions and redaction
  of every display field. Exercise joins and withdrawals in both
  subviews, a delayed cursor reply, queued Enter, stale previews, long
  commands and diffs, a clipped notice and a resize with pending history.
- Repeat a partially granted line in the same task and check that only
  the session remains on offer. Check quoted pipes with and without
  wrappers, and a Bash ask rule reloaded before a project command runs.
- With `make lint` already granted in t1, check both scopes for
  `timeout 10 make lint && touch marker`. Repeat as the lead with a
  session grant. Check a duplicate that still asks and a matching
  `--settings /rules.json` rule removed on reload. Keep useful grants
  unnamed for ambiguous names and partial coverage with a wrapper,
  redirect (including `2>&1`), assignment or unrelated quoted `&`.
  Try `a`, Tab and Enter together and across redraws. Check Backspace
  leaves the draft intact, and at 5 columns and 3 rows check that a
  clipped scope ignores confirmation but accepts Esc.
- At 24 columns and 3 rows switch to a clipped session label and check
  the key hints. Withdraw the picker with Enter or Backspace in flight.
  Check `timeout 10 time --version`, a duplicate stripped rule, a quoted
  separator in the stripped command and a settings-only grant after reload.
  Repeat a task's `cargo test` with a manifest outside both folders as
  the lead and as the task. Change the lead's mode during a task.
- Check the project wording after a takeover ends and when a task's
  mode differs from the lead's. Repeat a granted write after losing
  the takeover folder. Check the lifetime with a missing placeholder.
  Check that `touch $0` creates a file in bypass mode, that refusing
  `git log` leaves its command unapproved and that `cat $0` follows ask
  and deny rules for each argument.
- Approve `sort $0` with a file name, then pass `--output=result.txt`.
  Check that policy asks again, the written command stays trusted and
  the log keeps the original reason and arguments. Check two placeholder
  names at 60 columns and 14 rows, a literal command and an ask rule.
- Run formatting, workspace Clippy and test-rig Clippy with warnings
  denied, affected crate suites and the test-rig terminal suite on a
  machine with a terminal device. Check that the policy crate is unchanged.
