# ChatGPT sign-in for the OpenAI provider

**Status:** proposed, 2026-12-15; revised the same day after an independent design review. **Owner direction:** a person can sign in with their ChatGPT plan instead of an OpenAI API key, through OpenAI's published programme for open-source, locally run apps.

## The problem

Fusor reaches OpenAI only with an API key, billed per token. OpenAI now lets an open-source app that runs on the person's machine use the person's ChatGPT plan allowance, after a browser sign-in. Fusor has no browser flow, no token that expires and is renewed, and no notion of a turn whose dollar price it cannot know.

## What OpenAI requires

Read on 2026-12-15 from `https://developers.openai.com/siwc/token-sharing-open-source` and its sub-pages (`/sign-in`, `/token-reference`, `/profiles-and-sessions`, `/models-and-inference`, `/preview-limitations`, `/errors-and-recovery`, `/self-hosted-vms`), `/siwc/quickstart`, `/siwc/ui-ux-guidelines`, and the help article `help.openai.com/en/articles/20001542`. The builder of each step re-reads the page it implements. The limits page is titled a preview, so every rule can change. Points marked **unconfirmed** are inferred or contradicted between pages; the manual check (section 9) or OpenAI settles them.

| Point | Published | Fusor |
|---|---|---|
| Approval | None documented; no client secret or partner key. **Unconfirmed:** the quickstart says "open-source partners", the help article "supported open-source tools" | Nothing known to apply for; see "Before release" |
| Flow | Authorisation code with PKCE S256, loopback redirect on `127.0.0.1`, client registered inside the first authorise call | Section 2 |
| Model calls | `POST https://api.openai.com/v1/responses` only, with conditions | Section 5 |
| Eligible plans | The pages disagree: "Plus and Pro" (quickstart); "all ChatGPT users" for open-source tools (help article) | Fusor names no plan. The granted scope decides (section 2) |
| What a turn costs | No per-token price. Usage draws the plan allowance, then paid credits if the person opted in and set the app's limit to 100% (help article) | Section 7 |
| Remaining allowance, device-code flow | None documented | Fusor shows no allowance and links to the usage page; section 1, "No browser" |

## Scope

Added: a second way to authenticate the OpenAI provider, beside the API key.

Not added:

- **Subscription sign-in for Claude or Gemini.** Their terms do not allow a third-party tool to use a consumer subscription.
- **Reuse of another tool's stored login.** Fusor registers its own client and never reads another program's token file.
- **The vendor's app-server route.** It needs a second installed program; Fusor calls the Responses API itself.
- **ChatGPT's `backend-api` endpoints.** Forbidden by the programme.

## Design

### 1. What a person does and sees

**Commands.** Two subcommands, siblings of `setup`:

- `fusor login` signs in. It prints `Continue with ChatGPT` and the authorisation URL, opens the browser, and ends with `Signed in as <email>`, so a sign-in completed as another account is seen. `--status` prints, with no network call: the record's state, the account, whether plan usage is granted, about when the refresh token expires, and which access would be used and why. `--no-browser` only prints the URL. `--reconsent` repeats the flow with `prompt=consent`. `--switch` signs in as a different account (section 2).
- `fusor logout` revokes and removes the tokens (section 2). `fusor logout --forget` also deletes the record, registered clients included.

`fusor setup` offers `Continue with ChatGPT` first at its OpenAI step and runs the same flow. `--non-interactive` never starts a sign-in.

**Which access is used.** One value, `providers.openai.auth`, `"chatgpt"` or `"apiKey"`, or `--openai-auth` for one run. It is honoured only from `~/.fusor/settings.json` and the command line: a repository must not choose who pays.

**A sign-in exists** when `chatgpt-auth.json` is present and its `state` is anything but `signed_out` (section 3). That covers `signed_in`, `ended`, a record without plan usage, and a record Fusor cannot read (wrong mode, damaged, a newer version, another issuer). The rule, in order:

1. the setting or flag, when given;
2. otherwise plan access, when a sign-in exists, whether or not a key is present. `fusor login` says so when it finds a key, and names the setting that reverses it;
3. otherwise the key. Only `fusor logout`, or no record at all, leads here.

