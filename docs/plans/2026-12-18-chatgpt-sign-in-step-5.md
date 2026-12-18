# ChatGPT sign-in, step 5: commands and launch

**Spec** — [ChatGPT sign-in](../specs/2026-12-15-chatgpt-sign-in.md), build order 5.
**Base** — `b01a0d3cba5b5462b2df74ca1b3076937dfb03f4`.

A person signs in with `fusor login`, opens the printed page and confirms
the account in the terminal. From the next launch, a sign-in wins over
an OpenAI API key unless the person chooses the key. A plan turn uses
the billing, pause and recovery paths from step 4.

Only 5f enables this path and changes the store. Step 6 adds sign-in
inside the chat. Steps 5 and 6 ship in the same release.

## Spec proposals this step builds to

| Number | Effect here |
|---|---|
| 1 | The joint release disclosure names `/logout`. Its command and confirmation belong to step 6. |
| 7 | A first account or a change of account needs confirmation before storage. Mark unverified, absent and dropped email separately. |
| 8 | If the question might be needed, stop before the browser step without a usable terminal. |
| 9 | No opener gets the terminal. This release prints the URL on every machine. |
| 10 | Give the SSH port-forward route alongside moving the file over SSH. |
| 14 | Leave the prompt's `sign in` action for step 6. Release both steps together. |
| 16 | Device authorisation stays parked pending discovery support and permission for this registration. |

Proposal 15's explanatory command is later. The other chat proposals
change no command or launch in this step.

## Parts and order

| Part | What it adds | Needs | Estimated lines including tests |
|---|---|---|---:|
| 5a | Home settings, snapshot, selection, two launch methods and three key captures | Base | 610 |
| 5b | Account evidence, confirmation and the locked write | Base | 740 |
| 5c | Unregistered commands, printed URL and one live check | 5a and 5b | 1,100 |
| 5d | Effective availability, launch stops and the solo question | 5a, then 5c on shared files | 825 |
| 5e | Shared provider, scanner, spare key, notices and destinations | 5d | 985 |
| 5f | Schema 3, public entry points, three process tests and release text | 5e | 1,180 |

5a and 5b can run in parallel. They meet in 5c. The critical path is
5b → 5c → 5d → 5e → 5f, with 5a also required at the join.
The pure planner cases in 5d can start after 5a. Land 5c's changes to
`access.rs` before 5d uses its reasons and text.

| Shared files | Order |
|---|---|
| `main.rs`, `chatgpt/mod.rs` | 5a declares the launch interface and implementation. 5c declares the command code. 5f registers it in `main.rs`. |
| `chatgpt/flow.rs` | 5b adds confirmation. 5c adds the presentation option and the ignored test. |
| `access.rs` | 5a selection, 5c shared reasons, 5d role checks, 5e preparation, 5f installation |
| `launch.rs` | 5a result type, 5d planning inputs, 5e client assembly, 5f source and flag |
| `launch_plan.rs`, `tui_cmd.rs`, `headless.rs` | 5d availability, 5e final scanner and destinations, 5f run argument in `headless.rs` |
| `chatgpt/bridge.rs` | 5a record projection and open, 5e learning on load |
| `fusor-tui/src/commands.rs` | 5e destinations and eligibility, 5f command list |

Paths without a crate start at `crates/fusor-code/src/`. Other crate
paths start at `crates/`.

## Spec corrections needed

- `pairing.rs` lives in `fusor-provider/src`. `default_pairing` already
  gives the right order. The first-run planner now decides whether to
  ask for keys, offer a solo lead or ask about defaults.
- `flow::finish` currently compares subjects inside the write.
  `SignedIn.new_account` also looks in the client map. A switch back to
  a known client still needs a question. The shared reader takes a
  marked row and Enter. Replace the spec's typed yes.
- `flow::Options` has `switch`, `reconsent` and `port`. Add
  `no_browser` for presentation only. A new registration, including a
  switch, has no automatic fallback from 1455. A given port never falls back.
- `source::plan_openai` already returns a scanned provider and its source.
  `Provider::check` returns IDs. It loses the list shape. The stream
  decoder combines completed and incomplete and fills missing usage with
  zeroes. The live check needs the facts before those conversions.
- `Session::open` and `ModelSwitch::queue` require prices. This release
  keeps that rule. `status::App::lead` already says `Using ChatGPT plan`.
  `/sidekick` already has a handler when there are plan hooks.
- `jsonl::append` stamps both logs and journals. `print_new_lines` copies
  committed log bytes to standard output. A store version and the minimum
  version needed to read a line must be separate.

## The boundary through 5e

Keep `nothing_at_launch_builds_plan_access_yet` unchanged. It scans
every Rust file under the binary's `src` outside `chatgpt/`, tests included.
It pins five mentions of `chatgpt::` or the field `.plan`. It forbids
`plan_openai`, `PlanSource::new` and `OpenAiProvider::plan` there.
Keep the single `plan: None` in `launch.rs` and the one call starting
`key_provider(None,`. Keep `only_the_confirmed_answer_moves_openai_to_the_key`
throughout, including its checks on the private hook and the confirmed answer.

`access::installed() -> Option<Arc<dyn Backend>>` returns literal `None`
until 5f. The parser has no new commands or flag. No setting, environment
variable or debug executable can enable the path. The disconnected
modules may use a temporary `dead_code` allowance at their declaration.
Keep the flat sign-in module's lint block, source guards and trailing
test modules. No printing, process creation or environment access in its
production code.

## Rules and their tests

| Rule | Tests |
|---|---|
| Only the person's home layer and run flag choose access. No folder key, gateway, sign-in request or answer. | 5a's layer matrix and `a_folder_cannot_start_or_confirm_login` |
| Refresh and revocation go only to the stored issuer. Plan bearers go only to the fixed model and response endpoints. Any OpenAI base URL blocks plan use. | `tokens_go_only_to_the_stored_issuer_and_no_redirect_is_followed`, `the_plan_token_goes_only_to_api_openai_com`, `the_plan_client_follows_no_redirect`, 5d's base URL cases |
| No sign-in secret enters a log, journal, cache, child environment or either role's input. | `a_record_is_learned_before_the_first_input_or_request`, `a_learned_token_is_redacted_by_every_clone_and_an_open_stream` and 5e's environment test |
| No automatic fallback to a key at launch or after a failure. A session change needs the person's confirmed answer and priced models. | `only_a_sign_out_no_record_or_a_never_signed_in_record_lets_the_key_be_chosen` (5a), `an_ended_sign_in_or_one_without_plan_usage_stops_launch_and_never_uses_the_key` (5d), `a_plan_builder_has_no_openai_key` and `only_the_confirmed_answer_moves_openai_to_the_key` |
| A run on a key without a sign-in record keeps stdout, stderr, JSON, stream, journal, request bodies and exit codes byte for byte. | `a_key_run_keeps_its_bytes`, `api_key_request_bytes_are_unchanged` and both timestamp pins in 5f |
| An unattended run never asks, opens a browser, marks a notice or changes access. | `print_mode_asks_nothing`, `setup_non_interactive_never_prompts` and the three 5f process cases |
| Typed-ahead input, a paste and a held key cannot keep an account. | `the_account_list_requires_a_fresh_mark_and_enter` and 5c's browser-wait case |
| A stopped launch starts no resumed task. | `a_plan_stop_precedes_resumed_work` |
| Only 5f exposes plan access and changes the schema. | `the_public_entry_points_are_closed` and the launch guard through 5e, then `only_the_selected_launch_builds_plan_access` |

## 5a. Read the choice

| Files | Change |
|---|---|
| `fusor-config/src/{settings,lib}.rs` | Expose `OpenAiSettings`, `OpenAiAuthChoice` and `MergedSettings::openai_settings`. |
| `main.rs`, new `access.rs`, `launch.rs` | Declare `Backend`, `Snapshot`, `Selection`, `select`, `installed` and `launch::OpenedPlan`. |
| `chatgpt/mod.rs`, new `chatgpt/bridge.rs` | Implement the interface using the existing store and provider constructor. |
| `fusor-config/tests/settings.rs`, `fusor-code/tests/{headless,delegation}.rs` and `fusor-code/tests/fixtures/` | Layer cases and three captures of ordinary runs. |

