# ChatGPT sign-in for the OpenAI provider

**Status:** proposed, 2026-12-15; revised four times that day. **Owner direction:** a person can sign in with their ChatGPT plan instead of an OpenAI API key, through OpenAI's programme for open-source, locally run apps.

## The problem

Fusor reaches OpenAI only with an API key, billed per token. OpenAI now lets an open-source app on the person's machine use their ChatGPT plan allowance after a browser sign-in. Fusor has no browser flow, no renewable token, and no turn it cannot price.

## What OpenAI requires

Read on 2026-12-15 from `https://developers.openai.com/siwc/token-sharing-open-source` and its sub-pages, `/siwc/quickstart`, `/siwc/ui-ux-guidelines`, and the help article `help.openai.com/en/articles/20001542`. The limits page is titled a preview, so each step's builder re-reads the page it implements. Points marked **unconfirmed** are inferred or contradicted between pages; the manual check (section 9) or OpenAI ("Before release") settles them. Fusor names no eligible plan; the granted scope decides (section 2).

## Scope

Added: a second way to authenticate the OpenAI provider, beside the API key.

Not added:

- **Subscription sign-in for Claude or Gemini:** their terms forbid it to a third-party tool.
- **Reuse of another tool's stored login:** Fusor registers its own client and reads no other program's token file.
- **The vendor's app-server route** (a second installed program) and **ChatGPT's `backend-api` endpoints** (forbidden by the programme).
- A device-code flow, more than one account signed in at once, per-project accounts, and an OS keychain (the programme asks for an owner-only file).
- An allowance meter, a reset-time estimate, a dollar estimate for plan turns, a turn limit of Fusor's own on plan usage (section 7).
- WebSocket transport and `previous_response_id`.

## Design

### 1. What a person does and sees

**Commands,** siblings of `setup`:

- `fusor login` prints `Continue with ChatGPT` and the authorisation URL, opens the browser, and ends with `Signed in as <email>`. `--status` prints, with no network call, the record's state, the account, whether plan usage is granted, roughly when the refresh token expires, and which access would be used and why. `--no-browser` only prints the URL; `--reconsent` adds `prompt=consent`; `--switch` changes account (section 2).
- `fusor logout` revokes and removes the tokens (section 2); `--forget` also deletes the record, registered clients included (section 8).

`fusor setup` offers `Continue with ChatGPT` first at its OpenAI step; `--non-interactive` never signs in.

**Which access is used.** One value, `providers.openai.auth` (`"chatgpt"` or `"apiKey"`), or `--openai-auth` for one run, honoured only from `~/.fusor/settings.json` and the command line: a repository must not choose who pays.

**The promise.** Fusor never moves OpenAI requests between the plan and an OpenAI API key except when the person chooses it at a prompt, by a flag, by a setting, or by signing in or out.

**A sign-in exists** when `chatgpt-auth.json` is present and its `state` is neither `none` nor `signed_out` (section 3): so also when it is `ended`, lacks plan usage, or cannot be read. The rule, in order:

1. the setting or flag, when given;
2. otherwise plan access, when a sign-in exists; `fusor login` says so when it finds a key and names the setting that reverses it;
3. otherwise the key: after a completed `fusor logout`, with no record, or with a `none` record.

Plan access that cannot be used stops launch with exit 2 when a role would use OpenAI: `ChatGPT sign-in ended [or: does not include plan usage]. Run fusor login.` An unreadable record names its own remedy (section 8). With `auth: "chatgpt"` and no sign-in the text is `No ChatGPT sign-in. Run fusor login.` Only when a key is present does either add `, or pass --openai-auth api-key to use your API key`.

For the default pairing, OpenAI counts as available when a sign-in exists or `auth` is `"chatgpt"`, usable or not: an Anthropic key with `auth: "chatgpt"` and no sign-in stops at launch instead of falling silently to another metered sidekick.

The access and the account are fixed at each launch (a `/clear` or `/resume` in a chat is a launch). Within a session only the person's answer to a prompt changes the access (section 7); the account never changes.

**Where it shows.**

- The destinations line (`-p`, `setup`, `/status`): `openai (sidekick gpt-6-luna, ChatGPT plan)` or `(…, API key)`.
- The chat's status line: `Using ChatGPT plan` after the name of a model on the plan.
- `/status` adds `Manage usage: https://chatgpt.com/settings/usage`.
- The first chat after a sign-in prints `You're using your ChatGPT plan` and the notice of section 7, and waits for Enter (`Got it`), which alone sets `notice_shown`; an unattended run prints the notice each time.