Plan access that cannot be used stops launch with exit 2, before any request, when a role would use OpenAI: `ChatGPT sign-in ended [or: does not include plan usage; or: cannot be read]. Run fusor login, or pass --openai-auth api-key to use your API key.` Such a sign-in still makes OpenAI available to the default pairing, so the pairing never moves to another paid sidekick instead of stopping.

The access is fixed when the process starts. Nothing falls back from one to the other.

**Where it shows.**

- The destinations line (`-p`, `setup`, `/status`): `openai (sidekick gpt-6-luna, ChatGPT plan)` or `(…, API key)`.
- The chat's status line: `Using ChatGPT plan` after the name of a model on the plan.
- `/status` adds `Manage usage: https://chatgpt.com/settings/usage`.
- The first chat after a sign-in prints `You're using your ChatGPT plan` and the notice of section 7, and waits for Enter (`Got it`). Only that acknowledgement sets `notice_shown`; an unattended run prints the notice each time.

**No browser.** Fusor runs the system opener (`open`, `xdg-open`) as a child process and always prints the URL. Over SSH the callback must reach the remote loopback, so:

- the documented route: sign in on a machine with a browser, then **move** `chatgpt-auth.json` to the remote machine, which keeps its own host identifier and owns refreshes. Move, not copy: the source machine's next refresh would end the remote sign-in, and `fusor logout` there would revoke it;
- `fusor login --no-browser --port <n>` with the person's own SSH port forward also works.

### 2. The flow

**Host identifier.** `~/.fusor/host-id`, created once: `urn:uuid:` and a version-4 UUID from the system random source. It is not a credential and holds nothing about the person or machine.

**Listener.** `tokio::net::TcpListener` on `127.0.0.1` only, never `localhost` or `0.0.0.0`. Port 1455 first, then a port the system assigns; `--port` overrides. Whether a first registration may use another port is **unconfirmed**; until the manual check, a first sign-in that cannot bind 1455 stops and names the port to free.
 It accepts only `GET /auth/callback` with `Host: 127.0.0.1:<port>`; anything else gets 404. A missing or wrong `state` gets 400 and the listener keeps waiting, so one request to a known port cannot end a sign-in. Each connection has a five-second read timeout and an 8 KiB request cap. It closes after the one callback with the right `state`, or after five minutes.

**Authorise.** As the sign-in page lists: `client_id=dynamic_agent_client` and `agent_name_hint=Fusor` for a new registration, the account's client ID afterwards; the host identifier; the six scopes; `resource=https://api.openai.com/v1`; a fresh 32-byte `state`, `nonce` and PKCE verifier. Fusor sends neither `id_token_hint` nor `login_hint` (both optional), so the URL, which is printed and visible to other local users in the opener's arguments, carries no token.

**Callback checks,** after `state` (constant-time): an `error` parameter ends the attempt with the error named; a new registration must return a `client_id`, which is written to the record as `pending_client` at once, so a failed exchange does not lose it; a re-authorisation returning a different client ID is rejected. The page shown is static text, with no token, code or script in it.

**Token exchange and checks.** A form POST without a client secret. Verify the ID token's RS256 signature against the published key set, then `iss`, `aud`, `exp` and `nonce`; take `sub` as the account and `email` (an **unconfirmed** claim) for display. The ID token is then discarded, never stored. On a re-authorisation `sub` must equal the stored account, else nothing is stored and Fusor names `--switch`. Then check the granted scopes for `chatgpt.tokens.use.direct`: without it the sign-in is kept with `plan_usage: false`.

**Accounts.** One account is signed in at a time. The record keeps each account's client ID, keyed by `sub`, across sign-outs. `fusor login` re-authorises the last account. `fusor login --switch` signs the current account out and makes a new registration; if the account that returns already has a client ID, the new one replaces it. `invalid_client` drops that account's client ID, so the next `fusor login` registers again.