### Tasks

1. In `load_settings` take the choice and a `base_url_set` bit from the
   raw `Scope::FusorUser` object before `sanitise`. Keep this projection
   alongside `cache_pins`. `check_typed_leaves` drops a malformed URL.
   Presence includes null, malformed values and the official origin itself.
   Keep the parsed `base_url` getter and all existing reports unchanged.
   `providers.*` is already known. A file named by `--settings` has
   `Scope::Flag` and cannot supply these inputs.
2. Use exactly two synchronous methods on `access::Backend: Send + Sync`.

| Method | Result |
|---|---|
| `snapshot(&self, dir: &Path, scanner: &Scanner)` | `Result<Snapshot, String>`. Project `store::load` to state, account, optional safe email, grant, usable client and refresh issue time. Keep missing distinct from `none`. 5e teaches the scanner. |
| `open_plan(&self, dir: &Path, scanner: &Arc<Scanner>, sub: &str, base_url_set: bool)` | `Result<launch::OpenedPlan, String>`. Return `provider: Arc<dyn Provider>` and `source: PlanSource` from the single call to `super::source::plan_openai`. |

   Use the existing `PlanSource` import in `launch.rs`. The bridge returns
   closed error text. No raw tokens, client ID, record or endpoint cross the
   interface. Treat a dangling record link as unreadable. Only a truly
   absent path permits automatic key selection. Follow `refresh::Current::check` for the remaining ended
   state. Keep `only_a_refusal_that_still_holds_ends_a_sign_in` intact.
3. Make `select(flag, home, snapshot, has_key)` pure. Return access,
   reason, key presence and the launch subject where applicable. Use
   `provider_keys` for the real key, nonempty process value before
   `credentials::load`. Use `ConfigPaths.fusor_dir` throughout.

| First match | Selection |
|---|---|
| Unreadable record | Return its own remedy, even on an explicit key choice. No inference from absence. |
| `--openai-auth chatgpt` or `api-key` | Flag wins for this run. |
| Home `providers.openai.auth` | `"chatgpt"` or `"apiKey"`. Any other value is invalid. |
| `signed_in`, including no usage, or `ended` | Plan, even with a key. |
| Missing, `none` or `signed_out` | Key when present, otherwise no access. |

A forced choice stays selected if unusable. The invalid-setting text is
`providers.openai.auth in ~/.fusor/settings.json must be "chatgpt" or "apiKey".`
Use the person's actual home path when different. No new text reaches a run yet.

### Tests

- **First failure** — `a_sign_in_wins_over_a_key_and_the_setting_reverses_it`
  expects the plan with both credentials. Cover both settings, opposite
  flags, wrong case and a missing forced credential.
- `only_a_sign_out_no_record_or_a_never_signed_in_record_lets_the_key_be_chosen`
  covers every automatic row, a pending registration, stale grant bits
  and every unreadable cause. Only the last row permits a key.
- `a_repository_cannot_choose_the_access` tries all `PROJECT_SETTINGS_FILES`,
  trusted and declined, managed, compatibility user and flag files.
  Include provider objects, helper and environment keys, auth, URLs,
  answer and login entries. The home projection and key source stay fixed.
- `raw_home_url_presence_survives_validation` covers each URL case and
  a rejected folder value trying to mask a home value.
- `the_public_entry_points_are_closed` pins `installed`, old help,
  rejected forms, schema 2 and no effect from a planted record. Extend
  this test through 5e.

**Unchanged for a key-only user.** `home_access_preserves_key_settings`
compares `load_settings` and `merge` for values, sources, reports, aliases,
cache pins and parsed endpoints. `a_key_run_keeps_its_bytes` has exactly
three captures using the local servers in `tests/common/mod.rs`.

| Capture | Bytes and outcome |
|---|---|
| Direct keyed solo success, text | Answer, destinations, cost, request body and exit 0 |
| Metered lead and direct keyed sidekick, JSON | Both request bodies, both logs, nonempty journal, complete result, stderr and exit 0 |
| Direct keyed solo provider pause, stream JSON | Raw event lines, final result, matching log, stderr, request and exit 4 |

Use fixed fixture inputs. Substitute only generated paths, IDs, times,
durations, nonces and their derived references consistently. Compare the
remaining bytes in order, including whitespace, schema numbers and omitted
fields. Never reserialize captured JSON. Keep the request fixtures unchanged.

**Closed** — `installed` returns `None`. Both boundary tests pass.
**Out of scope** — command parsing, sign-in questions and launch consumers.

### Verification

```sh
cargo test --locked -p fusor-config
cargo test --locked -p fusor-code
cargo test --locked -p fusor-provider --test openai_key_pin --test request_pin
```

## 5b. Confirm the account

| Files | Change |
|---|---|
| `chatgpt/idtoken.rs` | Extend `Claims` with email evidence. Preserve signature and claim checks. |
| `chatgpt/flow.rs` | Add the terminal preflight and an owned confirmation hook to `sign_in`, `sign_in_within`, `Rest` and `finish`. |
| `chatgpt/fake.rs` and the existing tests in both modules | Vary signed claims and hold the answer, write and revocation independently. |

### Tasks

1. After verification keep the optional safe email and whether `email`
   and `email_verified` were present. Use `EmailMark` on the question.
   Only JSON true verifies an address.
   Keep the 254-character and `displays_plainly` checks. Drop an empty,
   malformed or unsafe address. A missing claim is distinct from one
   dropped. The question takes a safe subject and this evidence only.
   Persist the same optional email as before. Store no mark.

| Evidence | First line |
|---|---|
| Verified | `Signed in to ChatGPT as <email>.` |
| False, missing or mistyped verification | `Signed in to ChatGPT as <email>. OpenAI has not verified this address.` |
| Dropped | `Signed in to ChatGPT as account <sub>. OpenAI sent an email address that Fusor cannot show.` |
| Missing | `Signed in to ChatGPT as account <sub>. OpenAI sent no email address for this account.` |

   If the **displayed** address fails `str::is_ascii`, append a separate
   line, even when verified.

```text
This address contains non-ASCII characters. Check it carefully.
```

2. From the same initial load that gives `prior`, require a capable
   terminal when there is no account or `switch` is set. Return
   `fusor login needs a terminal to confirm the account.` before host
   creation, discovery, bind or presentation. Keep `prior` even if
   the last client ID was dropped.
3. After `idtoken::verify` and `drop(jwt)` in the spawned `finish`,
   load the current account again. Without a switch, reject a mismatch
   against either subject before asking. Ask on first sign-in and on a
   switch to another subject, including one in `clients`. Re-authorising
   the same account after logout or expiry asks nothing. Never base
   consent on `SignedIn.new_account`.
4. Send `ConfirmAccount` and a one-shot reply sender from the spawned
   task. Hold no lock while waiting. Closed channels decline. On yes
   use `locked` and `Locked::load`, repeat the prior and current subject
   checks and reject a changed account or forget during the question.
   Say `The ChatGPT account changed during sign-in. Run fusor login again.`
   Preserve a rotation of the same account. Use its latest client and
   tokens for the existing switch cleanup. Only the locked write installs
   the grant. Keep the original grant issue time.
5. On no, run `clear_pending(lock, &used)` in one `locked` call. Clear
   only the matching pending ID. Never remove the account's own ID.
   Use the existing common failure path to revoke the new refresh token
   exactly once after unlocking, even if cleanup failed. Return
   `SignInError::Declined` with the cleanup error, if any, and
   `token::Revoked`. A declined first attempt can leave `none`.
   Preserve the other rejection and revocation paths.

### Tests

