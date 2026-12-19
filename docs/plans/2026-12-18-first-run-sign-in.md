# First run, sign in and stay in Fusor

**Base** — `866a03b10ea81db7d090ff78f293539c7bf0b783`

**Specs** — [First run](../specs/2026-12-17-first-run.md), sections 1, 2
and 6, and [ChatGPT sign-in](../specs/2026-12-15-chatgpt-sign-in.md),
sections 1 to 3 and 7 to 9. The first three parts cover the notice,
the browser and a bare launch. Setup follows separately. Together they
cover [step 5, later parts 1 and 2](2026-12-18-chatgpt-sign-in-step-5.md#later-parts).

Run `fusor` once. Answer the trust question if it comes up. Choose
ChatGPT or paste one provider's key. Choose what to run if Fusor needs
to ask. With a pair available, pick defaults or leave them for later.
The chat opens in that terminal.

Paths such as `launch.rs` and `chatgpt/flow.rs` start at
`crates/fusor-code/src/`. Paths starting with a crate name start at
`crates/`. All line numbers refer to the base above. In the screens,
`<url>` stands for the whole sign-in URL on one line.

## Decisions for the owner

1. **When to ask.** Recommend the first new chat of a bare `fusor` only.
   Any key or a usable sign-in is enough to skip the screen. One working
   provider should cost no extra keystrokes. Keep the question about a
   missing model separate. Leave launches with arguments, including
   `--trust`, and later chats alone.
2. **A sign-in that needs repair.** With no keys, offer the same screen
   for an ended grant, a missing client or missing plan usage. Show the
   reason. Recommend letting the person sign in again there. Keep the
   chosen payer and every refusal on a direct OpenAI role. A damaged
   record or an incompatible setting still needs its own remedy. Part 3
   gives the cases.
3. **Enter starts sign-in.** The owner chose to mark ChatGPT first.
   A mistaken Enter can open a page. It cannot save a first account or
   its tokens. That takes a fresh choice at the unmarked account question
   (`login.rs:48-68`, `chatgpt/flow.rs:503-556`). Keep the quiet second
   between screens. Esc or Ctrl+C on the start list exits 2. Ctrl+C
   while entering a secret still exits 130.
4. **A plan by itself.** Keep the owner's decision that it gives no
   default pair (`docs/specs/2026-12-15-chatgpt-sign-in.md:508-510`).
   Offer Luna alone for this session. Keep the offer to add an Anthropic
   key there so the person can save a pair without leaving Fusor.
5. **One notice after sign-in.** The owner chose the words in part 1.
   Use the success line only for a completed sign-in. Keep the usage
   line for a run with plan access. Add the budget line only for an
   actual dollar cap. Leave acknowledgement for later
   (`docs/plans/2026-12-18-chatgpt-sign-in-step-5.md:1106-1109`).
6. **Link risk.** Some terminals may include the final full stop in the link. Keep it in the text and copy through `usage` only.
7. **Setup can wait.** Recommend keeping its job of saving a pair.
   If it needs a pair and cannot make one, keep the sign-in, name the
   solo route and exit 1. A successful `fusor login` still exits 0.

## Parts and order

| Part | What lands | Needs | Changed lines with tests |
|---|---|---|---:|
| 1 | Short sign-in, shared result and conditional budget line | Base | 760 |
| 2 | Open the printed page on a local desktop | 1 | 740 |
| 3 | Mark ChatGPT first, accept one key or sign in, then chat | 2 | 1,280 |
| | Requested work through part 3 | | 2,780 |
| 4, later | The OpenAI step of setup | 3 | 980 |
| | Including later setup | | 3,760 |

Parts 1 to 3 can ship without part 4. Keep 1 and 2 separate. Together
they come to about 1,500 changed lines. Even saving 80 lines of shared
presentation and test changes leaves about 1,420, above 1,300.

Each part can ship on its own. Write each failing test first. Use private
temporary homes, fake keys, a loopback issuer and scripted replies. No
test below opens a desktop browser or needs an account.

## 1. One notice and one sign-in

**Change** `login.rs`, `chatgpt/command.rs`, `launch.rs`,
`chatgpt/source.rs`, `fusor-code/tests/delegation.rs`,
`fusor-tui/tests/terminal/models.rs`, `docs/setup.md`,
`docs/headless.md` and `CHANGELOG.md`.

### What a person sees

Part 1 still prints the page for the person to open. Part 2 adds the
opener. Until then, the ordinary first screen of `fusor login` is

```text
Open this page in a browser to sign in:
<url>
```

Remove the heading, ordinary payment and code line, file and logout
line and usage notice from the page (`chatgpt/command.rs:67-83`).
The owner's wording replaces the general disclosure and the old ending
in `docs/specs/2026-12-15-chatgpt-sign-in.md:228-234` and
`docs/specs/2026-12-15-chatgpt-sign-in.md:38`. No blank lines in
their place. Only the exceptions below can precede the page.

**A home setting chooses the key.** Use exactly one of these lines,
only for `providers.openai.auth` set to `"apiKey"`. The sign-in spec
requires the replacement at `docs/specs/2026-12-15-chatgpt-sign-in.md:236`.
The first is for a key present. The second covers a missing key.
That qualification comes from `chatgpt/command.rs:64-71`. The spec
does not give separate words for a missing key.

```text
Your setting providers.openai.auth keeps OpenAI requests on your API key, which is metered. Signing in changes nothing until you change it. Your code goes to OpenAI either way.
```

```text
Your setting providers.openai.auth chooses the API key, but no OpenAI API key was found. Your code goes to OpenAI either way.
```

**A gateway would block the plan.** When a home OpenAI base URL is
set and signing in would select the plan, keep the warning before
the page (`docs/specs/2026-12-15-chatgpt-sign-in.md:157`). Do not
add it when the setting keeps requests on the key. Keep both forms of
`stop_text` (`access.rs:338-354`), with a key and without one.

```text
providers.openai.baseUrl is set, and a ChatGPT plan request goes only to https://api.openai.com. Remove the setting, or pass --openai-auth api-key to keep the gateway on the key.
```

```text
providers.openai.baseUrl is set, and a ChatGPT plan request goes only to https://api.openai.com. Remove the setting, or set an OpenAI API key and pass --openai-auth api-key to keep the gateway on the key.
```

**Help and guide only.** Add this text to `fusor login --help` and
`docs/setup.md`. Keep the short top-level description (`login.rs:11-16`).

```text
Fusor saves your sign-in to ~/.fusor/chatgpt-auth.json.
Run fusor logout to remove it.
```

In the guide explain `$FUSOR_HOME` and the difference between removing
tokens and deleting the record. Logout keeps registered clients.
`fusor logout --forget` removes the file without revoking tokens
(`login.rs:28-33`, `chatgpt/store.rs:479-511`, `fusor-config/src/paths.rs:52`).
Keep the code destination and payer rules in the guide too.

**Account.** For a first account with a verified address, keep this
unmarked list (`login.rs:48-68`, `chatgpt/flow.rs:128-170`). The address
belongs here alone during sign-in.

```text
Signed in to ChatGPT as a@example.test.
Is this your account?

  1. Yes, keep this sign-in
  2. No, discard it

No row is marked. Press ↑ ↓ or 1 to 2, then Enter.
```

**Success.** After the write succeeds, ordinary `fusor login` prints
these three lines on stdout and exits 0. Keep the final full stop.

```text
Signed in with ChatGPT.
Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. Set a limit at https://chatgpt.com/settings/usage.
Run fusor to start.
```

Use the same ending for `--no-browser`. First run and later setup get
only the first two lines. Never repeat the email or substitute an account
ID in the result, even when a returning account needed no question.
When a key loses precedence, keep its setting reminder
(`docs/specs/2026-12-15-chatgpt-sign-in.md:52`, `chatgpt/command.rs:202-204`).
Keep any previous-token
revocation result on a switch. Put these exceptional lines before the
success block, leaving its three lines together.

A saved sign-in without plan usage still exits 0 from the command.
Keep the reconsent remedy. If a setting keeps the key or a gateway
blocks plan use, keep the specific setting or gateway guidance. For
these saved but inactive plans, confirm the sign-in with the first
line alone and finish with the relevant guidance. Never claim the plan
is paying. A failed or declined sign-in gets only its failure result
(`chatgpt/command.rs:192-253`). Status and logout get no invitation.

### One notice and a separate budget line

Give the success line and the usage line separate constants. The
second line above is the entire `PLAN_NOTICE`. It replaces both strings
at `launch.rs:1741-1744`. Keep it byte for byte wherever it appears.
Do not add cost text, a `fusor: ` prefix or punctuation of your own.
For a launch with a checked plan and a dollar budget, add exactly

```text
Your dollar budget does not count ChatGPT plan turns.
```

Use `opened.is_some() && budget.is_some()` at the launch notice sites.
`--max-budget-usd` wins over `maxBudgetUsd`. Zero is a set budget
(`headless.rs:437-439`, `headless.rs:523-529`, `launch.rs:645-657`).
Use the resolved amount passed to the meter (`launch.rs:1212`).
A past plan turn on resume, a task ceiling or a stored account alone
does not qualify. A plan client prepared for a later lead change
counts. Print mode opens it only when needed (`launch.rs:771-810`,
`access.rs:145-169`). Keep the separate exhausted-budget result
(`output.rs:379-382`).

| Entry point | Lines and destination |
|---|---|
| `fusor login` | The three-line ending above. No run budget applies. |
| Sign-in at the start screen | Print the two success lines once on terminal stdout. Skip the usage line on launch stderr this time. If capped, print just the budget line there before work starts. |
| First chat using a saved sign-in, including after a separate login | Print only the usage line and, if capped, the budget line on stderr before work starts. No new sign-in took place. |
| First chat screen after it clears | Restore the usage line and any applicable budget line together as one note. Leave the success line behind. |
| `/clear` and `/resume` | Recompute for that launch. One note as above, no extra stderr copy. |
| `-p` with an opened plan | Only the usage line on stderr, then the budget line if capped. Every run. No success line, question or acknowledgement. |
| Later interactive setup | On new sign-in print the two success lines. On reuse print only the usage line. No run budget applies. |
| `fusor login --status`, logout, key-only or no opened plan at launch | No notice or budget line. Status keeps its offline account and access report. |

Keep stderr before resumed work (`launch.rs:1154-1159`, `launch.rs:1266`).
Use `first_run.notes` for the display copy (`launch.rs:1575-1578`).
Only the first chat clears the screen (`tui_cmd.rs:393-406`,
`fusor-tui/src/lib.rs:470-473`). The note reaches both new and resumed
chats (`fusor-tui/src/lib.rs:762-780`, `fusor-tui/src/lib.rs:820-822`).
Keep the lines out of model input, logs, journals and print-mode stdout,
including JSON. Never set `notice_shown` from a launch.

**Copying the URL.** The old notice already ends in `usage.`
(`launch.rs:1742`). The terminal writer preserves it. Chat trims
trailing whitespace only and indents notes
(`fusor-tui/src/transcript.rs:38-51`, `fusor-tui/src/transcript.rs:326-329`).
The chat can wrap inside a URL (`fusor-tui/src/render.rs:705-713`,
`fusor-tui/src/render.rs:751-756`, `fusor-tui/src/markdown.rs:500-535`).
Keep the notice as one logical line. Do not strip the stop or add a
link escape. The address to copy ends at `usage`. Automatic link
detection belongs to the terminal.

### One sign-in for all three entry points

1. Keep argument dispatch, runtime creation and the final stdout or
   stderr write at the command boundary (`main.rs:154-156`,
   `login.rs:71-92`). Status returns before creating an issuer client
   (`chatgpt/command.rs:35-49`). Leave that branch alone.
2. Factor the body of `Commands::run_login` into an async operation.
   Expose it as a method on `LoginArgs` implemented in
   `chatgpt/command.rs`. Take the current process paths, home OpenAI
   settings, actual key presence, shared scanner and presentation and
   confirmation callbacks. Standalone login gets its inputs without
   folder settings (`chatgpt/command.rs:123-151`). Keep its inner issuer
   argument for tests. In production use the fixed issuer only.
3. Return a typed success with the verified subject, usage grant and
   any setting, precedence or revocation result. Keep the open session
   store for a caller about to launch. Return the existing code and
   message on error. Never pass tokens back or infer success from text.
   Format success only once. The command alone adds the invitation.
   Keep the typed result inside the command until part 3 needs it.
4. Keep the store open and selection checks before authentication,
   including the refusal to sign in with unreadable home settings
   (`chatgpt/command.rs:159-189`). Keep `authenticate` polling the flow
   and the account question together until the flow finishes
   (`chatgpt/command.rs:86-103`). Make `confirm_with` borrow the caller's
   `Input`. Keep `confirm(lines)` as its wrapper for the command and
   the tests at `chatgpt/command.rs:915` and `chatgpt/flow.rs:3901`.
   Only a fresh mark on row 1 and Enter say yes. Keep the unverified,
   absent, unsafe and non-ASCII address warnings (`chatgpt/flow.rs:144-170`).

### On disk, compatibility and failures

No format change. Opening the store checks and initialises its schema
before sign-in (`fusor-store/src/lib.rs:192-204`). Opening the page
stores no sign-in. The host ID may already exist or be created, and a
callback can save a pending client before the question
(`chatgpt/flow.rs:369-382`, `chatgpt/host.rs:85-116`,
`chatgpt/flow.rs:405-411`, `chatgpt/store.rs:435-448`).
A first account and its tokens must wait for confirmation.

Verify the token. Refuse a different account without `--switch` before
asking. Skip the question only if the prior and current records both
name the returned subject. No lock covers the wait.
Recheck state and subject under the lock before saving
(`chatgpt/flow.rs:494-556`). Keep the private whole-file write to
`chatgpt-auth.json` and the reset of `notice_shown` at sign-in
(`chatgpt/flow.rs:573-608`, `chatgpt/store.rs:416-432`,
`fusor-git/src/secret.rs:27`). Launch never changes that bit.

No, Esc, Ctrl+C at the account list, EOF and a lost reply all decline.
Clear only the matching pending ID under lock, then revoke outside it
and report cleanup or revocation trouble. Keep the old grant on a failed
switch. Sign-in failure exits 1. A required question without a usable
terminal stops before discovery with 2. Keep the remaining-key hint only
when the key really stays in use (`chatgpt/flow.rs:173-179`,
`chatgpt/flow.rs:331-338`, `chatgpt/flow.rs:611-632`,
`chatgpt/command.rs:221-253`).

### Acceptance and wording pins

- **Before the page.** Update
  `a_setting_for_the_key_changes_the_disclosure_before_the_browser`
  (`chatgpt/command.rs:356-397`). Remove the ordinary disclosure
  expectation at `chatgpt/command.rs:375-378`, including the literal at
  `chatgpt/command.rs:377`. Remove the old usage copy at
  `chatgpt/command.rs:81`. Compare the complete print-only page.
  Test each key warning, each gateway variant and a forced key with a
  gateway. Only the key warning applies in the last case. No heading,
  payment claim, storage help or usage text before the URL.
- **Account.** Keep `the_account_list_requires_a_fresh_mark_and_enter`
  (`fusor-tui/src/ask/tests.rs:208-249`). Even after starting with Enter,
  another Enter, a paste or a held key cannot accept the account.
  Keep `a_pending_client_is_written_without_touching_the_sign_in`
  (`chatgpt/store.rs:907-935`).
- **Success.** Replace the address pins at `chatgpt/command.rs:717-718`
  and `chatgpt/command.rs:730-745` in
  `a_failed_first_sign_in_says_the_key_stays_in_use` and
  `login_and_logout_without_a_key_only_name_a_key_when_forced`.
  Keep precedence and failure assertions (`chatgpt/command.rs:692-724`,
  `chatgpt/command.rs:728-746`). Add `only_login_invites_a_new_launch`.
  Compare the three success lines literally, including the full stop.
  Cover reauthorisation, switch, forced key, missing usage and decline.
  No repeated name. No usage claim for an inactive grant.
- **Help and status.** Add `login_help_names_storage_and_logout`.
  Check both help lines and their absence from ordinary sign-in.
  Status has no usage notice (`chatgpt/command.rs:255-303`). Keep
  `status_never_writes_or_contacts_the_issuer` and
  `login_status_leaves_a_schema_2_home_untouched`
  (`chatgpt/command.rs:783-834`, `chatgpt/command.rs:580-614`).
- **Launch.** Replace the two-element expectations in
  `only_chat_prepares_a_later_plan_lead_and_a_failure_cannot_recover_a_key`
  (`chatgpt/source.rs:790-842`) and
  `one_plan_client_serves_the_list_both_roles_and_the_picker`
  (`chatgpt/source.rs:1122-1138`). Each gets the usage line alone.
  Add `only_a_capped_run_with_plan_access_gets_the_budget_line`.
  Cover a flag, a setting, both, zero, no cap, no client, a failed list,
  and a key resume with plan history (`launch.rs:3137-3178`).
  Keep `a_used_up_dollar_budget_says_plan_turns_stop_too`
  (`output.rs:1079-1102`).
- **Terminal.** In `later_chats_keep_plan_notices_in_the_transcript_only`
  (`chatgpt/source.rs:995-1056`), check first stderr once and later
  stderr empty for both cap states. Check the exact note on every chat.
  Add `the_chat_shows_one_plan_notice_after_the_clear` with the signed-in
  fixture (`fusor-tui/tests/terminal/models.rs:40-82`). No success line.
  Preserve the final stop even across a wrap. On a real terminal check
  that selecting through `usage` copies the exact 34-character address.
- **Whole process.** In `an_unattended_run_does_not_mark_the_notice_shown`
  (`chatgpt/source.rs:1061-1116`), replace the prefixed array checks.
  Keep both bit values, repeated runs, unchanged bytes and clean stdout.
  Check the usage line exactly once on stderr per run. Add a capped case
  with just the extra budget line. At `chatgpt/source.rs:1116` exclude
  the new strings from the log too. No success line on either stream.
  In `run_case` (`fusor-code/tests/delegation.rs:2481-2518`) replace
  both old literals at `fusor-code/tests/delegation.rs:2506-2507` with
  the single unprefixed usage line. Assert no budget line without a cap.
  Keep the separate pause reason and exits in
  `plan_process_lead_limit_exits_four`, `plan_process_sidekick_pause_exits_seven`
  and `plan_process_cancelled_pause_keeps_exit_zero`
  (`fusor-code/tests/delegation.rs:2548-2592`).
- **Historical text.** The old notices appear in
  `docs/specs/2026-12-15-chatgpt-sign-in.md:171` and
  `docs/specs/2026-12-15-chatgpt-sign-in.md:181`.
  Step 5 quotes the page, the result and the two launch lines at
  `docs/plans/2026-12-18-chatgpt-sign-in-step-5.md:337-352`,
  `docs/plans/2026-12-18-chatgpt-sign-in-step-5.md:382-393` and
  `docs/plans/2026-12-18-chatgpt-sign-in-step-5.md:765-775`.
  Its two-notice expectation at
  `docs/plans/2026-12-18-chatgpt-sign-in-step-5.md:821-823` is superseded.
  Leave those documents as history.
- **Guides.** Put storage, logout and the short command ending at
  `docs/setup.md:3-11`. At `docs/headless.md:190-192` show exact stderr
  with and without a cap. Retain the budget explanation and stop at
  `docs/headless.md:236-238`. Record the shorter login, new timing,
  removed address and changed stderr lines at `CHANGELOG.md:6`.

## 2. Open the printed page

**Change** `main.rs`, `login.rs`, new `opener.rs`, `chatgpt/command.rs`,
the print-only test in `chatgpt/flow.rs`, `fusor-code/tests/smoke.rs`,
`fusor-code/tests/headless.rs`, `README.md`, `docs/setup.md`,
`docs/roadmap.md` and `CHANGELOG.md`.

### What a person sees

On a local desktop replace part 1's print-only prompt with these two
lines. Only part 1's conditional warnings may come first. Always print
the URL, even when the opener succeeds.

```text
Opening your browser. If it does not open, use this page:
<url>
```

If the program is missing, cannot start, fails or times out, add one line.

```text
Fusor couldn't open the page. Copy the URL above into your browser.
```

With `fusor login --no-browser`, keep the print-only ending. Change the
option's help to `Print the sign-in page without opening a browser.`
The present help calls that the default (`login.rs:23-25`).

```text
Open this page in a browser to sign in:
<url>
```

Over SSH, even with a forwarded display, or on Linux without a display,
use three lines including the URL. Use the actual callback port.
This example uses 1455.

```text
No browser on this machine.
Forward port 1455 or move your sign-in. See docs/setup.md.
<url>
```

If a mandatory warning applies, put it first and omit the route hint.
Keep the no-browser line and URL. The whole message is at most three
lines. An explicit `--no-browser` still takes the print-only path.

Put the two routes in `docs/setup.md`
(`docs/specs/2026-12-15-chatgpt-sign-in.md:68-71`). For a new attempt
set up `ssh -L 1455:127.0.0.1:1455 <remote>`, then run
`fusor login --no-browser --port 1455` remotely. Open the printed page
locally. Or end the attempt, sign in elsewhere and move only
`chatgpt-auth.json` over SSH. Leave no copy behind. Each machine keeps
its own `host-id`. On a shared machine recommend `--no-browser`.
Other local users may see the state and challenge in the opener's
arguments (`docs/specs/2026-12-15-chatgpt-sign-in.md:79`).

### The one place that may open a page

1. Keep the flow's callback. It gets the URL and flag after binding
   loopback, before waiting (`chatgpt/flow.rs:381-399`). At the base
   `page` joins all the text and `present` ignores the flag
   (`chatgpt/command.rs:185-186`, `login.rs:42-46`). Pass optional
   warning text, original URL and flag separately to `login.rs`. Read
   the port from the generated redirect. Never recover a URL by
   splitting display text. Use only the authorisation URL from the fixed
   issuer's checked endpoint (`chatgpt/issuer.rs:24-30`, `chatgpt/issuer.rs:37-43`,
   `chatgpt/issuer.rs:155-183`, `chatgpt/flow.rs:64-94`).