**Issuer and endpoints.** The issuer is the constant `https://auth.openai.com`. A release build has no setting, variable or flag that changes it and no exception for loopback. Endpoints come from its `/.well-known/openid-configuration`, and each must be `https` on the issuer's host, else the sign-in stops. The record stores the issuer that minted its tokens; refresh and revocation go only to that issuer's endpoints, and a record whose issuer is not the build's constant is unreadable (section 1). Tests pass another issuer and API origin to the library's constructors; whole-program tests use variables read only under the existing `cfg(all(feature = "test-rig", debug_assertions))` gate, so they run on debug builds only.

**Refresh.** Before a request, when the access token has under five minutes left and `earliest_refresh_at` has passed. The refresh sends no `scope`, has a 30-second timeout, and its response's granted scope is checked again: plan usage withdrawn sets `plan_usage: false` and pauses. The refresh token rotates, so refreshes are serialised (section 3). A 401 on a model request causes one re-read of the file, one refresh and one retry; a second 401 pauses. Only the refusal codes the errors page lists end the sign-in; any other refresh error is transient and clears nothing.

**Sign-out.** POST the refresh token to the stored issuer's revocation endpoint; an empty 200 is success; a 5xx is retried three times with backoff. The tokens are then removed and the state set to `signed_out` whether or not revocation succeeded, and Fusor says which. The client IDs and the host identifier are kept, as the docs require.

### 3. Storage

`~/.fusor/chatgpt-auth.json`, a new file: a 0.1.0 build rewrites `credentials.json` from the keys it understands and would delete tokens kept there.

```json
{ "version": 1, "issuer": "https://auth.openai.com", "state": "signed_in",
  "account": {"sub": "…", "email": "…"}, "clients": {"<sub>": "oaiapp_…"}, "pending_client": null,
  "plan_usage": true, "notice_shown": true,
  "tokens": {"access_token": "…", "refresh_token": "…", "expires_at": "…",
             "earliest_refresh_at": "…", "refresh_issued_at": "…", "scope": "…"} }
```

- **`state`** is `signed_in`; `ended`, written with `tokens: null` when the server refuses a refresh; or `signed_out`, written only by `fusor logout`.
- **Refresh expiry** is not in any response. `--status` shows `refresh_issued_at` plus the documented 30 days, as "about".
- Mode 0600. A file readable by group or others is refused, as `credentials.json` is; Fusor does not repair it.
- **Writing.** Whole, under the lock: to the one fixed name `chatgpt-auth.json.tmp` (created 0600, synced), then renamed. `write_whole` takes that name as a parameter, since its per-process name cannot be listed as a secret file. A stray temporary file, left by a crash, is removed at the next load under the lock and never read. A crash between a refresh response and the rename loses the rotated token, so the next refresh ends the sign-in.
- **Two processes.** A lead and its sidekicks share one provider, guarded by an async mutex. Separate processes take the standard library's exclusive file lock on `~/.fusor/chatgpt-auth.lock` around refresh and every write, waiting at most 45 seconds, then failing as a transient error. After taking the lock a process re-reads the file and, if another has already refreshed, uses that token. A plain read takes no lock, since the rename is atomic. No lock is held across a model request.
- **No OS keychain.** The programme asks for an owner-only file. A keychain needs a dependency per platform and is absent on most servers, where the file-move route must work anyway.

### 4. Secret hygiene

The tokens are provider credentials. Per place:

- **Tool environments (`fusor-tools/src/env.rs`).** No change: no token is ever put in an environment variable or read from one.
- **File tools (`fusor-policy/src/paths.rs`).** `FUSOR_SECRET_FILES` must gain `chatgpt-auth.json` and `chatgpt-auth.json.tmp`. The owner approves this policy change, and step 1 does not ship without it. `host-id` and the lock file hold no secret.
- **Commits (`fusor-git/src/secret.rs`).** Both names join the secret names.
- **Scanner (`fusor-secrets`).** Known values are fixed at launch today. `Scanner` gains `learn(value)`, which the token source calls with every access and refresh token before using it. The known set moves behind one shared lock, so a learned value reaches every clone; a stream already open reads its look-back length per chunk instead of keeping the one it was built with (`stream.rs:42-47`). There is no format rule: the tokens' prefixes are **unconfirmed**.
- **Logs.** `RequestMeta` carries no headers. The token types have no `Debug`. The authorisation URL, the callback query and token-endpoint bodies are never logged.

