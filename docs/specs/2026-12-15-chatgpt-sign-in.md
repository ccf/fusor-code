# ChatGPT sign-in for the OpenAI provider

**Status:** proposed, 2026-12-15; revised twice the same day after independent design reviews. **Owner direction:** a person can sign in with their ChatGPT plan instead of an OpenAI API key, through OpenAI's published programme for open-source, locally run apps.

## The problem

Fusor reaches OpenAI only with an API key, billed per token. OpenAI now lets an open-source app that runs on the person's machine use the person's ChatGPT plan allowance, after a browser sign-in. Fusor has no browser flow, no token that expires and is renewed, and no notion of a turn whose dollar price it cannot know.

## What OpenAI requires

Read on 2026-12-15 from `https://developers.openai.com/siwc/token-sharing-open-source` and its sub-pages (`/sign-in`, `/token-reference`, `/profiles-and-sessions`, `/models-and-inference`, `/preview-limitations`, `/errors-and-recovery`, `/self-hosted-vms`), `/siwc/quickstart`, `/siwc/ui-ux-guidelines`, and the help article `help.openai.com/en/articles/20001542`. Each step's builder re-reads the page it implements; the limits page is titled a preview, so any rule can change. Points marked **unconfirmed** are inferred or contradicted between pages; the manual check (section 9) or OpenAI settles them.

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

- `fusor login` signs in. It prints `Continue with ChatGPT` and the authorisation URL, opens the browser, and ends with `Signed in as <email>`, so a sign-in as another account is seen. `--status` prints, with no network call: the record's state, the account, whether plan usage is granted, about when the refresh token expires, and which access would be used and why. `--no-browser` only prints the URL. `--reconsent` repeats the flow with `prompt=consent`. `--switch` signs in as a different account (section 2).
- `fusor logout` revokes and removes the tokens (section 2). `fusor logout --forget` also deletes the record, registered clients included.

`fusor setup` offers `Continue with ChatGPT` first at its OpenAI step and runs the same flow. `--non-interactive` never starts a sign-in.

**Which access is used.** One value, `providers.openai.auth`, `"chatgpt"` or `"apiKey"`, or `--openai-auth` for one run. It is honoured only from `~/.fusor/settings.json` and the command line: a repository must not choose who pays.

**A sign-in exists** when `chatgpt-auth.json` is present and its `state` is neither `none` nor `signed_out` (section 3). That covers `signed_in`, `ended`, a record without plan usage, and a record Fusor cannot read (wrong mode, damaged, a newer version, another issuer). The rule, in order:

1. the setting or flag, when given;
2. otherwise plan access, when a sign-in exists, key or no key. `fusor login` says so when it finds a key, and names the setting that reverses it;
3. otherwise the key. Only a completed `fusor logout`, no record, or a record that never held tokens (`none`) leads here; a failed sign-in or `--switch` changes none of these.

Plan access that cannot be used stops launch with exit 2, before any request, when a role would use OpenAI: `ChatGPT sign-in ended [or: does not include plan usage; or: cannot be read]. Run fusor login.` When `auth` is `"chatgpt"` and no sign-in exists the text is `No ChatGPT sign-in. Run fusor login.` Only when a key is present does either add `, or pass --openai-auth api-key to use your API key`. Such a sign-in still makes OpenAI available to the default pairing, which therefore stops instead of moving to another paid sidekick.

The access and the account are fixed when the process starts. Nothing falls back from one to the other.

**Where it shows.**

- The destinations line (`-p`, `setup`, `/status`): `openai (sidekick gpt-6-luna, ChatGPT plan)` or `(…, API key)`.
- The chat's status line: `Using ChatGPT plan` after the name of a model on the plan.
- `/status` adds `Manage usage: https://chatgpt.com/settings/usage`.
- The first chat after a sign-in prints `You're using your ChatGPT plan` and the notice of section 7, and waits for Enter (`Got it`). Only that acknowledgement sets `notice_shown`; an unattended run prints the notice each time.

**No browser.** Fusor runs the system opener (`open`, `xdg-open`) as a child process and always prints the URL. Over SSH the callback must reach the remote loopback, so:

- the documented route: sign in on a machine with a browser, then **move** `chatgpt-auth.json` to the remote machine, which keeps its own host identifier and owns refreshes. A copy left behind would end the remote sign-in at its next refresh or `fusor logout`;
- `fusor login --no-browser --port <n>` with the person's own SSH port forward also works.

### 2. The flow

**Host identifier.** `~/.fusor/host-id`, created once: `urn:uuid:` and a version-4 UUID from the system random source. It is not a credential and holds nothing about the person or machine.

**Listener.** `tokio::net::TcpListener` on `127.0.0.1` only, never `localhost` or `0.0.0.0`. Port 1455 first, then a port the system assigns; `--port` overrides. Whether a first registration may use another port is **unconfirmed**; until the manual check, a first sign-in that cannot bind 1455 stops and names the port. It accepts only `GET /auth/callback` with `Host: 127.0.0.1:<port>`; anything else gets 404. A missing or wrong `state` gets 400 and the wait continues, so one request to a known port cannot end a sign-in. Connections are served concurrently, at most eight at a time, each with a five-second read timeout and an 8 KiB request cap. It closes after the one callback with the right `state`, or after five minutes.

**Authorise.** As the sign-in page lists: `client_id=dynamic_agent_client` and `agent_name_hint=Fusor` for a new registration, `pending_client` when one is set, the account's client ID afterwards; the host identifier; the six scopes; `resource=https://api.openai.com/v1`; a fresh 32-byte `state`, `nonce` and PKCE verifier. Fusor sends neither optional hint (`id_token_hint`, `login_hint`), so the URL, printed and visible to other local users in the opener's arguments, carries no token.

**Callback checks,** after `state` (constant-time): an `error` parameter ends the attempt with the error named; a new registration must return a `client_id`, which is written to the record as `pending_client` at once, so a failed exchange does not lose it; a re-authorisation returning a different client ID is rejected. Writing `pending_client` changes neither `state` nor the tokens and, with no record, creates one as `none`; a successful sign-in clears it into that account's client ID. The page shown is static text, with no token, code or script in it.

**Token exchange and checks.** A form POST without a client secret. Verify the ID token's RS256 signature against the published key set, then `iss`, `aud`, `exp` and `nonce`; take `sub` as the account and `email` (an **unconfirmed** claim) for display. The ID token is then discarded, never stored. On a re-authorisation `sub` must equal the stored account, else no token is stored and Fusor names `--switch`. Then check the granted scopes for `chatgpt.tokens.use.direct`: without it the sign-in is kept with `plan_usage: false`.

**Accounts.** One account is signed in at a time. The record keeps each account's client ID, keyed by `sub`, across sign-outs. `fusor login` re-authorises the last account. `fusor login --switch` makes a new registration and keeps the current sign-in until the new one is stored; only then does it revoke the old tokens, as sign-out does. A switch that fails at any point changes nothing. If the account that returns already has a client ID, the new one replaces it. `invalid_client` drops the client ID that was sent, so the next `fusor login` registers again.

**Issuer and endpoints.** The issuer is the constant `https://auth.openai.com`. A release build has nothing that changes it and no exception for loopback. Endpoints come from its `/.well-known/openid-configuration`, and each must be `https` on the issuer's host, else the sign-in stops. The sign-in client and the plan provider's client follow no redirect, since a 307 or 308 would re-send a token to another host; a redirect is a transient error. The record stores the issuer that minted its tokens; refresh and revocation go only to that issuer's endpoints, and a record whose issuer is not the build's constant is unreadable (section 1). Tests pass another issuer and API origin to the library's constructors; whole-program tests use variables read only under the existing `cfg(all(feature = "test-rig", debug_assertions))` gate, so they run on debug builds only.

**Refresh.** Before a request, when the access token has under five minutes left and `earliest_refresh_at` has passed. The refresh sends no `scope`, has a 30-second timeout, and its granted scope is checked again: plan usage withdrawn sets `plan_usage: false` and pauses. The refresh token rotates, so refreshes are serialised (section 3). A 401 on a model request causes one refresh and one retry; a second 401, or a 403 with no `subscription_sharing_*` code, pauses with `sign_in_ended` and leaves the record alone. No error under plan access maps to `Auth`, whose hints name the key. Only the refusal codes the errors page lists, and `invalid_client`, which it lists apart, end the sign-in; any other refresh error is transient and clears nothing.

