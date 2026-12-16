# ChatGPT sign-in for the OpenAI provider

**Status:** proposed, 2026-12-15; revised four times that day; amended 2026-12-16 for sign-in from the chat (section 10) and the device-code sign-in (section 11). **Owner direction:** a person can sign in with their ChatGPT plan instead of an OpenAI API key, through OpenAI's programme for open-source, locally run apps.

## The problem

Fusor reaches OpenAI only with an API key, billed per token. OpenAI now lets an open-source app on the person's machine use their ChatGPT plan allowance after a browser sign-in. Fusor has no browser flow, no renewable token, and no turn it cannot price.

## What OpenAI requires

Read on 2026-12-15 from `https://developers.openai.com/siwc/token-sharing-open-source` and its sub-pages, `/siwc/quickstart`, `/siwc/ui-ux-guidelines`, and the help article `help.openai.com/en/articles/20001542`. The limits page is titled a preview, so each step's builder re-reads the page it implements. Points marked **unconfirmed** are inferred or contradicted between pages; the manual check (section 9) settles them. Fusor names no eligible plan; the granted scope decides (section 2). Fusor is open-source and the programme's terms apply, so no step waits for a confirmation from OpenAI.

Read again on 2026-12-16, with the issuer's discovery document, for a device-code sign-in: the programme documents none (section 11).

## Scope

Added: a second way to authenticate the OpenAI provider, beside the API key.

Not added:

- **Subscription sign-in for Claude or Gemini:** their terms forbid it to a third-party tool.
- **Reuse of another tool's stored login:** Fusor registers its own client and reads no other program's token file.
- **The vendor's app-server route** (a second installed program) and **ChatGPT's `backend-api` endpoints** (forbidden by the programme).
- More than one account signed in at once, per-project accounts, and an OS keychain (the programme asks for an owner-only file).
- An allowance meter (the programme's pages document no usage figure), a reset-time estimate, a dollar estimate for plan turns except the blended rate, a turn limit of Fusor's own on plan usage (section 7).
- WebSocket transport and `previous_response_id`.

Wanted and parked:

- **A device-code sign-in.** The owner wants it; OpenAI does not offer one to this programme. Section 11 says what is missing and when it is built.

## Design

### 1. What a person does and sees

**Commands,** siblings of `setup`:

- `fusor login` prints `Continue with ChatGPT` and the authorisation URL, opens the browser, asks the person to confirm the account when it is new to this machine (section 2), and ends with `Signed in as <email>`. `--status` prints, with no network call, the record's state, the account, whether plan usage is granted, roughly when the refresh token expires, and which access would be used and why. `--no-browser` only prints the URL; `--reconsent` adds `prompt=consent`; `--switch` changes account (section 2).
- `fusor logout` revokes and removes the tokens (section 2); `--forget` also deletes the record, registered clients included (section 8).
- In a chat, `/login` and `/logout` do the same without leaving it (section 10). `/login status` and `/login switch` are the chat's forms of `--status` and `--switch`.
- `fusor login --device` and `/login device` only say that the device-code sign-in is not available yet (section 11).

`fusor setup` offers `Continue with ChatGPT` first at its OpenAI step; `--non-interactive` never signs in.

**Which access is used.** One value, `providers.openai.auth` (`"chatgpt"` or `"apiKey"`), or `--openai-auth` for one run, honoured only from `~/.fusor/settings.json` and the command line: a repository must not choose who pays.

**The promise.** Fusor never moves OpenAI requests between the plan and an OpenAI API key except when the person chooses it at a prompt, by a flag, by a setting, or by signing in or out.

**A sign-in exists** when `chatgpt-auth.json` is present and its `state` is neither `none` nor `signed_out` (section 3): so also when it is `ended`, lacks plan usage, or cannot be read. The rule, in order:

1. the setting or flag, when given;
2. otherwise plan access, when a sign-in exists; `fusor login` says so when it finds a key and names the setting that reverses it;
3. otherwise the key: after a completed `fusor logout`, with no record, or with a `none` record.

Plan access that cannot be used stops launch with exit 2 when a role would use OpenAI: `ChatGPT sign-in ended [or: does not include plan usage]. Run fusor login.` An unreadable record names its own remedy (section 8). With `auth: "chatgpt"` and no sign-in the text is `No ChatGPT sign-in. Run fusor login.` Only when a key is present does either add `, or pass --openai-auth api-key to use your API key`.

For the default fusion, OpenAI counts as available when a sign-in exists or `auth` is `"chatgpt"`, usable or not: an Anthropic key with `auth: "chatgpt"` and no sign-in stops at launch instead of falling silently to another metered sidekick.

The access and the account are fixed at each launch (a `/clear` or `/resume` in a chat is a launch). Within a session only the person's answer to a prompt changes the access (section 7); the account never changes. A `/login` or `/logout` typed in a chat keeps both rules: it changes the record, and the session takes the new access or account only at its next launch, which the chat offers (section 10).

**Where it shows.**

- The destinations line (`-p`, `setup`, `/status`): `openai (sidekick gpt-6-luna, ChatGPT plan)` or `(…, API key)`.
- The chat's status line: `Using ChatGPT plan` after the name of a model on the plan.
- `/status` adds `Manage usage: https://chatgpt.com/settings/usage`. The blended-rate line belongs to the live-pairing design, which defines the figure and builds and tests it; when that design ships the line sits beside the plan line. No step here builds it.
- The first chat after a sign-in prints `You're using your ChatGPT plan` and the notice of section 7, and waits for Enter (`Got it`), which alone sets `notice_shown`; an unattended run prints the notice each time.

**No browser.** Fusor always prints the URL, from the command and from the chat. It runs the system opener with no terminal attached (its input and output are closed), so a text browser cannot take over the screen. It does not run the opener in an SSH session (`SSH_CONNECTION` or `SSH_TTY` is set) or, on Linux, with neither `DISPLAY` nor `WAYLAND_DISPLAY` set; it then says `No browser on this machine.` and names the two routes below. There is no device-code sign-in yet (section 11), so a machine with no browser has two routes:

- Sign in on a machine with a browser and **move** `chatgpt-auth.json` across over SSH (a copy left behind would end the remote sign-in at its next refresh or `fusor logout`). This is the route the programme documents. `host-id` is not moved: each machine keeps its own.
- Or forward the callback port: `ssh -L 1455:127.0.0.1:1455 <remote>`, then `fusor login --no-browser --port 1455` or `/login` on the remote machine, and open the printed URL in the local browser.

### 2. The flow

**Host identifier.** `~/.fusor/host-id`, created once: `urn:uuid:` and a random version-4 UUID.

**Listener.** `tokio::net::TcpListener` on `127.0.0.1` only, never `localhost` or `0.0.0.0`: port 1455, then a system-assigned port; `--port` overrides. Whether a first registration may use another port is **unconfirmed**; until the manual check, a first sign-in that cannot bind 1455 stops and names the port. Only `GET /auth/callback` with `Host: 127.0.0.1:<port>` is accepted; anything else gets 404, and a wrong or missing `state` gets 400 while the wait continues. Eight connections are served at a time and a ninth waits; each has a five-second read timeout and an 8 KiB cap. It closes after the one callback with the right `state`, or after five minutes.

**Authorise.** As the sign-in page lists: `client_id=dynamic_agent_client` and `agent_name_hint=Fusor` for a new registration, `pending_client` when one is set, the account's client ID afterwards; the host identifier; the six scopes; `resource=https://api.openai.com/v1`; a fresh 32-byte `state`, `nonce` and PKCE verifier. Neither optional hint (`id_token_hint`, `login_hint`) is sent, so the URL carries no token. It does carry `state` and the PKCE challenge, and while the opener runs, another user of the same machine can read it in the opener's arguments. With it they could finish the sign-in in their own browser and steer Fusor to their account. Fusor keeps the opener; the defence is the account check: a re-authorisation refuses another account, and a first sign-in or a change of account is stored only after the person confirms the email (below). `--no-browser` puts the URL in no process's arguments.

**Callback checks,** after `state` (constant-time): an `error` parameter ends the attempt, named; a new registration must return a `client_id`, written at once as `pending_client` so a failed exchange does not lose it; a re-authorisation returning a different client ID is rejected. Writing `pending_client` changes neither `state` nor the tokens and, with no record, creates one as `none`; a successful sign-in moves it to that account's client ID. The page shown is static text.

**Token exchange and checks.** A form POST without a client secret. Verify the ID token's RS256 signature against the published key set, then `iss`, `aud`, `exp` and `nonce`; take `sub` as the account and `email` (an **unconfirmed** claim) for display; discard the ID token. A re-authorisation whose `sub` is not the stored account stores no token and names `--switch`. A grant without the scope `chatgpt.tokens.use.direct` is kept with `plan_usage: false`, and Fusor says "Your plan does not grant usage to this app" with `--reconsent` or `--openai-auth api-key`.

**Confirming the account.** A sign-in can be steered to someone else's account (above), and on an empty record nothing else would show it. So after the ID token passes its checks and before any token is written, Fusor shows the email and asks, whenever the record names no account or the account returned is not the record's (a first sign-in, the first after `--forget`, a `--switch` to another account). A re-authorisation of the record's account asks nothing. `fusor login` and `fusor setup` print:

```
Signed in to ChatGPT as <email>.
Is this your account? Type yes to keep this sign-in:
```

Only `yes` or `y` keeps it. Anything else, the end of input or Ctrl+C revokes the new tokens, writes nothing but the `pending_client` already kept, and prints `Not signed in. Nothing was stored.` with whether the revocation succeeded, and exit 1. The chat asks the same in a row (section 10). When the question may be needed and standard input is not a terminal, `fusor login` stops before opening the browser: `fusor login needs a terminal to confirm the account.` If the ID token has no `email` (an **unconfirmed** claim), the question shows the account identifier instead and says `OpenAI sent no email address for this account`. No lock is held while the question waits; the write re-reads the record under the lock, as it does today.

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
- **File tools (`fusor-policy/src/paths.rs`).** `FUSOR_SECRET_FILES` must gain `chatgpt-auth.json` and `chatgpt-auth.json.tmp`; the owner approved this edit to the otherwise frozen crate on 2026-12-15. `host-id` and the lock file hold no secret.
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

### 6. Models and fusions

- **List.** `GET /v1/models` under plan access is documented as `{models: [{slug, display_name, visibility}]}`; that it differs from the key's `data[].id` is **unconfirmed**, so the reader accepts both. For the plan shape Fusor keeps `visibility == "list"`, sends `slug`, shows `display_name`. It is fetched at sign-in, by `fusor setup`, and at launch when its copy (`~/.fusor/chatgpt-models.json`, no secret) is over a day old.
- **Fusion** (section 1). Claude by key with a sign-in gives today's default fusion, the lead on the key and the sidekick on the plan; a sign-in alone gives none, as an OpenAI key alone gives none today.
- **A model the plan does not list** stops launch with a usage error that prints the listed slugs; Fusor never substitutes one. `fusor login` warns when the list lacks the default sidekick.
- **Prices.** A plan model's rates are looked up by the price-table id its slug maps to; step 5 gives every plan model Fusor lists a price row. One without (`no price · plan`) can still be chosen, with no rates or blended rate: the launch gate, `/model` and `setup` skip the check. Marking and pricing are per request (section 7).
- **Context window.** A plan model takes it from the price row when its slug is a price-table id, otherwise from `autoCompactWindow`; a plan lead with neither stops at launch and names the setting, unless `autoCompactEnabled` is `false`, when the chat shows the window as unknown. Whether the plan's slugs are the table's ids is **unconfirmed**; if not, resuming a plan session under the key needs `--model` and choice 2 is not offered.

### 7. Cost, and when plan access stops

Fusor cannot know what a plan turn costs, so it never shows a dollar cost or sum for one and never calls it free. List token rates and the blended rate as used are shown; only there does a plan-covered request count, at list rates.

**The notice** (first session, and `fusor login`): `Turns on your ChatGPT plan use your plan's allowance. If you allowed it in ChatGPT, they can also spend your credits. Fusor cannot show what they cost; dollar budgets do not count them.`

**Marking and sums, per request.** The access, the billing mark and the price are taken per request from the provider that served it, never from a marker fixed in the session. A `ModelTurn` or `ProviderError` served under the plan carries `billing: "plan"`, writes `cost_usd: 0` and charges no meter, even when `response.failed` carries usage; one served by the key omits the field and is priced and metered as today. A session moved to the key (choice 2) thus logs plan records, then metered ones. Every dollar sum (session, per model, per task, compaction, takeover) leaves marked records out, so a plan model with no price row cannot make a total `null`. On resume `billed_attempts` skips marked attempts. A marked record keeps its tokens by kind; marked records feed a plan tally per model: turns (successful requests), failed attempts, tokens.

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

**In a chat** the prompt appears once per cause and never holds or cancels the lead's turns and tool calls. It is a row above the input like a held landing: it takes no key until the person presses Tab; Enter and Esc mean `not now`; there is no timeout; a closed terminal or a quit selects nothing; the key choice has its own letter and a second confirmation that names metered billing. `/login` or `/sidekick` brings a dismissed prompt back. With none pending, `/sidekick` says so and names `/model`, and `/login` does what section 10 lists for the state it finds.

(a) `sign_in_ended`: `ChatGPT sign-in ended. The lead is carrying on without the sidekick. Sign in again? [sign in / not now]`. `sign in` is `/login` under another name: one flow, the one of section 10, with its screens, its wait and its cancel, here for the launch account only (with `prompt=consent` when plan usage was withdrawn). A failed or cancelled attempt brings the prompt back. Success, or a sign-in completed in another terminal and found by `/login`, reopens plan delegation. When the cause is that the record now holds another account (a `--switch` or `/login switch` since launch), signing in again cannot help, so the row is the other-account row of section 10 instead.

(b) `plan_limit`: `ChatGPT plan limit reached: your plan's allowance, or the limit you set for Fusor. The lead is carrying on without the sidekick.` with three choices and `not now`:

1. **Buy more usage.** Fusor shows `https://chatgpt.com/settings/usage`. `I have, try again` reopens plan delegation; if the limit still holds, the next task pauses and the prompt returns.
2. **Use my OpenAI API key for the rest of this session.** Offered only when a key exists and every OpenAI model in use, lead and sidekick, has a price row. The swap applies to sessions started after the answer, so delegation reopens on the key, and to a paused lead that is itself on the plan, through an explicit access switch beside the existing model switch, from its next request. A sidekick already running keeps the access it started with. The status line says `API key`; what the key serves is metered, shown, and counted by every dollar budget. The choice is journalled, lasts until this session ends and is **not saved**: the next launch, a `--resume`, and a `/clear` or `/resume` in the same process follow section 1 again; the journal entry is a record only and is never replayed. The prompt names the setting for a lasting change.
3. **Use a different sidekick.** Opens the model command's picker on Select sidekick only, as `docs/specs/2026-12-15-live-model-pairing.md` specifies: Enter applies the choice to this session's new delegation and saves nothing, with that design's warning that a new model rereads the whole context with no cache; Esc returns to this prompt. Paused tasks follow that design; `/model save` makes the choice a default afterwards. **Dependency:** until that design is built, choice 3 is not offered; the prompt instead names `--sidekick-model` and the `sidekick.model` setting for the next launch, saying that the setting in `~/.fusor/settings.json` covers every project and that the flag overrides it. Fusor writes neither.

**A lead on the plan** cannot carry on through either cause: its turn pauses. A chat shows the same prompt and waits; an unattended run exits 4, or 7 when a task is also left paused, as today.

**Unattended,** nothing is asked and no access changes. The run says once on stderr: `ChatGPT plan limit reached; task t3 is paused and the lead is carrying on without the sidekick. To use the sidekick again: buy usage at https://chatgpt.com/settings/usage, or pass --openai-auth api-key, or set sidekick.model; then fusor --resume <session>.` The key clause appears only when a key exists; for `sign_in_ended` the remedy is `fusor login`. The JSON result gains `fusor.plan_access`: `{"stopped": "plan_limit", "tasks": ["t3"]}`. It carries no answer: only a chat prompts, and reports the answer in its journal entry and `/status`. A paused task left for the person exits 7, as today.

**A paused task the lead then cancels** is terminal: `record_task` drops it from the report and the exit is the lead's own. So the run itself keeps `fusor.plan_access` for every task that paused with the cause, and prints the stderr line whatever became of them: the stop shows even on exit 0.

**Log compatibility.** The store's schema goes from 2 to 3 for the two error classes, the nullable `max_tokens`, the `billing` field and the journal entries for a stop and each answer, so a 0.1.0 build reports a newer schema instead of a corrupt log. `fusor login` opens the store, so the migration precedes any sign-in and a 0.1.0 binary sharing `~/.fusor` refuses the store instead of billing the key. Everyone who runs the release loses downgrade. The bump ships in step 5 with a no-op `v2_to_v3` in `MIGRATIONS`; schema 3 reads schema 2 unchanged. The changelog lists the bump, the classes and the JSON fields.

### 8. Failures

Where sections 2, 3 and 7 do not already say what the person sees:

- **Sign-in or `--switch` cancelled, denied or timed out; an ID token that fails a check; another account returning:** the reason (or `--switch`) and exit 1; nothing changes, and a first sign-in leaves `none` or no record. With a key present, a failed first sign-in adds `Your OpenAI API key stays in use.`
- **The account not confirmed** (section 2): the new tokens are revoked and nothing is stored; exit 1, or in a chat a note.
- **In a chat,** each of these is a note, the session carries on with the access it had, and no exit code is involved (section 10).
- **Code exchange `invalid_grant`:** "Sign in again"; `pending_client` is kept and sent next time.
- **An unknown `subscription_sharing_*` code, or the programme withdrawn:** the code, and "use an API key: `--openai-auth api-key`".

**A record that cannot be read** stops launch, `fusor login` and `fusor logout` alike, and `/login` and `/logout` in a chat (they print the remedy and do nothing), and nothing repairs or overwrites it unasked. Each cause ends with its own remedy:

- readable by group or others: ``run `chmod 600 ~/.fusor/chatgpt-auth.json` ``;
- written by a newer version: `upgrade Fusor, or run fusor logout --forget and sign in again`;
- damaged, or minted by another issuer: `run fusor logout --forget, then fusor login`.

`--forget` deletes the file unread, and says that tokens it could not read were not revoked and can be disconnected in ChatGPT's settings.

### 9. Privacy, disclosure and testing

**What goes where.** To `auth.openai.com`: the host identifier, the app name, and what the person types in the browser. To `api.openai.com`: what an API key sends. The account's `sub` and email stay local. Before opening the browser, `fusor login` and `/login` say the same thing, in these words, followed by the notice of section 7:

```
Continue with ChatGPT
Your ChatGPT plan will pay for OpenAI requests. Your code goes to OpenAI as it does with an API key.
The sign-in is kept in ~/.fusor/chatgpt-auth.json. fusor logout (or /logout) removes it.
```

**Documents.** README: the sign-in from the command and from the chat, the account question, the precedence rule, the promise, the prompts, the two routes for a machine with no browser, and that there is no device-code sign-in yet. `SECURITY.md`: the token file, the move-over-SSH route, and that a disconnect made in ChatGPT's settings shows only at the next refresh. `docs/headless.md`: the exit codes, the stderr line, the JSON fields.

**Tests** use no live sign-in: a mock server on `127.0.0.1` plays the issuer and the Responses API, passed to the library's constructors; whole-program tests read its address only under the existing `cfg(all(feature = "test-rig", debug_assertions))` gate.

**The manual check**, by the owner with their own account once per release that touches this code (sign in, one lead turn, one delegated task, a forced refresh, sign-out), settles every point marked unconfirmed, and:

- whether `response.completed` carries `usage`: without it threshold compaction needs a token estimate for plan sessions before step 5 releases;
- whether a session continues under the other access with its encrypted reasoning items replayed, as choice 2's access switch and a resume with `--openai-auth api-key` assume; if not, both drop those items;
- what a second registration for the same account returns;
- whether the ID token carries `email`: without it the account question shows only an identifier, and the userinfo endpoint is read for the email before step 5 releases;
- `/login` in a chat on a key, the relaunch, and `/logout` in a chat on the plan.

### 10. Signing in and out from the chat

Decided by the owner on 2026-12-16. `/login` and `/logout` are commands of the chat like `/model`: only a line the person types in the editor runs them. They never reach the lead, the lead has no tool that runs them, and nothing in a repository can.

**The rules it keeps.** Nothing here changes a running session's access or account.

- A sign-in changes the record. The session keeps the access and the account fixed at its launch; the next launch follows section 1. The chat offers that launch at once, and the person chooses it.
- The one exception is the one section 7 already has: a session launched on the plan whose sign-in ended resumes plan requests when its own launch account signs in again. That is the same access and the same account.
- The promise holds: OpenAI requests move between the plan and a key here only by signing in or out and then choosing a launch.
- One account at a time, and the account question of section 2, hold as for `fusor login`.

**The forms.**

| Typed | Does |
|---|---|
| `/login` | Signs in, or shows where the sign-in stands (the table below) |
| `/login status` | Prints what `fusor login --status` prints, and a last line: `This session: OpenAI requests use your ChatGPT plan [or: your API key; or: no OpenAI access], fixed at launch.` |
| `/login switch` | Signs in with a change of account, as `--switch` |
| `/login reconsent` | Signs in with `prompt=consent`, as `--reconsent` |
| `/login cancel` | Stops a sign-in that is waiting |
| `/login device` | Says the device-code sign-in is not available (section 11) |
| `/logout` | Signs out |

`--no-browser`, `--port` and `--forget` stay on the command line: the chat always prints the URL, uses the port rule of section 2, and names `fusor logout --forget` where section 8 does. Any other word after `/login` gets a notice that lists these forms.

**What `/login` does,** by what it finds, first match first:

| It finds | It does |
|---|---|
| A record that cannot be read | Prints the remedy of section 8. Nothing else |
| A sign-in already waiting | Prints the URL again. No second sign-in starts |
| A prompt of section 7, or a row of this section, pending or dismissed | Brings it back |
| The session launched on the plan; its sign-in ended or lost plan usage | Signs in, for the launch account only |
| The session launched on the plan; the record is signed in for the launch account | `Signed in as <email>. This session is using your ChatGPT plan. /login switch changes account; /logout signs out.` No browser opens |
| The record is signed in for another account than the session launched with | The other-account row, below |
| The session did not launch on the plan; the record is signed in (a sign-in made since launch, or a setting or flag that keeps the key) | What a completed sign-in shows, below. No browser opens |
| The session did not launch on the plan; no sign-in | Signs in: the last account when the record names one, otherwise a first sign-in |

**Signing in, step by step.**

1. The chat prints the disclosure of section 9 and the notice of section 7. With `providers.openai.baseUrl` set it adds what `fusor login` adds (section 5). Before `/login switch` in a session on the plan it adds: `Changing account stops this session's ChatGPT plan requests until you relaunch.`
2. It prints `Opening your browser. If it does not open, use this page:` and the URL, and runs the opener under the rules of section 1. Where the opener is not run, the line is `No browser on this machine.` with the two routes of section 1, then the URL. The URL is a live-only note: it is never in the session log or the lead's context.
3. A row above the input shows the wait: `Waiting for the ChatGPT sign-in · 4:59 left · /login cancel stops it`. The time counts down from the listener's five minutes. This row takes no key at all. The lead keeps working; the person can type, send, steer and answer approvals as before. Esc keeps its meaning (it interrupts the lead) and does not cancel the sign-in.
4. When the browser returns, the row becomes `Finishing the ChatGPT sign-in…` for the exchange and the checks.
5. When section 2 requires the account question, the row asks: `Signed in to ChatGPT as <email>. Is this your account? [y yes / n no]`. Until `y`, the tokens are held in memory only. `n`, `/login cancel`, or the end of the session revokes them and stores nothing: `Not signed in. Nothing was stored.` with whether the revocation succeeded. Enter and Esc answer nothing and leave the question open.
6. Success, one of three:
   - **The session launched on the plan and its launch account signed in again:** `Signed in as <email>. ChatGPT plan requests resume.` Plan delegation reopens (section 7). No relaunch.
   - **A setting or this run's flag keeps OpenAI on the key:** `Signed in as <email>. Your setting providers.openai.auth [or: the flag --openai-auth] keeps OpenAI on your API key. Nothing changes.`
   - **Otherwise:** `Signed in as <email>. OpenAI requests will use your ChatGPT plan from the next launch. This session stays as it is.` and the relaunch row.
   A grant without plan usage shows section 2's text, with `/login reconsent` in place of `--reconsent`, and no relaunch row.

**The relaunch row.** `Relaunch now to use your ChatGPT plan? The conversation is kept. [r relaunch / not now]`. `r` ends the session the way `/clear` and `/resume` end it, asking first about live work, and goes round the same relaunch loop in `tui_cmd.rs`. Where `/clear` starts a new session and `/resume` opens the picker, this resumes the session that just ended, so the conversation and its paused tasks come back as `fusor --resume` brings them. It is a launch: section 1 chooses the access, the command line's flags apply again, the launch line about plan turns prints, and the first-chat notice waits for Enter when it has not been shown. `not now` changes nothing; `/login` brings the row back, and any later `/clear`, `/resume` or start of `fusor` is a launch too and uses the plan.

The row is offered only when that launch would start. Fusor first runs the launch checks of sections 1, 5 and 6 against the new record and the model list fetched at sign-in. When one would stop the launch (a base URL set, a model in use that the plan does not list, a plan lead with no known context window), the chat prints that stop's text in place of the row and ends with `This session stays as it is.`

**The other-account row.** A session launched on one account never uses another's plan (section 2). When the record holds another account, after `/login switch` here or `fusor login --switch` elsewhere, the session's plan requests pause as section 2 says, and the row is: `Signed in as <new email>, not the account this session started with. Relaunch to use it? The conversation is kept. [r relaunch / not now]`. After a confirmed `/login switch` it appears at once, without waiting for a request to pause. Until the relaunch, a lead on the plan cannot take a turn and plan delegation is closed, as in section 7.

**Failures.** Each is a note; the row goes away and the session carries on with what it had. With a key present, a failed first sign-in adds `Your OpenAI API key stays in use.`

| Cause | The chat says |
|---|---|
| `/login cancel` | `Sign-in cancelled. Nothing changed.` |
| Five minutes with no callback | `Timed out waiting for sign-in. Nothing changed. /login starts again.` |
| The browser returned an error | `ChatGPT sign-in was denied (<error>). Nothing changed.` |
| Port 1455 taken on a first sign-in | `Sign-in port 1455 is already in use. Nothing changed.` |
| Another account returned | `Another account signed in. Nothing changed. /login switch changes account.` |
| The account not confirmed | `Not signed in. Nothing was stored.` |
| A failed exchange, an ID token that fails a check, discovery or the network | The reason section 8 gives, then `Nothing changed.` |
| The session ends, or `/clear` or `/resume` is chosen, during the wait | The sign-in is cancelled first, and the summary says so |

**Keys.** A sign-in can finish while the person is typing, so no key typed for something else may answer it.

- The waiting row takes no key.
- The question, the relaunch row and the other-account row follow section 7's row rule: nothing until Tab puts the row in front, and Tab completes a command name instead while the editor holds one.
- The merged rule of the model picker's warning applies to both steps: a Tab, and then a letter, counts only after a second with no key press (`PAUSE` in `approvals.rs`). On a row that has just appeared while the person types, the keys go to the draft.
- Enter and Esc never choose `yes`, `relaunch` or `sign out`.
- While an approval prompt is open it has the keys, as today. A command cannot be typed then; a sign-in already started carries on, and its row waits until the approval is answered.

**While the lead works.** `/login` and `/logout` run at once, as every command does while a turn is in progress. They do not interrupt the turn, and nothing they print enters the lead's context.

**`/logout`.**

- With no sign-in: `Not signed in to ChatGPT.`
- With a sign-in waiting: `A sign-in is waiting. /login cancel stops it first.`
- In a session that launched on the plan, it asks first, in a row under the same key rules: `Sign out of ChatGPT? This session's plan requests will stop. [s sign out / not now]`. In any other session it signs out at once: typing the command is the choice.
- It does what `fusor logout` does (section 2) and says `Signed out of ChatGPT.` with whether the revocation succeeded, as that command says it.
- In a session on the plan, the rule for a record changed under a running process then applies: plan delegation closes, a running plan sidekick's task pauses at its next request, and a lead on the plan pauses at its next turn. The chat says so once: `This session's ChatGPT plan requests have stopped. /login signs in again.` The re-sign-in prompt of section 7 is not raised for a sign-out made in this chat; `/login` does the same job.
- The session is never moved to a key. With a key present the chat adds `The next launch uses your OpenAI API key, which is metered.` and offers no relaunch: the person starts that launch themselves.
- Other Fusor processes on the plan pause under the same rule, as after `fusor logout`.

### 11. The device-code sign-in: wanted, blocked on OpenAI

The owner wants a sign-in that needs no browser on the machine: Fusor shows a short code and a page, and the person enters the code on any device. It is not designed here, because OpenAI does not offer one to this programme. Fusor does not build against endpoints OpenAI has not documented for it.

**What was found** on 2026-12-16:

- The issuer's discovery document has no `device_authorization_endpoint`, and its `grant_types_supported` is `authorization_code` and `refresh_token` only.
- No page of the programme mentions a device grant. Each describes a browser sign-in with a callback to `127.0.0.1`, required from the first registration.
- For a remote machine the programme documents one route: sign in on a local machine and move the credential file across.
- OpenAI's own command-line tool has a device sign-in. It uses routes that are not in the discovery document, that tool's own fixed client ID and a page branded for it, and each account must turn it on in ChatGPT's settings. Nothing offers it to other apps. Fusor uses neither those routes nor that client ID.

**What is missing** before Fusor can build it: the endpoint and the grant in discovery; how a client registered as `dynamic_agent_client`, the host identifier, `resource` and the plan scopes are carried; the page where the code is entered; the polling interval and the answers while waiting, on polling too fast and on expiry; whether the account setting applies to other apps; and OpenAI's word that the programme may use it.

**Until then.** A machine with no browser uses the two routes of section 1. `fusor login --device` (exit 2) and `/login device` contact nothing and print: `Device-code sign-in is not available: OpenAI does not offer it for this kind of app yet. On a machine with no browser, sign in elsewhere and move ~/.fusor/chatgpt-auth.json across, or forward port 1455 over SSH and run fusor login --no-browser.`

**When it is built.** When both hold: the discovery document lists a device authorisation endpoint on the issuer's host with its grant type, and the programme's pages (or OpenAI, in writing to the owner) permit it for apps registered as Fusor is. This spec is then amended with the exact screens before any code. These points are already fixed:

- the endpoints come from discovery only and pass section 2's checks;
- the token checks, the storage, the refresh and the sign-out are the browser flow's;
- the account question of section 2 is asked on every device sign-in, not only the first, because a code can be passed to a person by someone else;
- the screen warns: `Continue only if you started this sign-in in Fusor.`;
- polling follows the interval the server gives, slows when told to, and stops at the code's expiry or on cancel;
- the "No browser" paragraph then names it first.

## Build order

Each step is one pull request that builds and passes alone. Nothing a person can reach changes until step 5, the schema bump included; cost comes before the commands, so main never prices a plan turn from the price table, except in the blended rate. Only choice 3 of prompt (b) has a prerequisite outside these steps, the live-pairing design; the sign-in does not wait for it and ships naming the setting and the flag. Steps 5 and 6 go out in the same release, so no release has `fusor login` without `/login`. Step 7 is parked (section 11). The bullets under a step are its tests.

1. **Record, lock and hygiene.** Files: `fusor-code/src/chatgpt/store.rs`, `credentials.rs`, `fusor-secrets/src/{lib,stream}.rs`, `fusor-git/src/secret.rs`, `fusor-policy/src/paths.rs` (owner-approved, 2026-12-15). No new dependency.
   - record: `an_unreadable_record_is_refused_and_names_its_own_remedy` (readable by others, damaged, newer, foreign), `forget_deletes_a_record_it_cannot_read`, `a_stray_temporary_file_is_removed_and_never_read`, `a_lock_held_too_long_is_a_transient_error`, `the_host_id_and_client_ids_survive_sign_out`
   - hygiene: `a_learned_token_is_redacted_by_every_clone_and_an_open_stream`, `the_file_tools_cannot_read_the_token_file_or_its_temporary`
2. **The flow,** as a library with no command. Files: `fusor-code/src/chatgpt/{flow,listener,idtoken}.rs`. Dependencies, all in the lock file already: `sha2`, `getrandom`, `base64`, `ring` (RS256). No JWT or browser-opener crate.
   - listener: `a_callback_with_the_wrong_state_gets_400_and_the_wait_continues`, `the_listener_binds_loopback_only_and_refuses_another_host_header`, `a_slow_or_oversized_request_is_dropped_and_a_ninth_connection_waits`
   - sign-in: `the_authorisation_url_carries_no_token_and_never_reaches_a_log`, `a_new_client_id_is_kept_when_the_exchange_fails`, `a_failed_switch_or_first_sign_in_changes_nothing`, `a_reauthorisation_with_another_client_id_or_account_is_rejected`, `an_id_token_with_a_bad_signature_nonce_or_audience_is_refused`, `a_sign_in_without_the_plan_scope_is_kept_but_disabled`
   - refresh and issuer: `a_refused_refresh_ends_the_sign_in_but_never_overwrites_a_sign_out`, `an_unknown_refresh_error_clears_nothing`, `two_processes_refreshing_make_one_refresh_request`, `tokens_go_only_to_the_stored_issuer_and_no_redirect_is_followed`, `a_release_build_has_no_issuer_override`
3. **Provider mode** and the two error classes. Files: `fusor-provider/src/openai/{mod,request}.rs`, `errors.rs`, `provider.rs`, `fusor-protocol/src/event.rs`, and the two exhaustive matches the classes break. `pause_hint` in `fusor-code/src/output.rs` returns a fixed string for every paused-task line and the JSON `fix`, so it names no key: "run fusor login" for `sign_in_ended`, "buy usage at https://chatgpt.com/settings/usage, or set sidekick.model" for `plan_limit`; the caller adds the key clause only when a key exists. `pause_text` in `fusor-tui/src/panel.rs` gives "ChatGPT sign-in ended" and "ChatGPT plan limit reached". No new `TurnOutcome`: both are `Paused { class }`.
   - requests: `plan_request_bytes_match_the_golden_file`, `api_key_request_bytes_are_unchanged`, `the_plan_client_follows_no_redirect`, `the_model_list_reads_both_shapes`
   - classes: `a_401_refreshes_once_then_pauses_as_sign_in_ended`, `a_record_changed_by_another_process_pauses_the_session`, `a_plan_limit_even_mid_stream_is_a_plan_limit_and_is_not_retried`, `each_new_class_has_a_hint_and_a_panel_text_and_the_static_hint_names_no_key`
4. **Cost, and the prompts.** Files: `fusor-agent/src/{session,meter,rebuild}.rs`, `fusor-supervisor/src/{supervisor,end_run,tools,resume}.rs`, `fusor-code/src/{output,stats,tui_cmd}.rs`, `fusor-tui/src/{app,render,lib,commands,panel,chat_inbox}.rs`, `docs/headless.md`. New signals: a provider reports its access, which the session reads per request; a live event `PlanAccessStopped { cause, tasks }` from the supervisor to the chat; `RunReport.plan_access`; a journal entry for the stop and for each answer; `Supervisor::reopen_plan_delegation`; `Supervisor::use_openai_key`, which replaces the OpenAI entry of `Providers` for sessions started afterwards; an access switch beside `ModelSwitch` for the lead. `fusor-tui` cannot depend on `fusor-code`, so `Controls` gains injected hooks set from `tui_cmd.rs`. This step builds the prompt row, the handlers and the hooks, with the re-sign-in for the launch account behind the row's `sign in`. The name `/sidekick` joins `COMMANDS` in step 5; `/login` and `/logout` join in step 6, which builds the rest of section 10 on this step's row and flow hook.
   - cost: `a_metered_record_is_unchanged`, `a_plan_turn_or_failed_plan_attempt_adds_nothing_to_any_dollar_sum`, `a_plan_model_without_a_price_row_leaves_the_total_a_number`, `no_output_shows_a_dollar_figure_for_a_plan_model` and `a_resumed_session_prices_no_plan_attempt`, both except the blended rate
   - the pause: `a_plan_pause_pauses_the_task_and_the_lead_carries_on`, `delegation_to_a_plan_sidekick_is_refused_after_a_plan_pause_and_the_lead_may_do_the_work`, `the_lead_keeps_working_while_a_prompt_is_pending`
   - prompts: `no_default_enter_esc_or_stray_key_selects_the_api_key`, `a_sign_in_ended_prompt_signs_in_from_the_chat_and_reopens_delegation`, `a_declined_or_failed_sign_in_leaves_the_lead_working_alone`, `the_sign_in_url_reaches_neither_the_log_nor_the_lead`, `after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again`
   - the key: `the_key_is_used_only_after_the_person_chooses_it_and_its_cost_is_metered`, `the_key_choice_needs_a_key_and_a_price_row_for_every_openai_model_in_use`, `the_key_choice_ends_with_the_session_and_is_not_replayed_on_resume_or_clear`, `a_session_running_at_the_answer_keeps_its_marking_and_a_plan_lead_moved_to_the_key_is_priced`
   - the sidekick: `without_live_pairing_the_prompt_names_the_setting_and_the_flag_and_writes_nothing`; with it, `a_sidekick_chosen_at_the_prompt_applies_to_new_delegation_and_is_not_saved`
   - unattended: `an_unattended_run_asks_nothing_says_it_once_and_exits_7_with_a_paused_task`, `a_cancelled_paused_task_still_shows_in_plan_access_and_the_exit_is_the_leads`, `a_lead_on_the_plan_exits_4_at_a_plan_limit_with_no_task_left`
5. **Commands, the account question, selection, fusion, what shows, and the schema bump.** Files: `main.rs`, `setup.rs`, `launch.rs`, `headless.rs`, `pairing.rs`, `fusor-config/src/settings.rs`, `fusor-store/src/schema.rs`, `fusor-tui/src/{status,commands}.rs`, README, `SECURITY.md`; `fusor-code/src/chatgpt/flow.rs`, where `sign_in` gains a confirmation hook called after the ID token checks and before the write, the write still re-reading the record under the lock; and a new `fusor-code/src/opener.rs`, since `chatgpt/` may not start a process. `fusor login --device` prints section 11's text.
   - the account question: `a_first_sign_in_or_a_new_account_is_stored_only_after_the_person_confirms_it`, `an_unconfirmed_sign_in_revokes_its_tokens_and_leaves_the_record_as_it_was`, `a_reauthorisation_of_the_same_account_asks_nothing`, `fusor_login_without_a_terminal_stops_before_the_browser_when_it_would_have_to_ask`
   - the opener: `the_opener_gets_no_terminal_and_is_not_run_over_ssh_or_without_a_display`, `login_device_says_it_is_not_available_and_contacts_nothing`
   - selection: `a_sign_in_wins_over_a_key_and_the_setting_reverses_it`, `a_repository_cannot_choose_the_access`, `only_a_sign_out_no_record_or_a_never_signed_in_record_lets_the_key_be_chosen`, `a_failed_first_sign_in_says_the_key_stays_in_use`
   - launch stops: `an_ended_sign_in_or_one_without_plan_usage_stops_launch_and_never_uses_the_key`, `the_launch_stop_offers_the_key_only_when_one_is_present`, `auth_chatgpt_without_a_sign_in_stops_launch_and_picks_no_other_sidekick`, `plan_access_with_any_base_url_set_refuses_to_launch`, `a_plan_lead_with_no_known_context_window_stops_launch_unless_compaction_is_off`, `a_model_the_plan_does_not_list_stops_launch_with_the_list`
   - store: `fusor_login_opens_the_store_and_migrates_it`, `a_schema_2_store_migrates_to_3_and_its_log_reads_unchanged`
   - what shows: `claude_by_key_pairs_with_a_plan_sidekick`, `the_destinations_line_names_the_access`, `no_tool_environment_carries_a_token`, `an_unattended_run_does_not_mark_the_notice_shown`
6. **Sign-in and sign-out from the chat** (section 10). Files: `fusor-tui/src/{commands,app,render,quit,lib}.rs` and a new `fusor-tui/src/signin.rs` for the rows; `fusor-code/src/tui_cmd.rs`. `quit::After` gains `Relaunch` beside `Clear` and `Resume`, and `next` in `tui_cmd.rs` turns it into `Target::Id` of the session that ended. `Controls` gains the hooks for sign-out, status, cancel and the launch checks beside step 4's sign-in hook. No new dependency.
   - the rules: `login_in_a_chat_signs_in_while_the_lead_works_and_changes_no_access_until_a_launch`, `a_relaunch_resumes_the_same_session_under_the_plan`, `the_relaunch_is_offered_only_when_the_launch_would_start`, `a_setting_or_flag_for_the_key_gets_no_relaunch_offer`, `the_lead_cannot_run_login_or_logout`
   - what it finds: `login_while_signed_in_opens_no_browser_and_says_who`, `a_second_login_prints_the_url_again_and_starts_no_second_listener`, `login_finds_a_sign_in_made_in_another_terminal`, `login_status_names_the_access_fixed_at_launch`
   - the account: `the_chat_stores_a_new_account_only_after_y`, `login_switch_in_a_plan_session_stops_its_plan_requests_and_offers_the_relaunch`, `a_record_for_another_account_offers_the_relaunch_not_a_sign_in`
   - ending early: `login_cancel_a_timeout_or_the_end_of_the_session_stores_nothing`, `clear_or_resume_during_a_sign_in_cancels_it_first`
   - keys: `no_key_typed_during_the_wait_answers_a_sign_in_row`, `enter_and_esc_never_confirm_relaunch_or_sign_out`, `a_sign_in_row_waits_under_an_approval_prompt`
   - sign-out: `logout_in_a_plan_session_asks_first_then_stops_plan_requests_and_never_uses_the_key`, `logout_raises_no_sign_in_prompt_and_offers_no_relaunch`
7. **The device-code sign-in. Parked:** not built until section 11's condition holds and this spec has its screens.

## Decided by the owner, 2026-12-15

1. A key and a sign-in with no setting: the sign-in wins (section 1).
2. A sign-in alone gives no default fusion (section 6).
3. A plan without the default sidekick: launch stops with the plan's list; sign-in warns (section 6).
4. No turn limit of Fusor's own on plan usage (section 7).
5. Choice 2 also moves an OpenAI lead, through the access switch (section 7).
6. The `fusor-policy` edit adding both token files as secret files is approved (section 4).
7. A custom base URL with plan access stops launch (section 5).
8. The schema moves to 3 in step 5 (section 7).
9. All five steps are built; none waits for OpenAI: Fusor is open-source and the terms apply.

## Decided by the owner, 2026-12-16

In the owner's words: "Let's add a /login, that's how most users expect to do it. The device code flow is a nice touch."

1. `/login`, and with it `/logout`, in the chat (section 10; step 6).
2. A device-code sign-in is wanted. It is parked, not out of scope: OpenAI does not offer one to this programme, and it is built when section 11's condition holds.

Proposed with this amendment and awaiting the owner:

1. The account question on a first sign-in and on a change of account, for `fusor login` and `/login` (section 2).
2. A sign-in from the chat takes effect at the next launch, which the chat offers by resuming the same session; `/logout` offers no relaunch (section 10).
3. `/login switch` and `/login reconsent` exist in the chat; `--no-browser`, `--port` and `--forget` stay on the command line (section 10).
4. The opener is not run over SSH or without a display, and never gets the terminal (section 1).
5. `fusor login --device` and `/login device` exist now, only to say the sign-in is not available and what to do instead (section 11).