### 5. Requests under plan access

`OpenAiProvider` is built with `OpenAiAuth::ApiKey(key)` or `OpenAiAuth::Plan(source)`; the source returns the current access token and owns refresh. Under plan access:

- **Unchanged,** as Fusor already sends them: `store: false`, `stream: true`, the full context in `input`, `instructions`, no `previous_response_id`.
- **Left out:** `max_output_tokens` (refused), so the server's own ceiling applies; the log records `max_tokens: null` (section 7).
- **Tools:** function tools, grouped as the models-and-inference page requires and pinned with golden bytes. The native `apply_patch` type is not a supported kind, so it is sent as a function tool of the same name and parsed into the same call.
- **Unconfirmed:** `prompt_cache_key`, `prompt_cache_options`, `reasoning.effort` and `include: ["reasoning.encrypted_content"]` are neither allowed nor refused. Step 3 leaves the two cache fields out (their sibling `prompt_cache_retention` is refused) and keeps the reasoning fields, which a stateless tool loop needs. The cache tier is recorded as `auto`.
- **Success** is `response.completed` only; a `response.failed` mid-stream is classified by its code (section 8).

**Base URL.** Under plan access the provider is built with the constant `https://api.openai.com` and never reads `providers.openai.baseUrl`, so no setting can send a plan token to a gateway, local or remote. If that setting is present and plan access is selected, launch stops with exit 2 and names the two ways out: remove the setting, or `--openai-auth api-key` to keep the gateway on the key. It does not ignore the setting, because a gateway is often there on purpose. `fusor login` says this before opening the browser.

### 6. Models and pairing

- **List.** `GET /v1/models` under plan access is documented as `{models: [{slug, display_name, visibility}]}`; that it differs from the key's `data[].id` is **unconfirmed**, so the reader accepts both shapes. For the plan shape Fusor keeps entries with `visibility == "list"`, sends `slug`, shows `display_name`. The list is fetched at sign-in, by `fusor setup`, and at launch when its copy (`~/.fusor/chatgpt-models.json`, no secret) is over a day old.
- **Pairing.** A sign-in makes OpenAI available exactly as a key does. Claude by key with a sign-in gives today's default pairing: the lead on the key, the sidekick on the plan. A sign-in alone gives no default pairing, as an OpenAI key alone does today.
- **A model the plan does not list.** Launch stops with a usage error that prints the listed slugs; Fusor never substitutes one. `fusor login` warns when the list lacks the default sidekick, because signing in would turn a working Anthropic-only pairing into a launch stop.
- **Prices.** A model on the plan needs no price row: the launch gate, `/model` and `setup` skip the check, and its session holds the plan marker in place of a price.

### 7. Cost and limits

Fusor cannot know what a plan turn costs: it draws the plan allowance, or the person's paid credits if they opted in. Fusor never shows a dollar figure for it and never calls it free.

**The notice** (first session, and `fusor login`): `Turns on your ChatGPT plan use your plan's allowance. If you allowed it in ChatGPT, they can also spend your credits. Fusor cannot show what they cost; dollar budgets do not count them.`

**Marking.** Under plan access every `ModelTurn` and every `ProviderError` a session logs carries `billing: "plan"`; metered records omit the field. A plan `ModelTurn` writes `cost_usd: 0`, which no reader sums without checking the marker. The session charges no meter for a plan turn or a failed plan attempt, even when `response.failed` carries usage.

**Sums.** Every dollar sum leaves marked records out: the session total, per model, per task, compaction and takeover. They are never added as unknown, so a plan model with no price row cannot turn a total into `null`. Marked records feed a separate plan tally per model: turns, failed attempts, reported tokens.

