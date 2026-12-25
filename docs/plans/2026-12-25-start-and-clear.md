# Starting and clearing a chat, 25 December 2026

## Rulings

Limit the change to items 14 and 18 in the interactive chat. Keep the logo,
its motion and its existing display preferences. Put the version and home-relative
folder together. Leave a blank row before the three roles and another before
the destination sentence. Start the text in column three. Align by display
width, wrap between words and give up padding before losing information.

- Show each active model and who pays. Keep explicit flags, environment
  choices and project model files beside the role, including an explicit off.
  Leave ordinary setting sources, the path supplied with `--settings`
  and detailed model routes in `/status`. Keep the flag itself beside the role.
- Name distinct recipients in role order, including the critic and any
  gateway host. A custom endpoint replaces the provider URL. Name the host
  and port first and identify the configured service in parentheses. Fusor
  cannot tell where the gateway forwards a request. Use normal text for the
  sentence. Keep the private-copy explanation quiet and only say it when
  edits can use one. Keep the shorter sentence at startup. In the
  Delegation row of `/status`, say that scouts read the folder as it is
  and that delegated edits use a private copy when available.
- Count enabled skills and commands, leaving out empty categories. Hide the
  row when neither is on, unless an extension was skipped or needs attention.
  Then say `Check /extensions` and keep the reason. A personal off switch
  alone needs no warning. On `--continue` and `/resume`, restore the
  session's catalog before displaying or remembering the counts.
- Check text for secrets after formatting, joining, shortening and wrapping.
  Replace terminal controls and direction marks in notices. Give launch
  diagnostics a quiet vertical line on every wrapped row so a rejected
  value cannot pass for a role or a destination. Put file problems before
  the roles at every size. For more than three, show two one-row previews
  and the number left. Keep all current file problems in `/status`, even
  on a quiet clear. When the window cannot hold the opening, put counts and
  notices above the roles and destination. In a resumed chat, count the
  replayed conversation too, and keep it above the notices. Rows moved up
  stay there. Decide the order on the first draw even if a key or paste
  ends the animation and restores the full input area. Before the first
  key or paste, shrink the input area before scrolling the opening. For
  a change of height alone, replay only if the window got shorter and
  the rows above the actual input area would lose a role or destination.
- Preserve launch questions, trust, plan and key notices, folder overrides,
  unavailable roles, missing history, cache warnings and resume reminders.
  Keep them separate from the comparison of the recurring start details.
  Remember each informational notice across the run. On `/clear` show only
  new wording, even when the roles change. Always show questions, answers,
  current-session limits, recovery reports and outstanding work. Keep
  repeated notices out of the output between chats. If launch fails, retain
  the explanations that would otherwise have appeared in the chat.
- Before resuming a sidekick that can start paid work immediately, show
  the roles, payers, destinations, applicable project cost settings and
  plan credit and budget notices. Keep them in the reopened chat too.
- Draw the hint in an empty idle composer after launch or an answer. Let
  the real editor alone determine cursor position, messages and history.
  Drop the hint when space runs out or a question or work takes over.
  In a short window, use the room reserved for the answer to show the
  roles until the first key or paste. Keep the cursor on the same row.
- When `/clear` closes a chat, say `Starting a new chat…` on the error output
  if it is a terminal. Fill the row, so that anything the launch prints
  starts on the next one. Erase the line before a question or the new
  chat, and leave it above the reason when the launch fails.
- On `/clear`, draw one quiet rule across the window with `New chat` after
  two strokes and a space. Omit the block only if it matches the last
  opening and still described the chat when it ended. Compare active
  roles and payers and enabled extensions, ignoring pending switches,
  width and palette. Repeat changed details once, without the logo.
  Keep session transitions, pending work, configuration, charges, requests,
  records and unattended output intact.

## Files

- In `crates/fusor-code/src`, separate interactive start facts from the
  print report in `launch.rs`, `launch/origins.rs` and `launch/skills.rs`.
  Route early warnings through `launch/notices.rs`. Keep rejected critic
  values separate from the session report in `critic.rs` and its test
  fixture in `launch_plan.rs`.
  Share the alias and host lookups from `carry.rs` and `critic/chat.rs`.
  Connect the successive chats in `tui_cmd.rs` and `prechat.rs`. Keep the
  detailed report available to the existing tests of both launch modes.
- In `crates/fusor-tui/src`, keep the wordmark in `banner.rs`, draw the
  block and rule in `start.rs` and `transcript.rs`, and paint the hint in
  `render.rs`. Use `lib.rs` and `app.rs` for opening and sizing the chat,
  and clear the row a question starts on in `ask.rs`.
  Count restored extensions in `extensions.rs` and show delegation details
  and the full warnings in `commands/report.rs`.
- Update `docs/assets/fusor-startup.svg`, its display expectations,
  affected terminal fixtures, the launch and rendering tests and the
  unreleased section of `CHANGELOG.md`.

## Tests

Start with failing examples. Check both approved widths, a 14-row window,
very narrow widths, wide glyphs and resizing. Check known light and dark
backgrounds, unknown background, 16 colours and no colour. Pin the final
picture against actual rows and retain the checks for a self-contained image.
Exercise overrides, key and plan accounts, repeated and distinct destinations,
gateways, private copies, extension counts, redaction and retained notices.
Check empty input, typing, work, questions, draft, history and cursor.
Resume a chat in windows that can and cannot hold it. Type during the
animation on a 60×24 resume. Check the visible roles and destination
after shrinking from 40 rows to 24 or 25 at 60 columns and to 20, 21
or 22 at 100 columns. Check 60×30 to 60×26 and one visible opening
after 60×30 to 60×14 and back. Check the starting line before a chat,
a question and a failed launch, and with the error output redirected.
Exercise single and mixed counts, an empty catalog, skipped files,
repeated clears, changed notices, a changed block and a resume. Check
saved and temporary model changes, a refused project endpoint and
oversized project diagnostics. Exercise an unsaved critic change followed
by two clears, project cost changes before restart, a folder permission
notice with ten malformed rules, a resize from 100×24 to 60×14 and
commands added or removed while a chat is closed. Check the delegation
sentence in the live scout terminal case. Run both affected suites offline,
run the scripted terminal cases where a pseudoterminal is available,
and check formatting and both lint configurations.

## Deferred

- Interactive startup requires a terminal on stdin and stdout but writes
  advance disclosures to stderr. With stderr redirected, paid sidekick work
  can resume before the chat shows the roles, destinations and costs.
- Shrinking a new chat to 11 rows before the first key can hide the Lead
  row although it would fit.
- Shrinking until the notices move above the roles, then growing the window
  a lot before the first key, can show the opening twice in a terminal that
  gives its history back.
- `Starting a new chat…` is erased before the last steps of the launch. If
  those are slow or fail, it is already gone. It can also stay behind when
  the window gets narrower during a slow launch.
