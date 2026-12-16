# ChatGPT sign-in, step 3: provider mode and the two error classes

**Spec:** `docs/specs/2026-12-15-chatgpt-sign-in.md`, build order step 3, with sections 2 ("Refresh", "A record changed under a running process"), 3 ("Two processes"), 4, 5, 6 ("List"), 7 (the two classes) and 9.
**Earlier plans:** `docs/plans/2026-12-15-chatgpt-sign-in-step-1.md` and `-step-2.md`. Steps 1 and 2 are merged. Where the merged code differs from those plans, the code wins.
**Base commit:** `f2ba4ab` on `main`. Every file and line reference below was read at that commit.
**Shape:** four pull requests, 3a to 3d, built in that order. Each builds and passes alone. Each has its own base, files, tasks, tests, commands, out-of-scope list and reviewer list below, so each can be handed to a builder alone.

| Part | What it adds | Tasks | Base | Code | Tests | Total, with the usual overrun |
|---|---|---|---|---|---|---|
| 3a | The two classes, their hints, the plan error table, the plan request body, the model list in both shapes. No network code. | 3a.1 to 3a.5 | `f2ba4ab` | about 250 | about 500 | about 750, up to 1,000 |
| 3b | Plan mode in the OpenAI provider: the token source trait, the fixed host, the 401 retry, the stream under plan access | 3b.1 to 3b.3 | `main` after 3a merges | about 350 | about 800 | about 1,150, up to 1,300 |
| 3c | The token source in `fusor-code`: one refresh at a time, the cool-down after a failed refresh, and `plan_openai` | 3c.1 and 3c.2 | `main` after 3b merges | about 230 | about 800 | about 1,030, up to 1,300 |
| 3d | The scanner test, the drain before shutdown, the launch field, the two call sites and the guard test | 3d.1 and 3d.2 | `main` after 3c merges | about 100 | about 330 | about 430, up to 600 |

**Where the sizes come from.** The count of step 3 is about 3,360 changed lines, tests included. The first version of this plan said 2,200. It counted each test at too few lines.

- **How the tests are counted now.** A test that starts a mock server takes 35 to 50 lines in this repository. 3b has 14 such tests and 4 unit tests, a scripted source and its helpers. 3c has 14 tests on the fake issuer, a new fake of the Responses endpoint and the shared set-up. 3d has 7 tests. The test columns use those counts.
- **The last column.** Earlier parts of this work came in 30 to 50 per cent over their first counts. The counts above already hold the larger test size, so less of that is left. For 3a and 3d the last column adds about a third. For 3b and 3c it is the stop itself: either may reach it.
- **The stop.** No pull request should pass about 1,300 changed lines. A builder whose part passes 1,300 stops and reports; the builder does not trim tests to fit. The cut that would then be taken is named here, so the report can be short: 3b before Task 3b.3, and 3c between Tasks 3c.1 and 3c.2. Neither cut is made in advance; the lead decides when a builder reports.
- **Why 3d is its own part** (decided by the lead, 2026-12-16). The source and `plan_openai` build and pass alone, because nothing reaches them. The drain, the launch field and the two call sites touch the files every launch uses, and are small. Split, neither part needs a round trip for size.

**The seams.** 3a is pure functions: nothing in it sends a request. 3b sends plan requests, with a scripted token source in its tests. 3c supplies the real source and joins it to the sign-in record. 3d drains that source before shutdown and gives the launch a field to hold it.

**Where each spec test lives.** The spec names eight tests for step 3. Each is placed once, except the hint test, which must be two tests of one name (correction 11).

| Spec test | Part | Task | File |
|---|---|---|---|
| `api_key_request_bytes_are_unchanged` | 3a | 3a.3 | `crates/fusor-provider/tests/openai_key_pin.rs` |
| `plan_request_bytes_match_the_golden_file` | 3a | 3a.4 | `crates/fusor-provider/tests/openai.rs` |
| `the_model_list_reads_both_shapes` | 3a | 3a.5 | `crates/fusor-provider/tests/check.rs` |
| `each_new_class_has_a_hint_and_a_panel_text_and_the_static_hint_names_no_key` | 3a | 3a.1 | `crates/fusor-code/src/output.rs` and `crates/fusor-tui/src/panel/tests.rs` |
| `the_plan_client_follows_no_redirect` | 3b | 3b.2 | `crates/fusor-provider/tests/openai_plan.rs` |
| `a_plan_limit_even_mid_stream_is_a_plan_limit_and_is_not_retried` | 3b | 3b.3 | `crates/fusor-provider/tests/openai_plan.rs` |
| `a_401_refreshes_once_then_pauses_as_sign_in_ended` | 3c | 3c.2 | `crates/fusor-code/src/chatgpt/source.rs` |
| `a_record_changed_by_another_process_pauses_the_session` | 3c | 3c.2 | `crates/fusor-code/src/chatgpt/source.rs` |

> **Execution.** The builder has this plan, the spec and the repository. The builder has no network, cannot commit, and cannot run a test that starts a child process. No test in this step does: every test talks only to servers it starts itself, in its own process, on `127.0.0.1`. If the builder's sandbox refuses even a loopback socket, the builder says so and leaves those tests to the integrator ("verification", in each part).

## Spec corrections needed

Each was checked against the code at the base commit. The lead ruled on the open ones on 2026-12-16; each of those says so.

1. **Step 3 needs more files than the spec lists.** The spec lists `openai/{mod,request}.rs`, `errors.rs`, `provider.rs`, `event.rs`, `output.rs` and `panel.rs`. This plan also changes `openai/sse.rs` (a mid-stream failure is classified there, `sse.rs:176-182`) and `cache.rs`. It adds one argument to the model-list call in `anthropic/mod.rs` and `openrouter/mod.rs`. It adds `openai/plan.rs` in the provider crate and `chatgpt/source.rs` in `fusor-code`. It adds one read-only function to `chatgpt/refresh.rs` (the cool-down needs it). It adds one always-empty field to `launch.rs` and a few lines to `headless.rs` and `tui_cmd.rs` (the drain). It adds one line to `crates/fusor-code/Cargo.toml` and one to `Cargo.lock`.
2. **Three exhaustive matches break, not two.** A trial build at the base commit with the two classes added stopped at exactly three places: `retry_action` (`crates/fusor-provider/src/errors.rs:26`), `pause_hint` (`crates/fusor-code/src/output.rs:80`) and `pause_text` (`crates/fusor-tui/src/panel.rs:179`). The spec's "two" are the last two; the first is in a file it lists. Every other match on a class has a catch-all arm.
3. **The provider is not built from a public `OpenAiAuth` enum.** Section 5 says `OpenAiAuth::ApiKey(key)` or `OpenAiAuth::Plan(source)`. This plan keeps `OpenAiProvider::new(base_url, api_key)` as it is and adds `OpenAiProvider::plan(source)`, which takes no URL. A public value that pairs a source with a caller's base URL would be a way to send a plan token to a gateway (decision D2).
4. **The spec does not say how tools are "grouped".** Section 5 says function tools are "grouped as the models-and-inference page requires". Neither the spec nor the protocol facts recorded in the step 2 plan give the form. This plan sends the same flat function tools the key path sends, and marks the grouping "to verify on the first live run" (decision D5; "Needs the integrator first", cell 1). Decided by the lead, 2026-12-16.
5. **"A lead and its sidekicks share one provider behind an async mutex" (section 3).** They do share one provider: sidekick sessions are built in the lead's process and take the provider from the same map (`crates/fusor-supervisor/src/supervisor.rs:1937-1940`). The mutex in this plan is inside the token source and guards only the refresh. A mutex around the provider would send one model request at a time.
6. **"Then pauses with today's class" is not what today's code does (section 2).** A transient class (`Overloaded`, `Dropped`) is retried with backoff (`errors.rs:27`). When the retries run out, the turn ends as `Failed`, not `Paused` (`crates/fusor-agent/src/session.rs:2324-2330`). Step 3 does not change that: a refresh that keeps failing, and a 503 that keeps coming, end the turn as failed, as they do for a key today. Decided by the lead, 2026-12-16. Making them pause is left to step 4, which changes the session.
7. **Two documented codes are not `subscription_sharing_*` and so fall under the 403 rule.** Section 2 says a 403 with no `subscription_sharing_*` code pauses with `sign_in_ended`. `chatpass_v2_scope_not_authorized` and `chatpass_v2_invalid_authorization_context` are 403s of that kind. This plan follows the rule as written: both are `sign_in_ended`.
8. **A refusal that is not a limit and not a sign-in problem has no class of its own.** Section 8 says an unknown `subscription_sharing_*` code shows "the code, and use an API key". The spec adds only two classes and forbids `Auth`. This plan maps such a refusal to `Invalid`, which fails the turn, and keeps the cleaned code in the error's text (decision D7; decided by the lead, 2026-12-16). The sentence about the key is left to step 5, which adds the flag it names.
9. **"Success is `response.completed` only" (section 5).** Today `response.incomplete` is a finished response with usage and a stop reason (`sse.rs:162-175`). This plan keeps that under plan access: with no `max_output_tokens` sent, the server's ceiling can still cut an answer, and that is a truncated turn, not an error (decision D8).
10. **Two things section 5 asks of the log are not the provider's to write.** "The log records `max_tokens: null`" and "the cache tier is recorded as `auto`": the session writes `RequestMeta` (`session.rs:2145-2152`), and step 3 does not touch `fusor-agent`. Step 3 does the provider's half: under plan access, cache writes in usage are filed under `auto`. Step 4 does the log's half, when the session can read the access per request.
11. **The hint test must be two tests.** `pause_text` is private to `fusor-tui`'s private `panel` module (`crates/fusor-tui/src/lib.rs:18`), and `pause_hint` is in the `fusor` binary. One test cannot reach both. Each crate gets a test of the spec's name.
12. **`Scanner::learn` takes a name, and refresh already calls it.** Section 4 says the token source calls `learn(value)`. The merged method is `learn(name, value)` (`crates/fusor-secrets/src/lib.rs:172`), and the merged refresh learns the stored and the new tokens itself (`chatgpt/refresh.rs:120-121`; `chatgpt/token.rs`). The source learns the access token once more before it hands it out, so the rule can be read in one place.
13. **The model list returns slugs only.** Section 6 says Fusor "shows `display_name`". `Provider::check` returns ids (`provider.rs:90-92`). Step 3 reads both shapes and returns the slugs whose `visibility` is `list`. Step 5 adds the display names, when it has a place to show them.
14. **The mock is not passed to an ordinary constructor (section 9).** The plan-mode constructor that takes a URL exists only under the provider crate's `test-util` feature, and accepts only `http://127.0.0.1:<port>` (decision D2). A release build does not contain it.

## Needs the integrator first

1. **No crate needs fetching.** 3c adds `async-trait` as a direct dependency of `fusor-code`. It is in `Cargo.lock` already (version 0.1.92, a workspace dependency at `Cargo.toml:14`), and `fusor-provider` uses it. Checked by trial at the base commit: the edit adds one line, `"async-trait",`, to the `fusor-code` entry of `Cargo.lock`, downloads nothing, and `cargo metadata --offline --locked` then exits 0. See "Dependencies".
2. **Three protocol points the pages, as recorded, do not settle.** Nothing here blocks the builder: each has a default. The three defaults were decided by the lead, 2026-12-16. The first live run settles them. Nobody fetches a page for this step.

   | # | Point | Default in this plan | Where it lives |
   |---|---|---|---|
   | 1 | How function tools must be grouped under plan access | Flat, as the key path sends them | `request.rs`, the plan golden file |
   | 2 | Any header a plan request must carry beyond the bearer token | None | `openai/plan.rs` |
   | 3 | Where a `subscription_sharing_*` code sits in an error body | The three places read today (`error.code`, `response.error.code`, top-level `code`; `errors.rs:193-204`), then `error.type` | `errors.rs` |

## Protocol facts this step relies on

From OpenAI's pages as read on 2026-12-15 and recorded for this work. The project lead has not re-checked them. A row marked **to verify** holds something the pages, as recorded, do not state.

| Fact | Value | Source |
|---|---|---|
| Endpoints | `POST https://api.openai.com/v1/responses` and `GET https://api.openai.com/v1/models`. Never ChatGPT's backend. | pages; spec "Scope" |
| Credential | The access token of the sign-in, as a bearer token | pages; spec 5 |
| Other headers | None recorded | **to verify** |
| Body | The Responses body the key path sends, less what "The request under plan access" lists | spec 5 |
| `max_output_tokens` | Refused | spec 5 |
| `prompt_cache_key`, `prompt_cache_options`, `reasoning.effort`, `include` | Neither allowed nor refused | spec 5: **to verify** |
| Native `apply_patch` tool | Unsupported; sent as a function tool of the same name | spec 5. That its calls come back as function calls of that name: **to verify** |
| `subscription_sharing_user_not_eligible` | 403 | pages |
| `subscription_sharing_usage_limit_exceeded` | 429, and as a mid-stream `response.failed` | pages |
| `subscription_sharing_usage_unavailable` | 503, and as a mid-stream `response.failed` | pages |
| `subscription_sharing_unsupported_capability` | 400 | pages |
| `subscription_sharing_route_not_supported` | 403 | pages |
| `subscription_sharing_invalid_user` | 401 | pages |
| `chatpass_v2_scope_not_authorized`, `chatpass_v2_invalid_authorization_context` | 403 | pages |
| `subscription_sharing_user_unavailable` | 503 | pages |
| A failure before a stream opens | May carry a body of the form `{"detail": "..."}` with 401, 403 or 503 | pages |
| Where a code sits in a body | Not recorded | **to verify** (cell 3) |
| Model list under plan access | `{"models": [{"slug", "display_name", "visibility"}]}` | spec 6: **to verify** |
| What a person is shown | "Using ChatGPT plan" and a "Manage usage" link | pages. Steps 4 and 5 show them; step 3 shows nothing |

## The central design

### What crosses the crate boundary