**A record changed under a running process.** The source re-reads the record before each request. Unless it is `signed_in` for the account loaded at launch, the session pauses with `sign_in_ended`: a `fusor logout` elsewhere stops it at its next request, and a `--switch` never moves it to another account's plan.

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

- **`state`** is `none`, for a record that has never held tokens (a first sign-in that did not finish), treated everywhere as no sign-in; `signed_in`; `ended`, written with `tokens: null` when the server refuses a refresh; or `signed_out`, written only by `fusor logout`. A refused refresh writes `ended` only if the file, re-read under the lock, still holds the refused token, so it never overwrites a sign-out or a newer sign-in.
- **Refresh expiry** is not in any response. `--status` shows `refresh_issued_at` plus the documented 30 days, as "about".
- Mode 0600. A file readable by group or others is refused, as `credentials.json` is; Fusor does not repair it.
- **Writing.** Whole, under the lock: to the one fixed name `chatgpt-auth.json.tmp` (created 0600, synced), then renamed. `write_whole` takes that name as a parameter, since its per-process name cannot be listed as a secret file. A stray temporary file, left by a crash, is removed at the next load under the lock and never read. A crash between a refresh response and the rename loses the rotated token, so the next refresh ends the sign-in.
- **Two processes.** A lead and its sidekicks share one provider, guarded by an async mutex. Separate processes take the standard library's exclusive file lock on `~/.fusor/chatgpt-auth.lock` around refresh and every write, waiting at most 45 seconds, then failing as a transient error. After taking the lock a process re-reads the file and, if another has already refreshed for the same account, uses that token. A plain read takes no lock, since the rename is atomic. No lock is held across a model request or the browser wait: `fusor login` takes it only to write.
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
- **Tools:** function tools, grouped as the models-and-inference page requires and pinned with golden bytes. The native `apply_patch` type is not a supported kind, so it is sent as a function tool of the same name. That the model's calls to it parse into the same call is **unconfirmed** (section 9).
- **Unconfirmed:** `prompt_cache_key`, `prompt_cache_options`, `reasoning.effort` and `include: ["reasoning.encrypted_content"]` are neither allowed nor refused. Step 3 leaves the two cache fields out (their sibling `prompt_cache_retention` is refused) and keeps the reasoning fields, which a stateless tool loop needs. The cache tier is recorded as `auto`.
- **Success** is `response.completed` only; a `response.failed` mid-stream is classified by its code (section 8).

**Base URL.** Under plan access the provider is built with the constant `https://api.openai.com` and never reads `providers.openai.baseUrl`, so no setting can send a plan token to a gateway, local or remote. If that setting is present, plan access is selected and a role would use OpenAI, launch stops with exit 2 and names the two ways out: remove the setting, or `--openai-auth api-key` to keep the gateway on the key. It does not ignore the setting, because a gateway is often there on purpose. `fusor login` says this before opening the browser.

### 6. Models and pairing

- **List.** `GET /v1/models` under plan access is documented as `{models: [{slug, display_name, visibility}]}`; that it differs from the key's `data[].id` is **unconfirmed**, so the reader accepts both shapes. For the plan shape Fusor keeps entries with `visibility == "list"`, sends `slug`, shows `display_name`. The list is fetched at sign-in, by `fusor setup`, and at launch when its copy (`~/.fusor/chatgpt-models.json`, no secret) is over a day old.
- **Pairing.** A sign-in makes OpenAI available exactly as a key does. Claude by key with a sign-in gives today's default pairing: the lead on the key, the sidekick on the plan. A sign-in alone gives no default pairing, as an OpenAI key alone does today.
- **A model the plan does not list.** Launch stops with a usage error that prints the listed slugs; Fusor never substitutes one. `fusor login` warns when the list lacks the default sidekick, because signing in would turn a working Anthropic-only pairing into a launch stop.
- **Prices.** A model on the plan needs no price row: the launch gate, `/model` and `setup` skip the check, and its session holds the plan marker in place of a price.
- **Context window.** It comes from the price row today, and without one compaction is off. A plan model takes it from the price row when its slug is a price-table id, otherwise from `autoCompactWindow`, which then stands as the window; a plan lead with neither stops at launch and names the setting. Whether the plan's slugs are the table's ids is **unconfirmed**; if not, resuming a plan session under the key needs `--model`.

