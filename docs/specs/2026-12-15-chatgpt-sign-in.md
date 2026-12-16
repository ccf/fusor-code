# ChatGPT sign-in for the OpenAI provider

**Status:** proposed, 2026-12-15; revised four times that day; amended 2026-12-16 for sign-in from the chat (section 10) and the device-code sign-in (section 11), and revised after that amendment's review. **Owner direction:** a person can sign in with their ChatGPT plan instead of an OpenAI API key, through OpenAI's programme for open-source, locally run apps.

## The problem

Fusor reaches OpenAI only with an API key, billed per token. OpenAI now lets an open-source app on the person's machine use their ChatGPT plan allowance after a browser sign-in. Fusor has no browser flow, no renewable token, and no turn it cannot price.

## What OpenAI requires

Read on 2026-12-15 from `https://developers.openai.com/siwc/token-sharing-open-source` and its sub-pages, `/siwc/quickstart`, `/siwc/ui-ux-guidelines`, and the help article `help.openai.com/en/articles/20001542`. The limits page is titled a preview, so each step's builder re-reads the page it implements. Points marked **unconfirmed** are inferred or contradicted between pages; the manual check (section 9) settles them. Fusor names no eligible plan; the granted scope decides (section 2). Fusor is open-source and the programme's terms apply, so no step of the browser sign-in waits for a confirmation from OpenAI. Only the device-code sign-in does (section 11).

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

- **A device-code sign-in.** The owner called it "a nice touch"; OpenAI does not offer one to this programme. Section 11 says what is missing and when it is built.

## Design

### 1. What a person does and sees

**Commands,** siblings of `setup`:

- `fusor login` prints `Continue with ChatGPT` and the authorisation URL, opens the browser, asks the person to confirm the account when it is new to this machine (section 2), and ends with `Signed in as <email>`. `--status` prints, with no network call, the record's state, the account, whether plan usage is granted, roughly when the refresh token expires, and which access would be used and why. `--no-browser` only prints the URL; `--reconsent` adds `prompt=consent`; `--switch` changes account (section 2).
- `fusor logout` revokes and removes the tokens (section 2); `--forget` also deletes the record, registered clients included (section 8).
- In a chat, `/login` and `/logout` do the same without leaving it (section 10). `/login status`, `/login switch` and `/login no-browser` are the chat's forms of `--status`, `--switch` and `--no-browser`.
- `fusor login --device` and `/login device` only say that the device-code sign-in is not available (section 11).

`fusor setup` offers `Continue with ChatGPT` first at its OpenAI step; `--non-interactive` never signs in.

**Which access is used.** One value, `providers.openai.auth` (`"chatgpt"` or `"apiKey"`), or `--openai-auth` for one run, honoured only from `~/.fusor/settings.json` and the command line: a repository must not choose who pays.

**The promise.** Fusor never moves OpenAI requests between the plan and an OpenAI API key except when the person chooses it at a prompt, by a flag, by a setting, or by signing in or out.

**A sign-in exists** when `chatgpt-auth.json` is present and its `state` is neither `none` nor `signed_out` (section 3): so also when it is `ended`, lacks plan usage, or cannot be read. The rule, in order:

1. the setting or flag, when given;
2. otherwise plan access, when a sign-in exists; `fusor login` says so when it finds a key and names the setting that reverses it;
3. otherwise the key: after a completed `fusor logout`, with no record, or with a `none` record.

Plan access that cannot be used stops launch with exit 2 when a role would use OpenAI: `ChatGPT sign-in ended [or: does not include plan usage]. Run fusor login.` An unreadable record names its own remedy (section 8). With `auth: "chatgpt"` and no sign-in the text is `No ChatGPT sign-in. Run fusor login.` Only when a key is present does either add `, or pass --openai-auth api-key to use your API key`.

For the default fusion, OpenAI counts as available when a sign-in exists or `auth` is `"chatgpt"`, usable or not: an Anthropic key with `auth: "chatgpt"` and no sign-in stops at launch instead of falling silently to another metered sidekick.

The access and the account are fixed at each launch (a `/clear` or `/resume` in a chat is a launch). Within a session only the person's answer to a prompt changes the access (section 7); the account never changes. A `/login` or `/logout` typed in a chat keeps both rules: it changes the record, and the session takes the new access or account only at its next launch, which the chat offers after a sign-in (section 10).

**Where it shows.**

- The destinations line (`-p`, `setup`, `/status`): `openai (sidekick gpt-6-luna, ChatGPT plan)` or `(…, API key)`.
- The chat's status line: `Using ChatGPT plan` after the name of a model on the plan.
- `/status` adds `Manage usage: https://chatgpt.com/settings/usage`. The blended-rate line belongs to the live-pairing design, which defines the figure and builds and tests it; when that design ships the line sits beside the plan line. No step here builds it.
- The first chat after a sign-in prints `You're using your ChatGPT plan` and the notice of section 7, and waits for Enter (`Got it`), which alone sets `notice_shown`; an unattended run prints the notice each time.

**No browser.** Fusor always prints the URL, from the command and from the chat. It runs the system opener with no terminal attached (its input and output are closed), so a text browser cannot take over the screen. It does not run the opener in an SSH session (`SSH_CONNECTION` or `SSH_TTY` is set) or, on Linux, with neither `DISPLAY` nor `WAYLAND_DISPLAY` set; it then says `No browser on this machine.` and names the two routes below. On a machine shared with other users, `--no-browser` and `/login no-browser` run no opener at all (section 2 says why). There is no device-code sign-in (section 11), so a machine with no browser has two routes:

- Sign in on a machine with a browser and **move** `chatgpt-auth.json` across over SSH (a copy left behind would end the remote sign-in at its next refresh or `fusor logout`). This is the route the programme documents. `host-id` is not moved: each machine keeps its own.
- Or forward the callback port: `ssh -L 1455:127.0.0.1:1455 <remote>`, then `fusor login --no-browser --port 1455` or `/login` on the remote machine, and open the printed URL in the local browser. The programme's pages do not document this route.

### 2. The flow

**Host identifier.** `~/.fusor/host-id`, created once: `urn:uuid:` and a random version-4 UUID.

**Listener.** `tokio::net::TcpListener` on `127.0.0.1` only, never `localhost` or `0.0.0.0`: port 1455, then a system-assigned port; `--port` overrides. Whether a first registration may use another port is **unconfirmed**; until the manual check, a first sign-in that cannot bind 1455 stops and names the port. Only `GET /auth/callback` with `Host: 127.0.0.1:<port>` is accepted; anything else gets 404, and a wrong or missing `state` gets 400 while the wait continues. Eight connections are served at a time and a ninth waits; each has a five-second read timeout and an 8 KiB cap. It closes after the one callback with the right `state`, or after five minutes.

