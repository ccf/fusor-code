# ChatGPT sign-in for the OpenAI provider

**Status:** proposed, 2026-12-15; revised three times the same day after independent design reviews and the owner's decision on what happens when plan access stops (section 7). **Owner direction:** a person can sign in with their ChatGPT plan instead of an OpenAI API key, through OpenAI's published programme for open-source, locally run apps.

## The problem

Fusor reaches OpenAI only with an API key, billed per token. OpenAI now lets an open-source app that runs on the person's machine use the person's ChatGPT plan allowance, after a browser sign-in. Fusor has no browser flow, no renewable token, and no notion of a turn whose dollar price it cannot know.

## What OpenAI requires

Read on 2026-12-15 from `https://developers.openai.com/siwc/token-sharing-open-source` and its sub-pages (`/sign-in`, `/token-reference`, `/profiles-and-sessions`, `/models-and-inference`, `/preview-limitations`, `/errors-and-recovery`, `/self-hosted-vms`), `/siwc/quickstart`, `/siwc/ui-ux-guidelines`, and the help article `help.openai.com/en/articles/20001542`. Each step's builder re-reads the page it implements; the limits page is titled a preview, so any rule can change. Points marked **unconfirmed** are inferred or contradicted between pages; the manual check (section 9) or OpenAI settles them. Two concern the whole programme:

- **Approval (unconfirmed).** No application, client secret or partner key is documented, but the quickstart says "open-source partners" and the help article "supported open-source tools". See "Before release".
- **Eligible plans (unconfirmed).** "Plus and Pro" (quickstart) against "all ChatGPT users" (help article). Fusor names no plan; the granted scope decides (section 2).

## Scope

Added: a second way to authenticate the OpenAI provider, beside the API key.

Not added:

- **Subscription sign-in for Claude or Gemini.** Their terms do not allow a third-party tool to use a consumer subscription.
- **Reuse of another tool's stored login.** Fusor registers its own client and never reads another program's token file.
- **The vendor's app-server route** (it needs a second installed program) and **ChatGPT's `backend-api` endpoints** (forbidden by the programme).
- A keychain, a device-code flow, more than one account signed in at once, per-project accounts.
- An allowance meter, a reset-time estimate, a dollar estimate for plan turns, a turn limit of Fusor's own on plan usage (section 7).
- WebSocket transport and `previous_response_id`.

## Design

### 1. What a person does and sees

**Commands.** Two subcommands, siblings of `setup`:

- `fusor login` signs in. It prints `Continue with ChatGPT` and the authorisation URL, opens the browser, and ends with `Signed in as <email>`. `--status` prints, with no network call: the record's state, the account, whether plan usage is granted, about when the refresh token expires, and which access would be used and why. `--no-browser` only prints the URL. `--reconsent` repeats the flow with `prompt=consent`. `--switch` signs in as a different account (section 2).
- `fusor logout` revokes and removes the tokens (section 2). `fusor logout --forget` also deletes the record, registered clients included, without needing to read it.

`fusor setup` offers `Continue with ChatGPT` first at its OpenAI step and runs the same flow. `--non-interactive` never starts a sign-in. In a chat, `/login` runs the same flow in place (section 7).

**Which access is used.** One value, `providers.openai.auth`, `"chatgpt"` or `"apiKey"`, or `--openai-auth` for one run. It is honoured only from `~/.fusor/settings.json` and the command line: a repository must not choose who pays.

**The promise.** Fusor never moves OpenAI requests between the plan and an OpenAI API key except when the person chooses it at a prompt, by a flag, by a setting, or by signing in or out.

**A sign-in exists** when `chatgpt-auth.json` is present and its `state` is neither `none` nor `signed_out` (section 3). That covers `signed_in`, `ended`, a record without plan usage, and a record Fusor cannot read. The rule, in order:

1. the setting or flag, when given;
2. otherwise plan access, when a sign-in exists, key or no key. `fusor login` says so when it finds a key, and names the setting that reverses it;
3. otherwise the key: after a completed `fusor logout`, with no record, or with a record that never held tokens (`none`).