Refresh lives in `fusor-code` (`chatgpt/refresh.rs`). The provider lives in `fusor-provider`, which cannot depend on `fusor-code`. So the provider crate defines a trait, and `fusor-code` implements it.

```rust
// crates/fusor-provider/src/openai/plan.rs
/// Why the source has no token to give. It holds no text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStop {
    /// The sign-in cannot be used: the session pauses.
    SignInEnded,
    /// No token for now: the request is retried as a dropped one.
    Unavailable,
}

#[async_trait]
pub trait PlanTokenSource: Send + Sync {
    /// The token for the next request. Called before every request.
    async fn current(&self) -> Result<SecretString, PlanStop>;
    /// A token to replace one the API just answered with a 401.
    async fn replace(&self, rejected: &SecretString) -> Result<SecretString, PlanStop>;
}
```

That is all that crosses. Into the provider crate goes one opaque `secrecy::SecretString` per call. Out of it goes the rejected one. No record type, token type, issuer type, account, client ID, expiry or refresh token enters `fusor-provider`. The expiry stays in `fusor-code`: the provider has no use for it, because the source decides when a token is due (decision D1).

### How a plan request gets its token

In `OpenAiProvider`, under plan access, for `stream` and for `check`:

1. Build the body (for `stream`).
2. Call `source.current()`. `SignInEnded` returns a `ProviderError` of class `SignInEnded`. `Unavailable` returns one of class `Dropped`. Nothing is sent in either case.
3. Send the request with that token.
4. On a 401, whatever its body: drop the answer, call `source.replace(&token)`, and send the same request once more with the token it returns. A stop from `replace` is mapped as in step 2.
5. On a second 401: read its body and return class `SignInEnded`. The message keeps the body's code when it is a recognised one ("The error text under plan access"). The source is not asked again. The record is left alone.
6. Any other answer is classified by the plan table of 3a.

`current()` maps to `refresh(ctx, launch_sub, Why::Due)` and `replace()` to `refresh(ctx, launch_sub, Why::Rejected(token))` (`refresh.rs:150-156`, `17-20`). The one exception is the cool-down below: for 45 seconds after a refresh that failed for now, `current()` reads the record and sends no refresh request. An `Ok` from refresh is "the record's token", not "a fresh token": it may have expired when the issuer's earliest-refresh time has not come (`refresh.rs:147-149`). That is why step 4 exists. Nothing in the source or the provider treats an `Ok` as proof the token works.

`Dropped` is retried with backoff by the retry driver that already wraps every request (`crates/fusor-provider/src/retry.rs:181-219`; `errors.rs:27`). Each retry calls `current()` again, so a refresh that failed for now is tried again and clears nothing, as section 2 asks. While the stored token has not expired there is nothing to retry: `current()` hands that token out.

### Where the source lives, and one refresh at a time

`crates/fusor-code/src/chatgpt/source.rs` holds `PlanSource`, a cheap clone around one shared state:

- the `~/.fusor` directory, an `Arc<IssuerClient>`, a `Scanner`, and the account's `sub` as loaded at launch;
- **a gate:** one `tokio::sync::Mutex<()>`;
- **the tasks:** one `std::sync::Mutex` around a small struct that holds the list of handles, `Vec<JoinHandle<()>>`, and the closed flag. The two are under one mutex so that "is it closed?" and "add my handle" are one step (3c builds the list; 3d adds the flag);
- **the cool-down:** the time before which `current()` sends no refresh request, and its length, 45 seconds;
- the last cause of a stop (for step 4).

Every `current()` and `replace()` does this:

1. Take the tasks mutex. If the source is closed, return `Unavailable`. Otherwise drop the finished handles, spawn one task and push its handle, all before the mutex is released. A drain can therefore never find the list empty while a caller is between the check and the push.
2. In the task: take the gate. Then read the closed flag again; if it is set, answer `Unavailable` and end, with no call to refresh. A task that was waiting at the gate when the drain began starts no refresh.
3. Still in the task: get the token ("The cool-down" below; outside a cool-down this is one call to `refresh_with_tail`, `refresh.rs:162-168`); release the gate; send the result to the caller over a one-shot channel; then wait for the tail handle, if there is one.
4. The caller waits for the result. A caller that is dropped loses nothing: the task goes on, and its handle is in the list.

**Why the gate.** The record lock already makes two processes send one refresh (`refresh.rs:211-224`). But a caller waits for that lock on a blocking thread, polling for up to 45 seconds (`store.rs:24`, `331`). With a lead and several sidekick sessions in one process, each would hold a blocking thread. With the gate, one caller runs the refresh. The others wait on the async mutex. When they get it, their own call to refresh reads the record with no lock (`refresh.rs:207`), finds the new token, and returns with no request and no file lock. That holds when the refresh succeeded. When it failed for now, nothing was written, and the cool-down is what stops each waiting caller from sending its own request.