**Authorise.** As the sign-in page lists: `client_id=dynamic_agent_client` and `agent_name_hint=Fusor` for a new registration, `pending_client` when one is set, the account's client ID afterwards; the host identifier; the six scopes; `resource=https://api.openai.com/v1`; a fresh 32-byte `state`, `nonce` and PKCE verifier. Neither optional hint (`id_token_hint`, `login_hint`) is sent, so the URL carries no token. It does carry `state` and the PKCE challenge, and while the opener runs, another user of the same machine can read it in the opener's arguments. With it they could finish the sign-in in their own browser and steer Fusor to their account. Fusor keeps the opener; the defence is the account check: a re-authorisation refuses another account, and a first sign-in or a change of account is stored only after the person confirms the account (below). `--no-browser`, and `/login no-browser` in the chat, put the URL in no process's arguments.

**Callback checks,** after `state` (constant-time): an `error` parameter ends the attempt, named; a new registration must return a `client_id`, written at once as `pending_client` so a failed exchange does not lose it; a re-authorisation returning a different client ID is rejected. Writing `pending_client` changes neither `state` nor the tokens and, with no record, creates one as `none`; a successful sign-in moves it to that account's client ID. The page shown is static text.

**Token exchange and checks.** A form POST without a client secret. Verify the ID token's RS256 signature against the published key set, then `iss`, `aud`, `exp` and `nonce`; take `sub` as the account, and `email` and `email_verified` (both **unconfirmed** claims) for the account question (below); discard the ID token. A re-authorisation whose `sub` is not the stored account stores no token and names `--switch`. A grant without the scope `chatgpt.tokens.use.direct` is kept with `plan_usage: false`, and Fusor says "Your plan does not grant usage to this app" with `--reconsent` or `--openai-auth api-key`.

**Confirming the account.** A sign-in can be steered to someone else's account (above), and on an empty record nothing else would show it. So after the ID token passes its checks and before any token is written, Fusor shows the account and asks, in two cases only: the record names no account (a first sign-in, the first after `--forget`), or a `--switch` returned an account that is not the record's. A re-authorisation of the record's account asks nothing. A sign-in without `--switch` that returns another account than the record's is refused before any question, as above, and the write checks it again under the lock.

**What the question shows.** The email is the only thing a person can recognise, so it is shown plainly only when OpenAI vouches for it. Today `idtoken.rs` reads no `email_verified`, and silently drops an email that is too long or does not display plainly; step 5 changes both. The first line is one of:

| The ID token has | First line |
|---|---|
| `email`, with `email_verified` true | `Signed in to ChatGPT as <email>.` |
| `email`, with `email_verified` false or absent | `Signed in to ChatGPT as <email>. OpenAI has not verified this address.` |
| an `email` too long or unsafe to show | `Signed in to ChatGPT as account <sub>. OpenAI sent an email address that Fusor cannot show.` |
| no `email` | `Signed in to ChatGPT as account <sub>. OpenAI sent no email address for this account.` |

The mark is part of the question only. The record keeps the email as it does today, and a dropped one is not stored.

`fusor login` and `fusor setup` print that line, then:

```
Is this your account? Type yes to keep this sign-in:
```

Before they print it they discard whatever was typed in the terminal during the browser wait, so a `y` and Enter typed early answer nothing. Only `yes` or `y` keeps the sign-in. Anything else, the end of input or Ctrl+C keeps nothing:

- One locked step re-reads the record and clears `pending_client` when it is still the client ID this sign-in used. That is the merged rule for an answer showing the ID is not this person's (`clear_pending` in `flow.rs`). It writes nothing else, and an account's own client ID is never pending, so it is left alone.
- The new tokens are revoked after the lock is released.
- Fusor prints `Not signed in. Nothing was stored.` with whether the revocation succeeded, and exits 1.

The chat asks the same in a row (section 10). When the question may be needed and standard input is not a terminal, `fusor login` stops before opening the browser: `fusor login needs a terminal to confirm the account.` No lock is held while the question waits; the write re-reads the record under the lock, as it does today.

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

**In a chat** the prompt appears once per cause and never holds or cancels the lead's turns and tool calls. It is a row above the input like a held landing: it takes no key until the person presses Tab; Enter and Esc mean `not now`; there is no timeout; a closed terminal or a quit selects nothing; the key choice has its own letter and a second confirmation that names metered billing. `/login` or `/sidekick` brings a dismissed prompt back, unless it has gone stale (section 10). With none pending, `/sidekick` says so and names `/model`, and `/login` does what section 10 lists for the state it finds.

(a) `sign_in_ended`: `ChatGPT sign-in ended. The lead is carrying on without the sidekick. Sign in again? [sign in / not now]`. `sign in` is `/login` under another name: one flow, the one of section 10, with its screens, its wait and its cancel, here for the launch account only (with `prompt=consent` when plan usage was withdrawn). The row's `sign in` is built with that flow, in step 6; step 4 builds the row with `not now` and the line `Run fusor login in another terminal.` in its place. A failed or cancelled attempt brings the prompt back. Success, or a sign-in completed in another terminal and found by `/login`, reopens plan delegation, unless the person has since moved the session to the key (choice 2 below): then section 10's text for that case is shown and nothing reopens. When the cause is that the record now holds another account (a `--switch` or `/login switch` since launch), signing in again cannot help, so the row is the other-account row of section 10 instead.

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
- **The account not confirmed** (section 2): the new tokens are revoked, the pending client ID that sign-in used is cleared and nothing else is written; exit 1, or in a chat a note.
- **In a chat,** each of these is a note, the session carries on with the access it had, and no exit code is involved (section 10).
- **Code exchange `invalid_grant`:** "Sign in again"; `pending_client` is kept and sent next time.
- **An unknown `subscription_sharing_*` code, or the programme withdrawn:** the code, and "use an API key: `--openai-auth api-key`".

**A record that cannot be read** stops launch, `fusor login` and `fusor logout` alike, and `/login` and `/logout` in a chat (they print the remedy and do nothing), and nothing repairs or overwrites it unasked. Each cause ends with its own remedy:

- readable by group or others: ``run `chmod 600 ~/.fusor/chatgpt-auth.json` ``;
- written by a newer version: `upgrade Fusor, or run fusor logout --forget and sign in again`;
- damaged, or minted by another issuer: `run fusor logout --forget, then fusor login`.

`--forget` deletes the file unread, and says that tokens it could not read were not revoked and can be disconnected in ChatGPT's settings.

### 9. Privacy, disclosure and testing

**What goes where.** To `auth.openai.com`: the host identifier, the app name, and what the person types in the browser. To `api.openai.com`: what an API key sends. The account's `sub` and email stay local. Before the browser step, `fusor login` and every form of `/login` that signs in say the same thing, in these words, followed by the notice of section 7:

```
Continue with ChatGPT
Your ChatGPT plan will pay for OpenAI requests. Your code goes to OpenAI as it does with an API key.
The sign-in is kept in ~/.fusor/chatgpt-auth.json. fusor logout (or /logout) removes it.
```

When a setting, or in a chat this run's flag, keeps OpenAI on the key, the second line would be false, so it reads instead: `Your setting providers.openai.auth [or: the flag --openai-auth] keeps OpenAI requests on your API key, which is metered. Signing in changes nothing until you change it. Your code goes to OpenAI either way.`

**Documents.** README: the sign-in from the command and from the chat, the account question, the precedence rule, the promise, the prompts, the two routes for a machine with no browser, `--no-browser` and `/login no-browser` for a shared machine, and that there is no device-code sign-in. `SECURITY.md`: the token file, the move-over-SSH route, and that a disconnect made in ChatGPT's settings shows only at the next refresh. `docs/headless.md`: the exit codes, the stderr line, the JSON fields.

**Tests** use no live sign-in: a mock server on `127.0.0.1` plays the issuer and the Responses API, passed to the library's constructors; whole-program tests read its address only under the existing `cfg(all(feature = "test-rig", debug_assertions))` gate.

**The manual check**, by the owner with their own account once per release that touches this code (sign in, one lead turn, one delegated task, a forced refresh, sign-out), settles every point marked unconfirmed, and:

- whether `response.completed` carries `usage`: without it threshold compaction needs a token estimate for plan sessions before step 5 releases;
- whether a session continues under the other access with its encrypted reasoning items replayed, as choice 2's access switch and a resume with `--openai-auth api-key` assume; if not, both drop those items;
- what a second registration for the same account returns;
- whether the ID token carries `email` and `email_verified`: without a verified email the account question shows an unverified address or only an identifier. Reading the issuer's userinfo endpoint for the email is **unconfirmed** (the programme's pages do not document that endpoint for these tokens) and is not built without an amendment to this spec;
- `/login` in a chat on a key, the relaunch with a lead changed since launch, `/login cancel` before and after the browser returns, and `/logout` in a chat on the plan.

### 10. Signing in and out from the chat

`/login` in the chat was decided by the owner on 2026-12-16. The rest of this section was proposed with this amendment and awaits the owner (the list at the end). `/login` and `/logout` are commands of the chat like `/model`: only a line the person types in the editor runs them. They never reach the lead, the lead has no tool that runs them, and nothing in a repository can.

**Words used here.**

- **Launched on the plan:** section 1 chose plan access at this session's launch, whether or not a role uses OpenAI yet.
- **The launch account:** for a session launched on the plan, the account the record named at that launch. It never changes. Any other session has none.
- **The session's access:** what its OpenAI requests use now, as the status line and `/status` show it: the plan, the key, or none. It is the access fixed at launch, except after choice 2 of the plan-limit prompt (section 7): then it is the key until the session ends. "A session on the plan" and "a session on the key" mean the access now.
- **A sign-in in progress:** from the command until the sign-in is stored, refused, cancelled or timed out. The account question is part of it.

**The rules it keeps.** Nothing here changes a running session's access or account.

- A sign-in changes the record. The session keeps its access and its launch account; the next launch follows section 1. After a sign-in the chat offers that launch at once, and the person chooses it.
- The one exception is the one section 7 already has: a session on the plan whose sign-in ended resumes plan requests when its own launch account signs in again. That is the same access and the same account.
- A session the person moved to the key at the plan-limit prompt stays on the key until it ends. No sign-in moves it back to the plan or reopens plan delegation.
- The promise holds: OpenAI requests move between the plan and a key here only by signing in or out and then choosing a launch.
- One account at a time, and the account question of section 2, hold as for `fusor login`.

**The forms.**

| Typed | Does |
|---|---|
| `/login` | Signs in, or shows where the sign-in stands (the table below) |
| `/login status` | Prints what `fusor login --status` prints, and a last line about the session's access (below) |
| `/login switch` | Signs in with a change of account, as `--switch` |
| `/login reconsent` | Signs in with `prompt=consent`, as `--reconsent` |
| `/login no-browser` | Signs in as `/login` does but runs no opener: it only prints the URL, as `--no-browser`. It may follow `switch` or `reconsent`: `/login switch no-browser` |
| `/login cancel` | Stops a sign-in that is still waiting for the browser |
| `/login device` | Says the device-code sign-in is not available (section 11) |
| `/logout` | Signs out |

`--port` and `--forget` stay on the command line: the chat uses the port rule of section 2 and names `fusor logout --forget` where section 8 does. Any other word after `/login`, and any word after `/logout`, gets a notice that lists these forms and does nothing else.

The last line of `/login status` is one of:

- `This session: OpenAI requests use your ChatGPT plan, fixed at launch.`
- `This session: OpenAI requests use your API key, fixed at launch.`
- `This session: OpenAI requests use your API key, which you chose at the plan limit. It lasts until the session ends.`
- `This session: no OpenAI access.`

**What `/login` does,** by what it finds, first match first:

| It finds | It does |
|---|---|
| A record that cannot be read | Prints the remedy of section 8. Nothing else |
| A sign-in in progress | During the wait, prints the URL again. After the browser has returned, prints `The ChatGPT sign-in is finishing.` or brings the account question back. No second sign-in starts |
| A prompt of section 7, or a row of this section, pending or dismissed and not stale (below) | Brings it back. A stale one is withdrawn first, and the match goes on down the table |
| The session launched on the plan; the record is `ended`, lacks plan usage, is `signed_out` or `none`, or is gone | Signs in, for the launch account only: the chat passes the launch account as the one expected, and another account is refused. With plan usage lacking it adds `prompt=consent` |
| The session is on the plan; the record is signed in for the launch account | `Signed in as <email>. This session is using your ChatGPT plan. /login switch changes account; /logout signs out.` No browser opens. When the session's plan requests had stopped (a sign-in that ended, or a `/logout` here) and the sign-in was made since in another terminal, the line is instead `Signed in as <email>. ChatGPT plan requests resume.` and plan delegation reopens, as after a sign-in made here (step 6) |
| The session launched on the plan and is on the key by choice 2; the record is signed in for the launch account | `Signed in as <email>. This session stays on your API key, as you chose at the plan limit. The next launch uses your ChatGPT plan.` No browser opens, and no row |
| The session launched on the plan; the record is signed in for another account | The other-account row, below |
| The session did not launch on the plan; the record is signed in with plan usage (a sign-in made since launch, or a setting or flag that keeps the key) | What a completed sign-in shows, below. No browser opens |
| The session did not launch on the plan; the record is `ended` or lacks plan usage | Signs in again for the record's account, with `prompt=consent` when plan usage is lacking |
| The session did not launch on the plan; the record is `signed_out` or `none`, or there is none | Signs in: the last account when the record names one, otherwise a first sign-in |