- **First failure** — `a_first_sign_in_or_a_new_account_is_stored_only_after_the_person_confirms_it`
  holds the reply. No grant is stored. A second writer can take the lock.
  Exercise first, pending, forgotten, switch and switch back.
- `the_question_marks_an_unverified_email_and_says_when_one_was_dropped_or_missing`
  checks every line, invalid marks, excessive length and unsafe characters.
  `only_a_shown_non_ascii_address_adds_the_warning` covers a non-ASCII
  local part and domain, verified and unverified, ASCII and both fallbacks.
- `a_reauthorisation_of_the_same_account_asks_nothing` includes a missing
  client ID, same-account switch and reconsent.
- `another_account_without_switch_is_refused_before_any_question` changes
  each snapshot separately. No question, one revocation, `--switch` remedy.
- `an_unconfirmed_sign_in_revokes_its_tokens_and_leaves_the_record_as_it_was`
  checks no, dropped sender or receiver, failed cleanup and failed revoke.
  Compare every retained field and take the lock during `revocation_held`.
- `a_concurrent_account_change_invalidates_yes` races forget, switch
  and rotation. Only the same-account rotation survives the comparison.
- `fusor_login_without_a_terminal_stops_before_the_browser_when_it_would_have_to_ask`
  counts zero presentations and discovery calls. A known account without
  a switch can still re-authorise by the printed URL.

**Unchanged for a key-only user.** No existing key function changes.
`a_key_run_keeps_its_bytes` covers the three ordinary runs.
**Closed** — only library tests supply a hook. The launch guard stays green.
**Out of scope** — command dispatch, terminal ownership and signal handling.

### Verification

```sh
cargo test --locked -p fusor-code --bin fusor chatgpt::
```

## 5c. Commands and the printed URL

| Files | Change |
|---|---|
| `main.rs`, new `login.rs` | Declare the module. Define `LoginArgs`, `LogoutArgs`, terminal presentation, `account_question` and the command runtime. Use a test parser. |
| `chatgpt/mod.rs`, new `chatgpt/command.rs` | Add `run_login`, `status` and `run_logout`. Pass lines and questions to `login.rs`. |
| `chatgpt/flow.rs`, `access.rs` | Pass the presentation option, share reasons and add the one ignored live check in the trailing tests. |
| `fusor-provider/src/{lib,provider,openai/sse}.rs` | Observe list shape and completed usage under `test-util` only. |

### Tasks

1. Derive the argument structs. The help text is below. `--status` stands
   alone. The four sign-in options combine. Only logout accepts `--forget`.
   Invalid forms use the parser's usage error and exit 2.

| Form | Help |
|---|---|
| `fusor login` | `Sign in with ChatGPT for OpenAI requests.` |
| `--status` | `Show the saved sign-in and which access a launch would use.` |
| `--switch` | `Sign in to another ChatGPT account.` |
| `--reconsent` | `Ask ChatGPT for consent again.` |
| `--port PORT` | `Listen on this loopback port for the browser to return.` |
| `--no-browser` | `Print the sign-in page without opening a browser. This is the default.` |
| `fusor logout` | `Revoke and remove the ChatGPT sign-in.` |
| `--forget` | `Delete the sign-in file and registered clients without revoking tokens.` |

2. Use `Launch::here`, `load_settings` with `TrustState::Untrusted`
   and no flag file, and the personal key sources. No project trust
   question or update check. For actual login call `SessionStore::open`
   on the Fusor home before authentication. A failed open gives
   `fusor: <store error>` and 1. Use `IssuerClient::new(Issuer::openai())`,
   `flow::Ctx` and `flow::sign_in`. Copy the four options directly into
   `flow::Options`. Parse ports 1–65535. Add `no_browser: bool` and
   pass it to `present(url, no_browser)`. Have the callback report a
   failed write. Both values print the URL. No process starts.
   Only `reconsent` adds `prompt=consent`. The inner command accepts
   an issuer client so its tests can pass `FakeIssuer::client`. Only
   the real command constructs the fixed issuer. Keep the two launch
   methods independent of command I/O. Pass the safe question lines
   and reply across to `login.rs` without importing the guarded module.
3. Print this disclosure before presentation, followed by the page line
   and the whole URL on a line of its own. Flush before waiting.

```text
Continue with ChatGPT
Your ChatGPT plan will pay for OpenAI requests. Your code goes to OpenAI as it does with an API key.
The sign-in is kept in ~/.fusor/chatgpt-auth.json. fusor logout (or /logout) removes it.
Turns on your ChatGPT plan use your plan's allowance. If you allowed it in ChatGPT, they can also spend your credits. Fusor cannot show what they cost; dollar budgets do not count them.
Open this page in a browser to sign in:
<url>
```

With `"apiKey"` replace line two with
`Your setting providers.openai.auth keeps OpenAI requests on your API key, which is metered. Signing in changes nothing until you change it. Your code goes to OpenAI either way.`
Define `access::stop_text` here with the local reasons in 5d's table.
With a home base URL add its warning before the page line.
Sign-in itself uses the fixed issuer. No login-time list request.
A presentation failure closes the listener and returns 1 with
`Could not show the sign-in page.`

4. Require terminal input and output and `fusor_tui::ask::can_ask(TERM)`
   for a possible question. Give that capability to 5b before discovery.
   Missing capability gives its terminal line and exit 2, even with
   `--no-browser`. A known-account return can use the URL without asking.
   Poll the sign-in future alongside the question receiver. When it
   closes without a question, await the sign-in. When it asks, run
   `fusor_tui::ask::ask` on one `Input`. Use the 5b lines as the intro
   followed by this unmarked `Question`.

```text
Is this your account?

  1. Yes, keep this sign-in
  2. No, discard it

No row is marked. Press ↑ ↓ or 1 to 2, then Enter.
```

Set `marked: None`. Only `Answer::Row(0)` accepts. Keep the reader's
drain before the cursor query, full-fit rule, quiet second after drawing,
pause restart on early keys, repeats and paste, 50 ms burst rejection
and restart when the rows reappear. Neither `y` nor an unmarked Enter
accepts. Esc, raw Ctrl+C, EOF and read errors decline. Await cleanup.
No second input reader or pre-chat signal listener.

5. Success goes to stdout, failures to stderr. Use the following lines.

| Result | Text and exit |
|---|---|
| Stored | `Signed in as <email>.` or `Signed in as account <sub>.` Exit 0. |
| A key would lose precedence | `Your ChatGPT sign-in takes precedence over your OpenAI API key. To use the key, set providers.openai.auth to "apiKey" in ~/.fusor/settings.json.` |
| Forced key | `Your setting providers.openai.auth keeps OpenAI on your API key. Nothing changes.` |
| Stored without usage | `Your plan does not grant usage to this app. Run fusor login --reconsent.` Add 5d's key clause only with a key. Exit 0. |
| Previous tokens replaced on switch | `Previous tokens revoked.` or `Fusor could not confirm revocation of the previous tokens. Disconnect the previous sign-in in ChatGPT's settings.` |
| Declined | `Not signed in. Nothing was stored.` and the revocation line below. Add `Could not clear the pending client: <store error>` on cleanup failure. Exit 1. |
| Other sign-in failure | `fusor: <SignInError::fmt>`, exit 1. Preserve the closed denial, timeout, busy-port, invalid-grant, account and discovery messages. |
| Failed first attempt with a key still selected | Append `Your OpenAI API key stays in use.` only if a fresh snapshot confirms it. |

6. `--status` does a plain local load. No migration, lock, cleanup,
   discovery, refresh, list or write. Print these five lines and exit 0
   for readable states, including an ended sign-in.

```text
ChatGPT sign-in: <no record|none|signed_in|ended|signed_out>
Account: <email|account SUB|none>
Plan usage: <granted|not granted|not signed in>
Refresh token expires: <about TIME|unknown|not applicable>
OpenAI access: <ChatGPT plan|API key|none> (<reason>)
```