| Output | Metered | Plan |
|---|---|---|
| `-p` JSON | `total_cost_usd` (always a number), `usage`, `fusor.cost_by_model`: metered records only | `fusor.plan_usage`: per model, turns, failed attempts, tokens. `num_turns` counts both |
| `fusor stats` | Rows and totals as today | A separate row per model, cost column `plan`; JSON `"billing": "plan"` with no `cost_usd` key. A model used both ways has two rows |
| `/cost`, `/status`, cost line | `$0.42 metered` | `· 37 turns on your ChatGPT plan (no dollar figure)` |

**Limits.** `--max-budget-usd`, the session's spend ceiling and each delegated step's budget in cents count metered dollars, so none binds a plan turn, and `--max-turns` reaches only the lead. A plan sidekick would be bound by its step's wall clock alone. Plan turns therefore get limits of their own, counting every request made, failed attempts included:

- **Per step.** A plan sidekick's step has a turn limit across all its attempts, 40 by default, set in the level's limits beside `step_budget_max_s`. Reaching it ends the step as a spent cents budget does today, and the lead is told why.
- **Per session.** `--max-plan-turns` (`maxPlanTurns`), 400 by default, counts plan turns by the lead and every sidekick. A chat that reaches it pauses and asks whether to continue. Unattended, the lead stops with exit 5 and subtype `error_max_plan_turns`; a sidekick's step ends as it does when the spend ceiling is spent, and a run that leaves such a task exits 7 by today's precedence.

Launch prints one line whenever a role is on the plan: `ChatGPT plan turns are outside dollar budgets. Limits: 40 turns per delegated step, 400 per session (--max-plan-turns).`

**Allowance.** Not shown. `subscription_sharing_usage_limit_exceeded` (429, or mid-stream) is a new error class, `plan_limit`: it pauses, is not retried, and is never read as a rate limit. The text: "ChatGPT plan limit reached: your plan's limit, or the one you set for Fusor. See https://chatgpt.com/settings/usage. Fusor did not switch to an API key." No reset time is guessed.

**Unattended.** A lead that hits the plan limit exits 4 (paused) with `error_class: plan_limit`, like the spend-cap and credits classes; the subtype stays `error_during_execution`. In the default pairing the sidekick hits it: its task is recorded as paused with that class and the run exits 7, as any run with a paused task does. The session resumes with `--resume`.

**Log compatibility.** The store's schema goes from 2 to 3: the two new error classes (`plan_limit`, `sign_in_ended`) and a nullable `max_tokens` would make a 0.1.0 build fail a log as corrupt; with the bump it reports a newer schema. Schema 3 reads schema 2 unchanged, and a metered record differs from today's only in its schema number. The changelog lists the bump, the classes, the subtype and the JSON fields.

### 8. Failures