**The other forms and the table.**

- The first two rows hold for every form that signs in. With a sign-in in progress, none starts a second.
- `/login switch` and `/login reconsent` skip the remaining rows and start their sign-in. A pending row stays where it is until the record changes (stale rows, below).
- `/login reconsent` is for the launch account in a session launched on the plan, and for the record's account otherwise.
- `/login no-browser` follows the whole table. Where the third row would bring back the re-sign-in prompt of section 7, it starts that sign-in itself.

**Signing in, step by step.**

1. The chat prints the disclosure of section 9 and the notice of section 7. With `providers.openai.baseUrl` set it adds what `fusor login` adds (section 5). It then adds whichever of these apply:
   - In a session on the key, when no setting or flag keeps the key: `This session stays on your API key. The plan is used from the next launch.`
   - Before `/login switch` in a session on the plan: `Changing account stops ChatGPT plan requests in this session, and in every other Fusor session on it, until each is relaunched.`
   - Before `/login switch` in any other session, when the record is signed in: `Changing account stops ChatGPT plan requests in every other Fusor session on the current account, until each is relaunched.`
2. It prints `Opening your browser. If it does not open, use this page:` and the URL, and runs the opener under the rules of section 1. Where the opener is not run, the line is `No browser on this machine.` with the two routes of section 1, then the URL. With `no-browser` it runs no opener and the line is `Open this page in a browser to sign in:`. The URL is a live-only note: it is never in the session log or the lead's context.
3. A row above the input shows the wait: `Waiting for the ChatGPT sign-in · 4:59 left · /login cancel stops it`. The time counts down from the listener's five minutes. This row takes no key at all. The lead keeps working; the person can type, send, steer and answer approvals as before. Esc keeps its meaning (it interrupts the lead) and does not cancel the sign-in.
4. When the browser returns, the row becomes `Finishing the ChatGPT sign-in…` for the exchange and the checks. It takes no key, and from this moment `/login cancel` is refused (below).
5. When section 2 requires the account question, the row asks: section 2's first line for the email it has, then `Is this your account? [y yes / n no]`. Until `y`, the tokens are held in memory only. `n`, or the end of the session, keeps nothing, as a declined question does in section 2: the pending client ID is cleared, the tokens are revoked, and the chat says `Not signed in. Nothing was stored.` with whether the revocation succeeded.
6. Success, first match first:
   - **A grant without plan usage:** section 2's text, with `/login reconsent` in place of `--reconsent`. No row.
   - **The record now holds another account than the launch account** (a `/login switch` in a session launched on the plan): the other-account row, below.
   - **The session is on the plan and its launch account signed in again:** `Signed in as <email>. ChatGPT plan requests resume.` Plan delegation reopens (section 7). No relaunch.
   - **The session is on the key by choice 2 and its launch account signed in again:** `Signed in as <email>. This session stays on your API key, as you chose at the plan limit. The next launch uses your ChatGPT plan.` Plan delegation is not reopened. No row: `/clear`, `/resume` or `fusor --resume` is that launch.
   - **A setting or this run's flag keeps OpenAI on the key:** `Signed in as <email>. Your setting providers.openai.auth [or: the flag --openai-auth] keeps OpenAI on your API key. Nothing changes.`
   - **Otherwise:** `Signed in as <email>. OpenAI requests will use your ChatGPT plan from the next launch. This session stays as it is.` and the relaunch row.

**The relaunch row.** `Relaunch now to use your ChatGPT plan? The conversation is kept. [r relaunch / not now]`. `r` ends the session the way `/clear` and `/resume` end it, asking first about live work, and goes round the same relaunch loop in `tui_cmd.rs`. Where `/clear` starts a new session and `/resume` opens the picker, this resumes the session that just ended, so the conversation and its paused tasks come back as `fusor --resume` brings them. It is a launch: section 1 chooses the access, the command line's flags apply again, the launch line about plan turns prints, and the first-chat notice waits for Enter when it has not been shown. `not now` changes nothing; `/login` brings the row back, and any later `/clear`, `/resume` or start of `fusor` is a launch too and uses the plan.

**What the relaunch carries.** Today a resume takes the lead from the session's start record, and only `--model` overrides it (`launch.rs`). So the relaunch passes two things to the launch, as `--model` and `--sidekick-model` would, and they win over those flags on the original command line:

- the lead in use;
- the sidekick in use, when the person chose it for this session only (the session-only forms of the live-pairing design, and choice 3 of the plan-limit prompt, where they are built).

Nothing returns silently to the session's first model. A relaunch does not carry over:

- **The key chosen at the plan-limit prompt.** Section 7 ends that choice with the session; the relaunch follows section 1.
- **A sidekick the person did not choose.** The launch picks it again as section 6 does, so a sign-in can bring the default sidekick on the plan. When the sidekick would change, the row adds before its keys: `The sidekick becomes <model>, on your ChatGPT plan.`
- **Rows and prompts still pending.** The new launch starts with none.

**When the row is offered.** Only when that launch would start and would put a role on the plan. Fusor first runs the launch checks of sections 1, 5 and 6 against the new record, the models the relaunch carries and the model list fetched at sign-in.

- When a check would stop the launch (a base URL set, a model in use that the plan does not list, a plan lead with no known context window), the chat prints that stop's text in place of the row and ends with `This session stays as it is.`
- When no role would use OpenAI after the relaunch, the chat prints instead: `No model in this session would use OpenAI, so a relaunch changes nothing.`

**The other-account row.** A session launched on one account never uses another's plan (section 2). When the record holds another account, after `/login switch` here or `fusor login --switch` elsewhere, the session's plan requests pause as section 2 says, and the row is: `Signed in as <new email>, not the account this session started with. Relaunch to use it? The conversation is kept. [r relaunch / not now]`. After a confirmed `/login switch` it appears at once, without waiting for a request to pause. Until the relaunch, a lead on the plan cannot take a turn and plan delegation is closed, as in section 7. Its `r` is the relaunch above, with the same checks and the same things carried.

**A row that has gone stale.** The relaunch row and the other-account row each name one launch: on the plan, for the account in their text. The record can change after the row appears: a `/logout` here, a `/login switch`, a command in another terminal. So:

- The chat re-reads the record when `/login` or `/logout` runs, when a row is brought back, and when a key reaches a row. A row is withdrawn when the record is no longer signed in, with plan usage, for the account the row named: `That offer no longer matches the ChatGPT sign-in. /login shows where it stands.` A `/logout` here withdraws every row of this section. `/login` then acts on the record it finds, so after a `/logout` it signs in.
- On `r`, before the session ends, the chat re-reads the record and runs the launch checks again. If the row is stale or a check would stop the launch, nothing is relaunched, and the chat says which.
- The relaunch carries the access and the account the row named. The launch resolves section 1 afresh and compares. If it would run OpenAI on anything else (the key, or another account), it stops before any request, with exit 2: `The ChatGPT sign-in changed during the relaunch, so Fusor did not start the session. Run fusor --resume <session> to carry on.` A launch that stops in the relaunch loop ends `fusor`, as it does today after `/clear`. The expectation covers that one launch only.