Use `refresh_issued_at.checked_add(SignedDuration::days(30))` and
`rfc3339_seconds`. Overflow gives `unknown`, no tokens `not applicable`.
Ignore stale grant bits outside `signed_in`. Reasons are
`providers.openai.auth is "chatgpt"`, `providers.openai.auth is "apiKey"`,
`a sign-in takes precedence`, `no ChatGPT sign-in` or `no sign-in or API key`.
For a forced missing key use `none (providers.openai.auth is "apiKey", no API key found)`.
For a known block append `Launch would stop: <reason>`. An unreadable
record gives its `StoreError::fmt` remedy and 1. Invalid auth gives 2.

7. Ordinary logout calls `flow::sign_out`. Treat an absent, `none` or
   already signed-out record as `Not signed in to ChatGPT.` Otherwise
   print `Signed out of ChatGPT.` and exactly one of these lines.

```text
Tokens revoked.
There were no tokens to revoke.
Fusor could not confirm that the tokens were revoked. Disconnect Fusor in ChatGPT's settings to be sure they are dead.
```

Completed local removal returns 0. Failure to remove returns 1 with the
store error. If the next launch would select a present key, add
`The next launch uses your OpenAI API key, which is metered.`
`--forget` goes directly to `store::forget`, even for an unreadable
record. It removes both names without network access and leaves
`host-id`, keys and sessions alone. Print the absence line or
`Forgot the ChatGPT sign-in and registered clients. Tokens were not revoked. Disconnect Fusor in ChatGPT's settings.`

### Tests

- **First failure** — `a_setting_for_the_key_changes_the_disclosure_before_the_browser`
  compares the ordered lines with a key setting, normal precedence and
  a base URL. No opener or list call in any case.
- `the_login_parser_passes_the_four_options_unchanged` checks all forms,
  conflicts, port limits, the URL's consent parameter and opt-out parity.
- `input_typed_during_the_browser_wait_does_not_answer_the_question`
  holds the fake browser callback. Queued yes, digits and Enter select
  nothing on entry. `the_account_list_requires_a_fresh_mark_and_enter`
  drives `Asking` through paste, repeats, bursts, resize and one valid answer.
- `a_folder_cannot_start_or_confirm_login` supplies hostile provider,
  environment, permission and answer settings. No path starts login
  except the explicit command. No file supplies the reply.
- `a_failed_first_sign_in_says_the_key_stays_in_use` exercises denial,
  timeout and decline, a failed switch and a forced plan.
- `status_never_writes_or_contacts_the_issuer` covers the five states,
  time overflow and each remedy. `logout_and_forget_have_different_effects`
  covers rotation, failed revocation, repeat logout and unreadable deletion.
- `the_probe_distinguishes_an_empty_usage_object_from_no_usage` uses
  `FakeResponses` with both list shapes, incomplete, failed and completed
  streams. `FakeIssuer`, `grant_with` and `browse` supply signed claims
  and the actual loopback callback in ordinary tests.

### Live check

From the repository root, in a private terminal, the owner runs

```sh
cargo test --locked -p fusor-code --bin fusor -- --ignored --exact chatgpt::flow::tests::owner_checks_chatgpt_plan --nocapture --test-threads=1
```

Open the displayed page and confirm the account. This can spend plan
allowance or credits for one short request. The ignored test creates a
private `tempfile::TempDir` and passes its path directly to the store and
`Ctx`. Use the real issuer, normal sign-in, printed page and unmarked
question. Require an interactive terminal. The URL and account are confined to the
live confirmation UI. Keep the five-line results writer separate from
that UI. It accepts only the following facts.

```text
Claims present: <names>
Model list shape: <data[].id|models[].slug|unrecognised|not checked>
Listed slugs: <slugs|none|not checked>
Default sidekick listed: <yes|no|not checked>
Usage on response.completed: <yes|no|no completed response|not checked>
```

Report the required verified claim names and presence of `email` and
`email_verified`, never values. With usage granted, open the normal
scanned provider and call `check`. Send the probe only to `pairing::SIDEKICK`.
If it is not listed, skip the POST and report that it is not listed and
that usage was not checked: the check never sends a request to a model
the person did not expect. Send `Reply with OK.` with no tools or project
content.
Consume the stream to completion. Use `std::future::poll_fn` on the boxed
stream. Do not print the reply.

Use a task-local observer scoped to the test future, behind the provider's
existing `test-util` feature. In `model_ids` record the selected array shape
before flattening. In `Accumulator::handle` record only whether a
`response.completed` event has a usage object. No new endpoint, transport
or raw response capture. Reject unsafe or secret-bearing slugs. Drain the
source, sign out after every stored grant even on a failed probe, then
drop the temporary home. Fail with a fixed stage name on error or
unconfirmed cleanup. No assertion dumps, headers, claim values or token
files in the report. A missing usage object requires a reliable prompt
size estimate for threshold compaction before release.

**Unchanged for a key-only user.** `main` has no new match arm.
`openai_check_lists_the_keys_models` and `the_model_list_reads_both_shapes`
pin `model_ids`. `api_key_request_bytes_are_unchanged` and
`a_key_stream_keeps_its_two_error_texts` pin the key request and
`Accumulator::handle` with the observer inactive. Keep the three captures.

**Closed** — the argument types are used only by the test parser.
`the_public_entry_points_are_closed` still rejects both command names.
**Out of scope** — CLI registration, setup, opener, cache and external
signals. Two spec tests wait for their corresponding features,
`the_opener_gets_no_terminal_and_is_not_run_over_ssh_or_without_a_display`
for the opener and `login_device_says_it_is_not_available_and_contacts_nothing`
for device help.

### Verification

```sh
cargo test --locked -p fusor-code --bin fusor
cargo test --locked -p fusor-provider --features test-util
cargo test --locked -p fusor-tui --lib ask::
```

## 5d. Choose the roles and stop before a request

| Files | Change |
|---|---|
| `access.rs` | Add `Selection::available`, `check_models` and `check_role`. Keep the list in memory for one launch. |
| `launch.rs`, `launch_plan.rs` | Pass the selection into `prepare_resuming`'s `usage` and `plan_for`, `plan`, `Interactive`, `settle`, `can_run`, `with_defaults` and `launch_question`. |
| `defaults.rs` | Apply the same eligibility in `ask_defaults` and `offers` before a row can be saved. |
| `tui_cmd.rs`, `headless.rs` | Use effective availability for the resume picker, model resolution and profile. Keep the existing pairing table. |

### Tasks

1. Keep `first_run::attended` or `unattended`, the accepted folder
   snapshot and `load_noting` ahead of model planning. The resume picker's
   early `picker_usage` check reads only personal inputs. Pass effective
   availability to `find` and `picker_provider` for an explicit default.
   No network in the session picker. Select afresh at actual launch.
2. Start with `ProviderKeys::available()`. Insert `ProviderId::OpenAi`
   for a sign-in or an effective forced plan, even if blocked. Never
   insert a pretend key. An explicit key choice still needs a real key.
   Use the set in `choose_models`, `run_profile`, both empty-set
   branches of `settle` and every question. Keep `Destination::of` and
   the price requirement for a folder model. A folder cannot supply
   a new destination, credential, account or saved default. Reject an
   ineligible folder candidate through the existing refused-model path.
   A blocked personal selection cannot be repaired by a folder.
3. Check the lead, then the sidekick only when `may_delegate`.
   A selected direct plan role bypasses `provider_key` only. Keep
   `built` and `PriceTable::require_ref` in both passes. A plan model
   must also be listed. Use a hard `Err` before `Plan::Cannot` can
   offer alternatives, before `restored.sidekick.take_if` can drop an
   earlier choice and before defaults can be written. Recheck the final
   models before `start_delegation`. A resume keeps its provider and
   upstream restrictions.
4. `check_models` takes the scanned provider supplied by 5e. Call
   `Provider::check` once, with no separate list client. Require
   `Ok(Some(ids))`. The existing reader prefers `data[].id`, otherwise
   listed `models[].slug`. A listed ID is an exact match. Reject unsafe
   strings and scanner hits before display. An empty list offers nothing.
   Keep order for the comma-separated `<list>`, or print `none`.
   Never substitute a model, retry with a key or direct a plan error
   through setup's key failure messages.

