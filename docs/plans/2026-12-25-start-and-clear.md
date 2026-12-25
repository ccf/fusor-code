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
  gateway host. Use normal text for that sentence. Keep the private-copy
  explanation quiet and only say it when edits can use one. Count enabled
  skills and commands, with a blue `/extensions` link. Check sensitive
  text again as displayed, including joined and shortened text.
- Preserve launch questions, trust, plan and key notices, folder overrides,
  unavailable roles, missing history, cache warnings and resume reminders.
  Keep them separate from the comparison of the recurring start details.
- Draw the hint in an empty idle composer after launch or an answer. Let
  the real editor alone determine cursor position, messages and history.
  Drop the hint when space runs out or a question or work takes over.
  In a short window, use the room reserved for the answer to show the
  roles until the first key or paste. Keep the cursor on the same row.
- On `/clear`, draw one quiet rule across the window with `New chat` after
  two strokes and a space. Compare the new start details with the last
  displayed block in this run, independent of width and palette. Repeat
  changed details once, without the logo. Keep session transitions, pending
  work, configuration, charges, requests, records and unattended output intact.

## Files

- In `crates/fusor-code/src`, separate interactive start facts from the
  print report in `launch.rs`, `launch/origins.rs` and `launch/skills.rs`.
  Share the alias and host lookups from `carry.rs` and `critic/chat.rs`.
  Connect the successive chats in `tui_cmd.rs` and `prechat.rs`. Keep the
  detailed report available to the existing tests of both launch modes.
- In `crates/fusor-tui/src`, keep the wordmark in `banner.rs`, draw the
  block and rule in `start.rs` and `transcript.rs`, and paint the hint in
  `render.rs`. Use `lib.rs` and `app.rs` for opening and sizing the chat.
- Update `docs/assets/fusor-startup.svg`, its display expectations,
  affected terminal fixtures and the unreleased section of `CHANGELOG.md`.

## Tests

Start with failing examples. Check both approved widths, a 14-row window,
very narrow widths, wide glyphs and resizing. Check known light and dark
backgrounds, unknown background, 16 colours and no colour. Pin the final
picture against actual rows and retain the checks for a self-contained image.
Exercise overrides, key and plan accounts, repeated and distinct destinations,
gateways, private copies, extension counts, redaction and retained notices.
Check empty input, typing, work, questions, draft, history and cursor.
Exercise repeated clears, a changed block and a resume. Run both affected
suites offline, compile terminal cases, and check formatting and both lint
configurations. Leave the terminal runs for a real terminal.