**A prompt that has gone stale.** The re-sign-in prompt of section 7 names one state: the launch account's sign-in has ended. A `fusor login` in another terminal can end that state while the prompt is pending or dismissed. The chat re-reads the record for the prompt as it does for a row, and also when `/sidekick` runs. The prompt is withdrawn, and is not brought back, when the record is signed in again:

- **For the launch account, with plan usage, in a session on the plan:** `Signed in as <email>. ChatGPT plan requests resume.` Plan delegation reopens. A plan-limit prompt still pending keeps it closed until that prompt is answered.
- **For the launch account, with plan usage, in a session on the key by choice 2:** the key rule wins. The chat prints the text the table gives for that case, and nothing reopens.
- **For another account:** the other-account row takes the prompt's place.

A record signed in for the launch account without plan usage leaves the prompt as it is: its `sign in` asks for consent. The plan-limit prompt has no such rule, because nothing Fusor can read says the limit has lifted; its `I have, try again` is the test.

So no key pressed on a row can put a session on the metered key. A row names only the plan, and a launch that would resolve to anything else does not start.

**Cancelling.** `/login cancel` stops a sign-in only while it waits for the browser. The sign-in itself takes the cancel and answers whether the browser had already returned, so a cancel that races the callback gets the true text.

- **Before the callback:** the listener closes. `Sign-in cancelled. Nothing changed.`
- **Once the callback has arrived,** the cancel is refused: `Too late to cancel: the browser has returned and the sign-in is finishing. Answer n if the chat asks about the account. Once you are signed in, /logout undoes it.` The merged flow finishes a sign-in whose caller has given up, and stores the grant or revokes it (`finish` in `flow.rs` runs as its own task). This spec does not change that, and promises no cancel there.
- **With no sign-in in progress:** `No sign-in is waiting.`

**Failures.** Each is a note; the row goes away and the session carries on with what it had. With a key present, a failed first sign-in adds `Your OpenAI API key stays in use.`

| Cause | The chat says |
|---|---|
| `/login cancel` before the browser returns | `Sign-in cancelled. Nothing changed.` |
| Five minutes with no callback | `Timed out waiting for sign-in. Nothing changed. /login starts again.` |
| The browser returned an error | `ChatGPT sign-in was denied (<error>). Nothing changed.` |
| Port 1455 taken on a first sign-in | `Sign-in port 1455 is already in use. Nothing changed.` |
| Another account returned | `Another account signed in. Nothing changed. /login switch changes account.` |
| The account not confirmed | `Not signed in. Nothing was stored.` |
| A failed exchange, an ID token that fails a check, discovery or the network | The reason section 8 gives, then `Nothing changed.` |

**When the session ends during a sign-in:** a quit, `/clear`, `/resume` or a relaunch.

- **During the wait,** the sign-in is cancelled first, and the summary says `Sign-in cancelled. Nothing changed.`
- **At the account question,** the end counts as `n`: nothing is stored and the tokens are revoked.
- **While finishing, with no question to ask,** the sign-in completes, as under Cancelling.

In the last two cases the sign-in goes on after the session. Today `finish` in `flow.rs` runs as its own task: it can still exchange the code, fetch the signing keys and wait for the file lock, which time out at 30, 30 and 45 seconds. A wait that is shorter than that settles nothing. So the chat waits for two things and keeps them apart:

- **The record can no longer change.** The sign-in has written its result, or has ended without one. Clearing a pending client ID is a write and counts.
- **Revocation finished.** It comes after the record is settled and never writes it. It retries with backoff, and each request may take 30 seconds.

**At a quit** the chat waits up to ten seconds for both, before the runtime shuts down (`tui_cmd.rs` allows it five seconds more). The process then ends and nothing launches, so nothing reads a record that is about to change.

**Before a launch in the same process** (`/clear`, `/resume`, the relaunch) the rule is stricter, because that launch reads the record to choose its access (section 1). It does not start while a sign-in or a sign-out of this process may still write the record. A launch that read the record too early could start on the metered key seconds before the sign-in is stored.

1. The session ends, and the terminal shows one fixed line: `Waiting for the ChatGPT sign-in to finish before the next session starts…` (`sign-out` for a sign-out).
2. Fusor waits up to two minutes for "the record can no longer change". That covers the three limits above, which add up to 105 seconds.
3. Once it holds, Fusor waits up to ten seconds for the revocation, if there is one, and then launches whether or not it has finished. A revocation never holds a launch longer than that. It carries on in the same runtime, which outlives the launch loop in `tui_cmd.rs`.
4. If the two minutes pass, nothing launches and no picker opens. `fusor` ends with exit 2: `Fusor could not confirm what became of the ChatGPT sign-in, so it did not start the next session. Run fusor login --status to see whether it was stored. If it was not, disconnect Fusor in ChatGPT's settings to be sure its tokens are dead. Then run fusor --resume <session> to carry on.` A launch that stops in the loop ends `fusor`, as it does today.

A sign-out is held to the same rule because it revokes before it removes the record (`remove` in `flow.rs`), so a launch started at once could read the sign-in it is about to remove. Its worst case is longer than two minutes; the bound and the stop are the same, with `sign-out` in the text.

The summary says what is known, one of:

- `Not signed in. Nothing was stored.` with whether the revocation succeeded, or `Fusor could not confirm that the tokens were revoked. Disconnect Fusor in ChatGPT's settings to be sure they are dead.` when its ten seconds ran out;
- `Signed in as <email>.` and the sentence step 6 gives for the next launch;
- at a quit, when the ten seconds ran out before the record was settled: `Fusor could not confirm what became of the ChatGPT sign-in. fusor login --status shows whether it was stored. If it was not, disconnect Fusor in ChatGPT's settings to be sure its tokens are dead.`

**Keys.** A sign-in can finish while the person is typing, so no key typed for something else may answer it.

- The waiting row and the finishing row take no key.
- The question, the relaunch row, the other-account row and the sign-out row follow section 7's row rule: nothing until Tab puts the row in front, and Tab completes a command name instead while the editor holds one. Until then everything typed goes to the draft, as before.
- The merged rule of the model picker's warning applies to both steps: a Tab, and then a letter, counts only after a second with no key press (`PAUSE` in `approvals.rs`). A Tab or a letter pressed sooner is swallowed: it answers nothing and does not reach the draft.
- A row that replaces another (the question, then the relaunch row or the other-account row) starts out of front. It needs its own Tab and its own second of quiet, so a `y` followed at once by a word that starts with `r` cannot relaunch.
- In front, the question takes `y` and `n` only. Enter does nothing; Esc gives the keys back to the editor and leaves the question open.
- In front, the relaunch, other-account and sign-out rows take their letter (`r` or `s`). `n`, Enter and Esc are `not now`, as in section 7.
- Enter and Esc never choose `yes`, `relaunch` or `sign out`.
- While an approval prompt is open it has the keys, as today. A command cannot be typed then; a sign-in already started carries on, and its row waits until the approval is answered.