**No browser.** Fusor runs the system opener and always prints the URL. Over SSH, sign in on a machine with a browser and **move** `chatgpt-auth.json` across (a copy left behind would end the remote sign-in at its next refresh or `fusor logout`), or use `fusor login --no-browser --port <n>` with an SSH port forward.

### 2. The flow

**Host identifier.** `~/.fusor/host-id`, created once: `urn:uuid:` and a random version-4 UUID.

**Listener.** `tokio::net::TcpListener` on `127.0.0.1` only, never `localhost` or `0.0.0.0`: port 1455, then a system-assigned port; `--port` overrides. Whether a first registration may use another port is **unconfirmed**; until the manual check, a first sign-in that cannot bind 1455 stops and names the port. Only `GET /auth/callback` with `Host: 127.0.0.1:<port>` is accepted; anything else gets 404, and a wrong or missing `state` gets 400 while the wait continues. Eight connections are served at a time and a ninth waits; each has a five-second read timeout and an 8 KiB cap. It closes after the one callback with the right `state`, or after five minutes.

**Authorise.** As the sign-in page lists: `client_id=dynamic_agent_client` and `agent_name_hint=Fusor` for a new registration, `pending_client` when one is set, the account's client ID afterwards; the host identifier; the six scopes; `resource=https://api.openai.com/v1`; a fresh 32-byte `state`, `nonce` and PKCE verifier. Neither optional hint (`id_token_hint`, `login_hint`) is sent, so the URL, visible in the opener's arguments, carries no token.

**Callback checks,** after `state` (constant-time): an `error` parameter ends the attempt, named; a new registration must return a `client_id`, written at once as `pending_client` so a failed exchange does not lose it; a re-authorisation returning a different client ID is rejected. Writing `pending_client` changes neither `state` nor the tokens and, with no record, creates one as `none`; a successful sign-in moves it to that account's client ID. The page shown is static text.

**Token exchange and checks.** A form POST without a client secret. Verify the ID token's RS256 signature against the published key set, then `iss`, `aud`, `exp` and `nonce`; take `sub` as the account and `email` (an **unconfirmed** claim) for display; discard the ID token. A re-authorisation whose `sub` is not the stored account stores no token and names `--switch`. A grant without the scope `chatgpt.tokens.use.direct` is kept with `plan_usage: false`, and Fusor says "Your plan does not grant usage to this app" with `--reconsent` or `--openai-auth api-key`.

**Accounts.** One account is signed in at a time. The record keeps each account's client ID, keyed by `sub`, across sign-outs. `fusor login` re-authorises the last account. `--switch` makes a new registration and keeps the current sign-in until the new one is stored, then revokes the old tokens; a failed switch changes nothing. A returning account's new client ID replaces its old one. `invalid_client` drops the client ID sent, ends the sign-in when it answers a refresh, and says "Run `fusor login`", which registers again.

**Issuer and endpoints.** The issuer is the constant `https://auth.openai.com`; a release build has nothing that changes it, loopback included. Endpoints come from its `/.well-known/openid-configuration` and must each be `https` on the issuer's host, else the sign-in stops. Neither the sign-in client nor the plan provider's follows a redirect; one is a transient error. Refresh and revocation go only to the issuer stored with the tokens, and a record with another issuer is unreadable (section 8).

**Refresh.** Before a request, when the access token has under five minutes left and `earliest_refresh_at` has passed. It sends no `scope`, times out at 30 seconds, and re-checks the granted scope: plan usage withdrawn sets `plan_usage: false` and pauses with `sign_in_ended`. The refresh token rotates, so refreshes are serialised (section 3). A 401 on a model request causes one refresh and one retry; a second 401, or a 403 with no `subscription_sharing_*` code, pauses with `sign_in_ended` and leaves the record alone. No error under plan access maps to `Auth`, whose hints name the key. Only the errors page's refusal codes and `invalid_client` end the sign-in; any other refresh error, a lock wait that runs out, or `subscription_sharing_usage_unavailable` (503) is retried as transient and clears nothing, then pauses with today's class and no prompt.