### Stops

Print `fusor: <reason>` once on stderr and exit 2. No stdout, session
creation, task restart or model POST. An unreadable record stops every
launch. The remaining stops apply when direct OpenAI would run. An unused
blocked selection cannot furnish a client to a later change of lead.

| Condition | Reason |
|---|---|
| Forced plan and no sign-in | `No ChatGPT sign-in. Run fusor login.` |
| Ended or missing account client | `ChatGPT sign-in ended. Run fusor login.` |
| No grant | `ChatGPT sign-in does not include plan usage. Run fusor login --reconsent.` |
| Any personal OpenAI base URL, including the normal origin | `providers.openai.baseUrl is set, and a ChatGPT plan request goes only to https://api.openai.com. Remove the setting, or pass --openai-auth api-key to keep the gateway on the key.` |
| Unlisted model | `Your ChatGPT plan does not list <role> <slug>. Available models: <list>.` |
| No list, transport failure or unsafe list | `Could not check the ChatGPT plan model list. Try again later.` |
| `PlanLimit` on the list | `ChatGPT plan limit reached. Manage usage: https://chatgpt.com/settings/usage.` |
| `SignInEnded` on the list | Use the ended line, the consent line for withdrawn usage, the store remedy for an unreadable record or `The ChatGPT account changed. Start a new session.` |

For the first three lines only, insert
`, or pass --openai-auth api-key to use your API key` before the last
period when a nonempty key exists. With no key the base warning ends
`Remove the setting, or set an OpenAI API key and pass --openai-auth api-key to keep the gateway on the key.`
Test the raw presence bit before opening a client or fetching a list.
Keep the builder's own `BaseUrlSet` refusal as a second check.

Use `StoreError::fmt` verbatim for the record. It names the actual path.

| Cause | Remedy |
|---|---|
| Exposed | `To protect the file, run` followed by the quoted `chmod 600 <path>` |
| Newer | `To continue, upgrade Fusor, or run fusor logout --forget and sign in again` |
| Damaged or foreign issuer | `To sign in again, run fusor logout --forget, then fusor login` |
| I/O or lock | `<path>: <error>` or `waited <seconds> seconds for the lock on <path>` |

### First run and defaults

| Available access | Result without saved names or flags |
|---|---|
| Plan only, no key | Skip the key step. Show the launch question below. No default pair. |
| Anthropic key and plan | Direct `LEAD ✦ SIDEKICK`. The sidekick uses the plan. Absence of its slug stops launch. |
| Routed key and plan | The routed pair uses its own key. No direct credential goes to the router. |
| All three | Direct pair first. A blocked direct sidekick cannot promote the routed or same-provider pair. |
| No sign-in and no forced plan | Existing first-run behaviour, including the key prompts. |

For `Which::NoFusion` with only the plan, use the existing unmarked
question and one priced, listed solo candidate, `pairing::SIDEKICK`.
Use `model_name` and `list_rates`. Do not silently pick a different slug.

```text
With a ChatGPT plan alone, no default fusion can run.

  1. Use <name> alone for this session
     sent to OpenAI · ChatGPT plan · <rates> per million tokens, list rates
  2. Enter an Anthropic key
  3. Quit

No row is marked. Press ↑ ↓ or 1 to 3, then Enter.
```

Retain the unsavable-key omission and adjust numbering. The key row
asks only for that key, then plans again. Esc or Quit exits 2. The solo
answer saves nothing. A named runnable lead without a sidekick can run
alone in chat. Say `No default sidekick is available with your ChatGPT plan alone, so the lead works alone.`
Keep the existing no-repository and delegation-off reasons when applicable.
For `-p` or a terminal that cannot draw the solo question, use exit 2 and
`With a ChatGPT plan alone, no default fusion can run. Name a lead with --model openai:<slug> and pass --no-delegate, or add an Anthropic key.`
Use the candidate's actual slug. For a named lead missing a required
sidekick use `<ref> leads, but no default sidekick is available. Name one with --sidekick-model, or pass --no-delegate to run the lead alone.`

The defaults question still lists runnable pairs only. Keep `pairings`
order, direct, routed, same-provider, followed by any distinct runnable
personal pair in use and `Not now`. Require prices and direct plan
membership. Keep current list rates, destination confirmation, folder
exclusion and both-role writer. A lead that cannot delegate can still
save a future pair. Never save a payer. Keep the first-chat, flags,
resume and terminal gates. No sign-in row appears in either key step.

### Tests

- **First failure** — `auth_chatgpt_without_a_sign_in_stops_launch_and_picks_no_other_sidekick`
  supplies a lead key and both fallback options. Expect exit 2 before either runs.
- `an_ended_sign_in_or_one_without_plan_usage_stops_launch_and_never_uses_the_key`
  checks the two roles, a real spare key and a saved answer. No substitute,
  key client, model request or question.
- `the_launch_stop_offers_the_key_only_when_one_is_present` compares
  the full lines with environment, file, empty and absent keys.
- `plan_access_with_any_base_url_set_refuses_to_launch` covers malformed,
  null, identical and custom origins. No GET, POST or refresh. A folder
  URL cannot set or clear the bit.
- `a_model_the_plan_does_not_list_stops_launch_with_the_list` covers
  explicit, saved and default roles, hidden slugs, both list shapes,
  empty, None, error and one GET for two roles.
- `claude_by_key_pairs_with_a_plan_sidekick` checks direct precedence,
  profile, routed fallback order and no check of an unused sidekick.
- `a_sign_in_alone_gets_the_solo_question_without_a_key_prompt` checks
  all rows, no preselection, print mode and no saved default.
- `a_plan_stop_precedes_resumed_work` exercises a prior answer, changed
  record, unavailable sidekick and a resume with a restartable task.

**Unchanged for a key-only user.** With the plan input absent,
`key_only_planning_is_equivalent` compares `prepare_resuming`'s two
closures, `plan`, `settle`, `can_run`, `launch_question` and
`with_defaults` for resolved models, errors, rows and selected answers.
`the_recommended_pair_is_first_and_the_mark_is_on_the_pair_in_use`
and `no_row_comes_from_a_folders_settings` pin `ask_defaults` and `offers`.
`key_only_resume_and_profile_are_unchanged` covers `picker_usage`,
`find`, `picker_provider`, `choose_models` and `run_profile` with explicit
and default leads. Keep `print_launch_is_unchanged` and the three captures.

**Closed** — tests inject the selection and provider. Public preparation
has no backend. `the_public_entry_points_are_closed` includes the solo path.
**Out of scope** — pricing changes, live pairing, a model cache and setup
login. `a_plan_lead_with_no_known_context_window_stops_launch_unless_compaction_is_off`
waits for later part 5. This release retains the existing window rules
for priced models.

### Verification

```sh
cargo test --locked -p fusor-code --bin fusor -- launch_plan:: launch:: defaults:: tui_cmd:: headless:: access::
cargo test --locked -p fusor-code --test headless
cargo test --locked -p fusor-provider --test pairing --test check
```

## 5e. Share the plan client and isolate the key

| Files | Change |
|---|---|
| `chatgpt/bridge.rs`, `access.rs` | Teach stored tokens on load. Own the result of opening and checking plan access. |
| `launch.rs`, `launch_plan.rs` | Prepare one final scanner and one client. Split the key set before constructing providers. |
| `headless.rs`, `setup.rs`, `tui_cmd.rs` | Restrict `ProviderKeys`, format destinations, carry the view and issue two notices. |
| `fusor-tui/src/{lib,commands,models,tests}.rs`, `fusor-tui/src/{commands,models}/tests.rs` | Pass the display choice and checked IDs, guard a change and suppress a misleading estimate. |
| `chatgpt/source.rs` tests, `fusor-code/tests/headless.rs` | Exercise the real wrapper, the scanner and child environments. |