2. Give the presenter to an actual login command or to an explicitly
   confirmed ChatGPT row only. Check stdin and stdout are terminals and
   `TERM` can draw (`login.rs:36-40`). Check again before spawning.
   No opener for `--no-browser`, `--status`, logout, `-p`, unattended
   setup, a tool, a model response, a refresh or a folder setting.
   Offer no such tool. The two command runners already detach, close
   input and capture output (`fusor-tools/src/bash.rs:574-598`,
   `fusor-tools/src/process.rs:412-432`). Skip opening when the task
   marker `FUSOR_TASK` is set (`fusor-tools/src/reap.rs:36-37`).
3. Explicit print-only takes priority. Otherwise skip the opener for
   either `SSH_CONNECTION` or `SSH_TTY`, even set empty. On Linux require
   nonempty `DISPLAY` or `WAYLAND_DISPLAY`. Read process values directly,
   including non-Unicode presence. The launch map drops non-Unicode
   entries (`main.rs:205-208`). Never take these from settings.
4. Print and flush the entire page to terminal stdout first. A redirected
   stdout or failed write returns false and spawns nothing. A returning
   account with terminal stdout but piped stdin can still get the
   print-only page. A first account or switch without a terminal stops
   earlier (`chatgpt/flow.rs:369-377`). Do not write a URL to stderr.
