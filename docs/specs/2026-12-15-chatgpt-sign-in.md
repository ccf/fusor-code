# ChatGPT sign-in for the OpenAI provider

**Status:** proposed, 2026-12-15. **Owner direction:** a person can sign in with their ChatGPT plan instead of an OpenAI API key, through OpenAI's published programme for open-source, locally run apps.

## The problem

Fusor reaches OpenAI only with an API key, billed per token. OpenAI now lets an open-source app that runs on the person's machine use the person's ChatGPT plan allowance, after a browser sign-in. Fusor has none of what that needs: no browser flow, no token that expires and is renewed, no notion of a turn without a dollar price.

## What OpenAI requires

Read on 2026-12-15 from `https://developers.openai.com/siwc/token-sharing-open-source` and its sub-pages (`/sign-in`, `/token-reference`, `/profiles-and-sessions`, `/models-and-inference`, `/preview-limitations`, `/errors-and-recovery`, `/self-hosted-vms`), `/siwc/quickstart`, `/siwc/ui-ux-guidelines`, and the help article `help.openai.com/en/articles/20001542`. This spec cites those pages and does not restate them; the builder of each step re-reads the page it implements. The limits page is titled a preview, so every rule below can change.

| Point | Published | Fusor |
|---|---|---|
| Approval | None for this flow; no client secret, no partner key | Nothing to apply for; see "Before release" |
| Flow | Authorisation code with PKCE S256, loopback redirect on `127.0.0.1`, client registered inside the first authorise call | Section 2 |
| Model calls | `POST https://api.openai.com/v1/responses` only, with conditions | Section 5 |
| Eligible plans | The pages disagree: "Plus and Pro" (quickstart); "all ChatGPT users" for open-source tools (help article) | Fusor names no plan. The granted scope decides (section 2) |
| Remaining allowance | No header or endpoint documented | Fusor shows none and links to the usage page |
| Device-code flow | None documented | Section 1, "No browser" |

## Scope

Added: a second way to authenticate the OpenAI provider, beside the API key.

Not added:

- **Subscription sign-in for Claude or Gemini.** Their terms do not allow a third-party tool to use a consumer subscription. Anthropic and Google are reached by API key or OpenRouter only.
- **Reuse of another tool's stored login.** Fusor never reads another program's token file. It registers its own client and holds its own tokens.
- **The vendor's app-server route.** It needs a second installed program; Fusor calls the Responses API itself.
- **ChatGPT's `backend-api` endpoints.** Forbidden by the programme.

## Design

### 1. What a person does and sees

**Commands.** Two subcommands, siblings of `setup`:

- `fusor login` signs in. It prints `Continue with ChatGPT`, the authorisation URL, and opens the browser. `fusor login --status` prints the state without any network call: signed in or not, the account's email, whether plan usage is granted, when the refresh token expires, and which access the OpenAI provider would use and why. `fusor login --no-browser` only prints the URL. `fusor login --reconsent` repeats the flow with `prompt=consent`.
- `fusor logout` revokes and removes the tokens (section 2).

`fusor setup` offers `Continue with ChatGPT` as the first choice at its OpenAI step, before the hidden key prompt, and runs the same flow. `--non-interactive` never starts a sign-in.

**Which access is used.** One value, `providers.openai.auth`, `"chatgpt"` or `"apiKey"`, also settable for one run with `--openai-auth`. It is honoured only from `~/.fusor/settings.json` and the command line: a repository must not choose who pays. Without it:

1. only a sign-in, or only a key: that one;
2. both: the sign-in, because signing in is the more recent and more deliberate act. `fusor login` says so when it finds a key, and names the setting that reverses it.

The access is fixed when the process starts and never changes during it. Nothing falls back from one to the other (section 8).

**Where it shows.**

- The destinations line (`-p`, `setup`, `/status`): `openai (sidekick gpt-6-luna, ChatGPT plan)` or `(…, API key)`. Other providers are unchanged.
- The chat's status line: `Using ChatGPT plan` after the model name while the model in use is on the plan.
- `/status` adds `Manage usage: https://chatgpt.com/settings/usage`.
- The first session after a sign-in prints once: `You're using your ChatGPT plan`, what that means for cost (section 7), and waits for Enter (`Got it`) in a chat. An unattended run prints it and does not wait. The record stores that it was shown.