### Tasks

1. In the bridge's `snapshot` learn both stored values immediately
   through `Scanner::learn` with `chatgpt access token` and
   `chatgpt refresh token`. Do this even for a key override or a
   disabled grant. `ScanningProvider::stream` scans **before**
   `PlanSource::current`. The latter is too late to protect the first
   prompt. Seed the scanner from `keys_and_scanner` before `check_input`,
   `resume::choices` and any provider or task. Keep the existing
   learning of code, verifier and new tokens.
2. Preserve the scanner's `Arc` across a key entered in `settle` on
   a plan launch. Re-read real keys and teach their `secrets()` to
   that scanner. Never replace it under a checked client. A fresh
   launch gets a fresh snapshot, including after `/clear` and `/resume`.
   Keep the process flag. A journalled key choice is only a note.
3. Extract `prepare_access` from `prepare_resuming`. Open the store
   before the first possible refresh. Reuse the resume store. In a
   chat prepare a usable plan even when only a later `/model` might
   use it. In print mode skip opening when no role uses it. Apply
   local refusals before `Backend::open_plan`. Give that method the
   final scanner, selected subject and raw base bit. Call 5d's
   `check_models` on its provider. A failed check blocks direct use
   for this launch. Never treat a check failure as a missing key.
4. Before the ordinary builder sees any keys, run the single
   `key_provider` call on the original set. Only a usable source and
   a real key give a closure. It captures the winning `SecretString`
   and scanner. Building the key client waits for the confirmed answer.
   For **every** plan selection, even a blocked one without a source,
   consume `ProviderKeys` with `without_openai(self)`. Remove the
   direct entry from `keys` and every `OPENAI_API_KEY` entry from
   `found`, including a shadowed file value. Drop the originals.
   A key selection passes the original set through.
5. Give `prepare_clients` and the lazy `LeadProviders.build` closure
   only that resulting set. Neither receives the spare, the original
   keys, a credential loader or the process environment. The only
   remaining credential capable of constructing a metered direct client
   in the plan launch is inside the deferred closure. The scanner retains
   values for matching. The person's environment and files stay intact.
   A miss in the provider map cannot recover a key.
6. Insert the prepared provider once into `Providers`. Skip the ordinary
   direct-key check and construction for that entry. Share its `Arc`
   with `SessionDeps.provider`, the map cloned into `DelegationIn` and
   the map behind the picker. Include usable plan access in
   `LeadProviders.keyed`. For a blocked selection return its reason.
   An unexpected direct miss gives
   `ChatGPT plan access is unavailable. Run fusor login.`
   Keep the launch subject fixed. Every request still consults the source.
7. Pass the one checked ID set on `LeadProviders`. In `change_model`
   apply 5d's membership check to a typed or picked direct target.
   Use `not switched: <reason>`. Keep the existing destination warning
   and price gate. In `Warning::facts_with` give a plan target no
   dollar estimate. Its existing `cost unknown` path leaves
   `estimate_usd` empty. Determine coverage from the launch choice
   even before `request_change` sets `plan_provider`. Keep the present
   picker inventory. After
   `PlanPrompt::key_chosen()` use ordinary key eligibility and estimates.
   Preserve `Controls::lead_provider` and the existing key confirmation.
8. Keep the source through all fallible preparation. On error after
   opening, await `headless::finish_plan`. On success 5f transfers it
   to the existing drains after `drive` and `chat`. No dropped handle
   stands in for a drain. No refresh waits under a terminal question.

### What prints

For a plan role print these two lines once per launch, including resumes,
before `start_delegation` can run a restored task. Always print them in
`-p` on stderr with `fusor: ` on each line. Keep them visible across the
chat's first screen clear using `FirstRun.notes`. A chat with only a
possible later plan lead gets the same conditional notices before use.
Never ask for Enter or set `notice_shown`. Keep both lines out of the
journal and model input.

```text
ChatGPT plan turns are outside dollar budgets. Set a limit for Fusor at https://chatgpt.com/settings/usage.
Turns on your ChatGPT plan use your plan's allowance. If you allowed it in ChatGPT, they can also spend your credits. Fusor cannot show what they cost; dollar budgets do not count them.
```

Give `headless::destinations` and `TuiText.destinations` a display
argument `OpenAiLabel::{Plain, Plan, Key}` defined in `fusor-tui`. Append the suffix once inside
the direct provider group. Keep order and all other groups unchanged.

| Selection | Direct group |
|---|---|
| Ordinary key with no competing sign-in | `openai (lead <id>)` or the old role group unchanged |
| Plan | `openai (sidekick <id>, ChatGPT plan)` |
| Both direct roles | `openai (lead <id>, sidekick <id>, ChatGPT plan)` |
| A key chosen over the sign-in, including the session choice | `openai (lead <id>, API key)` with the same grouping rule |

Use `fusor: sending code to <destinations>` for print mode and
`code goes to: <destinations>` and `code will go to: <destinations>`
in `commands::status`. Use the current choice for both lines. Keep
`Using ChatGPT plan` on the lead where it already appears.

Setup still finds and tests keys. For its replacement question and
`Code goes to: <destinations>` use a local selection for the projected
next launch. With no sign-in keep `Plain`. If a proposed direct role
would be blocked locally, give the 5d reason and exit 1 before saving. No browser,
new key-step option or plan model request in setup.

### Tests

- **First failure** — `a_plan_builder_has_no_openai_key` gives different
  stored and environment keys. Both disappear from the builder's
  `get`, `available` and `secrets`. Drop the cached entry and request
  it again. No client can be built. The scanner still recognises both.
  Repeat with no usable source. A key selection retains its old set.
- `a_record_is_learned_before_the_first_input_or_request` tries both
  tokens in the first prompt and in requests for both roles, also on
  a key override. The scanner refuses them before logging or sending.
  A later key entry and rotation retain old and new coverage.
- `one_plan_client_serves_the_list_both_roles_and_the_picker` compares
  provider pointers and scanner identity. Use `FakeIssuer` and
  `FakeResponses` for one GET, a due refresh and two model requests.
  Confirm one rotation, the right origins and no secret in model bodies,
  logs, journal or output. Changing account pauses the next request.
- `no_tool_environment_carries_a_token` extends the environment probe
  to the lead, delegated task and gate. Check actual child output for
  the fake access and refresh values before and after rotation.
- `the_destinations_line_names_the_access` covers all groups, setup,
  a pending lead, a routed model and the confirmed key choice.
- `an_unattended_run_does_not_mark_the_notice_shown` compares record
  bytes before and after two runs for either initial bit. Each prints
  both notices once on stderr. No input or new JSON fields for the notices.
- `a_failed_preparation_drains_the_checked_source` holds a refresh tail
  across a model rejection. A successful handoff leaves the source open.

**Unchanged for a key-only user**

| Functions | Equivalence test |
|---|---|
| `keys_and_scanner`, `settle`, `find` | `key_only_scanners_keep_both_key_sources` checks winning and shadowed values, replacement keys and picker redaction. |
| `prepare_resuming`, `prepare_clients`, `key_provider`, `LeadProviders.build` | `a_key_launch_builds_no_key_provider`, `the_leads_own_provider_is_launchs_client_and_is_built_once` and `a_provider_built_at_the_switch_uses_the_users_base_url_and_key` preserve construction, reuse and key destination. |
| `destinations`, `setup::run`, `tui_cmd::chat`, `commands::status` | `setup_prints_destinations_and_not_available_lines`, `status_says_where_code_goes_now_and_from_the_next_turn` and the three captures preserve all plain lines. |
| `change_model` and `Warning::facts_with` | `a_key_change_keeps_the_warning_and_estimate` compares the full warning, timing and logged estimate with the empty plan input. |

**Closed** — private preparation accepts an injected backend. The public
path still supplies none and calls `key_provider(None, …)`. Both source
guards and `the_public_entry_points_are_closed` still hold.
**Out of scope** — new picker rows, status facts, notice acknowledgement
and changes to billing, prompts or the session's provider switch.