### 7. Cost and limits

Fusor cannot know what a plan turn costs, so it never shows a dollar figure for one and never calls it free.

**The notice** (first session, and `fusor login`): `Turns on your ChatGPT plan use your plan's allowance. If you allowed it in ChatGPT, they can also spend your credits. Fusor cannot show what they cost; dollar budgets do not count them.`

**Marking.** Under plan access every `ModelTurn` and every `ProviderError` a session logs carries `billing: "plan"`; metered records omit the field. A plan `ModelTurn` writes `cost_usd: 0`, which no reader sums without checking the marker. The session charges no meter for a plan turn or a failed plan attempt, even when `response.failed` carries usage.

**Sums.** Every dollar sum leaves marked records out: the session total, per model, per task, compaction and takeover. They are never added as unknown, so a plan model with no price row cannot turn a total into `null`. On resume, `billed_attempts` skips a marked attempt instead of returning it unpriced, which the takeover meter reads as its whole limit spent. Marked records feed a separate plan tally per model: turns, failed attempts, reported tokens.

| Output | Metered | Plan |
|---|---|---|
| `-p` JSON | `total_cost_usd` (a number, or `null` as today when a metered sidekick's log is unreadable), `usage`, `fusor.cost_by_model`: metered records only | `fusor.plan_usage`: per model, turns, failed attempts, tokens. `num_turns` counts both |
| `fusor stats` | Rows and totals as today | A separate row per model, cost column `plan`; JSON `"billing": "plan"` with no `cost_usd` key. A model used both ways has two rows |
| `/cost`, `/status`, cost line | `$0.42 metered` | `· 37 turns on your ChatGPT plan (no dollar figure)` |

**Limits.** `--max-budget-usd`, the session's spend ceiling and each delegated step's cents budget count metered dollars, and `--max-turns` reaches only the lead, so a plan sidekick would be bound by its step's wall clock alone. Plan turns get limits of their own. A plan turn is a request that succeeded or a failed attempt that carried usage; 429s and connection retries are not counted. A limit is checked before each request, as the dollar meter is: the last allowed request is sent and its answer used.

- **Per step.** A turn limit across all the step's attempts, set in the level's limits beside `step_budget_max_s`. Reaching it ends the step at Lead decision, as a spent cents budget does. `raise_budget` adds half the limit in turns beside its dollars and seconds, once per step, journalled with the raise.
- **Per session.** `--max-plan-turns` (`maxPlanTurns`) counts plan turns by the lead and every sidekick. A lead on the plan stops at it with exit 5 and subtype `error_max_plan_turns`.

**When a plan limit stops a sidekick** (the session limit, or the step limit with its raise used), nothing metered takes the plan's place unasked. Today a lead on an API key, bound by neither plan limit and by no default dollar ceiling, could take each stopped step over at Lead decision. So:

- the supervisor starts no further delegation on plan access in that run, and the lead may not take the stopped step over on a metered key on its own;
- unattended, the run ends at the lead's next safe point with subtype `error_max_plan_turns`, leaving the tasks for the person: exit 7 by today's precedence, exactly as at the spend ceiling;
- a chat, which today ends at its budget, asks the person instead: `continue` grants the session limit again and reopens plan delegation, `take over` lets the lead do the step on its metered key, `stop` ends the turn. Nothing metered happens until they answer.

**Resume.** Both counts are rebuilt from the marked log records, as dollar spend is from priced ones; a session resumed at its limit stops again unless `--max-plan-turns` is raised.

**Provisional numbers:** 600 turns per step, 3,000 per session. Nothing is measured yet, so they are set not to bind before today's bounds: a step may run 7,200 s and spend 10 dollars, hundreds of requests at a sidekick's prices, and 600 is one request every 12 seconds of that clock. Step 4's task, **measure requests per completed step** over recorded metered sidekick sessions, fixes them: per step, the 99th percentile plus half again, rounded up to a hundred; per session, ten times that.

Launch prints one line whenever a role is on the plan: `ChatGPT plan turns are outside dollar budgets. Limits: 600 turns per delegated step, 3000 per session (--max-plan-turns).`

**Allowance.** Not shown. `subscription_sharing_usage_limit_exceeded` (429, or mid-stream) is a new error class, `plan_limit`: it pauses, is not retried, and is never read as a rate limit. The text: "ChatGPT plan limit reached: your plan's limit, or the one you set for Fusor. See https://chatgpt.com/settings/usage. Fusor did not switch to an API key." No reset time is guessed.

**Unattended.** A lead that hits the plan limit exits 4 (paused) with `error_class: plan_limit`, like the spend-cap and credits classes; the subtype stays `error_during_execution`. In the default pairing the sidekick hits it: its task is paused with that class and the run exits 7, as with any paused task. The session resumes with `--resume`.

**Log compatibility.** The store's schema goes from 2 to 3: the two new error classes (`plan_limit`, `sign_in_ended`) and a nullable `max_tokens` would make a 0.1.0 build fail a log as corrupt; with the bump it reports a newer schema. It also stops a 0.1.0 binary sharing `~/.fusor` from ignoring the sign-in and billing the key. `store.json` holds one version for the whole store, so everyone who runs the release loses downgrade, signed in or not. The bump therefore ships in step 5, where a plan record can first be written, with a no-op migration `v2_to_v3` in `MIGRATIONS`, without which no existing store opens. Schema 3 reads schema 2 unchanged. The changelog lists the bump, the classes, the subtype and the JSON fields.

### 8. Failures

| Event | What the person sees | State after |
|---|---|---|
| Sign-in or `--switch` cancelled, denied, or timed out | The reason; exit 1 | Unchanged: a current sign-in stays; a first one leaves `none` or no record, so a key still works |
| Callback with a wrong `state` | Nothing; the wait continues | Unchanged |
| Code exchange `invalid_grant` | "Sign in again" | As above; `pending_client` kept and sent next time |
| ID token fails a check, or another account returns | Which check, or `--switch`; exit 1 | As above |
| Plan scope not granted or withdrawn | "Your plan does not grant usage to this app"; `--reconsent` or `--openai-auth api-key` | `plan_usage: false`; launch stops |
| Refresh refused | Class `sign_in_ended`: "ChatGPT sign-in ended. Run `fusor login`." A pause; exit 4 unattended | `state: ended`, tokens cleared, if the file still holds the refused token; later launches stop (section 1) |
| The record is no longer `signed_in` for the launch account, or a second 401 | The same class and text | Unchanged |
| Refresh fails any other way, the lock wait runs out, or `subscription_sharing_usage_unavailable` (503) | Retried as a transient error, then a pause | Unchanged |
| Plan limit | Section 7 | Unchanged |
| `invalid_client` | "Run `fusor login`" | The client ID sent is dropped. On a refresh, `state: ended`; at sign-in, `state` unchanged |
| An unknown `subscription_sharing_*` code, or the programme withdrawn | The code, and "use an API key: `--openai-auth api-key`" | Unchanged |

**No silent fallback.** No failure makes a request with the other access. Changing access takes a setting, a flag or a completed `fusor logout`, and takes effect at the next launch.

### 9. Privacy, disclosure and testing

**What goes where.** To `auth.openai.com`: the host identifier, the app name, and what the person types in the browser. To `api.openai.com`: what an API key sends. The account's `sub` and email are stored locally and sent nowhere. Before opening the browser `fusor login` says that the account's plan pays and credits may be spent, that code goes to OpenAI as before, where the tokens are stored, and how to sign out.

**Documents.** The README gains the sign-in, the precedence rule, and plan turns and their limits. `SECURITY.md` gains the token file, the move-over-SSH route and that a disconnect made in ChatGPT's settings is seen only at the next refresh. `docs/headless.md` gains the exit codes and JSON fields.

**Tests** use no live sign-in: a mock server on `127.0.0.1` plays the issuer (with a test RSA key) and the Responses API, reached as section 2 describes.

**The manual check**, done by the owner with their own account once per release that touches this code: sign in, one lead turn, one delegated task, a forced refresh, sign-out. It settles every point marked unconfirmed, and also:

- whether `response.completed` carries `usage`; threshold compaction depends on it, and without it plan sessions need a token estimate before step 5 releases;
- whether a session resumes under the other access with its encrypted reasoning items replayed, which is the recovery path after a plan limit; if not, such a resume drops those items;
- what a second registration for the same account returns;
- whether the model calls `apply_patch` as a function tool in the form Fusor parses;
- whether the plan's slugs are the price table's ids.

## Before release

Confirm with OpenAI, since no page states them: the terms a developer accepts; whether an open-source tool must be accepted as a partner; that a terminal's text line satisfies the button and "Using ChatGPT plan" guidelines; which plans are eligible.

## Not in this design

- A keychain, a device-code flow, more than one account signed in at once, per-project accounts.
- An allowance meter, a reset-time estimate, a dollar estimate for plan turns.
- WebSocket transport and `previous_response_id`.

## Build order

Each step is one pull request that builds and passes alone. Nothing a person can reach changes until step 5, the schema bump included; cost comes before the commands, so main never prices a plan turn from the price table.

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
   - `a_failed_switch_keeps_the_current_sign_in`
   - `a_failed_first_sign_in_leaves_the_key_usable`
   - `a_refused_refresh_does_not_overwrite_a_sign_out`
   - `the_callback_is_served_while_other_connections_idle`
   - `no_redirect_is_followed_from_the_token_or_revocation_endpoint`
   - `a_reauthorisation_with_another_client_id_or_account_is_rejected`
   - `an_id_token_with_a_bad_signature_nonce_or_audience_is_refused`
   - `a_sign_in_without_the_plan_scope_is_kept_but_disabled`
   - `each_refusal_code_on_refresh_marks_the_sign_in_ended`
   - `an_unknown_refresh_error_clears_nothing`
   - `two_processes_refreshing_make_one_refresh_request`
   - `refresh_and_revocation_go_only_to_the_stored_issuer`
   - `a_release_build_has_no_issuer_override`
3. **Provider mode** and the two error classes. Files: `fusor-provider/src/openai/{mod,request}.rs`, `errors.rs`, `provider.rs`, `fusor-protocol/src/event.rs`.
   Tests:
   - `plan_request_bytes_match_the_golden_file`
   - `api_key_request_bytes_are_unchanged`
   - `a_401_refreshes_once_then_pauses_as_sign_in_ended`
   - `a_record_changed_by_another_process_pauses_the_session`
   - `the_plan_client_follows_no_redirect`
   - `a_plan_limit_is_not_retried`, `a_plan_limit_mid_stream_is_a_plan_limit`
   - `the_model_list_reads_both_shapes`
4. **Cost and limits.** Files: `fusor-agent/src/{session,meter,rebuild}.rs`, `fusor-supervisor/src/{supervisor,profile,limits,review,machine,resume}.rs`, `output.rs`, `stats.rs`, `fusor-tui/src/{commands,resume,chat_inbox}.rs`, `docs/headless.md`. Task: measure requests per completed step and fix the two defaults (section 7).
   Tests:
   - `a_metered_record_is_unchanged`
   - `a_plan_turn_adds_nothing_to_any_dollar_sum`
   - `a_failed_plan_attempt_with_usage_is_not_priced`
   - `a_plan_model_without_a_price_row_leaves_the_total_a_number`
   - `no_output_shows_a_dollar_figure_for_a_plan_model`
   - `a_resumed_session_prices_no_plan_attempt`
   - `a_plan_sidekick_stops_at_its_step_turn_limit`
   - `the_session_plan_turn_limit_counts_lead_and_sidekicks`
   - `a_429_or_a_connection_retry_is_not_a_plan_turn`
   - `a_raise_adds_plan_turns_once_per_step`
   - `plan_turn_counts_survive_resume`
   - `a_metered_lead_does_not_take_over_a_step_a_plan_limit_stopped`
   - `an_unattended_run_at_a_plan_limit_exits_7_and_delegates_no_more`
   - `a_chat_at_a_plan_limit_asks_before_anything_metered`
   - `a_lead_plan_limit_exits_4_and_a_sidekick_one_exits_7`
5. **Commands, selection, pairing, what shows, and the schema bump.** Files: `main.rs`, `setup.rs`, `launch.rs`, `headless.rs`, `pairing.rs`, `fusor-config/src/settings.rs`, `fusor-store/src/schema.rs`, `fusor-tui/src/{status,commands}.rs`, README, `SECURITY.md`.
   Tests:
   - `a_sign_in_wins_over_a_key_and_the_setting_reverses_it`
   - `a_repository_cannot_choose_the_access`
   - `an_ended_sign_in_stops_launch_and_never_uses_the_key`
   - `a_sign_in_without_plan_usage_stops_launch_and_never_uses_the_key`
   - `only_a_sign_out_no_record_or_a_never_signed_in_record_lets_the_key_be_chosen`
   - `the_launch_stop_offers_the_key_only_when_one_is_present`
   - `plan_access_with_any_base_url_set_refuses_to_launch`
   - `a_plan_lead_with_no_known_context_window_stops_launch`
   - `a_schema_2_store_opens_and_migrates_to_3`, `a_schema_2_log_reads_unchanged`
   - `a_model_the_plan_does_not_list_stops_launch_with_the_list`
   - `claude_by_key_pairs_with_a_plan_sidekick`
   - `the_destinations_line_names_the_access`
   - `no_tool_environment_carries_a_token`
   - `an_unattended_run_does_not_mark_the_notice_shown`

## Open questions for the owner

1. **Both a key and a sign-in, no setting: which wins?** Recommended: the sign-in, now that an ended sign-in stops instead of yielding to the key. Refusing to start until the person chooses breaks every shell that exports a key.
2. **Should a sign-in alone give a default pairing?** Recommended: no; revisit once the manual check shows what plans list.
3. **Default sidekick when the plan does not list today's.** Recommended: stop with the list, warn at sign-in, and add a preference order only once the manual check has real slugs.
4. **The plan-turn limits.** Neither dollar budgets nor `--max-turns` bind a plan sidekick. Recommended: both limits on by default, at the provisional 600 turns per delegated step and 3,000 per session, which step 4's measurement of requests per completed step replaces. When either stops a sidekick, a metered lead does not take the work over unasked (question 10).
5. **The `fusor-policy` change.** Recommended: approve adding `chatgpt-auth.json` and `chatgpt-auth.json.tmp` to the secret files. Today's `.credentials.json.<pid>` has the same gap and is a separate change.
6. **Exit code for a plan limit.** Recommended: 4, paused, like a provider's spend cap; 5 stays for limits the run set itself, now including `--max-plan-turns`. A sidekick's plan limit exits 7 either way.
7. **A configured base URL and a sign-in.** Recommended: stop at launch until the person removes the setting or chooses the key. Letting the setting make the key win is gentler on a gateway but adds a second precedence rule.
8. **The schema bump.** Recommended: bump to 3, in step 5, so an older build reports a newer schema instead of a corrupt log or a silently billed key. The cost reaches every user, signed in or not: a store opened by that release cannot be read after a downgrade, as with schema 2.
9. **Release before OpenAI confirms the points under "Before release"?** Recommended: ship steps 1 to 4, which nobody can reach and which leave the store's schema alone, and hold step 5, with the bump, for the answers.
10. **When plan turns stop, does the run stop?** Recommended: yes: once a plan limit stops a sidekick, no further plan delegation starts and the lead may not take the step over on a metered key on its own. An unattended run ends at the lead's next safe point and leaves the tasks (exit 7), as at the spend ceiling; a chat asks the person first. Letting the lead carry on moves the remaining work to metered prices with no default dollar ceiling.