**No browser.** Fusor opens the browser with the system opener (`open`, `xdg-open`) through a child process, and always prints the URL, so a failed opener costs nothing. Over SSH the callback must reach the remote loopback, so:

- the documented route: sign in on a machine with a browser, then copy `chatgpt-auth.json` to the remote machine. The host identifier is a separate file for this reason: the remote machine keeps its own, and owns refreshes from then on;
- `fusor login --no-browser --port <n>` with the person's own SSH port forward also works, because the redirect is unchanged.

### 2. The flow

**Host identifier.** `~/.fusor/host-id`, created once: `urn:uuid:` and a version-4 UUID from the system random source. It is not a credential and holds nothing about the person or machine. The recommended key-thumbprint form would need a key pair, which nothing else uses.

**Listener.** `tokio::net::TcpListener` on `127.0.0.1` only, never `localhost` or `0.0.0.0`. Port 1455 first, then a port the system assigns; `--port` overrides. The path is always `/auth/callback`. The listener serves one callback and closes. It answers any other path, method or second request with 404, and gives up after five minutes. Whether a first registration may use a port other than 1455 is not stated; the manual check (section 9) settles it, and until then a first sign-in that cannot bind 1455 stops and names the port to free.

**Authorise.** Parameters as the sign-in page lists: `client_id=dynamic_agent_client` and `agent_name_hint=Fusor` the first time, the issued client ID afterwards; the host identifier; the six scopes; `resource=https://api.openai.com/v1`; a fresh 32-byte `state`, `nonce` and PKCE verifier per attempt. A re-authorisation sends `id_token_hint`, so the printed URL is redacted in every log.

**Callback checks,** in order: `state` equals the one sent (constant-time), else the page says "This sign-in was not started by Fusor" and the attempt ends; an `error` parameter ends it with the error named; a new registration must return a `client_id`; a re-authorisation returning a different client ID is rejected. The page shown is static text, "Signed in. Return to the terminal." or the failure, with no token, code or script in it.

**Token exchange and checks.** A form POST without a client secret. Then: verify the ID token's RS256 signature against the published key set, then `iss`, `aud`, `exp` and `nonce`; take `sub` as the account. Then check the granted scopes for `chatgpt.tokens.use.direct`. Without it the sign-in is kept with `plan_usage: false`, Fusor says the plan does not grant usage to this app and offers an API key, and no model request is made on the plan.

**Endpoints.** Read from `https://auth.openai.com/.well-known/openid-configuration`. Every endpoint in it must be `https` on `auth.openai.com`, else the sign-in stops.

**Refresh.** Before a request, when the access token has under five minutes left and `earliest_refresh_at` has passed. The refresh sends no `scope`. The refresh token rotates, so refreshes are serialised across processes (section 3). A 401 on a model request causes one re-read of the file and one refresh, then one retry; a second 401 pauses.

**Sign-out.** POST the refresh token to the revocation endpoint; an empty 200 is success; a 5xx is retried three times with backoff. The tokens are then deleted whether or not revocation succeeded, and Fusor says which happened. The client ID and the host identifier are kept, as the docs require.

### 3. Storage

`~/.fusor/chatgpt-auth.json`, a new file. It cannot go in `credentials.json`: a 0.1.0 build rewrites that file from the keys it understands and would delete the tokens.

```json
{ "version": 1, "client_id": "oaiapp_…", "account": {"sub": "…", "email": "…"},
  "plan_usage": true, "notice_shown": true,
  "tokens": {"access_token": "…", "refresh_token": "…", "id_token": "…",
             "expires_at": "…", "earliest_refresh_at": "…", "refresh_expires_at": "…", "scope": "…"} }
```