**While the lead works.** `/login` and `/logout` run at once, as every command does while a turn is in progress. They do not interrupt the turn, and nothing they print enters the lead's context.

**`/logout`.**

- With no sign-in, in section 1's meaning: `Not signed in to ChatGPT.`
- With a sign-in in progress: during the wait, `A sign-in is waiting. /login cancel stops it first.`; after the browser has returned, `A sign-in is finishing. Type /logout again when it is done.`
- In a session on the plan, it asks first, in a row under the same key rules: `Sign out of ChatGPT? This session's plan requests will stop. [s sign out / not now]`. When section 1 would then choose the key (a key is present and no setting or flag says `chatgpt`), the row adds before its keys: `A new session, /clear and /resume included, will use your metered OpenAI API key.` In any other session it signs out at once: typing the command is the choice.
- It does what `fusor logout` does (section 2) and says `Signed out of ChatGPT.` with whether the revocation succeeded, as that command says it. Every row of this section is withdrawn.
- The record changes only at the end of the sign-out, after the first revocation. Until then `/login` and `/logout` read nothing and answer `A sign-out is finishing. Try again when it is done.` A session that ends meanwhile follows the rule above for a launch in the same process.
- In a session on the plan, the rule for a record changed under a running process then applies: plan delegation closes, a running plan sidekick's task pauses at its next request, and a lead on the plan pauses at its next turn. The chat says so once: `This session's ChatGPT plan requests have stopped. /login signs in again.` The re-sign-in prompt of section 7 is not raised for a sign-out made in this chat; `/login` does the same job.
- The session is never moved to a key. When section 1 would then choose the key, the chat adds `The next launch, /clear and /resume in this chat included, uses your OpenAI API key, which is metered.` and offers no relaunch: the person starts that launch themselves.
- Other Fusor processes on the plan pause under the same rule, as after `fusor logout`.

### 11. The device-code sign-in: wanted, blocked on OpenAI

The owner called a device-code sign-in "a nice touch". It needs no browser on the machine: Fusor shows a short code and a page, and the person enters the code on any device. It is not designed here, because OpenAI does not offer one to this programme. Fusor does not build against endpoints OpenAI has not documented for it. Parking it, the condition for building it and the points fixed below are proposed with this amendment and await the owner.

**What was found** on 2026-12-16:

- The issuer's discovery document has no `device_authorization_endpoint`, and its `grant_types_supported` is `authorization_code` and `refresh_token` only.
- No page of the programme mentions a device grant. Each describes a browser sign-in with a callback to `127.0.0.1`, required from the first registration.
- For a remote machine the programme documents one route: sign in on a local machine and move the credential file across.
- OpenAI's own command-line tool has a device sign-in. It uses routes that are not in the discovery document, that tool's own fixed client ID and a page branded for it. It is off until it is turned on in ChatGPT's settings: by the person for a personal account, by the workspace's admin for a workspace. Nothing offers it to other apps. Fusor uses neither those routes nor that client ID.

**What is missing** before Fusor can build it: the endpoint and the grant in discovery; how a client registered as `dynamic_agent_client`, the host identifier, `resource` and the plan scopes are carried; the page where the code is entered; the polling interval and the answers while waiting, on polling too fast and on expiry; whether the setting above applies to other apps; and OpenAI's word that the programme may use it.

**Until then.** A machine with no browser uses the two routes of section 1. `fusor login --device` (exit 2) and `/login device` contact nothing and print: `Device-code sign-in is not available: OpenAI does not offer it for this kind of app. On a machine with no browser, sign in elsewhere and move ~/.fusor/chatgpt-auth.json across, or forward port 1455 over SSH and run fusor login --no-browser.`

**When it is built.** When both hold: the discovery document lists a device authorisation endpoint on the issuer's host with its grant type, and the programme's pages (or OpenAI, in writing to the owner) permit it for apps registered as Fusor is. This spec is then amended with the exact screens before any code. These points are fixed in advance:

- the endpoints come from discovery only and pass section 2's checks;
- the verification URL comes from the device response, not from discovery, and is shown only when it is `https` on the issuer's host; otherwise the sign-in stops;
- the device code is never logged, and the scanner learns it before use, as it learns the tokens (section 4);
- the token checks, the storage, the refresh and the sign-out are the browser flow's;
- the account question of section 2 is asked on every device sign-in, not only the first. Whoever sees the code can enter it, and Fusor would then be signed in to their account, so the question protects the person running Fusor;
- the limit is stated, on the screen's help and in the README: the question does nothing for a person who is handed someone else's code and enters it. Only OpenAI's page can protect that person;
- the screen is shown to the person who started the sign-in, so it tells them: `Enter this code yourself. Do not give it to anyone.`;
- polling follows the interval the server gives, slows when told to, and stops at the code's expiry or on cancel;
- the "No browser" paragraph then names it first.

## Build order

Each step is one pull request that builds and passes alone. Nothing a person can reach changes until step 5, the schema bump included; cost comes before the commands, so main never prices a plan turn from the price table, except in the blended rate. Only choice 3 of prompt (b) has a prerequisite outside these steps, the live-pairing design; the sign-in does not wait for it and ships naming the setting and the flag. Steps 5 and 6 go out in the same release, so no release has `fusor login` without `/login`, and none has the re-sign-in prompt without its `sign in`. Step 7 is parked (section 11). The bullets under a step are its tests.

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
4. **Cost, and the prompts.** Files: `fusor-agent/src/{session,meter,rebuild}.rs`, `fusor-supervisor/src/{supervisor,end_run,tools,resume}.rs`, `fusor-code/src/{output,stats,tui_cmd}.rs`, `fusor-tui/src/{app,render,lib,commands,panel,chat_inbox}.rs`, `docs/headless.md`. New signals: a provider reports its access, which the session reads per request; a live event `PlanAccessStopped { cause, tasks }` from the supervisor to the chat; `RunReport.plan_access`; a journal entry for the stop and for each answer; `Supervisor::reopen_plan_delegation`; `Supervisor::use_openai_key`, which replaces the OpenAI entry of `Providers` for sessions started afterwards; an access switch beside `ModelSwitch` for the lead. `fusor-tui` cannot depend on `fusor-code`, so `Controls` gains injected hooks set from `tui_cmd.rs`. This step builds the prompt row, the handlers and the hooks. It builds no sign-in in the chat: until step 6, prompt (a) has `not now` only, with the line `Run fusor login in another terminal.`, and plan delegation stays closed for that session. The name `/sidekick` joins `COMMANDS` in step 5; `/login` and `/logout` join in step 6, which builds section 10 and the prompt's `sign in` on this step's row.
   - cost: `a_metered_record_is_unchanged`, `a_plan_turn_or_failed_plan_attempt_adds_nothing_to_any_dollar_sum`, `a_plan_model_without_a_price_row_leaves_the_total_a_number`, `no_output_shows_a_dollar_figure_for_a_plan_model` and `a_resumed_session_prices_no_plan_attempt`, both except the blended rate
   - the pause: `a_plan_pause_pauses_the_task_and_the_lead_carries_on`, `delegation_to_a_plan_sidekick_is_refused_after_a_plan_pause_and_the_lead_may_do_the_work`, `the_lead_keeps_working_while_a_prompt_is_pending`
   - prompts: `no_default_enter_esc_or_stray_key_selects_the_api_key`, `the_sign_in_ended_prompt_offers_not_now_and_names_fusor_login_until_the_chat_can_sign_in`, `after_buying_usage_delegation_reopens_and_a_second_limit_prompts_again`
   - the key: `the_key_is_used_only_after_the_person_chooses_it_and_its_cost_is_metered`, `the_key_choice_needs_a_key_and_a_price_row_for_every_openai_model_in_use`, `the_key_choice_ends_with_the_session_and_is_not_replayed_on_resume_or_clear`, `a_session_running_at_the_answer_keeps_its_marking_and_a_plan_lead_moved_to_the_key_is_priced`
   - the sidekick: `without_live_pairing_the_prompt_names_the_setting_and_the_flag_and_writes_nothing`; with it, `a_sidekick_chosen_at_the_prompt_applies_to_new_delegation_and_is_not_saved`
   - unattended: `an_unattended_run_asks_nothing_says_it_once_and_exits_7_with_a_paused_task`, `a_cancelled_paused_task_still_shows_in_plan_access_and_the_exit_is_the_leads`, `a_lead_on_the_plan_exits_4_at_a_plan_limit_with_no_task_left`
5. **Commands, the account question, selection, fusion, what shows, and the schema bump.** Files: `main.rs`, `setup.rs`, `launch.rs`, `headless.rs`, `pairing.rs`, `fusor-config/src/settings.rs`, `fusor-store/src/schema.rs`, `fusor-tui/src/{status,commands}.rs`, README, `SECURITY.md`; `fusor-code/src/chatgpt/flow.rs`, where `sign_in` gains a confirmation hook called after the ID token checks and the other-account check and before the write, the write still re-reading the record under the lock, and where a declined answer clears the pending client ID; `fusor-code/src/chatgpt/idtoken.rs`, which reads `email_verified` and reports a dropped email apart from a missing one; and a new `fusor-code/src/opener.rs`, since `chatgpt/` may not start a process. `fusor login --device` prints section 11's text.
   - the account question: `a_first_sign_in_or_a_new_account_is_stored_only_after_the_person_confirms_it`, `an_unconfirmed_sign_in_revokes_its_tokens_and_leaves_the_record_as_it_was` (which also checks that the pending client ID the sign-in used is cleared in the same locked step, and an account's own client ID is not), `a_reauthorisation_of_the_same_account_asks_nothing`, `another_account_without_switch_is_refused_before_any_question`, `the_question_marks_an_unverified_email_and_says_when_one_was_dropped_or_missing`, `input_typed_during_the_browser_wait_does_not_answer_the_question`, `fusor_login_without_a_terminal_stops_before_the_browser_when_it_would_have_to_ask`
   - the opener: `the_opener_gets_no_terminal_and_is_not_run_over_ssh_or_without_a_display`, `login_device_says_it_is_not_available_and_contacts_nothing`, `a_setting_for_the_key_changes_the_disclosure_before_the_browser`
   - selection: `a_sign_in_wins_over_a_key_and_the_setting_reverses_it`, `a_repository_cannot_choose_the_access`, `only_a_sign_out_no_record_or_a_never_signed_in_record_lets_the_key_be_chosen`, `a_failed_first_sign_in_says_the_key_stays_in_use`
   - launch stops: `an_ended_sign_in_or_one_without_plan_usage_stops_launch_and_never_uses_the_key`, `the_launch_stop_offers_the_key_only_when_one_is_present`, `auth_chatgpt_without_a_sign_in_stops_launch_and_picks_no_other_sidekick`, `plan_access_with_any_base_url_set_refuses_to_launch`, `a_plan_lead_with_no_known_context_window_stops_launch_unless_compaction_is_off`, `a_model_the_plan_does_not_list_stops_launch_with_the_list`
   - store: `fusor_login_opens_the_store_and_migrates_it`, `a_schema_2_store_migrates_to_3_and_its_log_reads_unchanged`
   - what shows: `claude_by_key_pairs_with_a_plan_sidekick`, `the_destinations_line_names_the_access`, `no_tool_environment_carries_a_token`, `an_unattended_run_does_not_mark_the_notice_shown`
6. **Sign-in and sign-out from the chat** (section 10), and the `sign in` of prompt (a). Files: `fusor-tui/src/{commands,app,render,quit,lib}.rs` and a new `fusor-tui/src/signin.rs` for the rows; `fusor-code/src/{tui_cmd,launch}.rs`; `fusor-code/src/chatgpt/flow.rs`; README. `quit::After` gains `Relaunch` beside `Clear` and `Resume`, holding the access and the account the row named and the models the relaunch carries; `next` in `tui_cmd.rs` turns it into `Target::Id` of the session that ended. `launch.rs` gains the dry run of the launch checks, the models a relaunch passes, and the stop when a relaunch would resolve to another access or account. In `flow.rs` the wait takes a cancel and reports the callback's arrival, and a sign-in can be given the account to expect. `Controls` gains the hooks for sign-in, sign-out, status, cancel and the launch checks. No new dependency.
   - the rules: `login_in_a_chat_signs_in_while_the_lead_works_and_changes_no_access_until_a_launch`, `a_relaunch_resumes_the_same_session_under_the_plan`, `the_relaunch_is_offered_only_when_the_launch_would_start_and_would_use_the_plan`, `a_setting_or_flag_for_the_key_gets_no_relaunch_offer`, `the_lead_cannot_run_login_or_logout`
   - the relaunch: `a_relaunch_keeps_the_lead_in_use_and_a_session_only_sidekick`, `the_row_names_a_sidekick_the_relaunch_would_change`, `a_relaunch_that_would_resolve_to_another_access_or_account_does_not_start`
   - stale rows: `a_row_is_withdrawn_when_the_record_no_longer_matches_it`, `login_after_logout_signs_in_and_brings_back_no_row`, `a_sign_in_ended_prompt_is_withdrawn_when_another_terminal_signed_in_again_and_delegation_reopens`, `a_stale_sign_in_ended_prompt_reopens_nothing_after_the_key_was_chosen_at_the_plan_limit`, `a_stale_sign_in_ended_prompt_gives_way_to_the_other_account_row`, `plan_requests_stopped_by_logout_resume_when_login_finds_the_launch_account_signed_in_again`, `no_key_on_a_row_can_launch_a_session_on_the_metered_key` (a switch, `not now`, `/logout`, `/login`, then `r`)
   - what it finds: `login_while_signed_in_opens_no_browser_and_says_who`, `a_second_login_prints_the_url_again_and_starts_no_second_listener`, `login_finds_a_sign_in_made_in_another_terminal`, `login_status_names_the_access_in_use`, `a_plan_session_signs_in_again_after_a_sign_out_for_its_launch_account_only`, `a_key_session_with_an_ended_record_signs_in_again_for_its_account`
   - the forms: `login_reconsent_asks_for_consent`, `login_no_browser_prints_the_url_and_runs_no_opener`, `login_device_in_the_chat_says_it_is_not_available_and_contacts_nothing`, `an_unknown_form_lists_the_forms_and_does_nothing`, `switch_and_reconsent_start_no_second_sign_in`
   - the plan limit: `after_the_key_was_chosen_at_the_plan_limit_login_texts_say_the_key`, `a_sign_in_after_the_key_was_chosen_leaves_the_session_on_the_key_and_reopens_nothing`
   - the prompt: `a_sign_in_ended_prompt_signs_in_from_the_chat_and_reopens_delegation`, `a_declined_or_failed_sign_in_leaves_the_lead_working_alone`, `the_sign_in_url_reaches_neither_the_log_nor_the_lead`
   - the account: `the_chat_stores_a_new_account_only_after_y`, `login_switch_in_a_plan_session_stops_its_plan_requests_and_offers_the_relaunch`, `login_switch_warns_about_every_session_on_the_account`, `a_record_for_another_account_offers_the_relaunch_not_a_sign_in`
   - ending early: `login_cancel_or_a_timeout_before_the_browser_returns_stores_nothing`, `login_cancel_after_the_browser_returns_is_refused_and_the_sign_in_completes`, `clear_or_resume_during_the_wait_cancels_the_sign_in_first`, `the_end_of_the_session_at_the_question_revokes_and_stores_nothing`, `a_revocation_not_confirmed_in_ten_seconds_is_reported_as_unconfirmed`, `a_launch_after_clear_waits_for_a_sign_in_that_is_finishing`, `no_launch_in_the_same_process_reads_the_record_while_a_sign_in_may_still_write_it` (`/clear`, `/resume` and the relaunch, with the exchange, the key fetch and the lock each held past ten seconds), `a_sign_in_not_settled_in_two_minutes_stops_the_next_launch_and_says_what_to_do`, `a_revocation_still_running_holds_the_next_launch_ten_seconds_and_no_longer`, `a_quit_keeps_the_ten_second_wait_and_launches_nothing`, `a_launch_after_clear_waits_for_a_sign_out_that_is_finishing`, `login_or_logout_during_a_sign_out_is_refused_until_it_is_done`
   - keys: `no_key_typed_during_the_wait_answers_a_sign_in_row`, `a_letter_pressed_too_early_is_swallowed_and_does_not_reach_the_draft`, `a_row_that_replaces_another_needs_its_own_tab`, `enter_and_esc_never_confirm_yes_relaunch_or_sign_out`, `a_sign_in_row_waits_under_an_approval_prompt`
   - sign-out: `logout_in_a_plan_session_asks_first_then_stops_plan_requests_and_never_uses_the_key`, `the_logout_question_names_the_metered_key_for_new_sessions_clear_and_resume`, `logout_with_a_sign_in_in_progress_is_refused_with_the_text_for_its_stage`, `logout_raises_no_sign_in_prompt_and_offers_no_relaunch`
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
9. Steps 1 to 5 are built without waiting for OpenAI: Fusor is open-source and the terms apply. (Step 6 was added and step 7 parked on 2026-12-16; only step 7 waits for OpenAI.)

## Decided by the owner, 2026-12-16

In the owner's words: "Let's add a /login, that's how most users expect to do it. The device code flow is a nice touch."

1. `/login` in the chat (section 10; step 6).
2. The device-code flow is "a nice touch" (section 11).

Those words cover nothing else.

## Proposed with this amendment, awaiting the owner

1. `/logout` in the chat: it asks first in a session on the plan, never moves the session to a key and offers no relaunch (section 10).
2. `/login status`, with a last line that names the session's access (section 10).
3. `/login switch`, allowed in a session on the plan, where it stops plan requests in every session on the old account until each relaunches (section 10).
4. `/login reconsent` (section 10).
5. `/login cancel`, honoured only until the browser returns and refused afterwards (section 10).
6. `/login no-browser`, which prints the URL and runs no opener, for a shared machine (sections 1 and 10).
7. The account question before a first sign-in or a change of account is stored, for `fusor login`, `fusor setup` and `/login`; the email is shown plainly only when OpenAI marks it verified (section 2).
8. `fusor login` stops before the browser when it would have to ask and has no terminal (section 2).
9. The opener is not run over SSH or without a display, and never gets the terminal, for the command as for the chat (section 1).
10. The port-forward route over SSH is named beside the documented move-the-file route (section 1).
11. A sign-in from the chat changes nothing until a launch; the chat offers a relaunch that resumes the same session with the lead in use (section 10).
12. A row is withdrawn when the record no longer matches it, as is the re-sign-in prompt when another terminal has signed in again, and a relaunch that would resolve to another access or account does not start (section 10).
13. Section 7's row for a record that now holds another account changed from "sign in again" to the other-account relaunch row (sections 7 and 10).
14. The re-sign-in prompt's `sign in` is built in step 6, and steps 5 and 6 ship in one release (build order).
15. `fusor login --device` and `/login device` exist only to explain that the sign-in is not available and what to do instead (section 11).
16. The device-code sign-in is parked, and its build condition: discovery lists the endpoint and the grant, and OpenAI permits it for apps registered as Fusor is (section 11).
17. Section 11's points fixed in advance: endpoints from discovery only; the verification URL from the response and only `https` on the issuer's host; the code never logged and learned by the scanner; the account question on every device sign-in; its stated limit; the screen's warning; polling by the server's interval.
18. A launch in the same process (`/clear`, `/resume`, the relaunch) waits up to two minutes for a sign-in or sign-out of this process that may still write the record, and does not start when that cannot be confirmed; a revocation holds it ten seconds at most (section 10).