**A record changed under a running process.** The source re-reads the record before each request and, unless it is `signed_in` for the account loaded at launch, pauses the session with `sign_in_ended`: a `fusor logout` elsewhere stops plan requests, and a `--switch` never moves them to another account's plan.

**Sign-out.** POST the refresh token to the stored issuer's revocation endpoint; an empty 200 is success, a 5xx is retried three times with backoff. Either way the tokens are then removed, the state set to `signed_out`, and Fusor says whether revocation succeeded. Client IDs and the host identifier are kept, as the docs require.

### 3. Storage

`~/.fusor/chatgpt-auth.json`, a new file: a 0.1.0 build rewrites `credentials.json` and would delete tokens kept there.

```json
{ "version": 1, "issuer": "https://auth.openai.com", "state": "signed_in",
  "account": {"sub": "…", "email": "…"}, "clients": {"<sub>": "oaiapp_…"}, "pending_client": null,
  "plan_usage": true, "notice_shown": true,
  "tokens": {"access_token": "…", "refresh_token": "…", "expires_at": "…",
             "earliest_refresh_at": "…", "refresh_issued_at": "…", "scope": "…"} }
```

- **`state`** is `none` (never held tokens; treated everywhere as no sign-in), `signed_in`, `ended` (written with `tokens: null` when the server refuses a refresh), or `signed_out` (written only by `fusor logout`). A refused refresh writes `ended` only if the file, re-read under the lock, still holds the refused token, so it never overwrites a sign-out or a newer sign-in.
- **Refresh expiry** is in no response; `--status` shows `refresh_issued_at` plus the documented 30 days, as "about".
- Mode 0600; a file readable by group or others is refused (section 8).
- **Writing.** Whole, under the lock: to the fixed name `chatgpt-auth.json.tmp` (created 0600, synced), then renamed; `write_whole` takes that name as a parameter. A stray temporary file is removed at the next load under the lock and never read. A crash between a refresh response and the rename loses the rotated token, so the next refresh ends the sign-in.
- **Two processes.** A lead and its sidekicks share one provider behind an async mutex. Separate processes take the standard library's exclusive file lock on `~/.fusor/chatgpt-auth.lock` around refresh and every write, waiting at most 45 seconds, then failing as a transient error. A process that takes the lock re-reads the file and uses a token another has already refreshed for the same account. A plain read takes no lock; no lock is held across a model request or the browser wait.

### 4. Secret hygiene

- **Tool environments (`fusor-tools/src/env.rs`).** No token is ever put in or read from an environment variable.
- **File tools (`fusor-policy/src/paths.rs`).** `FUSOR_SECRET_FILES` must gain `chatgpt-auth.json` and `chatgpt-auth.json.tmp`; the owner approves this policy change and step 1 does not ship without it. `host-id` and the lock file hold no secret.
- **Commits (`fusor-git/src/secret.rs`).** Both names join the secret names.
- **Scanner (`fusor-secrets`).** `Scanner` gains `learn(value)`, called by the token source with every access and refresh token before use. The known set moves behind one shared lock, so a learned value reaches every clone, and an open stream reads its look-back length per chunk (`stream.rs:42-47`). No format rule: the tokens' prefixes are **unconfirmed**.
- **Logs.** `RequestMeta` carries no headers. The token types have no `Debug`. The authorisation URL, the callback query and token-endpoint bodies are never logged.

### 5. Requests under plan access

`OpenAiProvider` is built with `OpenAiAuth::ApiKey(key)` or `OpenAiAuth::Plan(source)`; the source returns the current access token and owns refresh. Under plan access the body keeps `store: false`, `stream: true`, the full context in `input`, `instructions` and no `previous_response_id`, and:

- **Left out:** `max_output_tokens` (refused), so the server's ceiling applies; the log records `max_tokens: null` (section 7).
- **Tools:** function tools, grouped as the models-and-inference page requires and pinned with golden bytes. The native `apply_patch` type is unsupported, so it goes as a function tool of the same name; that the model's calls to it parse into the same call is **unconfirmed** (section 9). History follows the same rule: under plan access a saved `apply_patch` call and its result are sent again as a function call and a function call output, never as the native `apply_patch_call` items the request builder writes today (`openai/request.rs`, `push_items`); requests under an API key are unchanged. The golden test covers a second request that carries the call and its result.
- **Unconfirmed:** `prompt_cache_key`, `prompt_cache_options`, `reasoning.effort` and `include: ["reasoning.encrypted_content"]` are neither allowed nor refused. Step 3 leaves the two cache fields out and keeps the reasoning fields. The cache tier is recorded as `auto`.
- **Success** is `response.completed` only; a `response.failed` mid-stream is classified by its code (sections 7 and 8).