- Mode 0600, written whole with the existing `write_whole` (temporary file, sync, rename). A file readable by group or others is refused with the same "chmod 600" error as `credentials.json`; Fusor does not repair it.
- **Two processes.** A lead and its sidekicks share one provider in one process, guarded by an async mutex. Separate processes take an exclusive lock on `~/.fusor/chatgpt-auth.lock` (the standard library's file lock) around read, refresh and write. After taking the lock a process re-reads the file; if another process has already refreshed, it uses that token and makes no request. No process holds the lock across a model request.
- **No OS keychain.** The programme asks for an owner-only file and does not mention a keychain. A keychain needs a dependency per platform, prompts on macOS for every new binary, and is absent on most servers, where the file-copy route must work anyway. The API keys already live in a 0600 file.

### 4. Secret hygiene

The tokens are provider credentials. Per place:

- **Tool environments (`fusor-tools/src/env.rs`).** No change: no token is ever put in an environment variable and Fusor reads none from one. A test holds this.
- **File tools (`fusor-policy/src/paths.rs`).** `FUSOR_SECRET_FILES` must gain `chatgpt-auth.json`. This is a policy change the owner approves, and step 1 does not ship without it. `host-id` and the lock file hold no secret. The temporary names `.chatgpt-auth.json.<pid>` and today's `.credentials.json.<pid>` are not denied; see open question 5.
- **Commits (`fusor-git/src/secret.rs`).** `chatgpt-auth.json` joins the secret names.
- **Scanner (`fusor-secrets`).** Known values are fixed at launch today. `Scanner` gains `learn(value)`, behind a lock, and the token source calls it with every access, refresh and ID token it loads or receives, before the token is used. There is no format rule: the tokens' prefixes are not documented. The manual check records whether one exists.
- **Logs.** `RequestMeta` carries no headers and stays so. The token types have no `Debug`. The authorisation URL, the callback query and token-endpoint bodies are never logged at any level.

### 5. Requests under plan access

`OpenAiProvider` is built with `OpenAiAuth::ApiKey(key)` or `OpenAiAuth::Plan(source)`, where the source returns the current access token and owns refresh. The request builder receives the same mode. Under plan access:

- **Unchanged:** `store: false`, `stream: true`, the full context in `input`, `instructions`, no `previous_response_id`. Fusor already works this way, so no feature that depends on stored responses or hosted tools is lost.
- **Left out:** `max_output_tokens` (refused), so the server's own ceiling applies and the log records that none was sent.
- **Tools:** function tools, grouped the way the models-and-inference page requires; the builder takes the exact shape from that page and pins it with golden bytes. The native `apply_patch` type is not among the supported kinds, so it is sent as a function tool with the same name and the reply is parsed into the same call.
- **Open, settled by the manual check:** `prompt_cache_key`, `prompt_cache_options`, `reasoning.effort` and `include: ["reasoning.encrypted_content"]` are neither allowed nor refused in the docs. Step 3 leaves the two cache fields out (their sibling `prompt_cache_retention` is refused) and keeps the reasoning fields, which a stateless tool loop needs. The cache tier is recorded as `auto`.
- **Success** is `response.completed` only; a `response.failed` mid-stream is classified by its code (section 8).

**Base URL.** Plan tokens go to `https://api.openai.com` and nowhere else. If `providers.openai.baseUrl` is set and plan access is selected, launch stops with a usage error. One exception for tests: a base URL or issuer whose host is the literal `127.0.0.1`, from user-scope settings only.

### 6. Models and pairing

- **List.** `GET /v1/models` under plan access returns a different shape; Fusor keeps entries with `visibility == "list"`, sends `slug`, shows `display_name`. The list is fetched at sign-in, by `fusor setup`, and at launch when its copy (`~/.fusor/chatgpt-models.json`, no secret) is over a day old.
- **Pairing.** A sign-in makes OpenAI available exactly as a key does. Claude by API key with a ChatGPT sign-in gives the default pairing of today: the lead on the key, the sidekick on the plan. A sign-in alone gives no default pairing, as an OpenAI key alone does today; the message gains the sign-in wording.
- **A model the plan does not list.** Launch stops with a usage error that prints the listed slugs. Fusor never substitutes a model. Whether the default sidekick is offered on plans is unknown until the manual check (open question 3).
- **Prices.** A model reached on the plan needs no price row. The launch gate, `/model` and `setup` skip the check for it.

### 7. Cost and limits

A plan turn has no dollar price. Fusor never estimates one.

- **Log.** `ModelTurn` gains `billing: "plan"`, omitted for metered turns, so today's logs are unchanged. `cost_usd` stays and is `0` on a plan turn: no money was charged through a key.
- **`-p` JSON.** `total_cost_usd` stays a number and means metered spend. `fusor.cost_by_model` lists metered models only. New: `fusor.plan_usage`, per model, with turns and whatever token counts the stream reported.
- **`fusor stats`.** A plan model's cost is blank in the table and `null` in JSON, as an unpriced model's already is, with `"billing": "plan"`.
- **`/cost`, `/status`, the cost line.** `$0.42 · 37 turns on your ChatGPT plan (not priced)`.
- **Budgets.** `--max-budget-usd` and the spend meter count metered dollars only. When a budget is set and a role is on the plan, launch says once that plan turns are outside it. `--max-turns` still bounds the run.
- **Allowance.** Not shown; none is published. `subscription_sharing_usage_limit_exceeded` (429, or mid-stream) is a new error class, `PlanLimit`: not retried, never read as a rate limit. The text: "ChatGPT plan limit reached. This can be your plan's limit or the limit you set for Fusor. See https://chatgpt.com/settings/usage. Fusor did not switch to an API key." No reset time is guessed.
- **Unattended.** A plan limit ends the run with exit 5 and subtype `error_plan_limit`. The session is saved and resumes with `--resume`. A sidekick that hits it is recorded as paused with that class and the lead is told.

### 8. Failures

| Event | What the person sees | State after |
|---|---|---|
| Sign-in cancelled, denied, or timed out | The reason; exit 1 | Unchanged |
| `state` mismatch | "Not started by Fusor"; exit 1 | Unchanged |
| Port in use | The next port is tried; on a first registration see section 2 | Unchanged |
| Code exchange `invalid_grant` | "Sign in again" | Unchanged |
| ID token fails a check | Which check; exit 1 | Nothing stored |
| Plan scope not granted | "Your plan does not grant usage to this app"; `--reconsent` or an API key | Sign-in kept, `plan_usage: false` |
| Access token expired | Nothing; refreshed | New tokens |
| Refresh refused (any code on the errors page's list) | "ChatGPT sign-in ended. Run `fusor login`." Exit 4, or a pause in a chat | Tokens cleared, client ID kept |
| Refresh cannot reach the network | Retried as a transient error, then a pause | Unchanged |
| Plan limit | Section 7 | Unchanged |
| `subscription_sharing_usage_unavailable` (503) | Retried, then a pause | Unchanged |
| `invalid_client`, an unknown `subscription_sharing_*` code, or the programme withdrawn | The code, and "use an API key: `--openai-auth api-key`" | Unchanged |

**No silent fallback.** No failure above makes a request with the other access. Changing access takes a setting, a flag, `fusor login` or `fusor logout`, and takes effect at the next launch.

### 9. Privacy, disclosure and testing

**What goes where.** To `auth.openai.com`: the host identifier, the app name, and what the person types in the browser. To `api.openai.com`: the same prompts and code an API key sends. Fusor stores the account's `sub` and email locally to show them in `--status`, and sends them nowhere. `fusor login` says before opening the browser: which account pays, that code is sent to OpenAI as before, where the tokens are stored, and how to sign out.

**Documents.** The README's "Models and keys" gains the sign-in and the precedence rule, and "Costs" the unpriced turns. `SECURITY.md` "Keys and secrets" gains the token file, its lifetime, the copy-over-SSH route and that a disconnect made in ChatGPT's settings is seen only at the next refresh. The changelog lists the new JSON fields.

**Tests** use no live sign-in: a mock server on `127.0.0.1` plays discovery, the key set (a test RSA key), the authorise redirect, the token and revocation endpoints and the Responses API. **The manual check**, once per release that touches this code and done by the owner with their own account: sign in, one lead turn and one delegated task, a forced refresh, sign-out. It records the answers to the open points in sections 2, 4, 5 and 6.

## Before release

Confirm with OpenAI, since no page states them: the terms a developer accepts; that a terminal's text line satisfies the button and "Using ChatGPT plan" guidelines; that `Fusor` as `agent_name_hint` needs no listing in the partner directory; which plans are eligible.

## Not in this design

- A keychain, a device-code flow, more than one signed-in account, and per-project accounts.
- An allowance meter, a reset-time estimate, or a dollar estimate for plan turns.
- Any other vendor's subscription.
- WebSocket transport and `previous_response_id`.

## Build order

Each step is one pull request that builds and passes on its own. Nothing a person can reach changes until step 4.

1. **Record, lock and hygiene.** The file format, load and store, the cross-process lock, `host-id`, `Scanner::learn`, the secret-name entries. Files: `fusor-code/src/chatgpt/store.rs`, `fusor-secrets/src/lib.rs`, `fusor-git/src/secret.rs`, `fusor-policy/src/paths.rs` (owner-approved). No new dependency.
   Tests:
   - `a_token_file_readable_by_others_is_refused`
   - `two_processes_refreshing_make_one_refresh_request`
   - `a_learned_token_is_redacted_in_a_later_stream`
   - `the_file_tools_cannot_read_the_token_file`
   - `no_tool_environment_carries_a_token`
   - `the_host_id_survives_sign_out`
2. **The flow.** Listener, authorise URL, callback checks, exchange, ID-token checks, refresh, revocation, as a library with no command. Files: `fusor-code/src/chatgpt/{flow,listener,idtoken}.rs`. Direct dependencies, all already in the lock file: `sha2` (PKCE), `getrandom`, `base64`, and `ring` for RS256 verification, which the TLS stack already builds. No JWT crate and no browser-opener crate.
   Tests:
   - `a_callback_with_the_wrong_state_is_rejected`
   - `the_listener_binds_loopback_only_and_serves_one_callback`
   - `a_new_registration_without_a_client_id_is_incomplete`
   - `a_reauthorisation_with_another_client_id_is_rejected`
   - `an_id_token_with_a_bad_signature_nonce_or_audience_is_refused`
   - `a_sign_in_without_the_plan_scope_is_kept_but_disabled`
   - `each_refusal_code_on_refresh_clears_the_tokens`
   - `a_discovery_endpoint_off_the_issuer_host_stops_the_sign_in`
   - `the_authorisation_url_never_reaches_a_log`
3. **Provider mode.** `OpenAiAuth`, the plan request shape, the model list, `PlanLimit`, refresh on 401. Files: `fusor-provider/src/openai/{mod,request}.rs`, `errors.rs`, `provider.rs`.
   Tests:
   - `plan_request_bytes_match_the_golden_file`
   - `api_key_request_bytes_are_unchanged`
   - `a_401_refreshes_once_then_pauses`
   - `a_plan_limit_is_not_retried`, `a_plan_limit_mid_stream_is_a_plan_limit`
   - `the_plan_model_list_keeps_only_listed_slugs`
4. **Commands, selection and pairing.** `login`, `logout`, the `setup` step, the setting and flag, destinations, status line, the base-URL rule, the model check. Files: `main.rs`, `setup.rs`, `launch.rs`, `headless.rs`, `pairing.rs`, `fusor-config/src/settings.rs`, `fusor-tui/src/{status,commands}.rs`, README, `SECURITY.md`.
   Tests:
   - `a_sign_in_wins_over_a_key_and_the_setting_reverses_it`
   - `a_repository_cannot_choose_the_access`
   - `plan_access_with_a_remote_base_url_refuses_to_launch`
   - `an_expired_sign_in_never_uses_the_stored_key`
   - `a_model_the_plan_does_not_list_stops_launch_with_the_list`
   - `claude_by_key_pairs_with_a_plan_sidekick`
   - `the_destinations_line_names_the_access`
5. **Cost and limits.** `billing`, the outputs, the budget note, exit 5. Files: `fusor-protocol/src/event.rs`, `fusor-agent/src/session.rs`, `output.rs`, `stats.rs`, `fusor-tui/src/commands.rs`. Step 4 does not release without this step.
   Tests:
   - `a_metered_log_line_is_byte_identical`
   - `a_plan_turn_adds_nothing_to_total_cost_usd`
   - `no_output_shows_a_dollar_figure_for_a_plan_model`
   - `a_budget_ignores_plan_turns_and_says_so`
   - `an_unattended_plan_limit_exits_5_and_resumes`

## Open questions for the owner

1. **Both a key and a sign-in, no setting: which wins?** Recommended: the sign-in, as designed. The alternative, refusing to start until the person chooses, is safer against surprise but breaks every shell that exports a key.
2. **Should a sign-in alone give a default pairing?** Recommended: not in this design. It keeps the rule that an OpenAI-only setup names its own models; revisit after the manual check shows what plans list.
3. **Default sidekick when the plan does not list today's.** Recommended: stop with the list, and add a bundled preference order only once the manual check has real slugs.
4. **A cap for plan turns in unattended runs.** Recommended: none now; `--max-turns` and the person's per-app limit in ChatGPT already bound it.
5. **Denying the temporary token file to the file tools.** Recommended: approve one `fusor-policy` change that adds `chatgpt-auth.json`, and decide there whether both temporary names are listed too. The window is one rename long.
6. **Exit code for a plan limit.** Recommended: 5, with the other limits. 4 would suggest the key was refused.
7. **Release before OpenAI confirms the points under "Before release"?** Recommended: ship steps 1 to 3, which nobody can reach, and hold step 4 for the answers.