Plan access that cannot be used stops launch with exit 2, before any request, when a role would use OpenAI: `ChatGPT sign-in ended [or: does not include plan usage]. Run fusor login.` A record that cannot be read names its own remedy (section 8). When `auth` is `"chatgpt"` and no sign-in exists the text is `No ChatGPT sign-in. Run fusor login.` Only when a key is present does either add `, or pass --openai-auth api-key to use your API key`.

For the default pairing, OpenAI counts as available when a sign-in exists or `auth` is `"chatgpt"`, usable or not. So an Anthropic key with `auth: "chatgpt"` and no sign-in stops at launch with `No ChatGPT sign-in` instead of falling silently to another metered sidekick, which is what `default_pairing` does today when OpenAI is absent.

The access and the account are fixed when the process starts. During a run only the person's answer to a prompt changes the access (section 7); the account never changes.

**Where it shows.**

- The destinations line (`-p`, `setup`, `/status`): `openai (sidekick gpt-6-luna, ChatGPT plan)` or `(…, API key)`.
- The chat's status line: `Using ChatGPT plan` after the name of a model on the plan.
- `/status` adds `Manage usage: https://chatgpt.com/settings/usage`.
- The first chat after a sign-in prints `You're using your ChatGPT plan` and the notice of section 7, and waits for Enter (`Got it`). Only that acknowledgement sets `notice_shown`; an unattended run prints the notice each time.

**No browser.** Fusor runs the system opener (`open`, `xdg-open`) as a child process and always prints the URL. Over SSH the callback must reach the remote loopback: either sign in on a machine with a browser and **move** `chatgpt-auth.json` to the remote one (a copy left behind would end the remote sign-in at its next refresh or `fusor logout`), or use `fusor login --no-browser --port <n>` with an SSH port forward.

### 2. The flow

**Host identifier.** `~/.fusor/host-id`, created once: `urn:uuid:` and a random version-4 UUID.

**Listener.** `tokio::net::TcpListener` on `127.0.0.1` only, never `localhost` or `0.0.0.0`. Port 1455 first, then a port the system assigns; `--port` overrides. Whether a first registration may use another port is **unconfirmed**; until the manual check, a first sign-in that cannot bind 1455 stops and names the port. It accepts only `GET /auth/callback` with `Host: 127.0.0.1:<port>`; anything else gets 404. A missing or wrong `state` gets 400 and the wait continues. Connections are served concurrently, at most eight at a time; a ninth waits for a free place and is not refused. Each has a five-second read timeout and an 8 KiB request cap. It closes after the one callback with the right `state`, or after five minutes.

**Authorise.** As the sign-in page lists: `client_id=dynamic_agent_client` and `agent_name_hint=Fusor` for a new registration, `pending_client` when one is set, the account's client ID afterwards; the host identifier; the six scopes; `resource=https://api.openai.com/v1`; a fresh 32-byte `state`, `nonce` and PKCE verifier. Fusor sends neither optional hint (`id_token_hint`, `login_hint`), so the URL, visible in the opener's arguments, carries no token.

**Callback checks,** after `state` (constant-time): an `error` parameter ends the attempt with the error named; a new registration must return a `client_id`, which is written to the record as `pending_client` at once, so a failed exchange does not lose it; a re-authorisation returning a different client ID is rejected. Writing `pending_client` changes neither `state` nor the tokens and, with no record, creates one as `none`; a successful sign-in clears it into that account's client ID. The page shown is static text.

**Token exchange and checks.** A form POST without a client secret. Verify the ID token's RS256 signature against the published key set, then `iss`, `aud`, `exp` and `nonce`; take `sub` as the account and `email` (an **unconfirmed** claim) for display. The ID token is then discarded, never stored. On a re-authorisation `sub` must equal the stored account, else no token is stored and Fusor names `--switch`. Then check the granted scopes for `chatgpt.tokens.use.direct`: without it the sign-in is kept with `plan_usage: false`.