**Base URL.** Under plan access the provider is built with the constant `https://api.openai.com` and never reads `providers.openai.baseUrl`, so no setting can send a plan token to a gateway. With that setting present, plan access selected and a role on OpenAI, launch stops with exit 2 and names the two ways out: remove the setting, or `--openai-auth api-key` to keep the gateway on the key. `fusor login` says this before opening the browser.

### 6. Models and pairing

- **List.** `GET /v1/models` under plan access is documented as `{models: [{slug, display_name, visibility}]}`; that it differs from the key's `data[].id` is **unconfirmed**, so the reader accepts both. For the plan shape Fusor keeps `visibility == "list"`, sends `slug`, shows `display_name`. It is fetched at sign-in, by `fusor setup`, and at launch when its copy (`~/.fusor/chatgpt-models.json`, no secret) is over a day old.
- **Pairing** (section 1). Claude by key with a sign-in gives today's default pairing, the lead on the key and the sidekick on the plan; a sign-in alone gives none, as an OpenAI key alone gives none today.
- **A model the plan does not list** stops launch with a usage error that prints the listed slugs; Fusor never substitutes one. `fusor login` warns when the list lacks the default sidekick.
- **Prices.** A model on the plan needs no price row: the launch gate, `/model` and `setup` skip the check. Marking and pricing are per request (section 7).
- **Context window.** A plan model takes it from the price row when its slug is a price-table id, otherwise from `autoCompactWindow`; a plan lead with neither stops at launch and names the setting, unless `autoCompactEnabled` is `false`, when the chat shows the window as unknown. Whether the plan's slugs are the table's ids is **unconfirmed**; if not, resuming a plan session under the key needs `--model` and choice 2 is not offered.

### 7. Cost, and when plan access stops

Fusor cannot know what a plan turn costs, so it never shows a dollar figure for one and never calls it free.

**The notice** (first session, and `fusor login`): `Turns on your ChatGPT plan use your plan's allowance. If you allowed it in ChatGPT, they can also spend your credits. Fusor cannot show what they cost; dollar budgets do not count them.`

**Marking and sums, per request.** The access, the billing mark and the price are taken per request from the provider that served it, never from a marker fixed in the session. A `ModelTurn` or `ProviderError` served under the plan carries `billing: "plan"`, writes `cost_usd: 0` and charges no meter, even when `response.failed` carries usage; one served by the key omits the field and is priced and metered as today. A session moved to the key (choice 2) thus logs plan records, then metered ones. Every dollar sum (session, per model, per task, compaction, takeover) leaves marked records out, so a plan model with no price row cannot make a total `null`. On resume `billed_attempts` skips marked attempts. Marked records feed a plan tally per model: turns (successful requests), failed attempts, reported tokens.

| Output | Metered | Plan |
|---|---|---|
| `-p` JSON | `total_cost_usd`, `usage`, `fusor.cost_by_model`: metered records only | `fusor.plan_usage`: per model, turns, failed attempts, tokens. `num_turns` counts both |
| `fusor stats` | As today | A row per model, cost column `plan`; JSON `"billing": "plan"`, no `cost_usd` key. A model used both ways has two rows |
| `/cost`, `/status`, cost line | `$0.42 metered` | `· 37 turns on your ChatGPT plan (no dollar figure)` |

**No limit of Fusor's own**, so no third prompt. A plan sidekick is bound by its step's wall clock (`step_budget_max_s`), the plan's allowance, and the limit the person sets for Fusor at `https://chatgpt.com/settings/usage`. Earlier revisions' turn limits (`--max-plan-turns`, `maxPlanTurns`, `error_max_plan_turns`, their resume counters, the measurement task) are dropped: the provider's cap already does this. With a role on the plan, launch prints: `ChatGPT plan turns are outside dollar budgets. Set a limit for Fusor at https://chatgpt.com/settings/usage.`