5. Put all process creation for the browser in `opener.rs`, outside
   `chatgpt/` (`docs/specs/2026-12-15-chatgpt-sign-in.md:485`). The complete
   list is [`/usr/bin/open`](https://macosbin.com/bin/open) on macOS
   and [`/usr/bin/xdg-open`](https://portland.freedesktop.org/doc/xdg-open.html)
   on Linux. Run the absolute path directly with the URL as its sole
   argument. No shell command, search of the caller's path, `BROWSER`,
   desktop command from settings or fallback executable. Use the
   spawn result to detect a missing program. No separate lookup.
6. Start in `/`. Clear the environment. Set a fixed `PATH=/usr/bin:/bin`
   for system helpers and retain only `HOME`, plus on Linux the two
   display variables, `XAUTHORITY`, `XDG_RUNTIME_DIR` and
   `DBUS_SESSION_BUS_ADDRESS` when present. No provider keys, tokens,
   proxies, loader settings or Fusor variables. Connect all three streams
   to the null device. Start a [new session](https://man7.org/linux/man-pages/man2/setsid.2.html)
   with `setsid` so the child has no controlling terminal. A failure to
   detach is a spawn failure. Never echo child output or a raw error.
7. Bound the opener wait to **two seconds** by a monotonic deadline.
   Poll the child with `try_wait` at short intervals until it exits
   or the deadline passes. On timeout or wait error terminate
   and reap only that child. Keep any slow cleanup off the callback path.
   Do not kill a browser it started. Missing file, permission failure,
   signal, nonzero exit and timeout get the same fallback. Zero only
   means the opener accepted the request. No retry or second URL.
   Once printed, the page counts as shown even if opening failed.

### On disk, compatibility and failures

No new file or setting. Keep `--switch`, `--reconsent` and `--port`.
The listener is bound throughout. Keep its separate five-minute wait,
port 1455 for new registrations, no fallback for a requested port, and
the method, host, path and state checks (`chatgpt/flow.rs:254-280`,
`chatgpt/listener.rs:17-18`, `chatgpt/listener.rs:33-39`,
`chatgpt/listener.rs:88-121`, `chatgpt/listener.rs:194-204`,
`chatgpt/listener.rs:234-240`).
A presentation failure closes the listener and exits 1 with
`Could not show the sign-in page.` A browser failure alone leaves it
waiting. The URL, callback query and grant stay out of logs, errors,
session notes and model input.

### Guards and acceptance

- **Source guards.** There is no binary-wide ban on an opener at this
  base. `the_sign_in_code_never_prints_and_has_no_deliberate_panic`
  bans process creation and output inside production `chatgpt/`.
  `a_release_build_has_no_issuer_override` also excludes environment
  reads and feature switches there (`chatgpt/mod.rs:44-66`,
  `chatgpt/mod.rs:77-101`, `chatgpt/mod.rs:198-236`). Keep both intact.
  The earlier plan reserved the opener test for later
  (`docs/plans/2026-12-18-chatgpt-sign-in-step-5.md:511-514`).
  Add `only_the_terminal_presenter_can_call_the_opener` to pin the
  single production call and both absolute paths.
- **Unit.** Adapt the callbacks in part 1's page test,
  `the_login_parser_passes_the_four_options_unchanged`,
  `fusor_login_opens_the_store_and_migrates_it`,
  `a_folder_cannot_start_or_confirm_login` and
  `unreadable_home_settings_allow_status_but_not_a_new_sign_in`
  (`chatgpt/command.rs:475-527`, `chatgpt/command.rs:618-647`,
  `chatgpt/command.rs:651-688`, `chatgpt/command.rs:756-770`).
  Update `attempt` to take the URL directly (`chatgpt/command.rs:547-558`).
  Keep `owner_checks_chatgpt_plan` ignored and print-only
  (`chatgpt/flow.rs:3897-3917`). Keep the top-level help and rejection of
  `login --device` pinned by `only_the_selected_launch_builds_plan_access`
  (`launch.rs:2236-2265`).
- **Unit.** `opening_needs_an_explicit_local_terminal_choice` covers
  both platforms, SSH, displays, every stream combination, task markers,
  flags and a failed flush. Pin the two-line local and print-only pages
  and the three-line remote page, including a nondefault port. With
  a mandatory warning, still count three remote lines. No success or
  allowance text until storage succeeds.
  `the_opener_failure_still_accepts_a_callback` drives the real flow
  against the fake issuer for each failure. Assert the fallback once.
  Retain `the_authorisation_url_carries_no_token_and_never_reaches_a_log`
  (`chatgpt/flow.rs:733-834`).
- **Terminal.** Add
  `the_opener_gets_no_terminal_and_is_not_run_over_ssh_or_without_a_display`.
  Run the presenter under a terminal as in
  `input_typed_during_the_browser_wait_does_not_answer_the_question`
  (`chatgpt/command.rs:908-958`). Inject a test child at the spawn
  boundary. Check one intact argument with query separators, the exact
  environment, no terminal, no child output, a reaped timeout and zero
  spawns on skips. On success require a flushed URL before the single
  spawn, no failure line and no second print. Never add an executable
  override to the binary.
- **Whole process.** Adapt `piped_output_never_receives_the_sign_in_page`
  (`chatgpt/command.rs:402-441`) to assert zero spawns. Add
  `login_help_and_piped_first_login_never_open_a_page` for the new help,
  exit 2 and no URL. Check zero discovery calls in
  `fusor_login_without_a_terminal_stops_before_the_browser_when_it_would_have_to_ask`
  (`chatgpt/flow.rs:1462-1501`). Exercise `--no-browser` with a successful
  fake callback, the same unmarked question and part 1's exact ending.
  Keep the storage and logout help. Drop only the default claim about
  `--no-browser` (`docs/plans/2026-12-18-chatgpt-sign-in-step-5.md:319`).
- **Whole process.** `a_tool_cannot_start_a_browser_login` runs
  `fusor login` from a scripted tool call in an empty test home
  (`fusor-code/tests/headless.rs:313-342`).
  Assert a terminal refusal, no page, no opener and no host ID.
- **Documents.** Replace the manual-only instructions
  (`README.md:147-152`, `docs/setup.md:3-6`). Include both remote routes,
  shared machines and the next command. Move **Browser sign-in** from
  `docs/roadmap.md:14-15` to the unreleased changes at `CHANGELOG.md:6`.
  Keep the 0.4.0 entry at `CHANGELOG.md:12-14` as history.

## 3. Choose once, then finish the launch

**Change** `main.rs`, `tui_cmd.rs`, `prechat.rs`, `launch.rs`,
`launch_plan.rs`, `setup.rs`, the test double in `defaults.rs`,
`login.rs`, `chatgpt/command.rs`, `chatgpt/source.rs`, `signin_rig.rs`,
`fusor-tui/tests/terminal/models.rs`, `fusor-tui/tests/terminal/trust.rs`,
`fusor-code/tests/headless.rs`, `fusor-code/tests/smoke.rs`, `README.md`,
`docs/setup.md`, `docs/headless.md`, `docs/roadmap.md` and `CHANGELOG.md`.
Reuse the question reader, pairing table and defaults writer as they are.

### What a person sees

Keep the order in `docs/specs/2026-12-17-first-run.md:342`. The new
list takes the key step's place. Ask about trust first. Remembering
the folder, trusting it for this session and starting without its files
can all lead to this list. Quit at trust ends the launch with 3.
Trust already granted stays granted
(`first_run.rs:832-880`, `first_run.rs:915-944`, `main.rs:40-51`).

```text
How would you like to start?

❯ 1. Continue with ChatGPT
  2. Anthropic API key
  3. OpenAI API key
  4. OpenRouter API key

↑ ↓ or 1–4 · Enter selects · Esc quits
```

Set `Question.marked` to `Some(0)`. A fresh Enter takes the first row
without a move. This is the person's choice to sign in. A digit or
arrow moves the mark only. Keep the reader's `❯` and temporary
`keys active in a moment` prefix. The short footer above fits 40
columns once the wait ends (`fusor-tui/src/ask.rs:228-262`,
`fusor-tui/src/ask.rs:418-442`).

Drawing the list contacts nobody. Never start a listener, check a
provider or open the store for the mark alone. Drain input before the
draw. Wait for a quiet second once the screen is readable. Discard an
Enter left over from trust, repeats, pastes and bursts under 50 ms
(`fusor-tui/src/ask.rs:298-399`, `fusor-tui/src/ask.rs:606-624`,
`fusor-tui/src/approvals.rs:151`). The default ends with this screen.
Keep the account, solo and new-destination questions unmarked
(`login.rs:48-68`, `launch_plan.rs:790-805`, `defaults.rs:234-240`).

Wrap at 40 columns and above. Below 40 columns, or when too short,
show only the applicable message, wrapped if needed.

```text
Make the window wider to answer.
```

```text
Make the window taller to answer.
```

Redraw on resize. Require a new quiet interval when all the rows are
visible again. Accept no choice while a row is hidden
(`fusor-tui/src/ask.rs:108-116`, `fusor-tui/src/ask.rs:439-455`,
`fusor-tui/src/ask.rs:574-593`). Esc or Ctrl+C here restores the
terminal and exits 2. No credential, default, sign-in or session is
written by cancelling. The launch list has the same exits
(`launch_plan.rs:457-477`, `fusor-tui/tests/terminal/models.rs:269-276`).

### Who reaches the screen

1. Before parsing, set `bare` when `args_os` has only the program name.
   Pass it through the interactive branch into `Prechat`. Default it to
   false for other callers. Require an interactive bare launch with an
   asker, the first chat, no resumed ID and a drawable terminal.
   The command split and print call are
   `main.rs:140-178` and `headless.rs:542-548`. Print has no asker.
   The terminal check, one trust decision and first-chat reset are
   `tui_cmd.rs:42-49`, `tui_cmd.rs:88-135` and `tui_cmd.rs:337-346`.
2. Require terminal stderr as well as stdin and stdout. Keep the trust
   refusal on a terminal that cannot ask, including changed rules.
   Keep the no-question error for redirected stderr. With trust settled
   and `TERM` missing, empty or `dumb`, retain the existing hidden key
   prompts. Never start sign-in there (`first_run.rs:524-551`,
   `launch.rs:857-889`, `fusor-tui/src/ask.rs:598-602`,
   `launch_plan.rs:1197-1211`). Keep the scripted skip in
   `launch.rs:840-853` ahead of the new question too.
3. In `assemble`, keep the accepted folder, guarded settings load and
   delegation decision (`launch.rs:607-634`, `launch.rs:728-750`).
   Read keys and make the first selection as at `launch.rs:684-708`.
   Put the screen after selection succeeds and before
   `print_needs_list` at `launch.rs:771`. Move the asker, first-chat,
   stderr and draw checks up to that point. These are local checks.
   Do not probe existing credentials to decide whether to ask.
4. Test the actual keys first. `keys_and_scanner` uses the process
   environment and the stored keys (`launch.rs:444-447`). A nonempty
   environment key wins over a nonempty file key for each of the three
   providers. Both values are known to the scanner
   (`headless.rs:307-346`, `credentials.rs:65-98`). Thus **any** entry in
   `keys.available()` skips the screen, even with a missing sidekick,
   an unusable saved lead or a plan stop. No extra key check or request.
5. With no keys, inspect the snapshot. A signed-in subject with plan
   usage and a usable client skips the screen too. This includes an
   access token due for refresh. A key preference or a base URL does
   not erase an existing grant. Let normal selection and its own stops
   govern those cases. `Bridge` learns both tokens and projects the
   client and scope (`chatgpt/bridge.rs:24-63`). `launch_sub` further
   requires selected plan access and no gateway (`access.rs:293-326`).
   The test `existing_access_skips_the_start_screen` below pins both
   early returns. A later list or refresh failure cannot reopen the screen.

Two tempting tests would give the wrong answer. `Selection::available`
counts even a blocked plan to keep it ahead of a paid fallback
(`access.rs:195-202`). With no keys, a named lead can give
`Plan::Cannot` instead of `Plan::NoKey`. Both reach the old three
prompts (`launch_plan.rs:115-127`, `launch_plan.rs:480-504`).
Do not wait for either result to decide whether to draw.

| With no keys and no usable grant | Action before model selection |
|---|---|
| Missing, `none` or `signed_out` | Draw the list. Reuse a pending registration or the last account under the normal login rules. |
| Ended or missing account client | Draw the list with `Your ChatGPT sign-in ended.` above it. Row 1 signs in again. |
| Signed in without usage | Draw the list with `ChatGPT hasn't granted plan usage. Continue with ChatGPT to ask again.` Row 1 uses reconsent. |
| Unreadable record, invalid choice or other selection error | Show the existing remedy and exit 2 before the list. Never overwrite or infer a sign-out. |
| Unusable credentials file on the no-key path | Keep the error and exit 1 before asking for a secret or sending one. Only setup can replace a broken file. |

Keep flag, home choice, sign-in, then key precedence
(`access.rs:389-426`). Leave folder settings out
(`fusor-config/src/settings.rs:553-575`, `fusor-config/src/settings.rs:926-945`).
If the home file is unreadable but selection allowed a missing record,
keep its warning and disable sign-in. Also disable row 1 when `apiKey`
is forced or a base URL is set. Use the applicable reason below.
Show the existing stop text if a blocked plan would actually run
(`access.rs:338-354`). This includes a default Luna sidekick after an
Anthropic key is added. A lead on Anthropic without delegation or a
pair entirely on OpenRouter can still run. Disable the direct OpenAI
key row while plan precedence would make that key ineffective. Keep
numbers stable with `Row::not_offered` (`fusor-tui/src/ask.rs:201-205`).
If row 1 is disabled, the reader clears the mark
(`fusor-tui/src/ask.rs:298-300`). Leave the list unmarked in that case.
Enter alone must never start a paid key prompt. Never write an auth
setting or treat adding a different key as consent to change payer.

```text
     Fix your Fusor settings before signing in.
     Your providers.openai.auth setting requires an API key.
     Remove providers.openai.baseUrl to use a ChatGPT plan.
     ChatGPT takes precedence. Run fusor setup to add a backup key.
```

### One key

Build the three key rows from `setup::PROVIDERS` and `display_name`.
Make the list visible to the launch. It matches the built providers
(`setup.rs:27-47`, `headless.rs:245-259`). `Local` has no client
(`launch.rs:1805-1817`). Ask only the chosen provider. These are
three alternative prompts.

```text
Anthropic API key (Enter to skip):
OpenAI API key (Enter to skip):
OpenRouter API key (Enter to skip):
```

After the chosen key passes and is saved, print only the matching line.
Use `key_var` (`headless.rs:271-278`). Do not print a provider result,
a model count or a second save message.

```text
Saved. You can also set ANTHROPIC_API_KEY in your shell.
```

```text
Saved. You can also set OPENAI_API_KEY in your shell.
```

```text
Saved. You can also set OPENROUTER_API_KEY in your shell.
```

Fusor cannot change the environment of the shell that started it.
It saves the key for later Fusor launches. Never set a process variable,
edit a shell startup file, print the value or pass it to a child.

1. Use `Prompts::question` and `Prompts::keys`. Replace the optional
   provider argument with `All`, `One(provider)` and `Start(provider)`
   in the reader, its test doubles and `key_step`
   (`launch_plan.rs:194-199`, `launch_plan.rs:1030-1045`,
   `defaults.rs:602-609`, `setup.rs:239-247`). Only the start screen
   passes `Start`. A single provider can also mean a missing model's
   key (`launch_plan.rs:476-482`, `launch_plan.rs:504`).
   Keep echo off from the trust answer through the new list, the gap
   before the prompt and the check. Keep the input flush before every
   hidden read. Flush any extra typing after the last check before
   restoring echo. Restore on all returns, including the browser branch
   (`first_run.rs:570-578`, `launch_plan.rs:207-272`,
   `prechat.rs:105-161`, `prechat.rs:174-180`).
2. Keep the file check before asking (`launch_plan.rs:484-495`). Use
   the launch form of `key_step` with retry enabled. It trims hidden
   input and checks the provider's model list with the person's endpoint
   and retention setting (`setup.rs:84-124`, `setup.rs:190-215`,
   `setup.rs:239-269`). Retry refused typed keys only. Never retry
   unreachable providers. Keep `KeyStatus` through the decision
   (`setup.rs:286-325`).
3. For `Start` only, suppress the pre-save success and generic save
   lines at `setup.rs:315-325` and `setup.rs:344-353`. Keep errors.
   Require `Usable` for that provider and a successful save. Print
   the one confirmation above on stdout. Reuse the three final reasons
   and exit 2 for blank input, refusal followed by skip, or an
   unreachable provider (`launch_plan.rs:523-530`).
   The existing single-provider repair loops even on skip
   (`launch_plan.rs:504-521`). Do not loop into the old all-key step.
   A terminal read failure exits 2, Ctrl+C at the key prompt 130, a
   failed save 1. No success hint in these cases.

### Continue with ChatGPT

Release the list's hidden-input mode. Await part 1 directly on the
chat runtime with the same input, scanner, paths and home settings.
Use part 2's presenter. Keep `switch` off and the default port rules.
Show only the page prompt, then part 1's account question when required.
The process keeps the trust answer and signal listener (`prechat.rs:17-30`,
`prechat.rs:46-81`). Never call the command runtime, execute `fusor`,
restart the launch or create a provisional chat.

After a successful sign-in print exactly

```text
Signed in with ChatGPT.
Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. Set a limit at https://chatgpt.com/settings/usage.
```

Do not repeat the address or invite the person to run Fusor again.
A new home with only the plan and no named lead gets the following
question. Rates here and in the next example are the bundled list
rates (`launch_plan.rs:1761`, `fusor-provider/tests/pricing.rs:268-279`).
Use the launch price table for the labels and the existing layout
(`defaults.rs:746-756`).

```text
With a ChatGPT plan alone, no default fusion can run.

  1. Use GPT-6 Luna alone for this session
     sent to OpenAI · ChatGPT plan · $0.10/$0.50 per million tokens, list rates
  2. Enter an Anthropic key
  3. Quit

No row is marked. Press ↑ ↓ or 1 to 3, then Enter.
```

This is the existing solo question (`launch_plan.rs:131-142`,
`launch_plan.rs:750-769`, `launch_plan.rs:1730-1769`). Row 1 continues
through defaults, finds no pair to save and opens the chat. A named,
runnable lead can already start alone (`launch_plan.rs:171-179`,
`launch_plan.rs:439-442`). Row 2 asks for just that key and plans again.
In a repository that can delegate, with no saved models and Luna
listed, the defaults question then reads

```text
Pick the models new sessions start with. The lead plans and reviews; the
sidekick does the delegated work. Rates are list prices per million tokens,
input/output.

❯ 1. Opus 5.5 ✦ GPT-6 Luna    $4/$20 ✦ $0.10/$0.50    Anthropic, OpenAI    recommended · in use
  2. Opus 5.5 ✦ Haiku 5.5     $4/$20 ✦ $0.10/$0.50    Anthropic
  3. Not now

Enter saves the marked row to ~/.fusor/settings.json. ↑ ↓ or 1 to 3 move.
```

### Rejoin the launch

1. After either answer discard the old selection. Reload keys with
   `credentials::load` and `provider_keys` against the original process
   environment. Exit 1 if the read fails or the saved key has disappeared.
   Learn every key in the same scanner, including shadowed values.
   Keep the checked scanner when another key is added later
   (`launch_plan.rs:510-519`).
2. The selector passed to `assemble` is `FnOnce` (`launch.rs:543-571`).
   Leave it for the first read. For the second call
   `access::with_backend` with the same paths, new keys, scanner,
   `args.openai_auth`, `settings.openai_settings()` and
   `preparing.backend` (`launch.rs:502-519`, `access.rs:115-131`).
   This takes a fresh record snapshot and starts with no cached list.
   On the ChatGPT branch require the stored grant to include usage and
   the new `launch_sub()` to match its verified subject. On the key
   branch refuse an unexpected new plan or changed account before any
   request. A concurrent logout or switch never chooses a new payer.
3. Put the sign-in's store in `early_store`. Only call `open_store`
   again if neither an early nor a resumed store exists. Retain the
   final store handoff (`launch.rs:799-810`, `launch.rs:1126-1129`).
   Run the **one** `open_checked` at the existing point. The backend
   builds a scanned plan client and source for that subject. Its
   `check` fetches the plan model IDs with `GET /v1/models`
   (`fusor-provider/src/openai/plan.rs:255-265`). Keep safe IDs or the failure
   on this selection (`access.rs:145-175`, `access.rs:204-251`,
   `chatgpt/source.rs:389-413`, `fusor-provider/src/openai/mod.rs:223-226`).
4. Only now form `Interactive`, the error formatter and `plan_for`
   (`launch.rs:811-866`). Recompute `selection.available(&keys)` on each
   pass. Feed it through `plan`, `choose_models` and `default_pairing`.
   Keep the person's lead and the folder destination check
   (`headless.rs:129-217`). Direct Anthropic and OpenAI give Opus and
   Luna. Next comes the routed pair, then Anthropic's Opus and Haiku.
   Direct OpenAI alone has no pair (`fusor-provider/src/pairing.rs:63-100`).
5. Keep `with_defaults` and `settle` on the same asker. After resolving
   any unusable models, ask on the first drawable new chat with neither
   model flag and at least one default unset. Build the person's pairs
   even for a session without delegation. Skip an empty list. Keep the
   price and plan-list filters, the mark in use and confirmation for
   new destinations (`launch_plan.rs:328-374`, `defaults.rs:133-158`,
   `defaults.rs:168-204`, `defaults.rs:216-276`). Then enter the usual
   banner and chat (`tui_cmd.rs:393-406`).
6. Keep final price and role checks, the shared client for both roles
   and the later picker, and the removal of the direct key from ordinary
   builders. A spare key stays behind the confirmed switch
   (`launch.rs:1035-1089`, `launch.rs:1474-1504`, `launch.rs:1706-1737`,
   `fusor-tui/src/plan_prompt/tests.rs:822-855`).
   Track the successful sign-in for this launch only. Suppress the
   duplicate usage line on stderr. Keep the separate budget line if
   capped and the display copy after the screen clears, as in part 1.

### On disk, compatibility and failures

- Use `~/.fusor/credentials.json` or `$FUSOR_HOME/credentials.json`.
  Merge only a checked typed key by provider name. Keep the other keys,
  0700 on a new directory and a whole 0600 file, synced and renamed
  (`fusor-config/src/paths.rs:52`, `setup.rs:327-354`,
  `credentials.rs:101-108`, `credentials.rs:129-163`). No key goes in
  settings or the sign-in record.
- Keep the sign-in as in part 1. Only a defaults answer saves the pair
  to the person's `settings.json`. Preserve other fields and existing
  mode, use 0600 for a new file, and keep a pick for this session if
  saving fails (`defaults.rs:30-100`, `defaults.rs:283-311`).
  Quitting a later question does not undo an earlier save.
- A denied, timed-out or declined sign-in ends with part 1's error.
  No retry on a key. A stored grant without usage stays stored. Stop
  with 2 and the reconsent remedy. On a changed subject or payer say
  `OpenAI access changed during sign-in. Run fusor again.` and exit 2.
  Never send a plan token to a configured gateway. Stop on list failure,
  a required unlisted model or a missing price. Keep the safe list and
  role in the error (`access.rs:254-290`, `launch_plan.rs:558-573`).
  Drain on failed checks and any later preparation failure
  (`access.rs:164-169`, `launch.rs:552-562`). Later requests still check
  the launch account (`chatgpt/refresh.rs:79-108`).

### Acceptance

- **Unit.** `existing_access_skips_the_start_screen` covers each provider
  alone from each source, both sources, plan alone, both payers, a forced
  choice, a failed list and a missing saved sidekick. Count zero start
  questions and sign-in attempts. `only_an_empty_bare_launch_asks` covers
  the table above, including a named home lead, forced plan with no
  record, a blocked key row, flags, print, resume and a second chat.
  Retain the blocked-role checks at `launch_plan.rs:1614-1664`. The
  new repair choice precedes the planner. It never weakens its stop.
  With an ended grant and no keys, test both explicit repair and Quit.
  With a spare key, keep the stop without any offer to switch.
- **Unit.** `a_start_key_checks_and_saves_only_its_provider` covers
  each exact confirmation, one refused retry, skip, unreachable, broken
  file, save failure and scanner hits. No save text on failure. Keep
  `the_key_step_for_one_provider_asks_once` (`setup.rs:1013-1035`),
  `the_key_step_asks_in_setups_order_and_stores_only_typed_keys`
  (`setup.rs:934-949`) and `setup_never_asks_again`
  (`launch_plan.rs:1285-1298`) on their original paths. Keep the old
  three-prompt cases outside the gate (`launch_plan.rs:1175-1239`).
- **Unit.** `start_marks_chatgpt_only_when_offered` checks the title,
  four rows, mark and short footer. A single fresh Enter returns row 1.
  Disable row 1 and check Enter does nothing. Digits need Enter.
  Keep the reader's unmarked and movement cases
  (`fusor-tui/src/ask/tests.rs:196-205`, `fusor-tui/src/ask/tests.rs:252-272`).
- **Unit with a local issuer.** `a_first_sign_in_reselects_before_opening_the_plan`
  starts empty. Count a fresh snapshot, one opened client, one list,
  a checked Luna and one session. Assert the scanner knows both tokens.
  `a_grant_cannot_change_accounts_on_the_way_to_chat` interposes logout,
  switch and lost scope. Assert no model call, fallback or defaults write.
  Reuse the local backend (`chatgpt/source.rs:628-656`). Remove its
  seeded record, both fixture keys and the helper's `--trust`
  (`chatgpt/source.rs:528`, `chatgpt/source.rs:677-704`, `launch.rs:1930-1938`).
  Keep the account tests at `chatgpt/flow.rs:1153`, `chatgpt/flow.rs:1200`,
  `chatgpt/flow.rs:1389`, `chatgpt/flow.rs:1424`, `chatgpt/flow.rs:1530`
  and `chatgpt/flow.rs:1643`.
- **Terminal rig.** `the_start_screen_waits_for_a_visible_fresh_choice`
  checks the initial mark. Leave the real pause and burst intervals
  in force for this test. Queue Enter before the screen and during
  the pause. Neither opens a page. Repeat with paste, held keys, bursts,
  a hidden list and a resize. Only Enter after a fresh quiet second
  starts one browser attempt. Check both resize messages, arrows, every
  digit, cancellation and restoration. Keep the timing and size pins
  (`fusor-tui/src/ask/tests.rs:734-751`, `fusor-tui/src/ask/tests.rs:774-792`).
  `a_key_or_a_sign_in_skips_start_on_both_launches` checks first and
  later runs, including a partial pair. Extend
  `two_enters_start_a_fresh_repository_and_neither_is_asked_again`
  (`fusor-tui/tests/terminal/trust.rs:1350-1392`) with the same absence.
- **Existing terminal cases.** In `fusor-tui/tests/terminal/models.rs:608-663`
  cover both gaps, trust to list and list to hidden read. For the marked
  screen omit the OpenAI base URL set by `home_with_mocks`
  (`fusor-tui/tests/terminal/models.rs:337-350`). Keep the Anthropic
  mock. Wait for the mark on ChatGPT, move to row 2, then press Enter.
  Keep a separate case with the gateway and no initial mark.
  At `fusor-tui/tests/terminal/models.rs:684-765` update the without-files
  and broad-home paths. Keep the explicit `--no-trust` path on its
  old prompts. Update the restoration table at
  `fusor-tui/tests/terminal/models.rs:979-1011` and
  `fusor-tui/tests/terminal/models.rs:1063-1084`. In both first-run
  sequences at `fusor-tui/tests/terminal/models.rs:1472-1549`, choose
  row 2 and remove the two skips. Check just the matching `Saved.`
  line before defaults. Check saved bytes and absence of the value,
  provider success, model count and file summary. Add equivalent
  terminal cases for rows 3 and 4. Keep the explicit `--trust` coverage
  at `fusor-tui/tests/terminal/models.rs:159-220` and
  `fusor-tui/tests/terminal/models.rs:422-428`. These still take the
  three prompts.
- **Whole process in a terminal.** `continue_with_chatgpt_reaches_chat_in_one_process`
  uses `Rig::bare_fresh` without flags or skipped keys
  (`fusor-tui/tests/terminal.rs:2466-2490`, `fusor-tui/tests/terminal.rs:2531`).
  Drive trust, then Enter alone on the marked row. Require the short
  page prompt. No notice yet. At the account question check that Enter
  alone saves nothing. Mark Yes and confirm. Check exactly the two
  success lines, the solo question and a scripted reply. One process
  ID and session, no repeated address, second trust, invitation or key
  prompt. Repeat with a home budget and check only the separate budget
  line among plan messages on launch stderr. Add Anthropic at the solo question, save the
  pair and start again. Only the usage line and any applicable budget
  line return. Check No at trust leaves delegation off. On decline
  require no success text, session, saved account or tokens.
- **Rig boundary.** Extend only the debug `test-rig` adapter with a
  fixed sign-in outcome for that private test home. It currently scripts
  the provider only (`main.rs:19-20`, `signin_rig.rs:18-47`,
  `signin_rig.rs:74-82`). Require the sentinel, fake subject and absent
  auth file for a new registration. Show a harmless fixed page and use
  the real account list.
  On yes, create a private fake record exclusively. Script the list
  and reply too. No user-supplied endpoint, executable, token or answer.
  Leave the OpenAI base URL unset. The key test helper sets it
  (`fusor-tui/tests/terminal/models.rs:337-350`). The separate local
  issuer test exercises the actual exchange and write.
  Keep the construction and release guards in
  `chatgpt/source.rs:2471-2489` and `chatgpt/source.rs:2547-2611`.
- **Whole process without questions.** Extend `print_mode_asks_nothing`,
  `p_with_no_key_names_the_keys_that_work` and `no_terminal_never_asks`
  (`fusor-code/tests/headless.rs:75`, `fusor-code/tests/headless.rs:1661`,
  `fusor-code/tests/smoke.rs:73`). Check no list, browser, sign-in or
  default save. Preserve the stderr-only refusal
  (`fusor-tui/tests/terminal/models.rs:490-525`).

**Documents.** Show the bare command, trust order, marked first row,
fresh Enter, unmarked account question, three single-line key results,
key storage, solo route and when defaults appear (`README.md:64-77`,
`README.md:147-166`, `README.md:247-255`, `docs/setup.md:3-56`).
Distinguish launches with flags. Keep the pricing explanation in the
guide and README (`README.md:216-224`). Include first-run sign-in in the
unattended-job warning (`docs/headless.md:179-194`). Move the first-run
half of **Continue with ChatGPT** from `docs/roadmap.md:16-17` to
`CHANGELOG.md:6`. Leave setup on the roadmap. Ship without waiting for it.

## 4. Later, offer ChatGPT at setup's OpenAI prompt

This part does not block parts 1 to 3. Until it lands, keep the existing
setup prompts and describe them as such (`docs/setup.md:109-116`).

**Change** `setup.rs`, `login.rs`, `launch.rs`, `chatgpt/source.rs`,
`fusor-code/tests/setup.rs`, `fusor-tui/tests/terminal/models.rs`,
`docs/setup.md`, `README.md`, `docs/headless.md`, `docs/roadmap.md` and
`CHANGELOG.md`.

### What a person sees

Keep Anthropic first and OpenRouter last. When interactive setup would
ask for an OpenAI key, show this list first.

```text
How would you like to use OpenAI?

  1. Continue with ChatGPT
  2. Enter an OpenAI API key
  3. Skip

No row is marked. Press ↑ ↓ or 1 to 3, then Enter.
```

Keep this separate setup list unmarked. Row 1 uses parts 1 and 2 and
returns to setup. For a new sign-in print the two success lines in
part 3. On reuse skip the browser and print only

```text
Fusor uses your plan's allowance, and your credits if you allowed that in ChatGPT. Set a limit at https://chatgpt.com/settings/usage.
```

No address, launch invitation or budget line. Keep the home-setting
restrictions and repair wording from part 3. Never sign in just because
a provider was missing.

If the home choice or sign-in would keep the plan ahead of a key,
add this detail on row 2. Storing a key in setup changes no preference.

```text
     A saved key won't override your ChatGPT plan.
```

Row 2 opens the appropriate hidden prompt. Skip or Esc is the previous
empty answer. Keep a refused stored key on disk when skipped.

```text
OpenAI API key (Enter to skip):
```

```text
OpenAI API key (Enter to keep the stored key):
```

Continue with the remaining provider after any of the three choices. For example,
with a checked Anthropic key, a newly granted plan and no saved models,
these are the OpenRouter prompt and the resulting pairing lines.

```text
OpenRouter API key (Enter to skip):
```

```text
Pairing: lead anthropic:claude-opus-5-5, sidekick openai:gpt-6-luna
Code goes to: anthropic (lead claude-opus-5-5), openai (sidekick gpt-6-luna, ChatGPT plan)
```

Keep the price, availability and save lines (`setup.rs:725-756`,
`headless.rs:365-389`). With only the plan and no pair to keep, say

```text
A plan alone gives no default pair.
Run fusor to choose a solo lead, or add an Anthropic key in fusor setup.
```

### How setup uses the answer and checks the pair

1. Keep the single provider loop. It currently asks on a missing key
   and on an authentication refusal of a stored key
   (`setup.rs:250-285`). Add a setup-only choice at both points,
   before the hidden read. A usable key, an environment key refused
   by its provider and a key the provider could not check have no
   new prompt. Never inject the question into the shared launch
   key reader. Distinguish the setup and launch paths in `SetupIo`
   (`setup.rs:152-188`).
2. Require interactive setup, terminal stdin, stdout and stderr, and
   a drawable `TERM`. Reuse the list and account reader on one input.
   Keep echo off across the transition to a key, flush before that
   read and restore on every exit. Drive the list and async sign-in
   from synchronous setup with its existing runtime, as for a check
   (`setup.rs:205-208`, `setup.rs:430-453`). Never block on it from
   inside itself. Read personal settings only (`setup.rs:396-401`).
3. Carry a separate plan answer containing the expected subject.
   Bypass key entry and retry for that provider on this answer.
   Finish the remaining key checks and the one batch save. Teach the
   same scanner every newly typed key before checking the plan. Never
   put a token, subject or invented key in `KeyStatus`, `ProviderKeys`
   or the credentials file.
4. Today only usable keys form the set at `setup.rs:457-461`.
   `judge` and `offered` consult key results
   (`setup.rs:470-506`, `setup.rs:813-852`). Access is projected for
   the destination line only after the roles have been resolved
   (`setup.rs:359-379`, `setup.rs:594-612`). Changing just that line
   would still recommend Haiku after a successful sign-in.
5. For a plan answer, reload keys after the save. Use the same installed
   backend and `with_backend` with no run flag, just as
   `for_launch` does (`access.rs:105-130`). Require the expected
   `launch_sub` and an open store before checking the list. Extract the
   existing checked open in `launch.rs:799-810` into a function there
   shared by launch and setup. Pass the same selection, backend, paths
   and keys with their scanner. Keep a single call to `open_checked`.
   In setup, drain the returned source with `finish_plan` right after
   the list check, before any further prompt or return. The selection
   owns the checked list (`access.rs:85-93`, `headless.rs:560-580`).
6. Add direct OpenAI to the set of **checked** providers only after
   this succeeds. Pass that set to `default_pairing`. Give `judge`
   the plan as access for a direct OpenAI role. Check every such kept
   or proposed model with `selection.check_role` and the price table.
   Use the same selection's label for the destination and replacement
   question. Reject a missing or unlisted model before writing. Never
   fall through to the key's list or silently recommend another pair.
   On other paths leave the existing key checks and projection alone.
7. Keep runnable saved models, including aliases. Fill only missing
   roles. Preserve the warning and default No for a replacement that
   moves code to another destination. Write only changed roles
   (`setup.rs:524-568`, `setup.rs:613-650`, `setup.rs:695-707`).
   With only a plan, both saved roles may already run. Use the no-pair
   text only when a recommendation is needed and cannot be made.
   The ordinary OpenAI-only error names a key
   (`fusor-provider/src/pairing.rs:36-43`).

### On disk, compatibility and failures

- Keep the existing setup rules for piped key input and
  `--non-interactive` (`setup.rs:68-81`, `setup.rs:256-269`).
  Neither path gets the new list, starts a sign-in, opens a browser,
  writes an auth record or makes a new plan request. Leave the three
  key slots in order. Do not consume a line meant for a key or a later
  replacement question.
- Ctrl+C on the new setup list exits 130. An actual sign-in refusal,
  decline or timeout ends setup with its error. Never treat that as
  Skip. No pending typed keys are saved on an early abort. No model
  defaults are written. Part 1's registration and revocation rules
  still apply.
- Keep one merge of typed keys, or one replacement with a private
  `credentials.json.bad` backup for a broken file
  (`setup.rs:398-428`, `setup.rs:327-354`, `credentials.rs:110-126`).
  A plan-only answer never replaces a credentials file. A failed key
  save, a stored grant with no usage, a changed subject, an unavailable
  list, a missing price for a plan role or no pair exits 1 with the
  reason. Do not undo any completed credential save. Never start chat
  from setup.

### Acceptance

- **Unit.** `setup_offers_chatgpt_only_before_an_openai_key_read`
  covers both prompt sites, all sources, skip, blocked rows and the
  shared launch reader. `setup_counts_a_checked_plan_before_judging_roles`
  covers Anthropic plus plan, plan alone, two runnable saved roles,
  routed pairs, missing Luna and an unavailable list. Count one list
  and a drained source. Keep `the_destinations_line_names_the_access`
  (`setup.rs:872-904`).
- **Source guard.** Extend
  `only_the_selected_launch_builds_plan_access`
  (`chatgpt/source.rs:2452`, `chatgpt/source.rs:2517-2592`) to pin
  exactly the two callers of the shared function. Retain the single
  checked open, backend and constructor counts, exact personal
  selection, key removal and the gated rig. No new `chatgpt::` imports
  or raw plan constructors outside the guarded module.
- **Terminal rig.** `setup_can_sign_in_between_anthropic_and_openrouter`
  verifies the unmarked setup list, order, explicit choice, account
  rejection and success. Pin the short page and two-line success.
  Check no repeated address, invitation, budget line or extra OpenAI
  prompt. Check exact destinations, file modes and exit.
  `setup_can_keep_a_sign_in_or_paste_a_key` checks only the usage line
  on reuse, a fresh hidden read, the refused-file prompt, Esc and no
  echo. Keep setup's batch key report separate from part 3's result.
  `setup_with_just_the_plan_points_to_a_solo_chat` checks exit 1,
  the retained record and no defaults.
- **Whole process.** Keep `setup_writes_pairing_and_credentials_0600`,
  `setup_non_interactive_never_prompts`, `setup_replaces_a_refused_stored_key`,
  `setup_replaces_a_broken_credentials_file_and_keeps_a_copy` and
  `setup_asks_before_moving_a_saved_model_to_another_destination`
  (`fusor-code/tests/setup.rs:128`, `fusor-code/tests/setup.rs:173`,
  `fusor-code/tests/setup.rs:307`, `fusor-code/tests/setup.rs:381`,
  `fusor-code/tests/setup.rs:676`). Add
  `piped_setup_and_non_interactive_setup_never_start_sign_in` with a
  marker for any attempted presentation. Compare auth bytes and the
  exact input consumed. Include `--non-interactive` on a terminal.

### Documents for later setup

Finish the OpenAI instructions in `docs/setup.md:109-147`. Show setup's
choice and the difference between new and reused sign-ins. Keep the
precedence and unattended-job warning in `README.md:147-155` and
`docs/headless.md:179-194`. Name all three sign-in entry points there.
Move the remaining setup half of `docs/roadmap.md:16-17` to
`CHANGELOG.md:6`. Make **Sign in from chat** the remaining item under
that heading (`docs/roadmap.md:18-19`). Keep the separate model picker
and plan work on the roadmap (`docs/roadmap.md:42-64`).

## Limits and checks for every part

Leave `/login`, `/logout`, relaunching a running chat and device-code
sign-in out. Later parts 3 to 7 stay separate
(`docs/plans/2026-12-18-chatgpt-sign-in-step-5.md:1101-1125`).
No new model picker, coverage labels, usage meter, acknowledgement,
list cache, missing-sidekick warning at login, unpriced models, signal
cleanup after callback, sharing-refusal changes, device help, wider
secret handling, capture matrix or long guides. An external kill can
still interrupt cleanup. The ordinary account decline must still
finish revocation before returning.

After each part run its unit, terminal and whole-process cases on macOS
and Linux. Run the full workspace checks both with and without the rig.
Keep the three process cases in the existing test job
(`.github/workflows/ci.yml:201-212`). Check a release build with the
rig feature enabled as well. Its test switches must have no effect.