### Verification

```sh
cargo test --locked -p fusor-code -p fusor-tui
cargo test --locked -p fusor-supervisor --test plan_access
cargo test --locked -p fusor-secrets -p fusor-tools
```

## 5f. Enable the commands and plan launches

| Files | Change |
|---|---|
| `fusor-store/src/{schema,jsonl,log,journal}.rs`, `fusor-store/tests/{store,journal}.rs` | Upgrade the root and write the minimum version for each body. |
| `main.rs`, `headless.rs`, `access.rs`, `launch.rs` | Register commands and flag. Install the real backend and hand off the source. |
| `chatgpt/{source,flow,listener,refresh,token,store}.rs` | Replace the launch guard and remove unused scaffolding. |
| `fusor-tui/src/{commands,app}.rs` and `fusor-tui/src/{commands,plan_prompt}/tests.rs` | Publish `/sidekick` in chats with hooks. Retain the confirmed-answer guard. |
| New `signin_rig.rs`, `fusor-agent/src/fake.rs`, `fusor-agent/Cargo.toml`, `fusor-code/Cargo.toml` | Decorate the real backend in the debug rig. Give the script a model-list answer. |
| `fusor-code/tests/delegation.rs`, `.github/workflows/ci.yml` | Run the three process cases with the binary's rig feature. |
| `README.md`, `SECURITY.md`, `CHANGELOG.md`, `docs/headless.md` | Publish the short descriptions below under the unreleased changes. |

### 1. Migration

Set `SCHEMA_VERSION` to 3. Append `v2_to_v3` to
`[no_store_has_v0, v1_to_v2]` in `MIGRATIONS`. It returns `Ok(())`.
`SessionStore::open` writes `{"schema":3}` on a new store. The existing
migration driver advances a 1 through 2 to 3 and a 2 directly to 3.
No session file or authentication record is rewritten.

Add `jsonl::Record::write_schema(body)` in `jsonl.rs`. Use it in `append` and
the timestamp tests' `check_line`. Choose by body, never by the payer
of the session. Log and journal can each contain 2, 3, then 2.

| Body | Line version |
|---|---:|
| `LogEvent::ModelTurn` with billing or `request.max_tokens == None` | 3 |
| `LogEvent::ProviderError` with billing or either plan error class | 3 |
| `SessionEnded` with `Paused` or `Failed` and either plan error class | 3 |
| `JournalEntry::PlanAccessStopped` or `PlanAccessAnswer` | 3 |
| Every other current body, including ordinary start, resume, turn, failure, `JournalEntry::Plan` and landing | 2 |

Use `PlanCause::of` for the two classes. Keep both timestamp byte strings.
Update fresh-store and migration expectations to 3. Keep ordinary
round-trip lines at 2, including the append to the old version-1
fixture. Change future-version cases to found 4, supported 3. Leave
`migrate_runs_registered_steps_in_order` at its explicit two steps.

Versions 0.1.0, 0.2.0 and 0.3.0 check the root before modifying it.
They report `session store schema 3 is newer than the supported schema 2`.
An older reader already holding the store, or reading a copied log,
also refuses a complete schema-3 line. `jsonl::scan` checks the typed
record's version and, on a decode failure, the header in valid JSON.
Both paths give `NewerSchema`. A committed line is never discarded as
a torn tail. The root cannot stop a process already running on the old
key. Close older copies before upgrading. Logout does not downgrade.

### 2. Connect the public paths

1. Register `Command::Login(LoginArgs)` and `Command::Logout(LogoutArgs)`
   beside `Setup` in `Cli`. Dispatch to 5c. Keep
   `args_conflicts_with_subcommands`. Add `RunArgs.openai_auth` as
   `Option<AuthArg>` with explicit values `chatgpt` and `api-key`.
   Help is `Choose ChatGPT plan or metered API key access for this run.`
   Keep the run flag across the chat loop. Never save it.
2. Install the bridge. At the single call in `prepare_resuming` pass
   `key_provider(source.as_ref(), &keys, &settings, &scanner)` before
   consuming the original keys. Put that result in `Launch.openai_key`
   and `plan: source` in the single literal. Keep the existing hooks,
   three reads of `launch.openai_key`, drain calls and return-to-plan note.
   A source and its checked provider travel together.
3. Replace the two closed-path tests with
   `only_the_selected_launch_builds_plan_access`. Assert one installed
   backend, a source only for selected usable plan access, the same
   source in the deferred hook and launch, schema 3 before the first
   auth write, and no plan on a plain key launch. Use the stripped key
   set as the no-fallback guarantee. No growing list of builder callers.
   Retain the issuer and origin guards. Update the old `key_provider(None,`
   condition in the confirmed-answer test to require the source-aware
   call. Keep its private hook and sole confirmed switch assertions.
   The rewritten guard must count `key_provider(` across all of `fusor-code/src/` outside `chatgpt/`.
4. Remove the temporary allowances, including the one on `mod chatgpt`.
   Drop unused `Listener::wait`. Move test-only `refresh::refresh` and
   `TokenError::is_transient` into the existing trailing test modules
   where needed. Remove unused `ClientChoice::Account.sub` and
   `SignedIn.new_account` if superseded. Preserve store diagnostics
   and the literal lint block. Do not add a new allowance.
5. Add `/sidekick` to `COMMANDS` with
   `bring back the ChatGPT plan prompt`. Share the existing
   `plan_hooks.is_some()` condition across `help`, `popup`, `complete`
   and `run`. Keep `plan_prompt::bring_back`. With nothing pending it
   says `No ChatGPT plan prompt is waiting. /model changes the lead's model.`
   Keep the old unknown-command behaviour without hooks. No chat login.

### 3. Three whole-process tests

Gate the rig with `cfg(all(feature = "test-rig", debug_assertions))`.
The binary passes the installed `Arc<dyn Backend>` to
`RigBackend` in `signin_rig.rs`. That file never names the sign-in
module. Keep all rig code outside `chatgpt/`.

- Forward `snapshot` unchanged. In `open_plan` call
  `self.inner.open_plan(dir, scanner, sub, base_url_set)?` **first**.
  The real constructor builds the fixed-origin client without making
  a request. Keep the returned source intact. Replace only `provider`,
  before `check`, with a `ScanningProvider` on the supplied scanner
  wrapping `FakeProvider::new(script).with_id(ProviderId::OpenAi).on_plan()`.
- Forward the binary's `test-rig` feature to a matching feature on
  `fusor-agent`. Under the same debug gate add `FakeProvider::with_models`
  and a scripted `check` returning `Ok(Some(ids))`. An unconfigured fake
  retains `Ok(None)`. Accept only a local scenario name through
  `FUSOR_RIG_SIGNIN`. Allow `lead-limit`, `sidekick-limit` and
  `cancelled-limit` with an isolated fake home. Reject other names.
  No URL, token source override or network fallback.
- Use `Env::git`, the existing lead mock and private 0600 fake records.
  Remove just the home OpenAI `baseUrl` planted by `Env::write_fusor_settings`.
  Keep the lead's loopback endpoint. Use `-p` with closed stdin,
  `--trust`, `--output-format json` and `--land hold` for delegation.
  Leave `FUSOR_FAKE_PROVIDER` and `FUSOR_RIG_SKIP_KEYS` unset.
  The ordinary launch, defaults, source, supervisor and output paths run.

| Test in `delegation.rs` | Assertions |
|---|---|
| `plan_process_lead_limit_exits_four` | Explicit direct lead, `--no-delegate` and a spare key. A plan limit gives exit 4, `lead: true`, no tasks and exactly one stop line with the key remedy. |
| `plan_process_sidekick_pause_exits_seven` | The default pair delegates once. A covered turn followed by a limit leaves `t1` paused. The lead finishes. Exit 7, one stop line, `plan_usage`, `plan_access.tasks == ["t1"]`, no key hint without a key. |
| `plan_process_cancelled_pause_keeps_exit_zero` | The lead cancels `t1` after its pause, then finishes. The task leaves `left.paused` but stays in `plan_access`. Print `task t1 paused (since cancelled)` once and exit 0. |