**When a plan sidekick cannot continue** (owner's decision), the run does not stop and the lead is under no new rule. The task pauses as any provider pause does today (`Event::ProviderPause` in `supervisor.rs`), keeping its state, and the lead is told. The lead carries on and may do the work itself on its own access, bounded by `--max-budget-usd` as today (no bound when none is set). What is added is a prompt to the person, after either of two new error classes, which pause and are never retried:

- **`sign_in_ended`:** a refused refresh, a record no longer `signed_in` for the launch account, plan usage withdrawn, or a second 401 (section 2).
- **`plan_limit`:** `subscription_sharing_usage_limit_exceeded`, as a 429 or mid-stream; never read as a rate limit, and no reset time is guessed. Fusor cannot tell the plan's allowance from the per-app limit, so the text names both.

The first such pause closes plan delegation: `delegate start` on a plan sidekick returns an error naming the cause. A paused task stays paused; the lead may cancel it and do the work, and `--resume` restarts it. The answer governs only new delegation.

**In a chat** the prompt appears once per cause and never holds or cancels the lead's turns and tool calls. It is a row above the input like a held landing: it takes no key until the person presses Tab; Enter and Esc mean `not now`; there is no timeout; a closed terminal or a quit selects nothing; the key choice has its own letter and a second confirmation that names metered billing. `/login` or `/sidekick` brings a dismissed prompt back. With none pending, `/sidekick` says so and names `/model`, and `/login` re-authorises the launch account; with no launch sign-in it does nothing and names `fusor login`.

(a) `sign_in_ended`: `ChatGPT sign-in ended. The lead is carrying on without the sidekick. Sign in again? [sign in / not now]`. `sign in` runs the flow of section 2 while the lead works, for the launch account only (with `prompt=consent` when plan usage was withdrawn). The URL is a live-only note, never in the session log or the lead's context. A callback with the right `state` and an `error`, or a failed exchange, ends the attempt and the prompt returns. Success, or a sign-in completed in another terminal and found by `/login`, reopens plan delegation.

(b) `plan_limit`: `ChatGPT plan limit reached: your plan's allowance, or the limit you set for Fusor. The lead is carrying on without the sidekick.` with three choices and `not now`:

1. **Buy more usage.** Fusor shows `https://chatgpt.com/settings/usage`. `I have, try again` reopens plan delegation; if the limit still holds, the next task pauses and the prompt returns.
2. **Use my OpenAI API key for the rest of this session.** Offered only when a key exists and every OpenAI model in use, lead and sidekick, has a price row. The swap applies to sessions started after the answer, so delegation reopens on the key, and to a paused lead that is itself on the plan, through an explicit access switch beside the existing model switch, from its next request. A sidekick already running keeps the access it started with. The status line says `API key`; what the key serves is metered, shown, and counted by every dollar budget. The choice is journalled, lasts until this session ends and is **not saved**: the next launch, a `--resume`, and a `/clear` or `/resume` in the same process follow section 1 again; the journal entry is a record only and is never replayed. The prompt names the setting for a lasting change.
3. **Use a different sidekick.** Opens the sidekick selection of the model command, specified in `docs/specs/2026-12-15-live-model-pairing.md`. The chosen sidekick applies to new delegation in the running session as that design specifies, with its warning that a new model rereads the whole context with no cache. Tasks already paused keep the sidekick they started with and are restarted by `--resume` or as that design says. Saving the choice as the default is that design's "save as default" action; this prompt saves nothing on its own. **Dependency:** until that design is built, choice 3 is not offered; the prompt instead names `--sidekick-model` and the `sidekick.model` setting for the next launch, saying that the setting in `~/.fusor/settings.json` covers every project and that the flag overrides it. Fusor writes neither.

**A lead on the plan** cannot carry on through either cause: its turn pauses. A chat shows the same prompt and waits; an unattended run exits 4, or 7 when a task is also left paused, as today.

**Unattended,** nothing is asked and no access changes. The run says once on stderr: `ChatGPT plan limit reached; task t3 is paused and the lead is carrying on without the sidekick. To use the sidekick again: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key, or set sidekick.model; then fusor --resume <session>.` The key clause appears only when a key exists; for `sign_in_ended` the remedy is `fusor login`. The JSON result gains `fusor.plan_access`: `{"stopped": "plan_limit", "tasks": ["t3"]}`. It carries no answer: only a chat prompts, and reports the answer in its journal entry and `/status`. A paused task left for the person exits 7, as today.

**A paused task the lead then cancels** is terminal: `record_task` drops it from the report and the exit is the lead's own. So the run itself keeps `fusor.plan_access` for every task that paused with the cause, and prints the stderr line whatever became of them: the stop shows even on exit 0.

**Log compatibility.** The store's schema goes from 2 to 3 for the two error classes, the nullable `max_tokens`, the `billing` field and the journal entries for a stop and each answer, so a 0.1.0 build reports a newer schema instead of a corrupt log. `fusor login` opens the store, so the migration precedes any sign-in and a 0.1.0 binary sharing `~/.fusor` refuses the store instead of billing the key. Everyone who runs the release loses downgrade. The bump ships in step 5 with a no-op `v2_to_v3` in `MIGRATIONS`; schema 3 reads schema 2 unchanged. The changelog lists the bump, the classes and the JSON fields.

### 8. Failures

Where sections 2, 3 and 7 do not already say what the person sees:

- **Sign-in or `--switch` cancelled, denied or timed out; an ID token that fails a check; another account returning:** the reason (or `--switch`) and exit 1; nothing changes, and a first sign-in leaves `none` or no record. With a key present, a failed first sign-in adds `Your OpenAI API key stays in use.`
- **Code exchange `invalid_grant`:** "Sign in again"; `pending_client` is kept and sent next time.
- **An unknown `subscription_sharing_*` code, or the programme withdrawn:** the code, and "use an API key: `--openai-auth api-key`".

**A record that cannot be read** stops launch, `fusor login` and `fusor logout` alike, and nothing repairs or overwrites it unasked. Each cause ends with its own remedy:

- readable by group or others: ``run `chmod 600 ~/.fusor/chatgpt-auth.json` ``;
- written by a newer version: `upgrade Fusor, or run fusor logout --forget and sign in again`;
- damaged, or minted by another issuer: `run fusor logout --forget, then fusor login`.

`--forget` deletes the file unread, and says that tokens it could not read were not revoked and can be disconnected in ChatGPT's settings.

### 9. Privacy, disclosure and testing

**What goes where.** To `auth.openai.com`: the host identifier, the app name, and what the person types in the browser. To `api.openai.com`: what an API key sends. The account's `sub` and email stay local. Before opening the browser `fusor login` says that the plan pays and credits may be spent, that code goes to OpenAI as before, where the tokens are stored, and how to sign out.

**Documents.** README: the sign-in, the precedence rule, the promise, the prompts. `SECURITY.md`: the token file, the move-over-SSH route, and that a disconnect made in ChatGPT's settings shows only at the next refresh. `docs/headless.md`: the exit codes, the stderr line, the JSON fields.

**Tests** use no live sign-in: a mock server on `127.0.0.1` plays the issuer and the Responses API, passed to the library's constructors; whole-program tests read its address only under the existing `cfg(all(feature = "test-rig", debug_assertions))` gate.

**The manual check**, by the owner with their own account once per release that touches this code (sign in, one lead turn, one delegated task, a forced refresh, sign-out), settles every point marked unconfirmed, and:

- whether `response.completed` carries `usage`: without it threshold compaction needs a token estimate for plan sessions before step 5 releases;
- whether a session continues under the other access with its encrypted reasoning items replayed, as choice 2's access switch and a resume with `--openai-auth api-key` assume; if not, both drop those items;
- what a second registration for the same account returns.

## Before release

Confirm with OpenAI, since no page states them or pages disagree: the terms a developer accepts; whether a tool must be accepted as a partner (the quickstart says "open-source partners"); which plans are eligible ("Plus and Pro" against "all ChatGPT users"); that a terminal's text line satisfies the button and "Using ChatGPT plan" guidelines.

## Build order

Each step is one pull request that builds and passes alone. Nothing a person can reach changes until step 5, the schema bump included; cost comes before the commands, so main never prices a plan turn from the price table. Only choice 3 of prompt (b) has a prerequisite outside these steps, the live-pairing design; the sign-in does not wait for it and ships naming the setting and the flag. The bullets under a step are its tests.

1. **Record, lock and hygiene.** Files: `fusor-code/src/chatgpt/store.rs`, `credentials.rs`, `fusor-secrets/src/{lib,stream}.rs`, `fusor-git/src/secret.rs`, `fusor-policy/src/paths.rs` (owner-approved). No new dependency.
   - record: `an_unreadable_record_is_refused_and_names_its_own_remedy` (readable by others, damaged, newer, foreign), `forget_deletes_a_record_it_cannot_read`, `a_stray_temporary_file_is_removed_and_never_read`, `a_lock_held_too_long_is_a_transient_error`, `the_host_id_and_client_ids_survive_sign_out`
   - hygiene: `a_learned_token_is_redacted_by_every_clone_and_an_open_stream`, `the_file_tools_cannot_read_the_token_file_or_its_temporary`
2. **The flow,** as a library with no command. Files: `fusor-code/src/chatgpt/{flow,listener,idtoken}.rs`. Dependencies, all in the lock file already: `sha2`, `getrandom`, `base64`, `ring` (RS256). No JWT or browser-opener crate.
   - listener: `a_callback_with_the_wrong_state_gets_400_and_the_wait_continues`, `the_listener_binds_loopback_only_and_refuses_another_host_header`, `a_slow_or_oversized_request_is_dropped_and_a_ninth_connection_waits`
   - sign-in: `the_authorisation_url_carries_no_token_and_never_reaches_a_log`, `a_new_client_id_is_kept_when_the_exchange_fails`, `a_failed_switch_or_first_sign_in_changes_nothing`, `a_reauthorisation_with_another_client_id_or_account_is_rejected`, `an_id_token_with_a_bad_signature_nonce_or_audience_is_refused`, `a_sign_in_without_the_plan_scope_is_kept_but_disabled`
   - refresh and issuer: `a_refused_refresh_ends_the_sign_in_but_never_overwrites_a_sign_out`, `an_unknown_refresh_error_clears_nothing`, `two_processes_refreshing_make_one_refresh_request`, `tokens_go_only_to_the_stored_issuer_and_no_redirect_is_followed`, `a_release_build_has_no_issuer_override`
3. **Provider mode** and the two error classes. Files: `fusor-provider/src/openai/{mod,request}.rs`, `errors.rs`, `provider.rs`, `fusor-protocol/src/event.rs`, and the two exhaustive matches the classes break. `pause_hint` in `fusor-code/src/output.rs` returns a fixed string for every paused-task line and the JSON `fix`, so it names no key: "run fusor login" for `sign_in_ended`, "buy usage at https://chatgpt.com/settings/usage, or set sidekick.model" for `plan_limit`; the caller adds the key clause only when a key exists. `pause_text` in `fusor-tui/src/panel.rs` gives "ChatGPT sign-in ended" and "ChatGPT plan limit reached". No new `TurnOutcome`: both are `Paused { class }`.
   - requests: `plan_request_bytes_match_the_golden_file`, `api_key_request_bytes_are_unchanged`, `the_plan_client_follows_no_redirect`, `the_model_list_reads_both_shapes`
   - classes: `a_401_refreshes_once_then_pauses_as_sign_in_ended`, `a_record_changed_by_another_process_pauses_the_session`, `a_plan_limit_even_mid_stream_is_a_plan_limit_and_is_not_retried`, `each_new_class_has_a_hint_and_a_panel_text_and_the_static_hint_names_no_key`
4. **Cost, and the prompts.** Files: `fusor-agent/src/{session,meter,rebuild}.rs`, `fusor-supervisor/src/{supervisor,end_run,tools,resume}.rs`, `fusor-code/src/{output,stats,tui_cmd}.rs`, `fusor-tui/src/{app,render,lib,commands,panel,chat_inbox}.rs`, `docs/headless.md`. New signals: a provider reports its access, which the session reads per request; a live event `PlanAccessStopped { cause, tasks }` from the supervisor to the chat; `RunReport.plan_access`; a journal entry for the stop and for each answer; `Supervisor::reopen_plan_delegation`; `Supervisor::use_openai_key`, which replaces the OpenAI entry of `Providers` for sessions started afterwards; an access switch beside `ModelSwitch` for the lead. `fusor-tui` cannot depend on `fusor-code`, so `Controls` gains injected hooks set from `tui_cmd.rs`. This step builds the prompt row, the handlers and the hooks; the names `/login` and `/sidekick` join `COMMANDS` only in step 5.
   - cost: `a_metered_record_is_unchanged`, `a_plan_turn_or_failed_plan_attempt_adds_nothing_to_any_dollar_sum`, `a_plan_model_without_a_price_row_leaves_the_total_a_number`, `no_output_shows_a_dollar_figure_for_a_plan_model`, `a_resumed_session_prices_no_plan_attempt`
   - the pause: `a_plan_pause_pauses_the_task_and_the_lead_carries_on`, `delegation_to_a_plan_sidekick_is_refused_after_a_plan_pause_and_the_lead_may_do_the_work`, `the_lead_keeps_working_while_a_prompt_is_pending`
   - prompts: `no_default_enter_esc_or_stray_key_selects_the_api_key`, `a_sign_in_ended_prompt_signs_in_from_the_chat_and_reopens_delegation`, `a_declined_or_failed_sign_in_leaves_the_lead_working_alone`, `login_in_a_chat_with_no_launch_sign_in_starts_nothing`, `the_sign_in_url_reaches_neither_the_log_nor_the_lead`, `after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again`
   - the key: `the_key_is_used_only_after_the_person_chooses_it_and_its_cost_is_metered`, `the_key_choice_needs_a_key_and_a_price_row_for_every_openai_model_in_use`, `the_key_choice_ends_with_the_session_and_is_not_replayed_on_resume_or_clear`, `a_session_running_at_the_answer_keeps_its_marking_and_a_plan_lead_moved_to_the_key_is_priced`
   - the sidekick: `without_live_pairing_the_prompt_names_the_setting_and_the_flag_and_writes_nothing`; with it, `a_sidekick_chosen_at_the_prompt_applies_to_new_delegation_and_is_not_saved`
   - unattended: `an_unattended_run_asks_nothing_says_it_once_and_exits_7_with_a_paused_task`, `a_cancelled_paused_task_still_shows_in_plan_access_and_the_exit_is_the_leads`, `a_lead_on_the_plan_exits_4_at_a_plan_limit_with_no_task_left`
5. **Commands, selection, pairing, what shows, and the schema bump.** Files: `main.rs`, `setup.rs`, `launch.rs`, `headless.rs`, `pairing.rs`, `fusor-config/src/settings.rs`, `fusor-store/src/schema.rs`, `fusor-tui/src/{status,commands}.rs`, README, `SECURITY.md`.
   - selection: `a_sign_in_wins_over_a_key_and_the_setting_reverses_it`, `a_repository_cannot_choose_the_access`, `only_a_sign_out_no_record_or_a_never_signed_in_record_lets_the_key_be_chosen`, `a_failed_first_sign_in_says_the_key_stays_in_use`
   - launch stops: `an_ended_sign_in_or_one_without_plan_usage_stops_launch_and_never_uses_the_key`, `the_launch_stop_offers_the_key_only_when_one_is_present`, `auth_chatgpt_without_a_sign_in_stops_launch_and_picks_no_other_sidekick`, `plan_access_with_any_base_url_set_refuses_to_launch`, `a_plan_lead_with_no_known_context_window_stops_launch_unless_compaction_is_off`, `a_model_the_plan_does_not_list_stops_launch_with_the_list`
   - store: `fusor_login_opens_the_store_and_migrates_it`, `a_schema_2_store_migrates_to_3_and_its_log_reads_unchanged`
   - what shows: `claude_by_key_pairs_with_a_plan_sidekick`, `the_destinations_line_names_the_access`, `no_tool_environment_carries_a_token`, `an_unattended_run_does_not_mark_the_notice_shown`

## Open questions for the owner

Settled and not asked: what happens when plan access stops (section 7).

1. **Both a key and a sign-in, no setting: which wins?** Recommended: the sign-in; an ended one stops launch instead of yielding to the key (section 1).
2. **Should a sign-in alone give a default pairing?** Recommended: no, as with an OpenAI key alone (section 6).
3. **The plan does not list today's default sidekick.** Recommended: stop with the list and warn at sign-in; no preference order yet (section 6).
4. **No turn limit of Fusor's own on plan usage.** Recommended: none; the provider's per-app limit is the cap (section 7).
5. **Choice 2 moves a lead on OpenAI to the key.** Decided here as yes, through the explicit access switch; the owner may overrule, and choice 2 is then not offered to a plan lead (section 7).
6. **The `fusor-policy` change.** Recommended: approve `chatgpt-auth.json` and `chatgpt-auth.json.tmp` as secret files (section 4).
7. **A configured base URL and a sign-in.** Recommended: stop at launch until the person removes the setting or chooses the key (section 5).
8. **The schema bump.** Recommended: to 3, in step 5; users of that release lose downgrade (section 7).
9. **Release before OpenAI confirms the points under "Before release"?** Recommended: ship steps 1 to 4 and hold step 5.