**Why a task per call.** `refresh_with_tail` returns the tail handle only when it returns. A caller that is dropped while it waits (a cancelled turn) would lose the handle, and the detached task would then be owned by nobody. With the call inside a task the source owns, a dropped caller cannot orphan it. The cost is one spawn and two small file reads per model request (the second is the cool-down's check, below); the spec asks for a read before every request (section 2, "A record changed under a running process").

**The record is re-read before each request.** Refresh's first step is a plain load and check against the launch account (`refresh.rs:207`, `79-127`). So `current()` before every request is the spec's re-read: a sign-out elsewhere, a switch of account, or plan usage withdrawn stops the next request with `sign_in_ended`. During a cool-down the read is `stored`'s, with the same check.

**The cool-down** (D16; decided by the lead, 2026-12-16).

- **The fault it closes.** Refresh hides one kind of failure. When a refresh made ahead of expiry fails for now and the stored token has not expired, refresh returns that token as an `Ok` (`refresh.rs:180-191`). Nothing is written. So the next caller at the gate finds the token still due and sends its own refresh request. With an issuer that hangs, the k-th of N waiting callers waits about k times 30 seconds for a token that was valid all along. With an issuer that answers 5xx at once, every model request in the last five minutes of a token sends the refresh token again, with no backoff.
- **The rule.** After a refresh that failed for now, `current()` hands out the stored access token, while it has not expired, for 45 seconds without another refresh request. `COOL_DOWN` in `source.rs` is 45 seconds.
- **The read-only entry it needs.** `refresh.rs` gains `pub(crate) fn stored(ctx: &Ctx<'_>, launch_sub: &str) -> Result<Stored, RefreshError>` and `pub(crate) struct Stored { pub(crate) unexpired: Option<Access>, pub(crate) due: bool }`.
  - It does a plain `store::load` and `Current::check`, the load and check refresh itself starts with.
  - `unexpired` is the record's access token and its expiry when the expiry is after now, the filter of `refresh.rs:186`. `due` is true when refresh's own rule would refresh it now (`usable` with `Why::Due` gives nothing, `refresh.rs:129-143`).
  - It takes no lock, makes no discovery and no request, writes nothing and cannot end a sign-in. It names no state of the record. `Stored` and `Access` stay `pub(crate)`: the trait still passes only a `SecretString`.
- **How the task uses it,** for `current()` only:
  1. If a cool-down is running: call `stored`. An error is mapped as a refresh error is, so a record that changed still stops the request. An `unexpired` token is handed out, with no call to refresh. With no unexpired token, go on to 2.
  2. Call `refresh_with_tail` with `Why::Due`. `Err(Transient)` starts a cool-down. After an `Ok`, call `stored` once: when `due` is still true, the refresh was wanted and did not happen, so it failed for now; start a cool-down. An error from this second read is ignored: the answer is already in hand, and the next request reads the record again.
- **The 401 path is not affected.** `replace()` never reads the cool-down and never starts one. A token the API rejected is refreshed at once, cool-down or not.
- **What it does not cover.** With a stored token that has expired there is nothing to hand out. Each request then tries the refresh, gets `Unavailable`, and is retried with backoff by the retry driver, as before.
- **What a person sees.** Nothing. The requests go on with the stored token. The refresh is tried again by the first request after the 45 seconds.

**Separate Fusor processes** (two terminals) each have their own source. The record lock serialises them, as step 2 built it.

### A sidekick session gets the same source

Nothing in `fusor-supervisor` changes. The launch puts each provider in a `Providers` map (`launch.rs:471`, `525-536`) and hands a clone to the supervisor (`launch.rs:615`; `supervisor.rs:113`). The supervisor wraps each entry once more in the scanning wrapper (`supervisor.rs:597-605`) and gives every sidekick session the entry for its model's provider (`supervisor.rs:1937-1940`). The map holds `Arc<dyn Provider>`, so the lead and every sidekick session reach the same `OpenAiProvider`, which holds the same `Arc<dyn PlanTokenSource>`, which holds the same gate. Task 3c.2 tests this.

### The drain before shutdown

A graceful exit shuts the runtime down with a five-second limit (`headless.rs:491`, `tui_cmd.rs:102`). That cancels a task that is still running. If the issuer has already rotated the token and the task is cancelled before it writes, the new token is neither written nor revoked, and the next refresh ends the sign-in. So the source's tasks are drained first.

- `PlanSource::drain(limit) -> bool`: under the tasks mutex, set the closed flag and take the list; then, within `limit`, wait for every handle taken. Take the list again until it is empty. True when all ended in time.
- **No refresh starts after the drain began.** A new caller finds the flag under the mutex (step 1 above). A task already waiting at the gate finds it when it gets the gate (step 2). Only a refresh that was already inside `refresh_with_tail` goes on.
- `chatgpt::source::DRAIN_WAIT` is 35 seconds (D10; decided by the lead, 2026-12-16). That is a refresh request's 30-second timeout (`chatgpt/issuer.rs:139`) and five seconds for the write. A best-effort revocation still running after that is abandoned.
- With nothing in flight, the drain returns at once. That is every ordinary exit.
- **A drain that has to wait says so.** When the drain has waited more than one second, one line goes to stderr: `fusor: waiting up to 35 seconds for a ChatGPT sign-in refresh to finish; a second interrupt now may end the sign-in`. Without it the process would sit silent and invite a second Ctrl+C.
- **A drain that gives up says so.** One line to stderr: `fusor: a ChatGPT sign-in refresh did not finish in time; if the sign-in has ended, run fusor login`. The words are true at an exit and also on `/clear` and `/resume`, where nothing exits.
- `Launch` gains `plan: Option<PlanSource>` (`launch.rs:136`). Step 3 always sets it to `None`. Step 5 sets it.
- **Unattended:** `headless::run` takes the source out of the launch before `drive`, and drains it after `drive` returns, inside the same `block_on`, before `shutdown_timeout` (`headless.rs:485-491`).
- **Chat:** `chat` clones the source out of the launch before the launch is moved into the terminal session, and drains it before it returns (`tui_cmd.rs:205-304`). Each `/clear` or `/resume` is a new launch with a new source (`tui_cmd.rs:73-100`), so each chat drains its own, and the last one is drained before `shutdown_timeout` (`tui_cmd.rs:102`). On `/clear` and `/resume` the next session starts when the drain ends, so it can start up to 35 seconds late.

**Accepted losses.** In each case the issuer may have rotated the token while this process neither wrote nor revoked the new one. The person then sees this: the next refresh may end the sign-in, and they run `fusor login` again.

- **A process that is killed, or that panics,** drains nothing. Spec section 3 already accepts that loss.
- **A second interrupt.** A second SIGINT or SIGTERM exits the process at once with code 130 (`headless.rs:1184-1187`, `1203-1206`; installed for both modes at `launch.rs:520`). It skips the drain. The waiting line above is the warning.
- **A refresh still waiting when the drain gives up.** The 35 seconds cover the request and the write. Inside `refresh_with_tail` two waits come before the request: the first discovery, up to 30 seconds (`issuer.rs:139`), and the wait for the file lock, up to 45 seconds (`store.rs:24`). A refresh that was in one of them when the drain began can send its request late and still be in flight when the drain gives up. The runtime then stops it within five seconds. The limit stays 35 seconds: an exit should not wait two minutes for a rare case.

### The one host

Under plan access the provider can send only to `https://api.openai.com`. Enforced in code, in `openai/plan.rs`:

- A private type `PlanOrigin` with private fields. It has one constructor, `PlanOrigin::openai()`, which takes no argument and holds the constant `https://api.openai.com`. The only other place that builds one is the gated test function below.
- `OpenAiProvider::plan(source)` takes no URL. It is the only public way to get plan access.
- Every plan URL is made by `PlanOrigin::url(&[segments])` with fixed segments: `v1`, `responses` or `v1`, `models`.
- One private function attaches the bearer header. It first checks `PlanOrigin::owns(&url)`: scheme, host and port equal the origin's, and no user name or password. It is the only place in the file that exposes the token.
- The plan client is built with `redirect(Policy::none())`, and with `https_only(true)` for the real origin. A 3xx answer is class `Dropped`: a transient error, as section 2 says.
- **For tests only:** `OpenAiProvider::plan_at_loopback(base, source)`, under `#[cfg(any(test, feature = "test-util"))]`. It calls the one gated function of `plan.rs`, `PlanAccess::at_loopback`, which panics unless `base` is `http://127.0.0.1:<port>` with no path. The `test-util` feature of `fusor-provider` already exists for tests of other crates (`crates/fusor-provider/Cargo.toml:25-27`), and is enabled only by dev-dependencies. Checked at the base commit: in a build of `fusor-code` without dev-dependencies, `fusor-provider` has no feature on.
- The setting `providers.openai.baseUrl` cannot reach any of this: no plan function takes it. And `plan_openai` (3c) refuses to build plan access at all while the setting is present, which is what step 5's launch stop will print (decision D3).
- A guard test, `the_plan_token_goes_only_to_api_openai_com` (Task 3b.1), pins the list above.

### Secrets

- **The scanner.** `plan_openai` (3c) takes the launch's scanner and returns the provider already inside the scanning wrapper, with that same scanner. The source keeps a clone of it; a clone shares the known set (`fusor-secrets/src/lib.rs:124-127`, `172-178`). So a token learned by a refresh is redacted at once by the wrapper, by the session (which gets the same scanner, `launch.rs:758`) and by the supervisor's wrappers (`launch.rs:637`). Task 3d.1 tests it.
- **When the scanner learns a token.** At the first use in this process: the first `current()` reads the record and learns the stored pair. Nothing is learned when the provider is built. A token rotated by another process is unknown here until the next plan request in this process reads the record. Until then this process would not redact it. The exposure is small: the sandbox and the file policy deny `~/.fusor`, so a tool cannot read the record.
- **Learned before use.** Refresh learns the stored tokens (`refresh.rs:120-121`) and `token::request` learns new ones. `stored` learns them by the same check. The source learns the access token again, under the name `chatgpt access token`, before it returns it.
- **Never logged.** `plan.rs` and `source.rs` have no logging call. `RequestMeta` carries no headers (`crates/fusor-protocol/src/event.rs:105-113`). The header value is marked sensitive, as the key's is today (`openai/mod.rs:110`).
- **Never in an error.** `PlanStop` holds nothing. A `ProviderError` made under plan access holds a fixed text and, at most, one cleaned code (below). It never holds a response body, a header value, the data of a stream event, or the text of a transport error, before a stream opens or inside one.
- **Never in a URL.** The URL is the origin and fixed segments.
- **Never in a body.** The scanning wrapper refuses a request whose body holds a known value (`crates/fusor-agent/src/scanning.rs:34-47`). After a refresh the new token is a known value.

### The error text under plan access

Today an OpenAI error keeps the response body as its message (`openai/mod.rs:142-148`; `sse.rs:176-178`), and the session logs that message, redacted (`session.rs:1152`). Under plan access no body text is kept. The message is one of these fixed forms:

- `ChatGPT plan request failed: <code>` when the body named a code, and `ChatGPT plan request failed` when it did not;
- `ChatGPT sign-in ended` for a stop from the source;
- for a second 401, `ChatGPT sign-in ended: <code>` when its body named a recognised code, and `ChatGPT sign-in ended` when it did not (D17; decided by the lead, 2026-12-16). The first live run's log then shows which 401 it got;
- `could not refresh the ChatGPT sign-in` for `Unavailable`;
- `the request to OpenAI failed` for a transport failure, and `OpenAI answered with a redirect` for a 3xx;
- `expected an event stream` for a success with another content type;
- inside a stream, `the stream from OpenAI was cut` for a transport error, and `OpenAI sent a stream event that could not be read` for an event that is not JSON. The key path keeps its two texts, which carry the error's own words (`sse.rs:150`, `255-258`).

`<code>` is kept only when it is 1 to 64 characters of `a-z`, `0-9` and `_`. Anything else becomes the fixed word `unknown`. This is the rule the sign-in module uses for token-endpoint codes (step 2, rule S3). A `detail` text is never kept.

A recognised code, for the second 401, is one the body named and that passes that rule. A code that fails the rule is not shown there at all, not even as `unknown`: the message is then the fixed text alone.

### The seams for steps 4 and 5

**What step 3 adds that nothing reaches yet:**

- the classes `SignInEnded` and `PlanLimit`, which no code produces outside plan access;
- `classify_openai_plan`, `build_plan_body`, `OpenAiProvider::plan`, the trait and `PlanStop`;
- `PlanSource`, `refresh::stored`, `plan_openai`, `PlanSource::cause()` and `Launch.plan`, which is always `None`.

**How it is tested without the commands:** against a local fake of the Responses endpoint and the merged fake issuer (`chatgpt/fake.rs`), through `plan_at_loopback` and a test-only entry of `plan_openai`.

**What stays unreachable until step 5:** no command, flag or setting selects plan access. `launch::prepare` never calls `plan_openai` (`launch.rs:525-536` builds every provider from a key, as today). `fusor setup` is unchanged. The dead-code allowance on `mod chatgpt;` stays (`crates/fusor-code/src/main.rs:5-6`). A guard test in 3d, `nothing_at_launch_builds_plan_access_yet`, pins this for every source file of `fusor-code` outside the sign-in module; step 5 removes it. Between the merges of 3c and 3d the pin is the reviewer's check 8 of 3c.

**For step 4:**

- The provider does not yet report its access. Step 4 adds that signal to the `Provider` trait, through the scanning wrapper, and the session then writes `billing`, the nullable `max_tokens` and the `auto` tier (correction 10).
- **Step 4 also forwards the check call through the wrapper.** `plan_openai` returns the provider inside the scanning wrapper, and the wrapper implements only `id` and `stream` (`crates/fusor-agent/src/scanning.rs:26-48`). So `check()` on what `plan_openai` returns gives the trait's default, `Ok(None)` (`provider.rs:90-92`), and the plan's model list cannot be reached through it. Step 3 does not touch `fusor-agent`. Step 4 edits the wrapper for the access signal, and adds a `check` that calls the inner provider's.
- **Step 4 decides whether an exhausted transient error pauses.** Under plan access it ends the turn as failed, as for a key today (correction 6).
- A failed plan attempt keeps its usage on the error, as a key's does (`sse.rs:179-180`). Step 4 marks it.
- `PlanSource::cause()` gives the reason for the last `sign_in_ended` as a closed value, taken from refresh's `Ended` reason and never from an error's text. Step 4's prompt reads it to choose `prompt=consent`.
- Step 4's `Supervisor::use_openai_key` replaces the OpenAI entry of the `Providers` map; the source is not involved.

**For step 5:**

- Call `plan_openai` in `launch::prepare` when plan access is selected, put the returned source in `Launch.plan`, print its `BaseUrlSet` error as the launch stop, add the key sentence to the texts, and remove the guard test.
- **The model list.** It cannot be reached through the scanning wrapper until step 4 has forwarded `check` (above). Step 5 needs the list at launch, at setup and at login, so it builds on that.
- **Two places with no drain.** Step 3 drains only where a `Launch` exists.
  - An error return in `launch::prepare` after `plan_openai` has no `Launch`, so nothing drains the source. Step 5 either builds the source last, after every step that can fail, or drains it on that return.
  - `fusor login` and `fusor setup` have no drain. If step 5 gives either a source (for the model list), it drains it before the command returns.

## The request under plan access

The same endpoint path and the same body builder as the key path, with these differences and no others. Task 3a.4 tests that the plan body equals the key body after exactly these edits.

| | Key path (today, unchanged) | Plan access |
|---|---|---|
| Host | `providers.openai.baseUrl`, else `https://api.openai.com` (`launch.rs:953-956`) | `https://api.openai.com` only |
| `Authorization` | `Bearer <key>` | `Bearer <access token>` |
| Other headers | `Content-Type: application/json` | The same. Nothing more (cell 2) |
| Redirects | Followed, the HTTP client's default | Never followed |
| `max_output_tokens` | Sent (`request.rs:203`) | Left out |
| `prompt_cache_key`, `prompt_cache_options` | Sent when set (`request.rs:211-216`) | Left out |
| `reasoning`, `include` | Sent for a reasoning model (`request.rs:207-210`) | The same |
| The `apply_patch` tool | `{"type": "apply_patch"}` (`request.rs:186-188`) | A function tool: `{"type": "function", "name": "apply_patch", "description", "parameters", "strict": false}`, from the tool's own description and schema, at the same place in the list |
| A saved `apply_patch` call | An `apply_patch_call` item (`request.rs:103-115`) | A `function_call` item, as any other tool call (`request.rs:127-141`) |
| Its result | An `apply_patch_call_output` item (`request.rs:116-126`) | A `function_call_output` item (`request.rs:142-150`) |
| Tool grouping | Flat | Flat (cell 1) |
| Cache writes in usage | Filed by the model's tiers | Filed under `auto` |
| `store`, `stream`, `instructions`, `input` otherwise, `model` | As today | The same |

**Never sent under plan access:** `previous_response_id`, a cookie, an organisation or project header, any ChatGPT account identifier, the refresh token, the ID token.

**To verify on the first live run:** whether a saved call that first arrived as a native `apply_patch_call` item (under a key) may be replayed as a `function_call` with that item's `id`. Step 3 sends the `id` as the generic arm does today. The spec's manual check already covers a session that moves between the two accesses.

## The plan error table

`classify_openai_plan(status, headers, body) -> PlanFailure { class, code }`, in `errors.rs`. `status` is `None` for a mid-stream `response.failed` or `error` event. The rules are tried in this order; the first that fits decides.

| # | When | Class | What happens (`retry_action`) |
|---|---|---|---|
| 1 | status 401, any body, `{"detail"}` included (so also `subscription_sharing_invalid_user`) | `SignInEnded` | Paused. The provider has already refreshed and retried once by then (3b). From the provider this row is reached only by a second 401: `send` takes the class and the code from it. |
| 2 | code `subscription_sharing_usage_limit_exceeded`, any other status or mid-stream | `PlanLimit` | Paused. Never retried. `retry-after` is not read. |
| 3 | code `subscription_sharing_usage_unavailable` or `subscription_sharing_user_unavailable`, any status or mid-stream | `Overloaded` | Transient: retried with backoff. |
| 4 | code `subscription_sharing_user_not_eligible`, `subscription_sharing_unsupported_capability` or `subscription_sharing_route_not_supported` | `Invalid` | Final: the turn fails. The code is in the message. Decided by the lead, 2026-12-16. |
| 5 | code `subscription_sharing_invalid_user` under another status | `SignInEnded` | Paused. |
| 6 | a code that starts `chatpass_v2_` | `SignInEnded` | Paused. |
| 7 | any other code that starts `subscription_sharing_` | `Overloaded` for a 5xx, else `Invalid` | Transient for a 5xx, else final, with the cleaned code in the message. Decided by the lead, 2026-12-16. |
| 8 | status 403 with none of the above (a `{"detail"}` body, or no body) | `SignInEnded` | Paused. |
| 9 | anything else | what `classify_openai` returns (`errors.rs:157-188`), with `Auth` replaced by `SignInEnded` | As today. So a `{"detail"}` body with 503 is `Overloaded`, and a plain 429 is a rate limit. |

No row returns `Auth`. `code` in the result is the cleaned code when the body named one.

## Dependencies

| Crate | Version in `Cargo.lock` | Why | Today |
|---|---|---|---|
| `async-trait` | 0.1.92 | `fusor-code` implements `PlanTokenSource`, an async trait. | Workspace dependency (`Cargo.toml:14`); used by `fusor-provider` (`crates/fusor-provider/Cargo.toml:11`). New direct dependency of `fusor-code`, in 3c (Task 3c.1). |

Nothing else is added. `secrecy`, `reqwest`, `tokio`, `url`, `wiremock` and `tempfile` are already dependencies of the crates that use them here (`crates/fusor-provider/Cargo.toml:10-33`; `crates/fusor-code/Cargo.toml:17-68`).

**The manifest edit (Task 3c.1)** and its check, offline:

```sh
cargo metadata --offline --format-version 1 > /dev/null   # rewrites Cargo.lock from the local cache
git diff --stat -- Cargo.lock                             # 1 insertion, 0 deletions
cargo metadata --offline --locked --format-version 1 > /dev/null   # exits 0
```

The inserted line is `"async-trait",` in the `fusor-code` entry. Any other change to `Cargo.lock` is a fault: stop and report.

## Decisions the spec leaves open

- **D1. Only a secret string crosses the crate boundary; no expiry.** Reason: the provider never needs the expiry, and every extra value is one more thing to keep out of errors and logs.
- **D2. `OpenAiProvider::plan(source)` takes no URL, and the test constructor is feature-gated and loopback-only.** Reason: a plan token must not be able to reach a gateway by any argument or setting.
- **D3. `plan_openai` refuses to build plan access while `providers.openai.baseUrl` is set.** The owner decided that the two together stop launch. Reason for doing it here: step 5 cannot then forget the check, and its message comes from one place.
- **D4. The refresh gate is inside the source.** Reason: correction 5.
- **D5. Tools are flat under plan access, as the key path sends them.** Decided by the lead, 2026-12-16; to verify on the first live run. Reason: the grouping is not recorded, and inventing a form is forbidden. The golden file is the one place to change.
- **D6. Any 401 gets the one refresh and retry, whatever its body.** Reason: section 2 says "a 401 on a model request", and a body cannot be trusted to say more.
- **D7. A sharing refusal that is neither a limit nor a sign-in problem is `Invalid`, with its cleaned code in the message.** That is `user_not_eligible`, `unsupported_capability`, `route_not_supported` and an unknown `subscription_sharing_` code. Decided by the lead, 2026-12-16. Reason: correction 8. `Invalid` fails the turn and prompts nobody; signing in again would not fix an ineligible plan or an unsupported field.
- **D8. `response.incomplete` is handled as today.** Reason: correction 9.
- **D9. A record that cannot be read while a session runs is `sign_in_ended`: the session pauses.** Decided by the lead, 2026-12-16. Refresh returns `Store(..)` for every store error but a lock that timed out (`refresh.rs:59-67`; `store.rs:88-92`), so this also covers a record the disk would not give up. Reason: such a record is not "signed in for the launch account", and `fusor login` then names the record's own remedy (spec section 8).
- **D10. The drain waits 35 seconds at most.** Decided by the lead, 2026-12-16. Reason: that covers the request and the write, which is what keeps the sign-in alive. A revocation can take about two minutes, and it is best effort (step 2, D12); an exit should not wait for it. What 35 seconds does not cover is listed under "Accepted losses".
- **D11. A closed source gives `Unavailable`, to a new caller and to a task that was waiting at the gate.** Reason: no refresh may start between the drain and the runtime's shutdown. The flag is read under the mutex that guards the handle list, and again inside the task after the gate.
- **D12. The plan model list is fetched with the same 401 rule as a request.** Reason: one rule for every plan call. Nothing reaches it through `plan_openai` until step 4 forwards `check` ("For step 4").
- **D13. No changelog entry and no document change in step 3.** Reason: nothing a person can reach changes; the spec puts the changelog in step 5.
- **D14. `api_key_request_bytes_are_unchanged` lives in its own test file.** Reason: a reviewer can then run it against the base commit's source, which has no plan function.
- **D15. The model reader takes the `models` shape only when the body has no `data` list, and only the OpenAI provider uses it.** The shared `list_ids` takes the reader as an argument. OpenAI's `check` passes the two-shape reader; Anthropic and OpenRouter pass today's reading. Reason: an answer in today's shape is read exactly as today, and the two providers this work does not concern read every answer as today.
- **D16. After a refresh that failed for now, the source hands out the stored, unexpired token for 45 seconds with no refresh request.** Decided by the lead, 2026-12-16. Reason: without it every request sends its own refresh while the issuer fails ("The cool-down"). A rejected token still refreshes at once.
- **D17. The second-401 message keeps a recognised code.** Decided by the lead, 2026-12-16. Reason: the first live run's log then shows which 401 came back.
- **D18. The two errors that can arise inside a plan stream have fixed texts.** Reason: "never the text of a transport error" is then true everywhere under plan access. Neither text could hold a token today; the rule is simply easier to check when it has no exception.
- **Two defaults for the first live run stand:** no header beyond the bearer token, and the code read from the places listed in cell 3. Decided by the lead, 2026-12-16.

---

# Part 3a: the classes, the plan error table, the plan body, the model list

**Base:** `f2ba4ab`. **Branch:** one, from `main`. **Estimate:** about 750 changed lines (about 250 of code, about 500 of tests), up to 1,000. **Needs from the integrator:** nothing.

## 3a files

| File | Change |
|---|---|
| `crates/fusor-protocol/src/event.rs` | `ErrorClass` (lines 29-42) gains `SignInEnded` and `PlanLimit`, after `Invalid`. |
| `crates/fusor-protocol/tests/serde.rs` | One test. |
| `crates/fusor-provider/src/errors.rs` | `retry_action` (25-35): both classes pause. New: `PlanFailure`, `classify_openai_plan`, the code constants. |
| `crates/fusor-provider/tests/errors.rs` | New tests. No existing test is edited. |
| `crates/fusor-code/src/output.rs` | `pause_hint` (79-89): two arms. A new `#[cfg(test)] mod tests` at the end of the file; it has none today. |
| `crates/fusor-tui/src/panel.rs` | `pause_text` (178-190): two arms. |
| `crates/fusor-tui/src/panel/tests.rs` | One test. |
| `crates/fusor-provider/src/openai/request.rs` | `Wire`; `build` takes it; `build_plan_body`. |
| `crates/fusor-provider/src/openai/mod.rs` | Line 35 re-exports `build_plan_body`. Line 128 passes `Wire::Key`. Line 171: `check` passes `model_ids`. Nothing else. |
| `crates/fusor-provider/src/cache.rs` | `RequestCache::provider_decided()`. |
| `crates/fusor-provider/src/provider.rs` | `data_ids` and `model_ids`; `list_ids` (117-167) takes the reader. |
| `crates/fusor-provider/src/anthropic/mod.rs`, `openrouter/mod.rs` | Lines 173, and 177 and 179: each `list_ids` call passes `data_ids`. One argument each; nothing else. |
| `crates/fusor-provider/tests/openai_key_pin.rs` | New. The key pin. |
| `crates/fusor-provider/tests/openai.rs` | Two tests. |
| `crates/fusor-provider/tests/check.rs` | One test, and one assertion added to each of two existing tests. |
| `crates/fusor-provider/tests/fixtures/openai/key_requests.jsonl`, `plan_requests.jsonl` | New. Two lines each. |

`crates/fusor-provider/tests/fixtures/cache_requests.jsonl`, `cache_prefixes.jsonl` and `fixtures/openai/request_body.json` do not change.

## 3a tasks

Each task, in every part: write the tests first and see them fail, then the code, then run the task's command. "Fails first" means the test does not compile or does not pass before the code is written. One test is a pin and passes from the start; its task says so.

### Task 3a.1: the two classes, their retry action and their texts

**Files:** `event.rs`, `errors.rs` (`retry_action` only), `output.rs`, `panel.rs`, and their tests.

**Change.**

- `ErrorClass::SignInEnded` and `ErrorClass::PlanLimit`. The enum's `rename_all = "snake_case"` (`event.rs:31`) gives the names `sign_in_ended` and `plan_limit`.
- `retry_action`: both join the `Pause` arm (`errors.rs:29-32`).
- `pause_hint`: `SignInEnded` gives `run fusor login`. `PlanLimit` gives `buy usage at https://chatgpt.com/settings/usage, or set sidekick.model`. These are the spec's words.
- `pause_text`: `SignInEnded` gives `ChatGPT sign-in ended`. `PlanLimit` gives `ChatGPT plan limit reached`.

Nothing else needs an arm. `stopped_by` turns any class whose action is `Pause` into `TurnOutcome::Paused { class }` (`session.rs:2324-2330`), so there is no new outcome. `pause_line` (`output.rs:105-135`), `check_fix` (`setup.rs:82-101`) and `retrying` (`crates/fusor-tui/src/transcript.rs:206-214`) have catch-all arms.

**Tests.**

- `the_two_plan_classes_have_snake_case_names` (`fusor-protocol/tests/serde.rs`): each class writes as the JSON string `"sign_in_ended"` or `"plan_limit"` and reads back; a `ProviderError` log event that holds each one round-trips.
- `the_two_plan_classes_pause_and_are_never_retried` (`fusor-provider/tests/errors.rs`): `retry_action` is `Pause` for both. Through `run_script` (`tests/errors.rs:261-290`), a script of the class and then a success makes exactly one call, returns the class, and the clock slept for nothing.
- `each_new_class_has_a_hint_and_a_panel_text_and_the_static_hint_names_no_key` (spec), the hint half, in `output.rs`: the two hints are exactly the texts above. Neither holds `key`, `API`, `OPENAI`, `--openai-auth` or `setup`, in any letter case. `paused_task_lines` and the JSON `fix` use them unchanged (`output.rs:155-158`, `246`): a report with a task paused on each class gives `task t3 paused: plan_limit; buy usage at …` and the same `fix`. `class_name` gives `sign_in_ended` and `plan_limit`.
- The same name, the panel half, in `panel/tests.rs`, modelled on `provider_waits_and_pauses_show_with_their_reason` (`panel/tests.rs:92-103`): a running task paused on each class shows `running, paused: ChatGPT sign-in ended` and `running, paused: ChatGPT plan limit reached`.

**Run:** `cargo test --locked -p fusor-protocol --test serde`, `cargo test --locked -p fusor-provider --test errors`, `cargo test --locked -p fusor-tui --lib each_new_class_has_a_hint`, `cargo test --locked -p fusor-code --bin fusor output::`. The panel test is run by name: another test of that module starts `git` (`panel/tests.rs:286`).

### Task 3a.2: the plan error table

**File:** `errors.rs`.

**Builds on:** `classify_openai` (`errors.rs:157-188`) and `openai_code` (`errors.rs:193-204`).

**Change.**

- `pub struct PlanFailure { pub class: ErrorClass, pub code: Option<String> }`, with `Debug`, `Clone`, `PartialEq`, `Eq`.
- `pub fn classify_openai_plan(status: Option<u16>, headers: &HeaderMap, body: &str) -> PlanFailure`: "The plan error table", rows 1 to 9, in that order.
- The code is read from the three places `openai_code` reads; when none holds a string, from `error.type` if that starts `subscription_sharing_` or `chatpass_v2_` (cell 3). It is cleaned by the rule in "The error text under plan access" before it is compared or returned.
- Each documented code is a named constant with one comment: "OpenAI's pages for the sign-in programme, read 2026-12-15; confirm on the first live run".
- `classify_openai` does not change, by one character.

**Tests,** in `tests/errors.rs`:

- `plan_errors_map_to_their_classes`: one row per line of the table, each with the documented status and again with `None` (the mid-stream forms, as `{"type":"response.failed","response":{"error":{"code":…}}}` and as a top-level `error` event). Also: the usage-limit code under 429 with a `retry-after: 5` header is `PlanLimit`, never `RateLimited`, and under 401 it is `SignInEnded` (row 1 comes first); `{"detail":"x"}` under 401 and 403 is `SignInEnded` and under 503 is `Overloaded`; an empty body under 403 is `SignInEnded`; a plain 429 is `RateLimited`; `context_length_exceeded` is `ContextOverflow`; an unknown `subscription_sharing_new_thing` under 400 is `Invalid` and under 503 is `Overloaded`; a code found only in `error.type` is read.
- `no_plan_error_is_auth`: for every status from 400 to 599 and `None`, crossed with every code in the table, `invalid_api_key`, no code, and a `detail` body, the class is never `Auth`.
- `a_plan_error_keeps_only_a_clean_code`: a documented code comes back as itself. A code with a space, with an upper-case letter, or of 100 characters comes back as `unknown`. A body whose `message` and `detail` hold `fake-plan-token-1` gives a result whose `Debug` text does not hold it.
- `the_key_table_is_unchanged`: the existing `classify_openai_maps_limits_quota_auth_and_context` (`tests/openai.rs:332`) still passes unedited; this new test adds that `classify_openai` still returns `Auth` for 401 and 403 and `RateLimited` for a 429 that carries the usage-limit code. The key path does not know the plan codes.

**Run:** `cargo test --locked -p fusor-provider --test errors --test openai`.

### Task 3a.3: pin the key path's request before touching it

**Do this task before any edit to `request.rs` or `mod.rs`.** Its test is a pin: it passes at the base commit and must pass, unedited, at every later point of step 3.

**File:** `tests/openai_key_pin.rs`, new, using only what exists at the base commit (`OpenAiProvider::new`, `build_body`).

**The two requests.** R1: model `gpt-6-luna`; one system block; tools `read` (any schema) and `apply_patch` (a description and a schema); one user message; `max_tokens` 4096; effort `High`; cache intent `Long`; `session_key` `Some("pin-session")`. R2: R1, then an assistant message with one `apply_patch` tool call whose `extra` holds `openai_item_id`, then a user message with that call's result.

**Test:** `api_key_request_bytes_are_unchanged` (spec):

- `serde_json::to_vec(&build_body(&r))` for R1 and R2 equals lines 1 and 2 of `fixtures/openai/key_requests.jsonl`, byte for byte. Capture the two lines from the base commit's builder, before any other edit.
- R1 sent through `OpenAiProvider::new` to a local mock server: the body received equals line 1; `authorization` is `Bearer test-openai-key`; `content-type` is `application/json`; and the sorted list of header names received equals a list written in the test, captured at the base commit. So a header added to the key path fails the test.
- A 401 from the mock gives class `Auth`, status 401, a message equal to the response body, and the mock received exactly one request. The key path has no refresh and no retry of its own.

**Run:** `cargo test --locked -p fusor-provider --test openai_key_pin`.

### Task 3a.4: the plan request body

**Files:** `request.rs`, `mod.rs` (lines 35 and 128), `cache.rs`.

**Builds on:** `build` (`request.rs:169-218`), `push_items` (`request.rs:82-155`), `RequestCache` (`cache.rs:49-70`).

**Change.**

- `pub(super) enum Wire { Key, Plan }`, `Clone`, `Copy`, `PartialEq`.
- `build(req, wire)`. `build_body(req)` stays, as `build(req, Wire::Key).0`. New `pub fn build_plan_body(req: &ModelRequest) -> Value`, as `build(req, Wire::Plan).0`.
- **The key path's statements stay as they are.** The workspace builds `serde_json` with `preserve_order` (`Cargo.toml:67`), so the order in which keys are inserted is the order on the wire. Do not build one object and remove keys for the plan: write the plan's object with its own literal, without `max_output_tokens`. The `json!` literal at `request.rs:198-206` is not edited.
- Under `Wire::Plan`: the differences in "The request under plan access", and no others. `push_items` takes a flag; when it is false the two native arms (`request.rs:103-126`) do not match, so the call and its result fall to the generic arms. The tool list maps `apply_patch` through the same `function` form as any other tool. The two cache fields are not inserted.
- `RequestCache::provider_decided()` in `cache.rs`: the family `TierFamily::ProviderDecided`, whose only tier is `auto` (`crates/fusor-protocol/src/cache.rs:80`). `build` returns it under `Wire::Plan`.

**Tests,** in `tests/openai.rs`, with R1 and R2 of Task 3a.3 (copy the two builders; a test file cannot import another):

- `a_plan_body_differs_from_the_key_body_only_as_listed`: for R1 and R2, take `build_body`, apply the listed edits in the test (walk the object's entries in order; skip the three fields; replace the one tool; replace the two item kinds), and compare with `build_plan_body`, as values and as bytes. Also, directly: no `max_output_tokens`, `prompt_cache_key`, `prompt_cache_options` or `previous_response_id` key; `store` false; `stream` true; `reasoning.effort` and `include` present; no item of type `apply_patch_call` or `apply_patch_call_output`; no tool of type `apply_patch`; the `apply_patch` function tool has the tool's description and schema; the replayed call's `arguments` parse back to the call's input.
- `plan_request_bytes_match_the_golden_file` (spec): `build_plan_body` for R1 and R2 equals lines 1 and 2 of `fixtures/openai/plan_requests.jsonl`, byte for byte. Line 2 is the spec's "second request that carries the call and its result". Capture the lines only after the test above passes.
- `a_model_outside_the_reasoning_families_gets_no_reasoning_under_plan_either`: `gpt-4.1` (as `tests/openai.rs:559`).

**Run:** `cargo test --locked -p fusor-provider --test openai --test openai_key_pin --test cache`. The existing `request_bytes_are_unchanged_for_each_provider` (`tests/cache.rs:174`), `request_body_matches_fixture` (`tests/openai.rs:136`) and `openai_request_offers_native_apply_patch` (`tests/openai.rs:604`) pass unedited.

### Task 3a.5: the model list in both shapes

**Files:** `provider.rs`; one argument at each call of `list_ids` (`openai/mod.rs:171`, `anthropic/mod.rs:173`, `openrouter/mod.rs:177` and `179`).

**Change.**

- `pub(crate) fn data_ids(v: &serde_json::Value) -> Vec<String>`: the `id` of each item of `data`, the statements of `provider.rs:161-166` moved into a function.
- `pub(crate) fn model_ids(v: &serde_json::Value) -> Vec<String>`: when `data` is an array, `data_ids`. Otherwise, when `models` is an array, the `slug` of each item whose `visibility` is the string `list`. Otherwise empty.
- `list_ids` gains a last argument, `read: fn(&serde_json::Value) -> Vec<String>`, and ends with `Ok(read(&v))`. It is otherwise unchanged.
- **Only OpenAI's `check` passes `model_ids`** (D15). Anthropic's call and both of OpenRouter's pass `data_ids`, so those two providers read every answer exactly as today. Their files change by that argument and nothing else.

**Tests,** in `tests/check.rs`:

- `the_model_list_reads_both_shapes` (spec), modelled on `openai_check_lists_the_keys_models` (`check.rs:61-72`): through `OpenAiProvider::new(..).check()` against a mock. The `data` shape gives its ids, as today. `{"models": [{"slug": "gpt-6-luna", "display_name": "Luna", "visibility": "list"}, {"slug": "hidden-one", "display_name": "H", "visibility": "hide"}, {"slug": "no-visibility"}]}` gives `["gpt-6-luna"]`. A body with both keys gives the `data` ids. A body with neither gives an empty list.
- One assertion added to `anthropic_check_lists_the_keys_models` (`check.rs:42`) and one to `openrouter_check_tests_the_key_then_lists_models` (`check.rs:75`): a model list in the `models` shape, with no `data` list, gives an empty list for that provider, as it does today. These two pass before the code changes; they are pins.

**Run:** `cargo test --locked -p fusor-provider --test check`.

## 3a verification

**The builder runs,** from the repository root. Add `--offline` to each if the sandbox needs it.

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-protocol
cargo test --locked -p fusor-provider
cargo test --locked -p fusor-tui --lib each_new_class_has_a_hint
cargo test --locked -p fusor-code --bin fusor -- output:: chatgpt::
git status --short -- Cargo.toml Cargo.lock crates/fusor-policy crates/fusor-agent crates/fusor-supervisor crates/fusor-provider/tests/fixtures/cache_requests.jsonl crates/fusor-provider/tests/fixtures/cache_prefixes.jsonl crates/fusor-provider/tests/fixtures/openai/request_body.json
```

The last command prints nothing. It is `git status`, not `git diff --stat`, because a diff does not show a new file that is not yet tracked. The builder cannot commit, so the working tree against `HEAD` is the whole change.

**Sandbox limits: left to the integrator:** the commit hook (`.githooks/pre-commit`); `cargo test --locked -p fusor-code` in full, whose other unit tests start `git` and whose integration tests start the `fusor` binary; the full suites of `fusor-agent`, `fusor-supervisor` and `fusor-tui`, which the two new classes could touch only through a missed match (the build would fail first); any test the sandbox could not run for want of a loopback socket, listed by name.

## 3a: out of scope

- Everything in "Out of scope for all of step 3" at the end of this plan.
- Everything of 3b, 3c and 3d: `openai/plan.rs`, any change to `OpenAiProvider`'s fields or constructors, `sse.rs`, `chatgpt/source.rs`, `chatgpt/refresh.rs`, `launch.rs`, `headless.rs`, `tui_cmd.rs`, the manifests and the lock file.
- Any change to `anthropic/mod.rs` or `openrouter/mod.rs` beyond the one argument at each `list_ids` call.
- Any caller of `classify_openai_plan` or `build_plan_body` outside tests.

## 3a: how the reviewer checks it

1. No manifest, lock, policy, agent or supervisor change, and the three existing golden files are untouched. On the committed branch: `git diff --stat f2ba4ab -- <the paths of the last verification command>` prints nothing, and `git status --short` is empty. A committed new file shows in that diff.
2. **The key pin holds against the base commit.** In a scratch copy: `git checkout f2ba4ab -- crates/fusor-provider/src crates/fusor-protocol/src`, then `cargo test -p fusor-provider --test openai_key_pin`. It passes. Restore the source; it passes again.
3. `git diff f2ba4ab -- crates/fusor-provider/src/openai/request.rs` shows the `json!` literal at lines 198-206 and the key path's arms unedited. `classify_openai` has no changed line.
4. Read `plan_requests.jsonl` by eye against "The request under plan access": no `max_output_tokens`, no cache field, a function tool named `apply_patch`, a `function_call` and a `function_call_output` in line 2.
5. `classify_openai_plan` has the nine rows in order, and no path returns `Auth`. Swap rows 1 and 2 for a moment: `plan_errors_map_to_their_classes` fails on the 401 that carries the usage-limit code. Restore them.
6. The two hints are the spec's words, letter for letter, and name no key. `git grep -n "ErrorClass::" crates` shows no exhaustive match left without the two classes; the build proves it.
7. `model_ids` reads `data` exactly as before when it is present. Only `openai/mod.rs` passes it to `list_ids`; `git diff f2ba4ab -- crates/fusor-provider/src/anthropic crates/fusor-provider/src/openrouter` shows three changed lines, each the added argument `data_ids`.
8. Nothing outside tests calls `classify_openai_plan` or `build_plan_body`. `fusor --help` prints what it printed at the base commit.
9. Nothing under "3a: out of scope" appears in the diff.

---

# Part 3b: plan mode in the OpenAI provider

**Base:** `main` after 3a merges. **Estimate:** about 1,150 changed lines (about 350 of code, about 800 of tests), up to the 1,300 stop. If it passes 1,300 the builder stops and reports; the cut would be before Task 3b.3. **Needs from the integrator:** nothing.

## 3b files

| File | Change |
|---|---|
| `crates/fusor-provider/src/openai/plan.rs` | New. The trait, `PlanStop`, `PlanOrigin`, the plan client, the send with one retry, the plan model list, the fixed messages, the guard test. |
| `crates/fusor-provider/src/openai/mod.rs` | `mod plan;` and `pub use plan::{PlanStop, PlanTokenSource};`. The struct (47-52) holds a private `Auth` enum. `plan` and `plan_at_loopback`. `stream` (124-164) and `check` (167-174) branch on it. A hand-written `Debug`. |
| `crates/fusor-provider/src/openai/sse.rs` | `events` (207-227) takes a `Wire`; the failure arm (176-182) uses the plan table under `Wire::Plan`; the two in-stream errors (150, 255-258) have fixed texts under `Wire::Plan`. |
| `crates/fusor-provider/tests/openai_plan.rs` | New. |

No manifest or lock change. `request.rs`, `errors.rs`, `provider.rs` and every fixture of 3a do not change.

**House rule for `plan.rs`:** its tests sit in one `#[cfg(test)] mod tests` at the end of the file, as in the sign-in module. The guard test relies on it.

## 3b tasks

### Task 3b.1: the trait, the one host, and the provider's two forms

**Files:** `plan.rs`, `mod.rs`.

**Builds on:** `OpenAiProvider` (`mod.rs:46-116`); `DEFAULT_CONNECT_TIMEOUT` and `DEFAULT_READ_TIMEOUT` (`crates/fusor-provider/src/anthropic/mod.rs:29`, `33`); `join` (`provider.rs:101-113`).

**Change, `plan.rs`:**

- `PlanStop` and `PlanTokenSource`, as in "What crosses the crate boundary". Both `pub`, re-exported from `openai`.
- `const PLAN_ORIGIN: &str = "https://api.openai.com";`, with a comment that names the source: the programme's pages, read 2026-12-15.
- `struct PlanOrigin { base: Url }`, private fields, no derive. `fn openai() -> Self` parses the constant. `fn url(&self, segments: &[&str]) -> Url`. `fn owns(&self, url: &Url) -> bool`, as in "The one host".
- `pub(super) struct PlanAccess { origin, source: Arc<dyn PlanTokenSource>, client: reqwest::Client }`. `pub(super) fn new(source) -> Self` uses `PlanOrigin::openai()`. `#[cfg(any(test, feature = "test-util"))] pub(super) fn at_loopback(base: Url, source) -> Self` panics unless the scheme is `http`, the host is `127.0.0.1`, a port is written, the path is `/` and there is no query, user name or password. Its client: the two default timeouts, `redirect(Policy::none())`, and `https_only(true)` when the origin's scheme is `https`. No proxy option is set, as for the key client today (step 2, D22).
- One private `fn bearer(&self, url: &Url, token: &SecretString) -> Result<HeaderValue, ProviderError>`: refuses a URL that fails `owns` (class `Invalid`, a fixed text); builds `Bearer <token>`; marks it sensitive. A token that is not a valid header value is class `SignInEnded` with a fixed text. This is the only use of `expose_secret` in the file.
- The fixed messages of "The error text under plan access", as constants, one `fn plan_message(code: Option<&str>) -> String` and one `fn ended_message(code: Option<&str>) -> String` for the second 401. `ended_message` shows a code only when the body named one and it passed the cleaning rule; it never shows `unknown`.

**Change, `mod.rs`:**

- A private `enum Auth { Key { base_url: Url, api_key: SecretString }, Plan(PlanAccess) }`. `OpenAiProvider { auth, client }`. `new` and `with_timeouts` keep their signatures and build `Auth::Key`. `endpoint` and `headers` (86-115) keep their bodies and read the `Key` fields.
- `pub fn plan(source: Arc<dyn PlanTokenSource>) -> Self` and `#[cfg(any(test, feature = "test-util"))] pub fn plan_at_loopback(base: Url, source: Arc<dyn PlanTokenSource>) -> Self`.
- `Debug` written by hand: the key form prints its base URL and no key; the plan form prints `plan` and nothing else.
- In this task `stream` and `check` under `Auth::Plan` may return a fixed `Invalid` error; Task 3b.2 fills them. Under `Auth::Key` their statements are today's, unedited.

**Tests.**

- `the_plan_token_goes_only_to_api_openai_com`, in `plan.rs`'s tests module. Behaviour: `PlanOrigin::openai().url(&["v1", "responses"])` is exactly `https://api.openai.com/v1/responses`, and the models URL `https://api.openai.com/v1/models`. `owns` is true for both and for `https://api.openai.com:443/v1/models`. It is false for `http://api.openai.com/v1/responses`, `https://api.openai.com:8443/x`, `https://api.openai.com.example.test/x`, `https://example.test/x`, `https://user@api.openai.com/x`, `https://chatgpt.com/backend-api/x` and `http://127.0.0.1:1455/x`. `bearer` for a foreign URL is an error whose text does not hold the token. Source, read at run time from `concat!(env!("CARGO_MANIFEST_DIR"), "/src/openai/plan.rs")`, the part before the last `#[cfg(test)]` that is followed by `mod tests`: the text `api.openai.com` appears once; `expose_secret` appears once; `feature = "test-util"` appears once, on the line before `pub(super) fn at_loopback`; `PlanOrigin {` is written as a value twice, once inside `openai()` and once inside `at_loopback`; the file holds none of `tracing::`, `println!`, `eprintln!`, `dbg!`, `backend-api` or `base_url`; and no line that starts `pub fn` or `pub(super) fn` holds `Url` in its arguments, but for `at_loopback`. And in `mod.rs`: the line `pub fn plan(source: Arc<dyn PlanTokenSource>) -> Self {` is present, and `plan_at_loopback` appears only after a line holding `feature = "test-util"`.
- `the_loopback_origin_refuses_anything_else`, in the same module: `at_loopback` panics for `http://localhost:1`, `https://127.0.0.1:1`, `http://127.0.0.1` with no port, `http://127.0.0.1:1/v1` and `http://api.openai.com`.
- `debug_shows_neither_a_key_nor_a_token`: the `Debug` text of a key provider and of a plan provider holds neither secret.

**Run:** `cargo test --locked -p fusor-provider --lib openai::`, then `cargo build --locked --release -p fusor-code`.

### Task 3b.2: the request, the 401 retry and the model list

**Files:** `plan.rs`, `mod.rs`, `tests/openai_plan.rs`.

**Builds on:** `request::build(req, Wire::Plan)` and `classify_openai_plan` (3a); `wire_bytes` (`provider.rs:96-98`); `model_ids` (3a); the content-type check of `mod.rs:150-162`.

**Change, `plan.rs`:**

- `async fn send(&self, method, url, body: Option<Vec<u8>>) -> Result<reqwest::Response, ProviderError>`: steps 2 to 5 of "How a plan request gets its token". It returns the answer for the caller to classify, except that a second 401 is returned as the error: `send` reads its body, takes the class and the code from `classify_openai_plan(Some(401), ..)` (row 1, so always `SignInEnded`), and builds the message with `ended_message`. The status is 401. A second 401 whose body cannot be read gives the fixed text alone. A transport failure is class `Dropped` with the fixed text; the transport error's own text is not kept.
- `async fn stream(&self, req) -> Result<BoxStream<..>, ProviderError>`: build the plan body; `send` a POST to `url(&["v1", "responses"])`; a 3xx is `Dropped` with the redirect text; any other answer that is not a success is read and classified by `classify_openai_plan`, and its error holds the status and `plan_message(code)`; a success that is not an event stream is `Invalid` with the fixed text; otherwise `sse::events(.., cache, Wire::Plan)`.
- `async fn models(&self) -> Result<Vec<String>, ProviderError>`: `send` a GET to `url(&["v1", "models"])` with no content type; the same handling of a 3xx and a failure; a body that is not JSON is `Invalid` with a fixed text; then `model_ids` (D12).

**Change, `mod.rs`:** `stream` and `check` call these under `Auth::Plan`.

**The scripted source for tests** (`tests/openai_plan.rs`): a struct with a queue of answers for `current`, a queue for `replace`, and a log of calls that records, for each `replace`, the token it was given.

**Tests,** in `tests/openai_plan.rs`. Every provider is built with `plan_at_loopback` on a mock server. Tokens are plain words of at least 8 characters, such as `fake-plan-token-1`.

- `a_plan_request_carries_the_sources_token_and_the_plan_body`: the mock received one POST to `/v1/responses`; `authorization` is `Bearer fake-plan-token-1`; the body's bytes equal `build_plan_body`'s; the sorted header names equal the list the key pin holds (3a.3), so plan access adds no header; there is no `cookie` header. The stream ends in `Done`. The source was asked `current` once and `replace` never.
- `a_401_asks_the_source_once_and_retries_once`: the mock answers 401, then a good stream. Two requests; the second carries the token `replace` returned; `replace` was given the first token; the stream ends in `Done`. The 401's body, planted with `subscription_sharing_invalid_user`, changes nothing.
- `a_second_401_is_sign_in_ended_and_the_source_is_not_asked_again`: 401 twice. The error's class is `SignInEnded`, its status 401; the mock received exactly two requests; `current` once, `replace` once. The message, by the second 401's body: with the code `subscription_sharing_invalid_user` it is exactly `ChatGPT sign-in ended: subscription_sharing_invalid_user`; with `{"detail": "fake-plan-token-1"}`, with no body, and with a code that holds a space, it is exactly `ChatGPT sign-in ended`. The first 401's body never shows. **This is the test of the 401 path over the wire.**
- `a_source_that_stops_sends_nothing`: `current` answers `SignInEnded`: class `SignInEnded`, no request. `current` answers `Unavailable`: class `Dropped`, no request. `replace` answers each of the two after a 401: the same classes, and exactly one request.
- `the_plan_client_follows_no_redirect` (spec): `/v1/responses` answers 302, 307 and 308 in turn, each with a `Location` on a second mock server. Each is class `Dropped`; the second server received nothing; the first received one request each time. The same for `/v1/models` through `check`. A redirect to another path of the first server is not followed either.
- `every_documented_plan_error_reaches_its_class_over_the_wire`: for each code of "Protocol facts" whose documented status is not 401, under that status, in the body `{"error": {"code": …, "message": "m"}}`, and for `{"detail": "d"}` under 403 and 503: the class is the table's, the status is kept, the mock received one request, and the message is `ChatGPT plan request failed: <code>` or, with no code, `ChatGPT plan request failed`. The 401 row is left out on purpose: a 401 never reaches this classifier, because `send` refreshes and retries first. `a_second_401_…` above covers the 401 path, and `plan_errors_map_to_their_classes` (3a.2) covers row 1 as a function.
- `no_plan_error_keeps_response_text`: bodies whose `message`, `detail` and an unknown field hold `fake-plan-token-1` and the sentence `secret words here`; a 200 with content type `text/html; fake-plan-token-1`; a connection the mock drops. For each, the error's `message`, `Display` and `Debug` hold neither. Task 3b.3 adds two cases inside a stream to this test.
- `a_plan_model_list_uses_the_sources_token_and_keeps_listed_slugs`: `check` sends one GET to `/v1/models` with the bearer token and no `content-type`; the plan shape gives the listed slugs; a 401 then a good answer gives two requests and the list; 401 twice is `SignInEnded`.
- `an_api_key_provider_is_untouched_by_plan_mode`: the key pin of 3a.3 passes unedited; and here, a key provider on a mock that answers 302 to a second server follows it as it does today (the second server receives the request), so the no-redirect rule did not leak into the key client.

**Run:** `cargo test --locked -p fusor-provider --test openai_plan --test openai_key_pin --test openai --test check`.

### Task 3b.3: a failure inside the stream

**File:** `sse.rs`; tests in `tests/openai_plan.rs`.

**Builds on:** the failure arm (`sse.rs:176-182`) and `Accumulator` (`sse.rs:65-70`).

**Change.** `events(input, cache, wire)`. The key call site (`mod.rs:163`) passes `Wire::Key`. `Accumulator` keeps the `Wire`. In the `"response.failed" | "error"` arm, under `Wire::Plan`: the class and the code come from `classify_openai_plan(None, &HeaderMap::new(), data)` and the message from `plan_message`; the event's data is not kept. The usage is attached as today (`sse.rs:179-180`). Under `Wire::Key` the arm's statements are today's. The existing unit tests of `sse.rs` (`sse.rs:274-281`) pass `Wire::Key`.

**Also, the two errors that arise inside a stream** (D18). Under `Wire::Plan`, an event that is not JSON (`sse.rs:150`) is class `Invalid` with the fixed text `OpenAI sent a stream event that could not be read`, and a transport error (`sse.rs:255-258`) is class `Dropped` with the fixed text `the stream from OpenAI was cut`. Neither keeps the error's own words. Under `Wire::Key` both keep today's statements and texts. The two other stream errors already have fixed texts and do not change (`sse.rs:259-262`; `anthropic/sse.rs:57`).

**Tests.**

- `a_plan_limit_even_mid_stream_is_a_plan_limit_and_is_not_retried` (spec). (a) HTTP: 429 with the usage-limit code and `retry-after: 5` is class `PlanLimit`, status 429. (b) Mid-stream: a 200 event stream with one text delta and then `response.failed` carrying the code and a usage object: the stream's last item is an error of class `PlanLimit` with that usage. (c) Not retried: the provider call wrapped in `with_retries` with a `FakeClock` (`retry.rs:112-113`) and a mock that would answer well the second time: exactly one request reached the mock, the result is `PlanLimit`, and the clock slept for nothing. (d) The same three for the mid-stream form.
- `usage_unavailable_mid_stream_is_retried_as_overloaded`: `response.failed` with `subscription_sharing_usage_unavailable`, then a good stream: through `with_retries` the mock received two requests and the turn completes; the class seen by `on_attempt` is `Overloaded`.
- `a_mid_stream_plan_failure_keeps_no_event_text`: a `response.failed` whose `message` holds `fake-plan-token-1`: the error's message is the fixed form with the code.
- Two cases added to `no_plan_error_keeps_response_text` (Task 3b.2). (a) A stream cut mid-way: a raw listener, as `cut_off_server` is (`tests/check.rs:103-122`), answers 200 with content type `text/event-stream` and a content length it does not honour, sends one text delta, and hangs up. The stream's last item is class `Dropped` and its message is exactly `the stream from OpenAI was cut`. (b) A 200 event stream whose second event is not JSON and holds `fake-plan-token-1`: the last item is class `Invalid` and its message is exactly `OpenAI sent a stream event that could not be read`. For both, `Display` and `Debug` hold neither the token nor the sentence.
- `a_key_stream_keeps_its_two_error_texts`, in `sse.rs`'s tests: with `Wire::Key`, an event that is not JSON gives a message that starts `malformed stream event: `, and a transport error gives one that starts `stream interrupted: `.
- `plan_usage_writes_are_filed_under_auto`: a completed plan stream whose usage reports cache writes with the 12-hour breakdown, for `gpt-6-luna`: the writes are under `CacheTier::Auto`, where the key path files them under `M30` and `H12` (`tests/openai.rs:211`).
- `a_function_call_named_apply_patch_parses_as_the_tool_call`: a plan stream with a `function_call` item named `apply_patch` gives a tool call of that name whose input is the parsed arguments. (Whether the live model sends this form is to verify; the spec says so.)
- The existing `failed_response_is_classified_and_carries_its_usage` (`sse.rs:300-307`) passes with `Wire::Key` and its message still holds the event's data.

**Run:** `cargo test --locked -p fusor-provider`.

## 3b verification

**The builder runs:**

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-provider
cargo test --locked -p fusor-code --bin fusor -- chatgpt:: output::
cargo tree --locked -p fusor-code -e no-dev -f '{p} {f}' | grep fusor-provider
git status --short -- Cargo.toml Cargo.lock crates/fusor-policy crates/fusor-agent crates/fusor-supervisor crates/fusor-code crates/fusor-provider/tests/fixtures
```

The `cargo tree` line shows `fusor-provider` with no feature after it. The last command prints nothing; `git status` also sees a new file that is not yet tracked.

**Sandbox limits: left to the integrator:** the commit hook; the full workspace suite; any test the sandbox could not run for want of a loopback socket, listed by name. Every test of `tests/openai_plan.rs` needs one.

## 3b: out of scope

- Everything in "Out of scope for all of step 3" at the end of this plan.
- Everything of 3c and 3d: `chatgpt/source.rs`, any change under `crates/fusor-code`, the manifests and the lock file.
- Any change to `request.rs`, `errors.rs`, `provider.rs` or a fixture of 3a, unless a test of 3b finds a fault in one; the builder then reports the fault with the fix.
- A cap on the size of an error body, a user agent, or any header the key path does not send.

## 3b: how the reviewer checks it

1. `OpenAiProvider::plan` takes only a source. No public function in `openai/` takes both a source and a URL, except `plan_at_loopback` behind the gate. `cargo build --release -p fusor-code` passes, and the `cargo tree` line shows no feature on `fusor-provider`.
2. Add `pub(super) fn plan_at(base: Url, source: ..)` to `plan.rs` for a moment: `the_plan_token_goes_only_to_api_openai_com` fails. Remove it. Add a second `expose_secret` call: it fails. Remove it.
3. In `plan.rs`, `send` asks `current` once and `replace` at most once per call, and returns after the second 401 without a third request. Change the retry to a loop for a moment: `a_second_401_is_sign_in_ended_and_the_source_is_not_asked_again` fails. Restore it. The second-401 message shows a code only through `ended_message`, and never `unknown`.
4. Remove `redirect(Policy::none())` for a moment: `the_plan_client_follows_no_redirect` fails, with a request at the second server. Restore it.
5. No `ProviderError` built in `plan.rs`, or anywhere in `sse.rs` under `Wire::Plan`, takes its message from a body, an event, a header or a transport error. Read each one: in `sse.rs` that is the failure arm, the event that is not JSON, and the transport error. Give the transport error back its `{e}` under `Wire::Plan` for a moment: case (a) of `no_plan_error_keeps_response_text` fails. Restore it.
6. Under `Auth::Key`, `stream`, `check`, `endpoint` and `headers` have the statements they had at the base commit. The key pin and every existing test of `tests/openai.rs`, `tests/check.rs` and `tests/cache.rs` pass unedited.
7. The three spec tests of this part and of 3a that touch the wire exist under their names.
8. `git diff --stat` against the base, and `git status --short`, show nothing under `crates/fusor-code`, and no manifest or lock change. `fusor --help` is unchanged.
9. Nothing under "3b: out of scope" appears in the diff.

---

# Part 3c: the token source and `plan_openai`

**Base:** `main` after 3b merges. **Estimate:** about 1,030 changed lines (about 230 of code, about 800 of tests), up to the 1,300 stop. If it passes 1,300 the builder stops and reports; the cut would be between Tasks 3c.1 and 3c.2. **Needs from the integrator:** nothing.

**What 3c leaves to 3d:** the closed flag, `drain`, `DRAIN_WAIT`, `drain_plan`, the launch field, the two call sites and the two guard-style tests that need them. In 3c the source keeps its handles and nothing waits for them yet. Nothing reaches the source, so that is safe.

## 3c files

| File | Change |
|---|---|
| `crates/fusor-code/Cargo.toml` | `async-trait.workspace = true`, first in `[dependencies]` (line 18 today). |
| `Cargo.lock` | One line, by the command in "Dependencies". |
| `crates/fusor-code/src/chatgpt/mod.rs` | Declare `source` (after line 24). |
| `crates/fusor-code/src/chatgpt/source.rs` | New. `PlanSource`, its trait implementation, the cool-down, `Cause`, `plan_openai`. |
| `crates/fusor-code/src/chatgpt/refresh.rs` | One read-only function, `stored`, with its result type `Stored` and one test. No existing line changes. |
| `crates/fusor-code/src/chatgpt/fake.rs` | A fake of the Responses endpoint. |

`store.rs`, `token.rs`, `flow.rs`, `issuer.rs`, `launch.rs`, `headless.rs`, `tui_cmd.rs` and everything under `crates/fusor-provider` and `crates/fusor-supervisor` do not change.

**The module's rules apply to `source.rs`** (`chatgpt/mod.rs:3-14`, and its guard tests at `mod.rs:73-235`): outside tests, no indexing, no unchecked arithmetic, no `.unwrap()` or `.expect(`, no printing, no logging, no environment read, no `feature =`, no `http://`, no `#[cfg(test)]` but the one tests module at the end. A poisoned mutex is read with `unwrap_or_else(|e| e.into_inner())`, as `fusor-secrets/src/lib.rs:166` does.

**The same rules bind `stored` in `refresh.rs`,** and three more keep it out of the guard tests' way:

- it does not write: no `lock`, `lock_within`, `write` or `end_if_holds`;
- it cannot end a sign-in: it names no state of the record, so `only_a_refusal_that_still_holds_ends_a_sign_in` (`mod.rs:173`) still counts none in `refresh.rs`;
- it exposes no token type across the crate boundary: `Stored` and `Access` stay `pub(crate)`, and neither appears in the trait implementation's signatures.

## 3c tasks

### Task 3c.1: the dependency, the read-only entry and the source

**Files:** `Cargo.toml`, `Cargo.lock`, `chatgpt/mod.rs`, `chatgpt/refresh.rs`, `chatgpt/source.rs`.

**Builds on:** `refresh_with_tail`, `Why`, `Access`, `Ended`, `RefreshError` (`refresh.rs:17-41`, `162-168`); `Current::check` and `usable` (`refresh.rs:79-143`); `Ctx` (`flow.rs:99-103`); `IssuerClient::new` and `Issuer::openai` (`issuer.rs:24`, `135`); `Scanner::learn` (`fusor-secrets/src/lib.rs:172`).

**Change, `refresh.rs`:** `Stored` and `stored`, as in "The cool-down". `stored` reads the clock with `Timestamp::now` and calls a private `stored_at(ctx, launch_sub, now: Timestamp)`, so its test can set the time, as `refresh_within` lets the refresh tests do (`refresh.rs:170-176`). A store error maps through the existing `From<StoreError>` (`refresh.rs:59-67`).

**Change, `source.rs`,** all `pub(crate)` unless said:

- `enum Cause { NotSignedIn, OtherAccount, Refused, ClientDropped, PlanUsageWithdrawn, Unreadable }`, with `Debug`, `Clone`, `Copy`, `PartialEq`. The first five mirror `Ended` (`refresh.rs:28-34`), by a `match` on the value. `Unreadable` is for `RefreshError::Store` (D9). Nothing reads an error's `Display` text.
- `struct PlanSource`, `Clone`, around an `Arc` of the state in "Where the source lives". No `Debug`. The handle list sits in a small private struct under one `std::sync::Mutex`, so that 3d can put the closed flag beside it.
- `const COOL_DOWN: Duration` of 45 seconds.
- `PlanSource::new(fusor_dir: &Path, client: Arc<IssuerClient>, scanner: &Scanner, launch_sub: &str) -> Self`. It keeps `scanner.clone()`. It calls a private `with_cool_down(.., cool_down: Duration)` with `COOL_DOWN`; tests call that function with a short one. No `#[cfg(test)]` is needed for it.
- A private `async fn get(&self, rejected: Option<SecretString>) -> Result<SecretString, PlanStop>`: steps 1, 3 and 4 of "Where the source lives", without the closed flag (3d adds it, and step 2). Inside the task it builds a `Ctx` from the state. For a rejected token it calls `refresh_with_tail` with `Why::Rejected` on the token's text. Otherwise it follows "How the task uses it" under "The cool-down". The result maps as: `Ok(access)` learns `access.token` under `chatgpt access token` and returns it; `Err(Ended(reason))` records the `Cause` and is `PlanStop::SignInEnded`; `Err(Store(_))` records `Unreadable` and is `SignInEnded`; `Err(Transient)` is `PlanStop::Unavailable` and records nothing. An error from `stored` in step 1 of the cool-down maps the same way. A caller whose channel closes without an answer gets `Unavailable`.
- `#[async_trait] impl PlanTokenSource for PlanSource`: `current` is `get(None)`; `replace` is `get(Some(rejected.clone()))`.
- `fn cause(&self) -> Option<Cause>`: the last recorded cause.
- **What the source keeps between calls:** the time a cool-down ends, and nothing else. It keeps no token and no expiry. It never reads `Access.expires_at`: `stored` does the comparing.

**Tests,** in `source.rs` unless said. Each uses a temporary directory, the merged `FakeIssuer` (`fake.rs:23-30`), `Scanner::empty()`, and a record planted through `Locked::write` as the refresh tests do (`refresh.rs:350`, `409`). A token is made due by planting `expires_at` and `earliest_refresh_at` in the past of the real clock; no test sleeps to make one due.

- `the_stored_token_is_read_without_a_lock_a_request_or_a_write`, in `refresh.rs`'s tests: for a token in date, `unexpired` holds it and `due` is false. For a token inside its last five minutes with its earliest-refresh time past, `unexpired` holds it and `due` is true. For an expired token, `unexpired` is `None`. For a record that is `signed_out`, and one for another `sub`, the error is the `Ended` reason refresh gives. In every case the issuer received nothing, the record's bytes are unchanged, the lock file was not created, and the scanner redacts the stored pair.
- `a_token_in_date_is_handed_out_with_no_request_and_is_learned`: `current` returns the stored access token; the issuer received nothing; the scanner redacts it.
- `a_due_token_is_refreshed_before_it_is_handed_out`: `current` returns the new access token; the token endpoint received one request; the record holds the new pair; the scanner redacts the new pair.
- `a_rejected_token_is_replaced_even_when_it_is_not_due`: with a token far from due, `replace` with the stored token makes one refresh request and returns the new one. `replace` with another token (one that another process has already replaced) returns the stored token with no request.
- `the_cause_follows_the_ended_reason_not_its_text`: for records that are `signed_out`, `ended` with and without the client ID, `none`, missing, for another `sub`, and without plan usage: `current` is `SignInEnded`, the issuer received nothing, and `cause()` is `NotSignedIn`, `Refused`, `ClientDropped`, `NotSignedIn`, `NotSignedIn`, `OtherAccount` and `PlanUsageWithdrawn` in turn. For a record readable by others: `SignInEnded` and `Unreadable`. A refresh the issuer refuses with `invalid_grant`: `SignInEnded` and `Refused`, and the record is `ended`.
- `a_refresh_that_fails_for_now_gives_unavailable_and_clears_nothing`: the token endpoint answers 500, with a stored token that has expired: `current` is `Unavailable`; the record's bytes are unchanged; `cause()` is `None`. With a stored token that is due but has not expired, `current` returns it (refresh's own rule, `refresh.rs:180-191`).
- `concurrent_requests_in_one_process_share_one_refresh`: a due token and a token answer delayed by 200 ms; eight tasks call `current` on clones of one source at once. The token endpoint received exactly one request, the discovery document one, and all eight got the same new token.
- `a_failed_refresh_is_not_repeated_while_the_stored_token_lasts`, the failure case beside the one above. The source is built with a cool-down of 300 ms. The stored token is due and has not expired; the token endpoint answers 500. In order:
  1. Eight tasks call `current` at once. All eight get the stored token. **The token endpoint received exactly one request.**
  2. One more `current`: the stored token, and still one request.
  3. `replace` with the stored token, inside the cool-down: the count is two at once, and the answer is `Unavailable`. The 401 path does not wait.
  4. The test rewrites the record as `signed_out`, inside the cool-down: `current` is `SignInEnded`. It then restores the record.
  5. The token endpoint is set to answer well. After 400 ms, `current` makes one request and returns the new token. The count is three.

**Run:** the three commands of "Dependencies", then `cargo test --locked -p fusor-code --bin fusor -- chatgpt::source chatgpt::refresh chatgpt::tests`.

### Task 3c.2: the source behind the provider

**Files:** `source.rs`, `fake.rs`.

**Builds on:** `OpenAiProvider::plan` and `plan_at_loopback` (3b); `ScanningProvider` (`crates/fusor-agent/src/scanning.rs:21-24`); `Providers` (`crates/fusor-provider/src/providers.rs:27-63`).

**Change, `source.rs`:**

- `enum PlanBuildError { BaseUrlSet, Client }`, with `Debug` and `Display`. `BaseUrlSet` reads: `providers.openai.baseUrl is set, and a ChatGPT plan request goes only to https://api.openai.com. Remove the setting.` Step 5 adds the sentence about the key. Neither variant holds a URL.
- `fn plan_openai(fusor_dir: &Path, scanner: &Arc<Scanner>, launch_sub: &str, base_url_set: bool) -> Result<(Arc<dyn Provider>, PlanSource), PlanBuildError>`: refuse when `base_url_set`; build `IssuerClient::new(Issuer::openai())`; call the private function below with `OpenAiProvider::plan`.
- A private `fn wrap(source: PlanSource, scanner: &Arc<Scanner>, make: impl FnOnce(Arc<dyn PlanTokenSource>) -> OpenAiProvider) -> (Arc<dyn Provider>, PlanSource)`: the provider is `make(Arc::new(source.clone()))`, inside a `ScanningProvider` whose scanner is that same `Arc`. Tests call `wrap` with `plan_at_loopback` and a source built on the fake issuer's client.
- `check()` on the returned provider gives `Ok(None)`: the wrapper does not forward it, and step 4 makes it do so ("For step 4"). No test of 3c calls `check` through the wrapper.

**Change, `fake.rs`** (test only): `struct FakeResponses` around a `wiremock::MockServer`, with `answers(Vec<ResponseTemplate>)` for `POST /v1/responses` in order, `completed()` (a 200 event stream that holds one `response.completed` event with a usage object), `bearer_tokens()` (the token of each request received, in order), `bodies()` and `uri()`.

**Tests,** in `source.rs`, each with a `FakeIssuer`, a `FakeResponses`, and a provider from `wrap`:

- `a_401_refreshes_once_then_pauses_as_sign_in_ended` (spec). (a) Responses answers 401, then completes: the issuer received exactly one refresh request; the second Responses request carries the new access token; the stream ends in `Done`; the record holds the new pair. (b) Responses answers 401 twice: the error's class is `SignInEnded` and its status 401; `retry_action` of it is `Pause`; Responses received exactly two requests and the issuer exactly one refresh; the record is still `signed_in` with the rotated pair, so the second 401 left it alone. (c) The stored token has expired but its earliest-refresh time is in the future: `current` hands it out with no request; Responses answers 401; the rejected path then refreshes at once; the second request carries the new token. This is "the record's token, not a fresh one".
- `a_record_changed_by_another_process_pauses_the_session` (spec): one good request first. Then, between requests, the test rewrites the record as another process would, in turn: `signed_out`; `signed_in` for another `sub` with other tokens; `signed_in` without plan usage; removed. After each, `stream` is an error of class `SignInEnded`; `retry_action` is `Pause`; Responses received no further request, so no token of the other account was ever sent; and the record's bytes are as the test wrote them.
- `a_refresh_that_keeps_failing_is_retried_as_dropped`: the token endpoint answers 500 with an expired stored token: `stream` is class `Dropped`, nothing reached Responses, and through `with_retries` with a `FakeClock` the call is made again after a backoff. The token endpoint received one request per attempt: with nothing unexpired to hand out, the cool-down holds nothing back.
- `the_lead_and_a_sidekick_share_one_source`: put the provider in a `Providers` map; apply `map` with a second `ScanningProvider`, as the supervisor does (`supervisor.rs:597-605`); take the OpenAI entry twice, as a lead and a sidekick session do. With a due token and a delayed token answer, two streams started at once make one refresh request, and both Responses requests carry the new token.
- `plan_access_is_not_built_while_a_base_url_is_set`: `plan_openai(.., true)` is `BaseUrlSet`, and its text names the setting and no URL but `https://api.openai.com`. `plan_openai(.., false)` returns a provider whose `id()` is `OpenAi`; no request is made in this test.
- `no_plan_error_or_stop_can_print_a_token`: `PlanStop`, `Cause` and `PlanBuildError` are printed with `Debug`, and `PlanBuildError` with `Display`, after a run that used `fake-access-1`; none holds it. `PlanSource` has no `Debug`: the source of `source.rs` before its tests module does not contain `Debug for PlanSource`, and the line before `pub(crate) struct PlanSource` does not derive `Debug`.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::source`.

## 3c verification

**The builder runs:**

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-code --bin fusor -- chatgpt:: credentials:: output::
cargo test --locked -p fusor-provider
git diff --stat -- Cargo.lock
git diff -- crates/fusor-code/src/chatgpt/refresh.rs | grep '^-[^-]'
git grep -n "plan_openai\|PlanSource::new\|OpenAiProvider::plan" -- crates ':!crates/fusor-code/src/chatgpt' ':!crates/fusor-provider'
git status --short -- Cargo.toml crates/fusor-policy crates/fusor-provider crates/fusor-agent crates/fusor-supervisor crates/fusor-tui crates/fusor-code/src/launch.rs crates/fusor-code/src/headless.rs crates/fusor-code/src/tui_cmd.rs crates/fusor-code/src/main.rs crates/fusor-code/src/setup.rs
```

`Cargo.lock` shows one insertion. The last three commands print nothing: `refresh.rs` lost no line, nothing outside the sign-in module names the new functions, and no file outside this part changed. The last is `git status`, which also sees a new file that is not yet tracked.

**Sandbox limits: left to the integrator:**

- the commit hook;
- `cargo test --locked -p fusor-code` in full: other unit tests start `git`, and the integration tests start the `fusor` binary;
- `cargo deny check`: it may need the network. The graph gains no crate, so it should pass unchanged;
- any `chatgpt::source` or `chatgpt::refresh` test the sandbox could not run for want of a loopback socket, listed by name. All of 3c's tests need one, except `plan_access_is_not_built_while_a_base_url_is_set`.

## 3c: out of scope

- Everything in "Out of scope for all of step 3" at the end of this plan.
- Everything of 3d: the closed flag, `drain`, `DRAIN_WAIT`, `drain_plan`, and any change to `launch.rs`, `headless.rs` or `tui_cmd.rs`.
- Any change to `refresh.rs` but the one read-only entry: `Stored`, `stored`, its private `stored_at` and their test. No existing line of `refresh.rs` is edited or removed. The entry does not lock, write, end a sign-in, send a request or run discovery.
- Any change to `store.rs`, `token.rs`, `flow.rs` or `issuer.rs`. If the source cannot be built on them as merged, the builder stops and reports.
- Any change under `crates/fusor-provider`, `crates/fusor-supervisor`, `crates/fusor-agent` or `crates/fusor-tui`.
- A token or an expiry kept in memory between calls. The time a cool-down ends is the one thing kept.
- A cool-down on the 401 path, or one that answers `Unavailable` without trying when the stored token has expired.

## 3c: how the reviewer checks it

1. `Cargo.lock` has one inserted line, `"async-trait",` in the `fusor-code` entry, and no new `[[package]]`. Nothing under `crates/fusor-policy` or `crates/fusor-provider` changed.
2. The trait implementation passes only a `SecretString` each way. `source.rs` imports from `fusor_provider` only `PlanStop`, `PlanTokenSource`, `OpenAiProvider` and `Provider`.
3. In `get`: the gate is taken inside the spawned task, before any read of the record, and released before the answer is sent; the tail is awaited inside the same task; the handle is pushed under the mutex, before the caller waits.
4. The gate cannot be shown by a count of requests when the refresh succeeds, because the record lock gives the same count. Read it: without the gate, each of the eight callers in `concurrent_requests_in_one_process_share_one_refresh` would reach `store::lock_within` on a blocking thread (`refresh.rs:214-218`).
5. **The cool-down.** `refresh.rs` gained `Stored`, `stored` and `stored_at` and lost no line. `stored` calls only `store::load`, `Current::check` and `usable`. In `get`, only the `current` path reads or starts a cool-down. Remove the line that starts it after an `Ok` for a moment: step 1 of `a_failed_refresh_is_not_repeated_while_the_stored_token_lasts` counts eight requests and fails. Restore it. Make `replace` honour the cool-down for a moment: step 3 fails. Restore it.
6. `Cause` is set by a `match` on `Ended` and on the `RefreshError` variant. `git grep -n "to_string()\|format!" crates/fusor-code/src/chatgpt/source.rs` shows nothing before the tests module that touches a `RefreshError`.
7. The module's three guard tests (`mod.rs:73-235`) pass and now cover `source.rs`. `source.rs` has one tests module, at its end, and no other `#[cfg(test)]`.
8. **Nothing reaches it.** `git grep -n "plan_openai\|PlanSource::new\|OpenAiProvider::plan" -- crates ':!crates/fusor-code/src/chatgpt' ':!crates/fusor-provider'` prints nothing. This is the pin until 3d's guard test merges.
9. The two spec tests of this part exist under their names. With 3a and 3b, all eight step 3 tests of the spec exist, as the table at the top says.
10. `cargo build --release -p fusor-code` passes. `fusor --help` prints what it printed at the base commit.
11. Nothing under "3c: out of scope" appears in the diff.

---

# Part 3d: the scanner test, the drain and the launch field

**Base:** `main` after 3c merges. **Estimate:** about 430 changed lines (about 100 of code, about 330 of tests), up to 600. **Needs from the integrator:** nothing.

## 3d files

| File | Change |
|---|---|
| `crates/fusor-code/src/chatgpt/source.rs` | The closed flag beside the handle list; the second check inside the task; `drain`, `DRAIN_WAIT`, `DRAIN_NOTICE`, `drain_plan`; seven tests. |
| `crates/fusor-code/src/launch.rs` | `Launch` (136-178) gains `plan: Option<PlanSource>`; the one place that builds a `Launch` (811-839) sets `None`. |
| `crates/fusor-code/src/headless.rs` | `finish_plan`, which prints the two lines; `run` (474-493) calls it; `drive`'s destructuring (899-922) names the field. |
| `crates/fusor-code/src/tui_cmd.rs` | `chat` (205-304) calls `finish_plan` before it returns. |

No manifest or lock change. `refresh.rs`, `store.rs`, `token.rs`, `flow.rs`, `issuer.rs`, `fake.rs` and everything under `crates/fusor-provider`, `crates/fusor-agent` and `crates/fusor-supervisor` do not change.

The module's rules still bind `source.rs` (see 3c). In particular it prints nothing: the two stderr lines are written in `headless.rs`.

## 3d tasks

### Task 3d.1: the scanner test and the drain

**File:** `source.rs`.

**Builds on:** `get` and the handle list of 3c; `wrap` and `FakeResponses` (3c); `revocation_held` (`fake.rs:126`).

**Change.**

- The struct under the tasks mutex gains `closed: bool`.
- `get`, step 1: under that mutex, return `Unavailable` when `closed`; otherwise spawn and push before the mutex is released.
- `get`, step 2: inside the task, after the gate is taken and before any read of the record or call to refresh, read `closed` again under the mutex. When it is set, answer `Unavailable` and end the task.
- `const DRAIN_WAIT: Duration` of 35 seconds and `const DRAIN_NOTICE: Duration` of one second.
- `async fn drain(&self, limit: Duration) -> bool`, as in "The drain before shutdown".
- `pub(crate) async fn drain_plan(plan: Option<PlanSource>, on_wait: impl FnOnce()) -> bool`: true for `None`. Otherwise it calls a private `drain_noting(plan, DRAIN_WAIT, DRAIN_NOTICE, on_wait)`: start the drain; if it has not ended after the notice time, call `on_wait` once and go on waiting for the same drain; return its answer. `on_wait` is how the caller prints: `source.rs` itself prints nothing.

**Tests,** in `source.rs`:

- `a_refreshed_token_is_redacted_by_the_wrappers_scanner_and_never_sent_in_a_body`: one `Arc<Scanner>` is given to `wrap`. After a request that forces a refresh, that scanner redacts the new access token and the new refresh token in a line of text, and so does a stream opened from it before the refresh (`Scanner::stream`). Then a request whose user message holds the new access token is refused: class `Invalid`, a message that names `chatgpt access token` and not the value, and Responses received no further request.
- `a_refresh_whose_caller_gave_up_is_finished_before_drain_returns`: a due token; the token answer is delayed by 300 ms. A task calls `current` and is aborted once the token endpoint has the request. `drain(5 s)` returns true, and at that moment, with no further wait, the record holds the new pair. Without the drain the test's own check would race the write.
- `a_drain_lets_the_refresh_in_flight_finish_and_starts_no_other`: a due token; the token endpoint answers 500 after a delay of 300 ms, so the refresh in flight fails for now and writes nothing. One task calls `current`; once the token endpoint has its request, a second task calls `current` and waits at the gate. Then `drain(5 s)` is started. It returns true. **The token endpoint received exactly one request.** The first caller got the stored token, and the second got `Unavailable`. The source is built with a cool-down of zero, so the count shows the closed flag and not the cool-down.
- `drain_stops_new_refreshes_and_gives_up_at_its_limit`, in two halves, each with its own source, because a drained source is closed for good. First half: after `drain`, `current` is `Unavailable` and the issuer receives nothing. Second half, on a fresh source: with a refreshed grant that cannot be written and a revocation held for two seconds (`revocation_held`, `fake.rs:126`; the write is made to fail as `refresh.rs:765` does), `drain(100 ms)` returns false. **A drain that gives up keeps the handles it could not finish:** they go back on the source's list, so a later drain waits for the same work. A second `drain(5 s)` is then started while the revocation is still held: it must still be pending after 300 ms, and it returns true only once the test releases the revocation, at which point the issuer has received that one revocation request. A drain that dropped the unfinished handles would return true at once from an empty list, and this test must fail for it.
- `a_source_with_nothing_in_flight_drains_at_once`: after twenty requests in date, `drain` returns true in under 100 ms and the task list is empty. `drain_plan(None, ..)` is true, and neither call runs `on_wait`.
- `a_drain_that_has_to_wait_says_so_once`: with the held revocation of the test above, `drain_noting` with a limit of 5 s and a notice time of 50 ms calls `on_wait` exactly once and returns true. With a limit of 100 ms and a notice time of 50 ms it calls `on_wait` once and returns false.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::source`.

### Task 3d.2: the launch field, the two call sites and the guard test

**Files:** `launch.rs`, `headless.rs`, `tui_cmd.rs`; one test in `source.rs`.

**Change.**

- `launch.rs`: the field `pub plan: Option<PlanSource>` on `Launch`, with a comment: the ChatGPT token source, when OpenAI runs on plan access; step 5 sets it. `plan: None` where the `Launch` is built.
- `headless.rs`: `pub(crate) async fn finish_plan(plan: Option<PlanSource>)`. It calls `drain_plan` with an `on_wait` that prints the waiting line to stderr, and prints the gave-up line when the answer is false. The two lines are the texts in "The drain before shutdown", each a constant. This is the only place that prints either.
- `headless.rs`, in `run`: `Ok(mut launch)`; take `launch.plan` before `drive`; after `drive` returns, `finish_plan`. Then return the code. `drive`'s destructuring gains `plan: _`.
- `tui_cmd.rs`, in `chat`: clone `launch.plan` after the launch is known good (after line 220); before the final return (line 303), `headless::finish_plan`. There is no other return after the launch exists. `tui_cmd.rs` already uses `headless` (`tui_cmd.rs:21`).
- With `plan` always `None`, `finish_plan` returns at once and prints nothing. An API-key user's exit is unchanged.

**Test,** in `source.rs`:

- `nothing_at_launch_builds_plan_access_yet`: walk `crates/fusor-code/src` at run time, into every directory but `chatgpt`, and read every `.rs` file, as the module's guard tests read theirs (`mod.rs:43-65`; that walk is flat, this one is not). None holds `plan_openai`, `OpenAiProvider::plan` or `PlanSource::new`. The walk found `launch.rs`, `headless.rs`, `tui_cmd.rs`, `setup.rs` and `main.rs`, so an empty walk cannot pass. `launch.rs` holds `plan: None` exactly once and no `plan: Some`. A comment on the test says: step 5 removes it. The walk covers this crate only. `OpenAiProvider::plan` is public, so another crate could call it; the reviewer's check 6 covers that.

**Run:** `cargo test --locked -p fusor-code --bin fusor -- chatgpt::`. The unit tests of `launch.rs` and `headless.rs` start `git` (`launch.rs:1035`, `headless.rs:1368`), so the builder cannot run them; the build proves the new field is set and named everywhere.

## 3d verification

**The builder runs:**

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo clippy --locked -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --locked --workspace --tests
cargo build --locked --release -p fusor-code
cargo test --locked -p fusor-code --bin fusor -- chatgpt:: credentials:: output::
git status --short -- Cargo.toml Cargo.lock crates/fusor-code/Cargo.toml crates/fusor-policy crates/fusor-provider crates/fusor-agent crates/fusor-supervisor crates/fusor-tui crates/fusor-code/src/chatgpt/refresh.rs crates/fusor-code/src/chatgpt/fake.rs
```

The last command prints nothing; `git status` also sees a new file that is not yet tracked.

**Sandbox limits: left to the integrator:**

- the commit hook;
- `cargo test --locked -p fusor-code` in full: the unit tests of `launch.rs` and `headless.rs` start `git`, and the integration tests start the `fusor` binary. They are what shows that `-p` and the chat still exit as before with the new field and the drain;
- any `chatgpt::source` test the sandbox could not run for want of a loopback socket, listed by name. All of 3d's need one, except `nothing_at_launch_builds_plan_access_yet`.

After 3d merges nothing a person can reach has changed. The first live run needs the commands of step 5; it settles the three cells of "Needs the integrator first" and every row marked "to verify".

## 3d: out of scope

- Everything in "Out of scope for all of step 3" at the end of this plan.
- Any change to `refresh.rs`, `store.rs`, `token.rs`, `flow.rs`, `issuer.rs` or `fake.rs`.
- Any change under `crates/fusor-provider`, `crates/fusor-supervisor`, `crates/fusor-agent` or `crates/fusor-tui`. Any manifest or lock change.
- A drain limit other than 35 seconds, or a check of the closed flag inside `refresh.rs` (between the discovery, the lock and the request). That case is an accepted loss.
- A change to what a second interrupt does (`headless.rs:1184-1187`).
- A drain in `launch::prepare`'s error returns, in `fusor login` or in `fusor setup`: step 5 ("For step 5").

## 3d: how the reviewer checks it

1. No manifest or lock change. Nothing under `crates/fusor-policy`, `crates/fusor-provider`, `crates/fusor-agent` or `crates/fusor-supervisor` changed, and `refresh.rs` did not change.
2. **The closed flag.** It is a field of the struct that holds the handle list, under one `std::sync::Mutex`. In `get`, the check, the spawn and the push happen under one hold of that mutex. Inside the task, the flag is read again after the gate is taken and before anything else. Remove that second read for a moment: `a_drain_lets_the_refresh_in_flight_finish_and_starts_no_other` counts two requests and fails. Restore it.
3. **The tail.** The tail handle is awaited inside the spawned task. Move that wait out of the task for a moment: the second half of `drain_stops_new_refreshes_and_gives_up_at_its_limit` fails, because `drain(100 ms)` no longer sees the held revocation and returns true. Restore it. (`a_refresh_whose_caller_gave_up_is_finished_before_drain_returns` does not fail on this: on the success path the write ends before `refresh_with_tail` returns, `refresh.rs:243-252`, `282`, and the tail has nothing left to do.)
4. `wrap` gives the wrapper and the source the same scanner. Give the source `Scanner::empty()` for a moment: `a_refreshed_token_is_redacted_by_the_wrappers_scanner_and_never_sent_in_a_body` fails. Restore it.
5. In `headless::run` the call to `finish_plan` is inside `block_on`, after `drive`, before `shutdown_timeout`. In `chat` it is before the only return that follows a good launch. `launch::prepare` sets `plan: None` and calls nothing in `chatgpt::source`. The two stderr lines are the plan's words, and the gave-up line does not say "exit".
6. **Nothing builds plan access.** `nothing_at_launch_builds_plan_access_yet` walks every source file of `fusor-code` outside `chatgpt`. Add a call of `PlanSource::new` to `output.rs` for a moment: it fails. Remove it. For the other crates: `git grep -n "OpenAiProvider::plan" -- crates ':!crates/fusor-provider' ':!crates/fusor-code/src/chatgpt'` prints nothing.
7. The module's three guard tests (`mod.rs:73-235`) pass. `source.rs` has one tests module, at its end, and holds no printing call.
8. `cargo build --release -p fusor-code` passes. `fusor --help` prints what it printed at the base commit, and a run with an API key sends the bytes it sent before (the key pin of 3a) and exits as fast as before.
9. Nothing under "3d: out of scope" appears in the diff.

---

## Out of scope for all of step 3

Do not start any of this. Each belongs to a later step, or to nobody.

- Any change to `crates/fusor-policy`. It is frozen.
- `fusor login`, `fusor logout`, `--openai-auth`, `providers.openai.auth`, access selection, the launch stops and their texts, the destinations line, the notice. Any call of `plan_openai` outside tests. Removing the dead-code allowance on `mod chatgpt;`.
- `fusor setup`: it builds its providers from keys as today (`setup.rs:163-179`).
- Cost: `billing`, `cost_usd: 0`, the meter, the nullable `max_tokens`, the `auto` tier in the log, the plan tally, any change to `fusor-agent` or `fusor-store`, the schema bump.
- The prompts, `PlanAccessStopped`, `RunReport.plan_access`, the unattended stderr line, the key clause of a hint, `Supervisor::use_openai_key`, the access switch. Any change to `fusor-supervisor`.
- A signal on the `Provider` trait that reports the access. Step 4 adds it.
- `chatgpt-models.json`, the display names, the plan's model check at launch, price rows for plan models.
- A change to what happens when a transient class runs out of retries (correction 6).
- Tool grouping of any form other than flat; a new header; a user agent on plan requests; `previous_response_id`; WebSocket transport.
- README, `SECURITY.md`, `docs/headless.md` and the changelog: nothing a person can reach changes.
- Any real request to an OpenAI host, in a test or by hand. Any fetch of OpenAI's pages. Reading any other program's stored login.