**Accounts.** One account is signed in at a time. The record keeps each account's client ID, keyed by `sub`, across sign-outs. `fusor login` re-authorises the last account. `fusor login --switch` makes a new registration and keeps the current sign-in until the new one is stored; only then does it revoke the old tokens, as sign-out does. A switch that fails at any point changes nothing. If the account that returns already has a client ID, the new one replaces it. `invalid_client` drops the client ID that was sent, so the next `fusor login` registers again.

**Issuer and endpoints.** The issuer is the constant `https://auth.openai.com`. A release build has nothing that changes it and no exception for loopback. Endpoints come from its `/.well-known/openid-configuration`, and each must be `https` on the issuer's host, else the sign-in stops. Neither the sign-in client nor the plan provider's follows a redirect, which could re-send a token to another host; a redirect is a transient error. The record stores the issuer that minted its tokens; refresh and revocation go only to that issuer's endpoints, and a record whose issuer is not the build's constant is unreadable (section 8). Tests pass another issuer and API origin to the library's constructors; whole-program tests use variables read only under the existing `cfg(all(feature = "test-rig", debug_assertions))` gate.

**Refresh.** Before a request, when the access token has under five minutes left and `earliest_refresh_at` has passed. The refresh sends no `scope`, has a 30-second timeout, and its granted scope is checked again: plan usage withdrawn sets `plan_usage: false` and pauses with `sign_in_ended`. The refresh token rotates, so refreshes are serialised (section 3). A 401 on a model request causes one refresh and one retry; a second 401, or a 403 with no `subscription_sharing_*` code, pauses with `sign_in_ended` and leaves the record alone. No error under plan access maps to `Auth`, whose hints name the key. Only the refusal codes the errors page lists, and `invalid_client`, which it lists apart, end the sign-in; any other refresh error is transient and clears nothing.

**A record changed under a running process.** The source re-reads the record before each request. Unless it is `signed_in` for the account loaded at launch, the session pauses with `sign_in_ended`: a `fusor logout` elsewhere stops plan requests, and a `--switch` never moves them to another account's plan.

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
- Mode 0600. A file readable by group or others is refused, as `credentials.json` is (section 8).
- **Writing.** Whole, under the lock: to the one fixed name `chatgpt-auth.json.tmp` (created 0600, synced), then renamed. `write_whole` takes that name as a parameter, since its per-process name cannot be listed as a secret file. A stray temporary file, left by a crash, is removed at the next load under the lock and never read. A crash between a refresh response and the rename loses the rotated token, so the next refresh ends the sign-in.
- **Two processes.** A lead and its sidekicks share one provider, guarded by an async mutex. Separate processes take the standard library's exclusive file lock on `~/.fusor/chatgpt-auth.lock` around refresh and every write, waiting at most 45 seconds, then failing as a transient error. After taking the lock a process re-reads the file and uses a token another has already refreshed for the same account. A plain read takes no lock, since the rename is atomic. No lock is held across a model request or the browser wait.
- **No OS keychain.** The programme asks for an owner-only file, and a keychain is absent on most servers, where the file-move route must work.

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
- **Success** is `response.completed` only; a `response.failed` mid-stream is classified by its code (sections 7 and 8).

**Base URL.** Under plan access the provider is built with the constant `https://api.openai.com` and never reads `providers.openai.baseUrl`, so no setting can send a plan token to a gateway. If that setting is present, plan access is selected and a role would use OpenAI, launch stops with exit 2 and names the two ways out: remove the setting, or `--openai-auth api-key` to keep the gateway on the key. `fusor login` says this before opening the browser.

### 6. Models and pairing