| Event | What the person sees | State after |
|---|---|---|
| Sign-in cancelled, denied, or timed out | The reason; exit 1 | Unchanged |
| Callback with a wrong `state` | Nothing; the wait continues | Unchanged |
| Code exchange `invalid_grant` | "Sign in again" | `pending_client` kept |
| ID token fails a check, or another account returns | Which check, or `--switch`; exit 1 | Nothing stored |
| Plan scope not granted or withdrawn | "Your plan does not grant usage to this app"; `--reconsent` or `--openai-auth api-key` | `plan_usage: false`; launch stops |
| Refresh refused (a code on the errors page's list) | Class `sign_in_ended`: "ChatGPT sign-in ended. Run `fusor login`." A pause; exit 4 unattended | `state: ended`, tokens cleared; later launches stop (section 1) |
| Refresh fails any other way, the lock wait runs out, or `subscription_sharing_usage_unavailable` (503) | Retried as a transient error, then a pause | Unchanged |
| Plan limit | Section 7 | Unchanged |
| `invalid_client` | "Run `fusor login`" | That client ID dropped, `state: ended` |
| An unknown `subscription_sharing_*` code, or the programme withdrawn | The code, and "use an API key: `--openai-auth api-key`" | Unchanged |

`sign_in_ended` is its own class because `Auth` tells the person to check the key with `fusor setup`, the paid path.

**No silent fallback.** No failure makes a request with the other access. Changing access takes a setting, a flag or `fusor logout`, and takes effect at the next launch.

### 9. Privacy, disclosure and testing

**What goes where.** To `auth.openai.com`: the host identifier, the app name, and what the person types in the browser. To `api.openai.com`: what an API key sends. The account's `sub` and email are stored locally and sent nowhere. Before opening the browser `fusor login` says that the account's plan pays and credits may be spent, that code goes to OpenAI as before, where the tokens are stored, and how to sign out.

**Documents.** The README gains the sign-in, the precedence rule, and plan turns and their limits. `SECURITY.md` gains the token file, the move-over-SSH route and that a disconnect made in ChatGPT's settings is seen only at the next refresh. `docs/headless.md` gains the exit codes and JSON fields.

**Tests** use no live sign-in: a mock server on `127.0.0.1` plays the issuer (with a test RSA key) and the Responses API, reached as section 2 describes.

**The manual check**, done by the owner with their own account once per release that touches this code: sign in, one lead turn, one delegated task, a forced refresh, sign-out. It settles every point marked unconfirmed, and also:

- whether `response.completed` carries `usage`; threshold compaction depends on it, and without it plan sessions need a token estimate before step 5 releases;
- whether a session resumes under the other access with its encrypted reasoning items replayed, which is the recovery path after a plan limit; if not, such a resume drops those items;
- what a second registration for the same account returns.

## Before release

Confirm with OpenAI, since no page states them: the terms a developer accepts; whether an open-source tool must be accepted as a partner; that a terminal's text line satisfies the button and "Using ChatGPT plan" guidelines; which plans are eligible.

## Not in this design

- A keychain, a device-code flow, more than one account signed in at once, per-project accounts.
- An allowance meter, a reset-time estimate, a dollar estimate for plan turns.
- WebSocket transport and `previous_response_id`.

## Build order

Each step is one pull request that builds and passes alone. Nothing a person can reach changes until step 5; cost comes before the commands, so main never prices a plan turn from the price table.

1. **Record, lock and hygiene.** Files: `fusor-code/src/chatgpt/store.rs`, `credentials.rs`, `fusor-secrets/src/{lib,stream}.rs`, `fusor-git/src/secret.rs`, `fusor-policy/src/paths.rs` (owner-approved). No new dependency.
   Tests:
   - `a_token_file_readable_by_others_is_refused`
   - `a_stray_temporary_file_is_removed_and_never_read`
   - `a_lock_held_too_long_is_a_transient_error`
   - `a_learned_token_is_redacted_by_every_clone_and_an_open_stream`
   - `the_file_tools_cannot_read_the_token_file_or_its_temporary`
   - `the_host_id_and_client_ids_survive_sign_out`
2. **The flow,** as a library with no command. Files: `fusor-code/src/chatgpt/{flow,listener,idtoken}.rs`. Dependencies, all already in the lock file: `sha2`, `getrandom`, `base64`, and `ring` for RS256. No JWT or browser-opener crate.
   Tests:
   - `a_callback_with_the_wrong_state_gets_400_and_the_wait_continues`
   - `the_listener_binds_loopback_only_and_refuses_another_host_header`
   - `a_slow_or_oversized_request_is_dropped`
   - `the_authorisation_url_carries_no_token_and_never_reaches_a_log`
   - `a_new_client_id_is_kept_when_the_exchange_fails`
   - `a_reauthorisation_with_another_client_id_or_account_is_rejected`
   - `an_id_token_with_a_bad_signature_nonce_or_audience_is_refused`
   - `a_sign_in_without_the_plan_scope_is_kept_but_disabled`
   - `each_refusal_code_on_refresh_marks_the_sign_in_ended`
   - `an_unknown_refresh_error_clears_nothing`
   - `two_processes_refreshing_make_one_refresh_request`
   - `refresh_and_revocation_go_only_to_the_stored_issuer`
   - `a_release_build_has_no_issuer_override`
3. **Provider mode,** the two error classes and the schema bump. Files: `fusor-provider/src/openai/{mod,request}.rs`, `errors.rs`, `provider.rs`, `fusor-protocol/src/event.rs`, `fusor-store/src/schema.rs`.
   Tests:
   - `plan_request_bytes_match_the_golden_file`
   - `api_key_request_bytes_are_unchanged`
   - `a_401_refreshes_once_then_pauses`
   - `a_plan_limit_is_not_retried`, `a_plan_limit_mid_stream_is_a_plan_limit`
   - `the_model_list_reads_both_shapes`
   - `a_schema_2_log_reads_unchanged`
4. **Cost and limits.** Files: `fusor-agent/src/{session,meter}.rs`, `fusor-supervisor/src/{supervisor,profile}.rs`, `output.rs`, `stats.rs`, `fusor-tui/src/commands.rs`, `docs/headless.md`.
   Tests:
   - `a_metered_record_differs_only_in_its_schema_number`
   - `a_plan_turn_adds_nothing_to_any_dollar_sum`
   - `a_failed_plan_attempt_with_usage_is_not_priced`
   - `a_plan_model_without_a_price_row_leaves_the_total_a_number`
   - `no_output_shows_a_dollar_figure_for_a_plan_model`
   - `a_plan_sidekick_stops_at_its_step_turn_limit`
   - `the_session_plan_turn_limit_counts_lead_and_sidekicks`
   - `a_lead_plan_limit_exits_4_and_a_sidekick_one_exits_7`
5. **Commands, selection, pairing and what shows.** Files: `main.rs`, `setup.rs`, `launch.rs`, `headless.rs`, `pairing.rs`, `fusor-config/src/settings.rs`, `fusor-tui/src/{status,commands}.rs`, README, `SECURITY.md`.
   Tests:
   - `a_sign_in_wins_over_a_key_and_the_setting_reverses_it`
   - `a_repository_cannot_choose_the_access`
   - `an_ended_sign_in_stops_launch_and_never_uses_the_key`
   - `a_sign_in_without_plan_usage_stops_launch_and_never_uses_the_key`
   - `only_a_sign_out_or_no_record_lets_the_key_be_chosen`
   - `plan_access_with_any_base_url_set_refuses_to_launch`
   - `a_model_the_plan_does_not_list_stops_launch_with_the_list`
   - `claude_by_key_pairs_with_a_plan_sidekick`
   - `the_destinations_line_names_the_access`
   - `no_tool_environment_carries_a_token`
   - `an_unattended_run_does_not_mark_the_notice_shown`

## Open questions for the owner

1. **Both a key and a sign-in, no setting: which wins?** Recommended: the sign-in, now that an ended sign-in stops instead of yielding to the key. Refusing to start until the person chooses breaks every shell that exports a key.
2. **Should a sign-in alone give a default pairing?** Recommended: no; revisit once the manual check shows what plans list.
3. **Default sidekick when the plan does not list today's.** Recommended: stop with the list, warn at sign-in, and add a preference order only once the manual check has real slugs.
4. **The plan-turn limits.** Dollar budgets do not bind plan turns and `--max-turns` does not reach sidekicks. Recommended: both new limits on by default for every run, at 40 turns per delegated step and 400 per session, tuned after the manual check.
5. **The `fusor-policy` change.** Recommended: approve adding `chatgpt-auth.json` and `chatgpt-auth.json.tmp` to the secret files. Today's `.credentials.json.<pid>` has the same gap and is a separate change.
6. **Exit code for a plan limit.** Recommended: 4, paused, like a provider's spend cap; 5 stays for limits the run set itself, now including `--max-plan-turns`. A sidekick's plan limit exits 7 either way.
7. **A configured base URL and a sign-in.** Recommended: stop at launch until the person removes the setting or chooses the key. Letting the setting make the key win is gentler on a gateway but adds a second precedence rule.
8. **The schema bump.** Recommended: bump to 3, so an older build reports a newer schema instead of a corrupt log. The cost: a store opened by this release cannot be read after a downgrade, as with schema 2.
9. **Release before OpenAI confirms the points under "Before release"?** Recommended: ship steps 1 to 4, which nobody can reach, and hold step 5 for the answers.