Use the step 4 `output::plan_stop_line` expectations with the actual ID.
Each case checks both launch lines, no question, no automatic answer,
no secret in captured bytes and no metered direct request. The existing
in-process cases cover the two causes together.

### 4. Tests

- **First failure** — `a_schema_2_store_migrates_to_3_and_its_log_reads_unchanged`
  sees root 2. Open twice, compare the old bytes and append all five
  table cases. Read and resume mixed records. Reject future records
  without truncation.
- `fusor_login_opens_the_store_and_migrates_it` runs the command handler
  in process with a version-2 home. Inspect the marker before presentation
  using the local issuer. A future root prevents discovery. Status does
  not migrate. No live account is needed.
- `only_the_selected_launch_builds_plan_access` covers parser dispatch,
  the source handoff and the dormant blocked case. A release build with
  the rig feature still ignores the scenario variable.
- `sidekick_brings_back_a_dismissed_prompt_only_with_plan_hooks` now sees
  the help entry with hooks. `a_key_session_never_shows_the_row` still
  sees the old command set. Both chat sign-in names remain unknown.

**Unchanged for a key-only user.** The store marker and added CLI help
are the intended visible exceptions. `a_key_run_keeps_its_bytes` covers
`main`, `RunArgs`, `installed`, `prepare_resuming`, `jsonl::append`,
`tail_log` and `print_new_lines` in the enabled binary. `log_timestamp_bytes`,
`landing_journal_timestamp_bytes` and `stream_json_prints_one_line_per_log_event_then_the_result`
keep exact record bytes. `key_help_and_completion_are_unchanged` compares
`App::popup`, `App::on_key` on Tab, `commands::popup`, `complete`,
`help` and `run` with
the previous twelve commands. `an_unconfigured_fake_has_no_list` pins
`FakeProvider::new` and `FakeProvider::check` outside the new scenarios.

### 5. Release text

**README.md** — qualify both sign-in entries for the joint release and
the cost claim for metered turns. Include this short passage.

> Run `fusor login`, open the printed page and confirm the account.
> A ChatGPT sign-in takes precedence over an OpenAI API key. Use
> `fusor login --status` to see which access a launch would use.
> `--openai-auth api-key` selects metered access for one run.
> Set `providers.openai.auth` to `"apiKey"` at home for a lasting choice.
> `fusor logout` signs out. With only a sign-in, choose a solo lead.
> Plan turns can spend allowance and credits outside dollar budgets.

**SECURITY.md**

> Keep `~/.fusor/chatgpt-auth.json` and its temporary private. Fusor writes
> them with mode 0600. Programs running as you can read them. Never share
> the printed page or tokens. Check the account before accepting it.
> Move the file over SSH without leaving a copy. Keep `host-id` on each
> machine. Alternatively forward the callback with
> `ssh -L 1455:127.0.0.1:1455 <remote>` and run
> `fusor login --no-browser --port 1455` there.
> A disconnect in ChatGPT settings may show only at the next refresh.
> `--forget` deletes the local record without revocation.

Name `https://auth.openai.com` for exchange, refresh and revocation.
Plan requests use only `https://api.openai.com/v1/models` and
`https://api.openai.com/v1/responses`. Qualify the existing session-ID
sentence. Plan requests omit the session cache key.

**CHANGELOG.md**, under `## [Unreleased]`

> Opening the session store upgrades it to schema 3, including on a
> key-only run. Versions 0.1.0 and 0.2.0 refuse a schema 3 store.
> Version 0.3.0 also refuses it. Close older copies first. Signing out
> does not restore downgrade compatibility.
>
> Signing in on a machine whose unattended jobs use `OPENAI_API_KEY`
> moves those jobs to the ChatGPT plan by default and stops them when
> the sign-in ends. Pass `--openai-auth api-key` to keep a job on the key.
> Scripts can see `sign_in_ended`, `plan_limit`, `billing: "plan"`,
> `request.max_tokens: null`, `fusor.plan_usage` and `fusor.plan_access`.
> `fusor stats --json` puts plan rows in `plan_models`.

**docs/headless.md** — remove the future-command qualifier. Add the
following beside the existing plan stop examples.

> `-p` never signs in or switches to a backup key. A blocked plan launch
> exits 2. A paused lead exits 4. A task left paused gives 7. Plan
> notices go to stderr. `fusor.plan_usage` and `fusor.plan_access` are
> separate from metered totals. Covered turns have `billing: "plan"` and
> `request.max_tokens: null`. The new classes are `sign_in_ended` and
> `plan_limit`. Compatible log and journal lines keep schema 2.

**Out of scope** — publishing, version changes, step 6 and the later
parts below. This is the only part that activates the feature.

### Verification

Add the `plan_process_` invocation to the existing full CI job. The
ordinary workspace test does not enable the binary's rig feature.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo test --locked --workspace
cargo test --locked -p fusor-code --features test-rig --test delegation plan_process_
cargo test --locked -p fusor-tui --features test-rig --test terminal -- --test-threads=2
cargo build --locked --release -p fusor-code --features test-rig
cargo build --locked --release -p fusor-code
cargo deny check
node --test npm/*.test.js
```

## Decisions this plan makes

- An unreadable record stops launch even with an explicit key. Section 8
  requires its own remedy. Missing and unreadable must stay distinct.
- A fresh mark and Enter keep an account. The existing reader can discard
  pasted or early input and requires the whole question to fit.
- A saved grant without usage succeeds with a warning. The person can
  reconsent without losing the registration.
- Logout succeeds after local removal and reports revocation separately.
  Forget must work even when the file cannot be trusted.
- A sole sign-in gets the existing solo candidate and no default fusion.
  The launch uses exact listed, priced IDs so a key change remains safe.
- Both notices appear on each relevant launch. The record's notice bit
  stays untouched by launch.
- Show the key suffix only when the person chose it over a sign-in.
  Ordinary key runs keep their existing destination bytes.
- Step 6 can reuse the question channel, claim evidence, status, disclosure,
  fixed launch subject, selection and role checks. It owns chat commands,
  cancellation, stale prompts, the re-sign-in answer and relaunch.

## Later parts

1. **Browser opener.** Open the printed page automatically where a local
   graphical browser is available. Until then everyone opens the URL by hand.
2. **First run and setup.** Offer `Continue with ChatGPT` before the OpenAI
   key prompt in both places. Until then sign in with `fusor login` first.
3. **Picker and status on the plan.** Show the plan's own list and names,
   `covered by your plan` and the manage-usage line. Until then the picker
   lists the existing priced inventory and a change can be refused.
   If the live list shape hides usable IDs from the current reader, bring
   recognition of that shape forward.
4. **Acknowledgement, cache and warning.** Remember acknowledgement, reuse
   a fresh model list and warn at sign-in if the default sidekick is missing.
   Until then notices repeat and a launch fetches the list and reports the
   missing default. If the live check finds it absent, bring the warning
   forward before release.
5. **Models without price rows.** Allow listed models without rates and
   handle unknown lead windows. Until then a price row is required.
   If the live slugs do not match price-table IDs, this part must come
   first so the plan can actually run.
6. **Signals, sharing refusals and device help.** Add cleanup for external
   signals at confirmation, a specific sharing-refusal hint and the
   explanatory `--device` form. Until then an external kill may interrupt
   cleanup, refusals retain their current hints and device login is unavailable.
   Signal cleanup also covers revoking an unstored grant if the terminal
   closes or an interrupt arrives between the browser's return and the
   account question in `fusor login`.
7. **Further secret protection, full captures and guides.** Extend the
   protection against echoed secrets and indirect file imports, expand the
   key-run matrix and publish the long guides. Until then the existing
   redaction limits apply and only the three representative runs are pinned.