- **List.** `GET /v1/models` under plan access is documented as `{models: [{slug, display_name, visibility}]}`; that it differs from the key's `data[].id` is **unconfirmed**, so the reader accepts both shapes. For the plan shape Fusor keeps entries with `visibility == "list"`, sends `slug`, shows `display_name`. The list is fetched at sign-in, by `fusor setup`, and at launch when its copy (`~/.fusor/chatgpt-models.json`, no secret) is over a day old.
- **Pairing.** A sign-in, or `auth: "chatgpt"` (section 1), makes OpenAI available exactly as a key does. Claude by key with a sign-in gives today's default pairing: the lead on the key, the sidekick on the plan. A sign-in alone gives no default pairing, as an OpenAI key alone does today.
- **A model the plan does not list.** Launch stops with a usage error that prints the listed slugs; Fusor never substitutes one. `fusor login` warns when the list lacks the default sidekick, since signing in would then turn a working pairing into a launch stop.
- **Prices.** A model on the plan needs no price row: the launch gate, `/model` and `setup` skip the check, and its session holds the plan marker in place of a price.
- **Context window.** It comes from the price row today, and without one compaction is off. A plan model takes it from the price row when its slug is a price-table id, otherwise from `autoCompactWindow`, which then stands as the window; a plan lead with neither stops at launch and names the setting. The stop does not apply when `autoCompactEnabled` is `false`: compaction is then off by choice and the chat shows the window as unknown. Whether the plan's slugs are the table's ids is **unconfirmed**; if not, resuming a plan session under the key needs `--model`.

### 7. Cost, and when plan access stops

Fusor cannot know what a plan turn costs, so it never shows a dollar figure for one and never calls it free.

**The notice** (first session, and `fusor login`): `Turns on your ChatGPT plan use your plan's allowance. If you allowed it in ChatGPT, they can also spend your credits. Fusor cannot show what they cost; dollar budgets do not count them.`

**Marking and sums.** Under plan access every `ModelTurn` and `ProviderError` a session logs carries `billing: "plan"`; metered records omit the field. A plan `ModelTurn` writes `cost_usd: 0`, and the session charges no meter for a plan turn or a failed plan attempt, even when `response.failed` carries usage. Every dollar sum (session, per model, per task, compaction, takeover) leaves marked records out and never adds them as unknown, so a plan model with no price row cannot turn a total into `null`. On resume, `billed_attempts` skips a marked attempt instead of returning it unpriced, which the takeover meter reads as its whole limit spent. Marked records feed a plan tally per model: turns (requests that succeeded), failed attempts, reported tokens.

| Output | Metered | Plan |
|---|---|---|
| `-p` JSON | `total_cost_usd`, `usage`, `fusor.cost_by_model`: metered records only, as today | `fusor.plan_usage`: per model, turns, failed attempts, tokens. `num_turns` counts both |
| `fusor stats` | Rows and totals as today | A row per model, cost column `plan`; JSON `"billing": "plan"`, no `cost_usd` key. A model used both ways has two rows |
| `/cost`, `/status`, cost line | `$0.42 metered` | `· 37 turns on your ChatGPT plan (no dollar figure)` |

**No limit of Fusor's own.** A plan sidekick is bound by its step's wall clock (`step_budget_max_s`), the plan's allowance, and the limit the person sets for Fusor at `https://chatgpt.com/settings/usage`. The turn limits of earlier revisions are dropped, with `--max-plan-turns`, `maxPlanTurns`, the subtype `error_max_plan_turns`, their resume counters and the measurement task: they existed to stop a metered lead taking work over, which the decision below allows, and as a cap on plan usage they would duplicate the provider's under a number Fusor could only guess. Launch prints one line when a role is on the plan: `ChatGPT plan turns are outside dollar budgets. Set a limit for Fusor at https://chatgpt.com/settings/usage.`

**When a plan sidekick cannot continue** (owner's decision). The run does not stop and the lead is under no new rule. The task pauses exactly as any provider pause pauses it today (`Event::ProviderPause` in `supervisor.rs`): it keeps its state, the runtime no longer advances it, and the lead is told. The lead carries on and may do the work itself on its own access, bounded by `--max-budget-usd` exactly as today, which is no bound when none is set. What is added is a prompt to the person. Two causes lead to it, each a new error class that pauses and is never retried:

- **`sign_in_ended`:** the refresh was refused, the record is no longer `signed_in` for the launch account, plan usage was withdrawn, or a second 401 (section 2).
- **`plan_limit`:** `subscription_sharing_usage_limit_exceeded`, as a 429 or mid-stream. It is never read as a rate limit and no reset time is guessed. Fusor cannot tell the plan's allowance from the per-app limit, so the text names both.

On the first such pause the supervisor closes plan delegation: `delegate start` on a plan sidekick returns an error naming the cause, so the lead does not start tasks that would pause at their first request. A paused task stays paused; the lead may cancel it and do the work, and `--resume` restarts it. The person's answer governs only whether and how new delegation resumes.

**In a chat** the prompt appears once per cause. The lead is not blocked while it is pending: its turns and tool calls are neither held nor cancelled. `Not now` dismisses it; `/login` or `/sidekick` brings it back.

(a) `sign_in_ended`: `ChatGPT sign-in ended. The lead is carrying on without the sidekick. Sign in again? [sign in / not now]`. `sign in` runs the flow of section 2 in place: the URL is printed in the transcript, the browser opened, and the listener waits while the lead works. It re-authorises the launch account (with `prompt=consent` when plan usage was withdrawn); another account is rejected. On success plan delegation reopens. `/login` also finds a sign-in completed in another terminal.

(b) `plan_limit`: `ChatGPT plan limit reached: your plan's allowance, or the limit you set for Fusor. The lead is carrying on without the sidekick.` with three choices and `not now`:

1. **Buy more usage.** Fusor shows `https://chatgpt.com/settings/usage`; it can buy nothing. `I have, try again` reopens plan delegation; if the limit still holds, the next task pauses and the prompt returns.
2. **Use my OpenAI API key for the rest of this session.** Offered only when a key exists and the sidekick's model has a price row. New OpenAI requests go to the key, a lead on OpenAI included; delegation reopens; the status line says `API key`; the cost is metered, shown, and counted by every dollar budget. The choice is journalled, lasts for the process and is **not saved**: the next launch and a `--resume` follow section 1 again. A lasting change of who pays belongs to the setting, which the prompt names.
3. **Use a different sidekick.** Fusor lists the sidekicks the present keys allow, writes the chosen one to `sidekick.model` in `~/.fusor/settings.json`, and says it applies **from the next launch** (`fusor --resume`); meanwhile the lead carries on alone. The sidekick is fixed per run: `SidekickConfig` and its launch checks (key, price row, pairing, context window) are settled before the supervisor is built, and the journal and resume assume one sidekick model.

(c) No third prompt exists, since Fusor keeps no limit of its own.

**A lead on the plan** cannot carry on through either cause: its turn pauses, as a lead pauses today. A chat shows the same prompt and waits for the answer; an unattended run exits 4.

**Unattended.** Nobody can answer, so nothing is asked. The lead carries on; its spend stays bounded by `--max-budget-usd` exactly as today. The run says once on stderr what happened and what the person can do: `ChatGPT plan limit reached; task t3 is paused and the lead is carrying on without the sidekick. To use the sidekick again: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key, or set sidekick.model; then fusor --resume <session>.` The key is named only when one exists; for `sign_in_ended` the remedy is `fusor login`. The JSON result gains `fusor.plan_access`: `{"stopped": "plan_limit", "tasks": ["t3"], "choice": null}`, beside each paused task's `error_class` and `fix` in `paused`. The exit code follows today's rules: a paused task left for the person exits 7.

**A paused task the lead then cancels** is terminal, so `record_task` drops it from the report and the exit is the lead's own, 0 if it finished the work. That stands. `fusor.plan_access` is kept by the run, not derived from the tasks left: it lists every task that paused with the cause, and the stderr line is printed whatever became of them, so plan access stopping is visible even on exit 0.

**Log compatibility.** The store's schema goes from 2 to 3: the two new error classes and a nullable `max_tokens` would make a 0.1.0 build fail a log as corrupt; with the bump it reports a newer schema. `fusor login` opens the store, so the migration runs before a sign-in exists; from then a 0.1.0 binary sharing `~/.fusor` refuses the store instead of ignoring the sign-in and billing the key. `store.json` holds one version for the whole store, so everyone who runs the release loses downgrade. The bump ships in step 5 with a no-op migration `v2_to_v3` in `MIGRATIONS`; schema 3 reads schema 2 unchanged. The changelog lists the bump, the classes and the JSON fields.

### 8. Failures

| Event | What the person sees | State after |
|---|---|---|
| Sign-in or `--switch` cancelled, denied, or timed out | The reason; after a first sign-in with a key present, `Your OpenAI API key stays in use.`; exit 1 | Unchanged: a current sign-in stays; a first one leaves `none` or no record |
| Code exchange `invalid_grant` | "Sign in again" | As above; `pending_client` kept and sent next time |
| ID token fails a check, or another account returns | Which check, or `--switch`; exit 1 | As above |
| Plan scope not granted at sign-in | "Your plan does not grant usage to this app"; `--reconsent` or `--openai-auth api-key` | `plan_usage: false`; launch stops |
| Refresh refused, or plan scope withdrawn at a refresh | `sign_in_ended`; prompt (a), section 7 | `state: ended`, tokens cleared, if the file still holds the refused token (or `plan_usage: false`); later launches stop |
| The record is not `signed_in` for the launch account, or a second 401 | The same | Unchanged |
| Plan limit | `plan_limit`; prompt (b), section 7 | Unchanged |
| Refresh fails any other way, the lock wait runs out, or `subscription_sharing_usage_unavailable` (503) | Retried as a transient error, then a pause with today's class; no prompt | Unchanged |
| `invalid_client` | "Run `fusor login`" | The client ID sent is dropped. On a refresh, `state: ended`; at sign-in, `state` unchanged |
| An unknown `subscription_sharing_*` code, or the programme withdrawn | The code, and "use an API key: `--openai-auth api-key`" | Unchanged |

**A record that cannot be read** stops launch (section 1), `fusor login` and `fusor logout` alike, each cause with its own remedy; nothing repairs or overwrites it unasked:

| Cause | Text ends with |
|---|---|
| Readable by group or others | ``run `chmod 600 ~/.fusor/chatgpt-auth.json` ``, as `credentials.json` says today |
| Written by a newer version | `upgrade Fusor, or run fusor logout --forget and sign in again` |
| Damaged, or minted by another issuer | `run fusor logout --forget, then fusor login` |

`fusor logout --forget` deletes the file without reading it, and says that tokens it could not read were not revoked and can be disconnected in ChatGPT's settings.

### 9. Privacy, disclosure and testing

**What goes where.** To `auth.openai.com`: the host identifier, the app name, and what the person types in the browser. To `api.openai.com`: what an API key sends. The account's `sub` and email are stored locally and sent nowhere. Before opening the browser `fusor login` says that the account's plan pays and credits may be spent, that code goes to OpenAI as before, where the tokens are stored, and how to sign out.

**Documents.** The README gains the sign-in, the precedence rule, the promise of section 1 and the prompts; `SECURITY.md` the token file, the move-over-SSH route and that a disconnect made in ChatGPT's settings is seen only at the next refresh; `docs/headless.md` the exit codes, the stderr line and the JSON fields.

**Tests** use no live sign-in: a mock server on `127.0.0.1` plays the issuer (with a test RSA key) and the Responses API, reached as section 2 describes.

**The manual check**, done by the owner with their own account once per release that touches this code: sign in, one lead turn, one delegated task, a forced refresh, sign-out. It settles every point marked unconfirmed, and also:

- whether `response.completed` carries `usage`; threshold compaction depends on it, and without it plan sessions need a token estimate before step 5 releases;
- whether a session resumes under the other access with its encrypted reasoning items replayed, which choice 2 and `--openai-auth api-key` on a resume rely on; if not, such a resume drops those items;
- what a second registration for the same account returns;
- whether the model calls `apply_patch` as a function tool in the form Fusor parses;
- whether the plan's slugs are the price table's ids; if not, choice 2 is not offered.

## Before release

Confirm with OpenAI, since no page states them: the terms a developer accepts; whether an open-source tool must be accepted as a partner; that a terminal's text line satisfies the button and "Using ChatGPT plan" guidelines; which plans are eligible.

## Build order

Each step is one pull request that builds and passes alone. Nothing a person can reach changes until step 5, the schema bump included; cost comes before the commands, so main never prices a plan turn from the price table.

1. **Record, lock and hygiene.** Files: `fusor-code/src/chatgpt/store.rs`, `credentials.rs`, `fusor-secrets/src/{lib,stream}.rs`, `fusor-git/src/secret.rs`, `fusor-policy/src/paths.rs` (owner-approved). No new dependency.
   Tests:
   - `a_token_file_readable_by_others_is_refused_and_names_chmod`
   - `a_damaged_newer_or_foreign_record_names_its_own_remedy`
   - `forget_deletes_a_record_it_cannot_read`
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
   - `a_ninth_connection_waits_and_is_served`
   - `the_authorisation_url_carries_no_token_and_never_reaches_a_log`
   - `a_new_client_id_is_kept_when_the_exchange_fails`
   - `a_failed_switch_keeps_the_current_sign_in`
   - `a_failed_first_sign_in_leaves_the_key_usable`
   - `a_refused_refresh_does_not_overwrite_a_sign_out`
   - `no_redirect_is_followed_from_the_token_or_revocation_endpoint`
   - `a_reauthorisation_with_another_client_id_or_account_is_rejected`
   - `an_id_token_with_a_bad_signature_nonce_or_audience_is_refused`
   - `a_sign_in_without_the_plan_scope_is_kept_but_disabled`
   - `each_refusal_code_on_refresh_marks_the_sign_in_ended`
   - `an_unknown_refresh_error_clears_nothing`
   - `two_processes_refreshing_make_one_refresh_request`
   - `refresh_and_revocation_go_only_to_the_stored_issuer`
   - `a_release_build_has_no_issuer_override`
3. **Provider mode** and the two error classes. Files: `fusor-provider/src/openai/{mod,request}.rs`, `errors.rs`, `provider.rs`, `fusor-protocol/src/event.rs`, and the two exhaustive matches the classes break: `fusor-code/src/output.rs` (`pause_hint`: `sign_in_ended` gives "run fusor login"; `plan_limit` gives "buy usage at https://chatgpt.com/settings/usage, pass --openai-auth api-key, or set sidekick.model") and `fusor-tui/src/panel.rs` (`pause_text`: "ChatGPT sign-in ended", "ChatGPT plan limit reached"). No new `TurnOutcome`: both are `Paused { class }`.
   Tests:
   - `plan_request_bytes_match_the_golden_file`
   - `api_key_request_bytes_are_unchanged`
   - `a_401_refreshes_once_then_pauses_as_sign_in_ended`
   - `a_record_changed_by_another_process_pauses_the_session`
   - `the_plan_client_follows_no_redirect`
   - `a_plan_limit_is_not_retried`, `a_plan_limit_mid_stream_is_a_plan_limit`
   - `each_new_class_has_a_hint_and_a_panel_text`
   - `the_model_list_reads_both_shapes`
4. **Cost, and the prompts.** Files: `fusor-agent/src/{session,meter,rebuild}.rs`, `fusor-supervisor/src/{supervisor,end_run,tools,resume}.rs`, `output.rs`, `stats.rs`, `fusor-tui/src/{commands,panel,chat_inbox}.rs`, `docs/headless.md`. New signals: a live event `PlanAccessStopped { cause, tasks }` from the supervisor to the chat; `RunReport.plan_access`; a journal entry for the stop and for each answer; `Supervisor::reopen_plan_delegation` and `Supervisor::use_openai_key`, the second replacing the OpenAI entry of `Providers`, which becomes swappable; `/login` and `/sidekick`.
   Tests:
   - `a_metered_record_is_unchanged`
   - `a_plan_turn_adds_nothing_to_any_dollar_sum`
   - `a_failed_plan_attempt_with_usage_is_not_priced`
   - `a_plan_model_without_a_price_row_leaves_the_total_a_number`
   - `no_output_shows_a_dollar_figure_for_a_plan_model`
   - `a_resumed_session_prices_no_plan_attempt`
   - `a_plan_pause_pauses_the_task_and_the_lead_carries_on`
   - `delegation_to_a_plan_sidekick_is_refused_after_a_plan_pause_and_the_lead_may_do_the_work`
   - `the_lead_keeps_working_while_a_prompt_is_pending`
   - `a_sign_in_ended_prompt_signs_in_from_the_chat_and_reopens_delegation`
   - `a_declined_sign_in_leaves_the_lead_working_alone`
   - `after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again`
   - `the_key_is_used_only_after_the_person_chooses_it_and_its_cost_is_metered`
   - `the_key_choice_is_offered_only_with_a_key_and_is_not_saved`
   - `a_different_sidekick_is_saved_and_applies_at_the_next_launch`
   - `an_unattended_run_asks_nothing_says_it_once_and_exits_7_with_a_paused_task`
   - `a_cancelled_paused_task_still_shows_in_plan_access_and_the_exit_is_the_leads`
   - `a_lead_on_the_plan_exits_4_at_a_plan_limit`
5. **Commands, selection, pairing, what shows, and the schema bump.** Files: `main.rs`, `setup.rs`, `launch.rs`, `headless.rs`, `pairing.rs`, `fusor-config/src/settings.rs`, `fusor-store/src/schema.rs`, `fusor-tui/src/{status,commands}.rs`, README, `SECURITY.md`.
   Tests:
   - `a_sign_in_wins_over_a_key_and_the_setting_reverses_it`
   - `a_repository_cannot_choose_the_access`
   - `an_ended_sign_in_stops_launch_and_never_uses_the_key`
   - `a_sign_in_without_plan_usage_stops_launch_and_never_uses_the_key`
   - `only_a_sign_out_no_record_or_a_never_signed_in_record_lets_the_key_be_chosen`
   - `the_launch_stop_offers_the_key_only_when_one_is_present`
   - `auth_chatgpt_without_a_sign_in_stops_launch_and_picks_no_other_sidekick`
   - `a_failed_first_sign_in_says_the_key_stays_in_use`
   - `plan_access_with_any_base_url_set_refuses_to_launch`
   - `a_plan_lead_with_no_known_context_window_stops_launch_unless_compaction_is_off`
   - `fusor_login_opens_the_store_and_migrates_it`
   - `a_schema_2_store_opens_and_migrates_to_3`, `a_schema_2_log_reads_unchanged`
   - `a_model_the_plan_does_not_list_stops_launch_with_the_list`
   - `claude_by_key_pairs_with_a_plan_sidekick`
   - `the_destinations_line_names_the_access`
   - `no_tool_environment_carries_a_token`
   - `an_unattended_run_does_not_mark_the_notice_shown`

## Open questions for the owner

Settled by the owner and no longer asked: what happens when plan access stops (section 7).

1. **Both a key and a sign-in, no setting: which wins?** Recommended: the sign-in; an ended one stops launch instead of yielding to the key (section 1).
2. **Should a sign-in alone give a default pairing?** Recommended: no, as with an OpenAI key alone today (section 6).
3. **The plan does not list today's default sidekick.** Recommended: stop with the list and warn at sign-in; no preference order until the manual check shows real slugs (section 6).
4. **No turn limit of Fusor's own on plan usage.** Recommended: none; the provider's per-app limit is the cap and launch points to it (section 7).
5. **The key chosen at a prompt lasts for the session only, and a changed sidekick applies at the next launch.** Recommended: both as written; saving the key choice would change who pays at every later launch from one keypress (section 7).
6. **The `fusor-policy` change.** Recommended: approve adding `chatgpt-auth.json` and `chatgpt-auth.json.tmp` to the secret files (section 4).
7. **A configured base URL and a sign-in.** Recommended: stop at launch until the person removes the setting or chooses the key (section 5).
8. **The schema bump.** Recommended: to 3, in step 5; every user of that release loses downgrade (section 7).
9. **Release before OpenAI confirms the points under "Before release"?** Recommended: ship steps 1 to 4, which nobody can reach, and hold step 5.
