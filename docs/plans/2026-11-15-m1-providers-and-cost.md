# M1 Plan 3: Providers and cost

> **Status: built and merged (2026-12-13).** All 11 tasks are on `main`. Nothing below this note has been rewritten; where the build differs from the task text, the code and these notes win.
>
> **As built, where it differs from the task text below:**
> - **Cache tiers** default to short for `-p` without delegation. In chat and delegating runs, Claude models take the long tier and others the short one, including through OpenRouter. A `/model` switch takes the new model's tier. An explicit provider setting wins.
> - **Cache output** has changed since Ruling P4. `fusor stats` shows one write column per tier with writes, JSON reports `cache_writes` by tier, and `cacheTtl` accepts provider tier names. See [Cache tiers](../../README.md#cache-tiers) for the short and long sums retained for one release in stats and `-p` JSON.
> - **Sidekick waits** keep the child session open. After the supervisor waits out a rate limit, the sidekick retries the same request with its history intact.
> - **Profiles** are version 2 (`name@2/level`), with Standard and Max levels chosen by `--level` or settings.
> - **Routing** is rules only. A rule matches a protected directory itself, any path component and any ASCII case. The lead's override of the router's advice is journalled and shown in the task panel.
> - **Failed attempts** are priced at the model that made them, including after a model switch.
>
> **Known and not fixed:** no live provider call has been made by the test suite (the OpenRouter smoke test is ignored by default); at Max, a task touching more than 8 files gets routing advice to keep it with the lead, which the lead can override with a reason; it is not an enforced limit.

> **Execution:** each task is one branch and one pull request from an up-to-date `main`, built by one agent with one review and one fix round. Steps use checkbox (`- [ ]`) syntax, and every assertion written as a comment in a test sketch becomes a real `assert!`. Step 4 of every task also runs `cargo build --workspace --tests`, so a new field or variant that breaks a struct literal in another crate fails that task, not CI. Several test-name filters go after `--` (`cargo test -p <crate> -- a b c`). The tree builds and passes after every task: no task consumes what a later task produces.

**Goal.** Run Fusor with the spec's default pairing, an Opus 5.5 lead and a GPT-6 Luna sidekick, through direct keys or one OpenRouter key, and see what every run cost per model. Then add what keeps that usable over a working day: a first-run `fusor setup`, compaction for long sessions, waits that outlast rate limits, per-provider caching, the Standard and Max effort levels and advisory routing.

**Already built.** M0 and plan 1 give a headless `-p` harness in which an Anthropic lead delegates to an Anthropic sidekick through `fusor-supervisor`, with landing, gates, a dated price table (`crates/fusor-provider/src/pricing.rs`, `prices.json`), per-session spend (`SpendMeter`), `fusor stats` (`crates/fusor-code/src/stats.rs`) and error classes with retries (`crates/fusor-provider/src/{errors.rs,retry.rs}`). Plan 2 (safety) is parked part-built: the secret scanner and `ScanningProvider`, `.fusorignore`, ask classes, `path_operands` and the sandbox scope code exist; the auto reviewer, the OS sandbox and the injection suites do not, and this plan neither builds nor depends on them. `ProviderId { Anthropic, OpenAi, OpenRouter, Local }` already exists in `fusor-protocol`, the secret rules already know OpenAI and OpenRouter key formats, and child processes already lose `OPENAI_API_KEY` and `OPENROUTER_API_KEY`.

**Order.**

- Task 1 comes first; everything else needs it.
- **Providers:** 1 → 2 → 3 → 4 → 5 → 6.
- **Compaction:** Task 7 needs only Task 1 and may run in parallel with Tasks 2 to 6.
- **Waits:** Task 8 needs only Task 1 and may run in parallel with Tasks 2 to 7, but merges before Task 6, which adds the retired model's replacement to its `pause_hint`. Tasks 7 and 8 both edit `crates/fusor-agent/src/session.rs` in different functions; whichever merges second rebases.
- **Tuning:** Task 9 needs Task 5; Task 10 needs Task 6; Task 11 needs Task 10.

**First usable milestone: Task 3.** After it, `fusor -p "..." --sidekick-model openai:gpt-6-luna` with `ANTHROPIC_API_KEY` and `OPENAI_API_KEY` set delegates to a GPT sidekick, and the run ends with a cost line per model; `fusor stats last` shows the same split. Task 5 adds the one-key OpenRouter route, and Task 6 makes the default pairing appear without flags.

**Compaction, judged.** The default lead, Opus 5.5, has a very large context window, so a `-p` run rarely overflows it; long sessions are a TUI problem (plan 5). But a session that grows to hundreds of thousands of tokens pays for them on every request, and an OpenRouter or OpenAI lead may have a smaller window. A simple version (Task 7) is therefore built now, in parallel with the provider chain, so the TUI starts on a session that can run all day. The spec's full re-injection table, shrink ladder and cold-wake rebuild go to Later.

## Done when

1. With an Anthropic and an OpenAI key, `fusor -p` delegates to a GPT-6 Luna sidekick, and the text result, the JSON result and `fusor stats` show cost per `provider:model`, the lead and sidekick split, and the price table's date with an "estimate may be stale" label when it is old.
2. With only an OpenRouter key, the same run sends both models through OpenRouter, with a sticky `session_id`, `data_collection: deny` and no `provider.order`.
3. Luna edits files with `apply_patch`, and the user's `Edit` and `Write` rules judge those edits exactly as they judge Claude's.
4. `fusor setup` finds or asks for keys, tests each, picks the pairing, prints where code will be sent, and says plainly that the sandbox and the auto reviewer are not available in this release.
5. A lead whose context passes its threshold compacts itself, keeps the plan and every task's state, and never loses history to a failed summary; a context overflow compacts once and retries.
6. A rate limit makes a sidekick wait and resume by itself, and a lead wait up to a set limit; a spend cap, credit, auth or retired-model error stops with the reason and the fix.
7. `--level max` runs the pairing's Max profile, and the lead gets routing advice it must give a reason to ignore.

## Rulings

Numbered P1, P2, … to keep them apart from plan 1's and plan 2's.

- **P1. Model names.** A model is written `provider:model` (`openai:gpt-6-luna`, `openrouter:openai/gpt-6-luna`). A bare `claude-*` name or alias means Anthropic and a bare `gpt-*` name means OpenAI, so every existing setting and flag keeps working; `default` and `opusplan` keep today's fallback to the default model (with `opusplan`'s note) and are handled before any of this. Any other bare name is a usage error naming the form.
- **P2. Price keys.** `prices.json` keys are `provider:model`, and a bare key means Anthropic, so the five existing rows and old logs price unchanged. Each new row records its source page; prices and ids for Luna and the OpenRouter upstreams are copied from the vendors' public pricing pages when Task 2 and Task 5 are built, never guessed.
- **P3. The logged prefix.** The blob that `anthropic::prefix_bytes` writes today (system blocks and tools as JSON) becomes Fusor's canonical, provider-neutral prefix form, moved to `fusor_provider::prefix` unchanged. It describes the `ModelRequest`, not any wire body, so `rebuild_requests` rebuilds requests for every provider and old logs read as before.
- **P4. Cache tiers.** `CacheTtl` keeps its two values and their `5m`/`1h` serde names, read as the short and the long tier. Each provider maps a tier to its own wire value and duration (`fusor_provider::cache::ttl_duration`); `Usage.cache_write_5m` and `cache_write_1h` and the matching `Rates` columns hold short-tier and long-tier writes. No log or schema migration is needed; a provider that charges nothing for writes prices them at zero.
- **P5. OpenAI API.** The OpenAI provider uses the Responses API statelessly (`store: false`, encrypted reasoning included), and replays each reasoning item verbatim as `ContentBlock::Raw` so tool turns stay valid. `Effort::Max` and `XHigh` clamp to the highest effort the model accepts, from a small table in the provider.
- **P6. OpenRouter API.** The OpenRouter provider uses its OpenAI-compatible Chat Completions endpoint for every upstream. `apply_patch` is offered there as an ordinary function tool with the same operation schema, because the native tool type exists only in OpenAI's Responses API; Task 4's per-model failure counts show whether that costs edits.
- **P7. Canonical tools.** A tool may name the canonical calls that rules judge (`Tool::canonical`). `apply_patch`'s `create_file` is judged as `Write` and `update_file` and `delete_file` as `Edit`, on the operation's path, through the existing `evaluate` with no policy change. The model sees one call per operation, so a patch never half-applies across files.
- **P8. Key storage.** Keys come from the environment first, then from `~/.fusor/credentials.json`, which `fusor setup` writes with mode 0600 and which Fusor refuses to read if group or others can. The OS keychain is Later. Every loaded key joins `KnownSecrets`' extras.
- **P9. Which model is the lead.** The lead is `--model`, else Fusor's new `lead.model` key, else Claude Code's `model` setting, else the default pairing. `lead.model` sits above `model` because `fusor setup` writes the pairing and Claude Code's `model` names only Claude models. The sidekick is `--sidekick-model`, else `sidekick.model`, else the pairing's sidekick; a bare Claude model from `model` goes through OpenRouter (`openrouter:anthropic/<id>`) when only an OpenRouter key is present.
- **P10. Default pairing.** With no model named, the pairing comes from the keys present: direct Anthropic and OpenAI keys give Opus 5.5 with Luna; otherwise an OpenRouter key gives the same pair through OpenRouter; otherwise an Anthropic key gives Opus 5.5 with Haiku 5.5, labelled "same-vendor fallback". An OpenAI key alone is refused with a message naming the keys that work (owner question 2).
- **P11. Summary call.** The compaction summary is an ordinary, logged and metered model turn on the lead's own provider, system blocks and tools, so it reuses the cached prefix and `rebuild_requests` reproduces it. This narrows plan 1's sketched `Compactor` API to supplying what is re-injected; the session owns the call.
- **P12. Lead waits.** The lead waits out a rate limit inside its session up to `providers.maxWaitMinutes` (default 60, read only from `~/.fusor/settings.json`) instead of the fixed 15 minutes; past that it pauses with exit 4. Waits are in-process only; persisted waits are M2.
- **P13. Routing is advice.** The router never blocks a delegation. When it advises against one, `Delegate start` without a `reason` returns the advice as a tool error; with a `reason`, the task starts and the override is journalled.
- **P14. Profiles.** The draft profile format is JSON with a closed schema, embedded in the binary like `prices.json`; there are no user profile files yet. The spec's YAML form and user-written profiles are Later, because no YAML parser is in the workspace and M1 needs only the built-ins.

---

### Task 1: Model references and a provider per role

**Files:**
- Modify: `crates/fusor-provider/src/{lib.rs,models.rs,pricing.rs,anthropic/request.rs}`, create `crates/fusor-provider/src/{prefix.rs,providers.rs}`
- Modify: `crates/fusor-protocol/src/usage.rs` (`Display` for `ModelRef`), `crates/fusor-agent/src/{session.rs,rebuild.rs,fake.rs}`, `crates/fusor-supervisor/src/supervisor.rs`, `crates/fusor-code/src/{headless.rs,stats.rs}`
- Test: `crates/fusor-provider/tests/{models.rs,pricing.rs}`, `crates/fusor-agent/tests/rebuild.rs` (with a fixture log written by `main` before this task), `crates/fusor-supervisor/tests/supervisor.rs`, `crates/fusor-code/tests/headless.rs`

**Interfaces:**
- Produces:
  - `fusor_provider::models::parse_model_ref(s: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<ModelRef, ModelRefError>`, resolving `ALIASES` first and then Ruling P1. `headless` still runs `choose` first, so `default` and `opusplan` fall back as today and never reach `parse_model_ref`. `impl Display for ModelRef` prints `provider:model`.
  - `PriceTable::lookup_ref(&ModelRef)` and `require_ref(&ModelRef)` (Ruling P2). `Session::new` and `Summary::from_session` price by `ModelRef`.
  - `fusor_provider::prefix::{prefix_bytes, parse_prefix}`, moved from `anthropic::request` with identical output (Ruling P3); `anthropic` re-exports them for one release. `session.rs` and `rebuild.rs` import the neutral path.
  - `fusor_provider::Providers`: a map from `ProviderId` to `Arc<dyn Provider>` with `get(ProviderId) -> Result<Arc<dyn Provider>, MissingProvider>`. `SupervisorDeps.provider` becomes `providers: Providers`; the lead uses `providers.get(lead.provider)` and each sidekick `providers.get(SidekickConfig.model.provider)`, each wrapped in `ScanningProvider` as the single provider is today.
  - `FakeProvider` takes its `ProviderId`, so tests can tell two apart.
  - `headless`: `--model` and `--sidekick-model` parse through `parse_model_ref`. A model whose provider is not built yet fails with exit 2, "fusor: provider openai is not available yet".
- Consumes: `ModelRef`, `ProviderId` (`fusor-protocol`), `ScanningProvider` (`fusor-agent`).

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn parses_provider_prefixed_and_bare_models()   // "openai:gpt-6-luna", "openrouter:openai/gpt-6-luna",
                                                        // "opus" → anthropic alias, "gpt-6-luna" → OpenAi, "llama-3" → error naming the form
#[test] fn default_and_opusplan_still_fall_back()       // --model default and --model opusplan run the default model; opusplan prints its note
#[test] fn prices_key_by_provider_and_bare_means_anthropic()
#[tokio::test] async fn sidekick_uses_its_own_provider() // two FakeProviders; the lead's sees only lead requests
#[test] fn old_logs_still_rebuild()                     // fixture log from main → rebuild_requests byte-identical
#[test] fn p_model_with_unbuilt_provider_exits_2()
```

- [ ] **Step 2:** Run `cargo test -p fusor-provider -p fusor-agent -p fusor-supervisor -p fusor-code -- parses_provider default_and_opusplan prices_key sidekick_uses old_logs p_model_with`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p fusor-provider -p fusor-agent -p fusor-supervisor -p fusor-code` and `cargo build --workspace --tests`. Expected: PASS.
- [ ] **Step 5:** Commit: `refactor(provider): models name their provider, and lead and sidekick each get their own`.

---

### Task 2: The OpenAI provider

**Files:**
- Create: `crates/fusor-provider/src/openai/{mod.rs,request.rs,sse.rs}`, `crates/fusor-provider/tests/openai.rs`, fixtures under `crates/fusor-provider/tests/fixtures/openai/`
- Modify: `crates/fusor-provider/src/{lib.rs,errors.rs,provider.rs}`, `crates/fusor-provider/prices.json` (Luna row with source), `crates/fusor-agent/src/session.rs` (sets `session_key`)

**Interfaces:**
- Produces:
  - `OpenAiProvider::new(base_url: Url, api_key: SecretString)`, `id() == ProviderId::OpenAi`, streaming `POST /v1/responses`.
  - `ModelRequest.session_key: Option<String>`, set by the session to its session id; OpenAI sends it as the prompt cache key and OpenRouter (Task 5) as `session_id`. Anthropic ignores it.
  - Request mapping: system blocks joined into `instructions`; user and assistant text, `ToolUse` as `function_call`, `ToolResult` as `function_call_output`, `ContentBlock::Raw` reasoning items replayed verbatim (Ruling P5); tools as function tools; `max_tokens` as `max_output_tokens`; `Effort` as `reasoning.effort`, clamped.
  - Usage mapping: `input = input_tokens − cached_tokens`, `cache_read = cached_tokens`, writes zero, `output = output_tokens` (which includes reasoning), `thinking = Some(reasoning_tokens)`.
  - `classify_openai(status, headers, body) -> ErrorClass`: 429 with a reset header → `RateLimited { retry_after }`, `insufficient_quota` → `CreditsExhausted`, 401 and 403 → `Auth`, an unknown or retired model → `RetiredModel`, `context_length_exceeded` → `ContextOverflow`, 5xx → `Overloaded`.
- Consumes: `Provider`, `ModelRequest`, `StreamEvent`, `ProviderError` (`provider.rs`), `with_retries` (`retry.rs`).

- [ ] **Step 1: Write the failing tests** (wiremock serving recorded SSE fixtures):

```rust
#[tokio::test] async fn request_body_matches_fixture()
#[tokio::test] async fn streams_text_and_tool_calls()
#[tokio::test] async fn usage_counts_reasoning_in_output_and_cached_as_read()
#[tokio::test] async fn reasoning_items_replay_verbatim()   // second request carries the first's reasoning item byte for byte
#[test] fn effort_max_clamps_to_the_models_highest()
#[test] fn classify_openai_maps_limits_quota_auth_and_context()
#[test] fn turn_cost_prices_luna_from_the_table()           // output includes reasoning tokens, so spend is not undercounted
```

- [ ] **Step 2:** Run `cargo test -p fusor-provider --test openai`. Expected: FAIL.
- [ ] **Step 3:** Implement. Check the Responses API's streaming events, usage fields and reasoning options against OpenAI's public docs at build time and record the page and date in `openai/mod.rs`.
- [ ] **Step 4:** Run `cargo test -p fusor-provider -p fusor-agent` and `cargo build --workspace --tests`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(provider): OpenAI Responses provider with usage, effort and error classes`.

---

### Task 3: A delegated run with an OpenAI sidekick, and what it cost

**Files:**
- Modify: `crates/fusor-code/src/{headless.rs,output.rs,stats.rs,main.rs}`, `crates/fusor-config/src/settings.rs` (`providers.openai.baseUrl` and `providers.openrouter.baseUrl`, honoured only from `Scope::FusorUser` like the Anthropic one)
- Test: `crates/fusor-code/tests/{delegation.rs,stats.rs,headless.rs}`, `crates/fusor-config/tests/settings.rs`

**Interfaces:**
- Produces:
  - `headless::provider_keys(env, settings) -> ProviderKeys`, reading `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` and `OPENROUTER_API_KEY`. `headless` builds a `Providers` holding only the providers the lead and the sidekick use; a missing key exits 2 naming its variable. Every loaded key goes into `KnownSecrets::from_env`'s extras.
  - `SidekickConfig.model` comes from the parsed sidekick reference; the hard-coded `ProviderId::Anthropic` goes.
  - At session start `-p` prints one stderr line naming the destinations: `fusor: sending code to anthropic (lead claude-opus-5-5), openai (sidekick gpt-6-luna)`.
  - At the end `-p` prints one stderr cost line: total, lead and sidekick per `provider:model`, and `prices as of <date>`, adding `(estimate may be stale)` when `PriceTable::is_stale`. The JSON result gains `fusor.cost_by_model` (`"provider:model"` → USD) and `fusor.prices_as_of`.
  - `fusor stats`: rows keyed by `provider:model`, a subtotal per provider, and the same stale label.
- Consumes: `Providers`, `parse_model_ref`, `require_ref` (Task 1); `OpenAiProvider` (Task 2).

- [ ] **Step 1: Write the failing tests** (two wiremock servers, Anthropic and OpenAI, base URLs set in the fixture's `~/.fusor/settings.json`):

```rust
#[test] fn p_delegates_to_an_openai_sidekick_and_reports_its_cost()
        // lead requests reach the Anthropic mock only, sidekick requests the OpenAI mock only;
        // exit 0; stderr cost line names both models; fusor.cost_by_model sums to total_cost_usd
#[test] fn p_openai_sidekick_without_key_exits_2_naming_it()
#[test] fn p_prints_destinations_at_start()
#[test] fn p_reports_stale_prices()
#[test] fn openai_key_is_redacted_from_tool_output()
#[test] fn stats_rows_are_per_provider_model()
#[test] fn openai_base_url_only_from_fusor_user_settings()
```

- [ ] **Step 2:** Run `cargo test -p fusor-code -p fusor-config -- p_delegates_to_an_openai p_openai_sidekick p_prints_destinations p_reports_stale openai_key_is stats_rows openai_base_url`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p fusor-code -p fusor-config` and `cargo build --workspace --tests`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(code): -p delegates to an OpenAI sidekick and reports cost per model`.

---

### Task 4: `apply_patch` for GPT sidekicks

**Files:**
- Create: `crates/fusor-tools/src/{patch.rs,apply_patch.rs}` (the V4A parser and applier, and the tool)
- Modify: `crates/fusor-tools/src/{lib.rs,registry.rs}`, `crates/fusor-agent/src/session.rs` (canonical evaluation, `FILE_TOOLS` handling for `apply_patch`), `crates/fusor-provider/src/openai/request.rs` (native tool), `crates/fusor-supervisor/src/supervisor.rs` (sidekick registry), `crates/fusor-code/src/stats.rs`
- Test: `crates/fusor-tools/tests/apply_patch.rs`, `crates/fusor-agent/tests/session.rs`, `crates/fusor-provider/tests/openai.rs`, `crates/fusor-supervisor/tests/supervisor.rs`, `crates/fusor-code/tests/stats.rs`

**Interfaces:**
- Produces:
  - `Tool::canonical(&self, input: &Value) -> Option<Vec<(&'static str, Value)>>`, defaulting to `None`. The session evaluates each canonical call with the existing `evaluate` and acts on the strictest result: any Deny denies the call, else any Ask asks once with the first ask's reason and class, else Allow (Ruling P7). The log records the real tool name and input.
  - `ApplyPatchTool`, named `apply_patch`, whose input is one operation `{type: "create_file"|"update_file"|"delete_file", path, diff}` with a V4A `diff`. Context that does not match fails the call with `is_error` and a message naming the first unmatched hunk, and writes nothing.
  - `ToolRegistry::sidekick_for(model: &ModelRef) -> ToolRegistry`: OpenAI models, direct or through OpenRouter, get `apply_patch` in place of `Edit` and `Write`; every other model keeps `sidekick_default()`.
  - OpenAI mapping: the `apply_patch` tool is sent as `{type: "apply_patch"}`; an `apply_patch_call` becomes a `ToolUse` named `apply_patch` with the operation as input, and its `ToolResult` goes back as `apply_patch_call_output { status, output }`. Check the shapes against OpenAI's apply_patch guide at build time.
  - `fusor stats`: `edit_failures` per `provider:model`, counting error results of `Edit`, `Write` and `apply_patch`, beside the call counts.
- Consumes: `evaluate`, `ToolCall` (`fusor-policy`, unchanged); `OpenAiProvider` (Task 2).

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn v4a_update_applies_hunks_with_context()
#[test] fn v4a_create_and_delete()
#[test] fn v4a_mismatched_context_fails_without_writing()
#[tokio::test] async fn apply_patch_is_judged_as_edit_by_rules()     // deny Edit(src/secret.rs) → apply_patch update on it is denied
#[tokio::test] async fn apply_patch_create_is_judged_as_write()
#[tokio::test] async fn openai_request_offers_native_apply_patch()
#[tokio::test] async fn apply_patch_call_round_trips_as_tool_use()
#[test] fn gpt_sidekick_gets_apply_patch_and_claude_keeps_edit()
#[test] fn stats_count_edit_failures_per_model()
```

- [ ] **Step 2:** Run `cargo test -p fusor-tools --test apply_patch` and the named tests in the other crates. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p fusor-tools -p fusor-agent -p fusor-provider -p fusor-supervisor -p fusor-code` and `cargo build --workspace --tests`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(tools): apply_patch for GPT sidekicks, judged by rules as Edit and Write`.

---

### Task 5: The OpenRouter provider

**Files:**
- Create: `crates/fusor-provider/src/openrouter/{mod.rs,request.rs,sse.rs}`, `crates/fusor-provider/tests/openrouter.rs`, fixtures under `crates/fusor-provider/tests/fixtures/openrouter/`
- Modify: `crates/fusor-provider/src/{lib.rs,errors.rs}`, `prices.json` (rows for `openrouter:anthropic/claude-opus-5-5`, `openrouter:openai/gpt-6-luna` and `openrouter:anthropic/claude-haiku-5-5`, with source), `crates/fusor-config/src/settings.rs` (`providers.openrouter.zdr`, FusorUser only), `crates/fusor-code/src/headless.rs`
- Test: `crates/fusor-code/tests/delegation.rs`

**Interfaces:**
- Produces:
  - `OpenRouterProvider::new(base_url, api_key, zdr: bool)`, streaming `POST /api/v1/chat/completions` (Ruling P6).
  - Body: `session_id` from `ModelRequest.session_key`; `provider: { data_collection: "deny", zdr }` and never `order`; for `anthropic/*` upstreams, `cache_control` with the request's TTL on the cached system block and the last tool; `reasoning: { effort }`; reasoning details on assistant turns replayed as `ContentBlock::Raw`.
  - Usage: `cache_read = cached_tokens`, the tier's write column from `cache_write_tokens`, `input` the rest of `prompt_tokens`, `output = completion_tokens` (reasoning included), `thinking` from the reasoning token count.
  - `classify_openrouter`: 402 → `CreditsExhausted`, 429 → `RateLimited`, 401 → `Auth`, context errors → `ContextOverflow`, upstream 5xx → `Overloaded`.
  - `headless`: an `openrouter:` model needs `OPENROUTER_API_KEY`; the destinations line names OpenRouter and the upstream.
  - `live_openrouter_smoke`, `#[ignore]`d and run only with `FUSOR_LIVE_OPENROUTER=1` and a key: one tiny delegated run through OpenRouter, capped at $0.50. It is the spec's "M1 tests the route end to end", run by hand (owner question 3).
- Consumes: `Providers` (Task 1), the Responses-shaped tool and reasoning handling of Task 2 where shared, `sidekick_for` (Task 4).

- [ ] **Step 1: Write the failing tests:**

```rust
#[tokio::test] async fn openrouter_body_sends_session_id_and_never_order()
#[tokio::test] async fn openrouter_body_denies_data_collection_and_sets_zdr_when_set()
#[tokio::test] async fn claude_upstream_gets_cache_control_with_ttl()
#[tokio::test] async fn openrouter_usage_maps_cached_and_writes()
#[test] fn classify_openrouter_402_is_credits()
#[test] fn p_runs_lead_and_sidekick_through_one_openrouter_key()   // one mock; both models; cost per model
#[tokio::test] #[ignore] async fn live_openrouter_smoke()
```

- [ ] **Step 2:** Run `cargo test -p fusor-provider --test openrouter` and `cargo test -p fusor-code -- p_runs_lead_and_sidekick_through`. Expected: FAIL.
- [ ] **Step 3:** Implement. Check the request fields and usage fields against OpenRouter's public API and prompt-caching docs at build time and record the pages and date.
- [ ] **Step 4:** Run `cargo test -p fusor-provider -p fusor-config -p fusor-code` and `cargo build --workspace --tests`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(provider): OpenRouter provider with sticky sessions, no data collection and cache TTLs`.

---

### Task 6: The default pairing and `fusor setup`

**Files:**
- Create: `crates/fusor-provider/src/pairing.rs`, `crates/fusor-code/src/{setup.rs,credentials.rs}`
- Modify: `crates/fusor-provider/src/{provider.rs,models.rs,anthropic/mod.rs,openai/mod.rs,openrouter/mod.rs}`, `crates/fusor-code/src/{main.rs,headless.rs,output.rs}`, `crates/fusor-config/src/settings.rs` (Fusor key `lead.model`), `crates/fusor-code/Cargo.toml` (`rpassword` for hidden key input)
- Test: `crates/fusor-provider/tests/pairing.rs`, `crates/fusor-code/tests/setup.rs`, `crates/fusor-code/tests/headless.rs`

**Interfaces:**
- Produces:
  - `Provider::check(&self) -> Result<Option<Vec<String>>, ProviderError>`: lists the models the key can use through the provider's free model-list or key endpoint. The default returns `None`, meaning unknown, and setup then skips the presence check.
  - `pairing::default_pairing(available: &BTreeSet<ProviderId>) -> Result<Pairing, NoPairing>` with `Pairing { lead: ModelRef, sidekick: ModelRef, label: Option<&'static str> }` (Ruling P10). `headless` uses it when no model is named (Ruling P9), replacing `DEFAULT_SIDEKICK` as the only default.
  - `models::RETIRED: &[(&str, &str)]` (retired id, suggested replacement). A `RetiredModel` error prints "model X is retired; try Y" in `-p` (through Task 8's `pause_hint`) and in setup.
  - Model choice follows Ruling P9, including the sidekick's precedence and a Claude `model` setting routed through OpenRouter.
  - `credentials::{load, store}` for `~/.fusor/credentials.json` (Ruling P8).
  - `fusor setup [--non-interactive]`:
    1. Finds keys in the environment and the credentials file. Interactively, asks for each missing one with hidden input; Enter skips it.
    2. Calls `check` on each key and prints ok, or the error class and fix. A bad key does not stop the others.
    3. Picks the pairing, confirms both models appear in `check`'s list when it has one (else the retired-model message), and writes `lead.model` and `sidekick.model` to `~/.fusor/settings.json`, keeping its other keys. It stores only keys typed in, never ones from the environment.
    4. Prints the pairing and its label, the destinations, the price table's date with the stale label, a warning for any chosen model with no price, and two fixed lines: "Sandbox: not available in this release; commands run with your user's rights." and "Auto reviewer: not available in this release; auto mode asks or denies as manual mode does."
- Consumes: `Providers` and the three providers (Tasks 1, 2, 5), `PriceTable`.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn pairing_prefers_direct_then_openrouter_then_fallback()   // OpenAI alone → NoPairing naming the keys that work
#[test] fn setup_writes_pairing_and_credentials_0600()   // mocks for all three; keys on stdin; settings.json keeps an unrelated key
#[test] fn setup_non_interactive_never_prompts()
#[test] fn setup_reports_bad_key_and_keeps_going()
#[test] fn setup_prints_destinations_and_not_available_lines()
#[test] fn setup_flags_retired_pairing_model_with_replacement()
#[test] fn credentials_file_readable_by_group_is_refused()
#[test] fn p_uses_credentials_file_key()
#[test] fn p_default_pairing_uses_luna_when_openai_key_set()
#[test] fn lead_model_setting_beats_claude_model_setting()
#[test] fn claude_model_setting_with_only_openrouter_key_goes_through_openrouter()   // sidekick from the pairing
```

- [ ] **Step 2:** Run `cargo test -p fusor-provider --test pairing` and `cargo test -p fusor-code --test setup`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p fusor-provider -p fusor-config -p fusor-code` and `cargo build --workspace --tests`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(code): fusor setup tests keys, picks the pairing and shows where code goes`.

---

### Task 7: Compaction, first version

**Files:**
- Create: `crates/fusor-agent/src/compact.rs`, `crates/fusor-supervisor/src/compactor.rs`
- Modify: `crates/fusor-protocol/src/event.rs` (`LogEvent::CompactionStarted { reason, messages }`, `LogEvent::HistoryReplaced`), `crates/fusor-provider/src/pricing.rs` and `prices.json` (`context_window`), `crates/fusor-agent/src/{lib.rs,session.rs,rebuild.rs}`, `crates/fusor-supervisor/src/supervisor.rs`, `crates/fusor-config/src/settings.rs` (interpret `autoCompactEnabled` and `autoCompactWindow`), `crates/fusor-code/src/{headless.rs,stats.rs}`
- Test: `crates/fusor-agent/tests/compact.rs`, `crates/fusor-supervisor/tests/supervisor.rs`, `crates/fusor-code/tests/stats.rs`

**Interfaces:**
- Produces:
  - `ModelPrice.context_window: Option<u64>`, filled for every shipped model from the vendors' model pages.
  - `LeadConfig.compact_at: Option<u64>`: 85% of the smaller of the model's window and `autoCompactWindow`; `None` when the window is unknown or `autoCompactEnabled` is false. A turn with no window prints one notice that compaction is off.
  - `pub trait Compactor: Send + Sync { fn reinject(&self) -> Vec<ContentBlock>; }` and `SessionDeps.compactor: Option<Arc<dyn Compactor>>` (Ruling P11).
  - The session's cycle, at the first safe point after a turn whose prompt tokens (input, cache reads and cache writes) reach `compact_at`, after `Inbox::at_safe_point` and before the next request is built:
    1. It logs `CompactionStarted { reason: Threshold, messages }`, where `messages` is how many history messages it summarizes (all of them here), and sends those messages plus the fixed `COMPACT_INSTRUCTION` user message, with the same system blocks and tools. The reply is an ordinary logged, metered `ModelTurn`, but neither the instruction nor the reply ever joins the history.
    2. It accepts the summary only if the reply is text with no tool call and its output tokens are under half the prompt tokens it replaces.
    3. On acceptance the history becomes one user message: the summary inside `<fusor_summary>`, then `reinject()`'s blocks, then every on-demand instruction body the session has placed so far (nested `CLAUDE.md` files and path rules, kept in load order, since `OnDemand` will not load them again), then "Continue from here."; any messages not summarized follow it unchanged. It logs `HistoryReplaced { messages }` before the next request.
    4. On failure it keeps the history, logs nothing more, and does not try again in that session except on overflow.
  - Overflow: a `ContextOverflow` on an ordinary request triggers the cycle once with `reason: Overflow` and retries the request; a second overflow in the same step fails the turn as today. The overflow cycle summarizes only the messages of the last request that succeeded, which are known to fit, so its request is smaller than the rejected one; the messages added since stay after the summary.
  - `rebuild_requests` rebuilds the turn after `CompactionStarted` from the first `messages` history messages plus `COMPACT_INSTRUCTION`, adds neither to the history, and changes the history only at `HistoryReplaced`, so a rejected summary leaves replay where the live session is and every request still rebuilds byte for byte.
  - `PlanCompactor` (supervisor): re-injects the current plan from `Plan::fold`, leaving out retracted and superseded steps, and each task's state; sidekick-written notes go inside the untrusted envelope with fresh nonces from the session's `Nonces` (plan 1, Ruling 59). A `--no-delegate` session gets no compactor beyond the summary itself. The system prompt, root instructions and rules live in the system blocks, which compaction never touches.
  - `fusor stats`: `compactions`, `compaction_usd` and failed attempts.
- Consumes: `Providers` (Task 1); `Inbox`, `Plan::fold`, `Nonces` (plan 1).

- [ ] **Step 1: Write the failing tests** (`FakeProvider` with scripted usage):

```rust
#[tokio::test] async fn compaction_replaces_history_and_requests_rebuild()
#[tokio::test] async fn failed_summary_keeps_history()
#[tokio::test] async fn non_shrinking_summary_keeps_history()
#[tokio::test] async fn overflow_compacts_and_retries_once()
#[tokio::test] async fn overflow_summary_sends_less_than_the_rejected_request()
#[tokio::test] async fn rejected_summary_then_ordinary_turn_rebuilds()
#[tokio::test] async fn loaded_instructions_survive_compaction()   // a nested CLAUDE.md read before compaction is in the replaced history, byte for byte
#[tokio::test] async fn second_overflow_fails_the_turn()
#[tokio::test] async fn no_window_no_compaction()
#[tokio::test] async fn reinjected_plan_lists_task_states_and_drops_retracted_steps()
#[test] fn stats_count_compactions_and_their_cost()
```

- [ ] **Step 2:** Run `cargo test -p fusor-agent --test compact` and the named supervisor and stats tests. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p fusor-protocol -p fusor-provider -p fusor-agent -p fusor-supervisor -p fusor-config -p fusor-code` and `cargo build --workspace --tests`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(agent): the lead compacts its history at a threshold and on overflow`.

---

### Task 8: Provider waits

**Files:**
- Modify: `crates/fusor-supervisor/src/{supervisor.rs,machine.rs}` (drop `ProviderLimit`, `ProviderPause` and `LimitLifted` from `DORMANT`), `crates/fusor-agent/src/session.rs`, `crates/fusor-config/src/settings.rs` (`providers.maxWaitMinutes`, FusorUser only), `crates/fusor-code/src/{headless.rs,output.rs}`
- Test: `crates/fusor-supervisor/tests/supervisor.rs`, `crates/fusor-agent/tests/session.rs`, `crates/fusor-code/tests/headless.rs`

**Interfaces:**
- Produces:
  - **Sidekick waits.** The supervisor owns the wait: a sidekick's `LeadConfig.retry.max_wait` is zero, and its session's `on_attempt` breaks on any `RateLimited`, with or without `retry_after`, so the session returns a rate limit at once instead of waiting or backing off inside `with_retries`; `Overloaded` and `Dropped` keep their backoff retries. When `after_run` moves the task to Waiting on `Event::ProviderLimit`, it awaits the wait inline (`retry_after` when known, else 60 s doubling to 15 min), raced against the end-of-run cancel. When the wait ends it sends `Event::LimitLifted`, the task returns to its saved state, and `after_run` returns `Next::Again` with "The provider's limit has lifted; continue the task.", as a malformed-report restart does. Time in Waiting does not count against the step's wall clock. Ending the run cancels the wait and the task stays Waiting.
  - **Sidekick pauses.** `ProviderPause` (spend cap, credits, auth, a retired model) keeps today's behaviour: the task pauses and the lead is told. The end-of-run summary now lists each paused task with its class and fix.
  - **Lead waits.** `LeadConfig.retry.max_wait` comes from `providers.maxWaitMinutes` (Ruling P12). Each wait prints one stderr line: `fusor: <provider> rate limit; waiting until <time>`. Past the limit the lead pauses and `-p` exits 4, as today, printing the reset time.
  - `output::pause_hint(&ErrorClass) -> &'static str`: the fix line for each pausing class ("raise the spend limit in the provider's console", "add credits", "check the key with fusor setup", "pick another model with --model or fusor setup" for a retired model, to which Task 6 adds the replacement).
  - A paused lead in `-p` ends the run through plan 1's `end_run`, which already stops sidekicks at a safe boundary, so no new task starts.
- Consumes: `machine`'s Waiting transitions and `saved` (plan 1), `ErrorClass` (`fusor-protocol`), `FakeProvider` scripting error classes.

- [ ] **Step 1: Write the failing tests** (tokio paused time):

```rust
#[tokio::test] async fn sidekick_rate_limit_waits_and_resumes()      // session does not wait itself; Waiting → LimitLifted → Running; task finishes
#[tokio::test] async fn sidekick_session_returns_rate_limits_with_and_without_reset() // both return on the first attempt; an Overloaded still retries
#[tokio::test] async fn waiting_time_does_not_count_against_the_step_clock()
#[tokio::test] async fn sidekick_credits_exhausted_pauses_and_lead_is_told()
#[tokio::test] async fn ending_the_run_cancels_waits()
#[tokio::test] async fn lead_waits_through_a_known_reset()
#[test] fn lead_wait_past_max_exits_4_with_reset_time()
#[test] fn p_pause_prints_class_and_fix()
```

- [ ] **Step 2:** Run `cargo test -p fusor-supervisor -p fusor-agent -p fusor-code -- sidekick_rate_limit sidekick_session_returns waiting_time sidekick_credits ending_the_run lead_waits lead_wait_past p_pause_prints`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p fusor-supervisor -p fusor-agent -p fusor-config -p fusor-code` and `cargo build --workspace --tests`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(supervisor): sidekicks wait out provider limits and resume; the lead waits up to a set limit`.

---

### Task 9: Cache TTL per provider

**Files:**
- Create: `crates/fusor-provider/src/cache.rs`
- Modify: `crates/fusor-provider/src/{lib.rs,openai/request.rs,openrouter/request.rs}`, `crates/fusor-supervisor/src/supervisor.rs` (`SidekickConfig.cache_ttl`), `crates/fusor-config/src/settings.rs` (`providers.<id>.cacheTtl`: `short` or `long`, FusorUser only), `crates/fusor-code/src/{headless.rs,stats.rs}`
- Test: `crates/fusor-provider/tests/cache.rs`, `crates/fusor-supervisor/tests/supervisor.rs`, `crates/fusor-code/tests/stats.rs`

**Interfaces:**
- Produces:
  - `cache::ttl_duration(provider: ProviderId, model: &str, tier: CacheTtl) -> Duration` and `cache::default_tier(&ModelRef) -> CacheTtl` (Ruling P4), with the spec's values: Anthropic and Claude upstreams 5 min and 1 h, defaulting to 1 h; OpenAI models 30 min and 12 h on OpenRouter and the provider's documented retention when direct. Check the values and the OpenAI retention parameter at build time.
  - The lead's and the sidekick's tiers each come from their own provider, or from a pinned `providers.<id>.cacheTtl`; the hard-coded `CacheTtl::OneHour` in `headless` goes, and the sidekick no longer inherits the lead's.
  - `stats`: the expected-miss check compares gaps with the request's provider's `ttl_duration`.
- Consumes: the neutral prefix (Task 1), the OpenAI and OpenRouter request builders (Tasks 2 and 5).

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn ttl_durations_follow_the_provider()
#[tokio::test] async fn sidekick_ttl_follows_its_provider()
#[test] fn pinned_ttl_setting_wins()
#[test] fn stats_uses_provider_ttl_for_expected_misses()
```

- [ ] **Step 2:** Run `cargo test -p fusor-provider --test cache` and the named supervisor and stats tests. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p fusor-provider -p fusor-supervisor -p fusor-config -p fusor-code` and `cargo build --workspace --tests`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(provider): cache tiers per provider, and stats judge misses by them`.

---

### Task 10: Effort levels and the draft profile format

**Files:**
- Create: `crates/fusor-supervisor/src/profile.rs`, `crates/fusor-supervisor/profiles/{opus-luna.json,opus-luna-openrouter.json,opus-haiku.json,generic.json}`
- Modify: `crates/fusor-supervisor/src/{lib.rs,limits.rs}`, `crates/fusor-config/src/settings.rs` (Fusor key `profile.level`), `crates/fusor-code/src/{headless.rs,output.rs}`
- Test: `crates/fusor-supervisor/tests/profile.rs`, `crates/fusor-code/tests/headless.rs`

**Interfaces:**
- Produces:
  - `Profile { name, version: u32, lead: ModelRef, sidekick: ModelRef, levels: { standard: Level, max: Level } }` and `Level { lead_effort: Effort, sidekick_effort: Effort, limits: LimitOverrides, routing: RoutingRules }`, deserialised with unknown keys refused (Ruling P14). `LimitOverrides` covers only `max_attempts`, `lead_decisions`, `step_budget_max_cents` and `step_budget_max_s`, applied over `Limits::default()`. `RoutingRules` is consumed by Task 11 and is empty here.
  - `profile::for_pairing(lead: &ModelRef, sidekick: &ModelRef) -> &'static Profile`: the built-in for a shipped pairing, else `generic`.
  - Standard delegates freely with medium sidekick effort. Max raises both efforts and the attempt and decision limits; its routing keeps more work on the lead once Task 11 lands.
  - `--level standard|max` and the Fusor `profile.level` setting pick the level, Standard by default. The names avoid `effort`: Claude Code's `effortLevel` setting and `--effort` keep their per-request meaning, and `--effort` still sets the lead's per-request effort and wins over the profile. The `-p` JSON result reports `fusor.profile` as `"<name>@<version>/<level>"`.
- Consumes: `Pairing` (Task 6), `Limits` (plan 1).

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn builtin_profiles_load()
#[test] fn profile_with_unknown_key_is_refused()
#[test] fn unknown_pairing_gets_generic_profile()
#[test] fn max_level_raises_efforts_and_limits()
#[test] fn effort_flag_still_overrides_lead_effort()
#[test] fn p_reports_profile_and_level()
```

- [ ] **Step 2:** Run `cargo test -p fusor-supervisor --test profile` and `cargo test -p fusor-code -- effort_flag p_reports_profile`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p fusor-supervisor -p fusor-config -p fusor-code` and `cargo build --workspace --tests`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(supervisor): Standard and Max levels from built-in pairing profiles`.

---

### Task 11: Rules-only routing

**Files:**
- Create: `crates/fusor-supervisor/src/router.rs`
- Modify: `crates/fusor-supervisor/src/{supervisor.rs,tools.rs,profile.rs}`, the built-in profiles, `crates/fusor-protocol/src/journal.rs` (`JournalEntry::RouterOverride`), `crates/fusor-code/src/stats.rs`
- Test: `crates/fusor-supervisor/tests/router.rs`, `crates/fusor-code/tests/stats.rs`

**Interfaces:**
- Produces:
  - `RoutingRules { keep_on_lead: Vec<String> /* path globs */, max_files: Option<u32> }` in each `Level`.
  - `Router::advise(&TaskBrief, &RoutingRules) -> Advice { Delegate, KeepOnLead { why: String } }`. It looks only at `brief.files` against the globs and the file count; it never reads file contents.
  - `Delegate start` consults the router before `delegate_start`. On `KeepOnLead` without the Delegate tool's existing `reason` field, it returns a tool error carrying the advice and saying the lead may retry with a `reason` or do the work itself. With a `reason`, the task starts and `RouterOverride { step, advice, reason }` is journalled (Ruling P13). The `reason` field's description becomes "cancel: why; start: why you override routing advice", and the tool description says the same.
  - `fusor stats`: overrides counted beside `delegation_share`.
- Consumes: `Profile` and `Level` (Task 10), `TaskBrief` (`fusor-protocol`).

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn brief_touching_keep_on_lead_glob_is_advised_against()
#[test] fn brief_over_max_files_is_advised_against()
#[tokio::test] async fn delegate_without_reason_gets_advice_and_no_task()
#[tokio::test] async fn delegate_with_reason_starts_and_journals_override()
#[test] fn stats_count_router_overrides()
```

- [ ] **Step 2:** Run `cargo test -p fusor-supervisor --test router` and `cargo test -p fusor-code -- stats_count_router`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p fusor-protocol -p fusor-supervisor -p fusor-code` and `cargo build --workspace --tests`. Expected: PASS.
- [ ] **Step 5:** Commit: `feat(supervisor): advisory routing from the profile, with overrides journalled`.

---

## Later

- TTL chosen from observed gaps, and keep-alives.
- Shared-prefix fan-out over `sidekick_system` (needs M2's parallel sidekicks).
- `lead_only_range_usd` calibration; it stays `null` and labelled as modelled.
- `fusor tune`, replay and automatic tuning suggestions.
- Lead effort per turn type (brief, review, takeover) and Max's extra review pass.
- User-written profiles, the YAML form and profile versioning rules (Ruling P14).
- Per-model fallback lists.
- Local models, Bedrock, Vertex and Azure.
- OS keychain or an `apiKeyHelper`-style command for keys (Ruling P8).
- Enforcing the provider allowlist, and asking before a new destination is used; this plan only prints destinations.
- Reviewer and verifier models in profiles, and as listed destinations (plan 2, parked).
- The sandbox offer in `fusor setup` (plan 2, parked); setup prints the fixed "not available" line.
- A separate error class for a request the scanner backstop refused; `ErrorClass::Invalid` stays.
- The overflow shrink ladder (85, 70, 50 and 35% of the rejected size).
- The full re-injection table: running sidekicks' verdicts and notes from the store, recent files and skills with caps, git status.
- The summary rewrite that `plan.retract` triggers, and dropping superseded diffs from kept history.
- The refill-loop breaker that moves the run to Needs you.
- Manual `/compact`, which the TUI adds over the same session cycle.
- Compaction for sidekicks, and a sidekick reporting Blocked near its window.
- Cold-wake rebuild from the run record without a summary.
- Persisted waits across process restarts (M2).
- Naming the prompt block that broke the cache in `fusor stats` (`first_differing_block`, `cache.misses[]`).
- Spend totals across sessions (`fusor stats --since`).
- A GPT or other non-Claude lead, once tested (Ruling P10).
- Comparing OpenRouter's reported `cost` with Fusor's own pricing.
- Confirming that HTTP proxy variables are honoured, with a test (the OS trust store already is).

## Owner questions

Each has a default, which the plan already takes, so no task waits on an answer.

1. **Where keys are stored.** The spec says keychain or helper. Default: environment variables, then a 0600 `~/.fusor/credentials.json`, with the keychain Later (Ruling P8).
2. **An OpenAI key alone.** The spec offers a same-vendor fallback but names only the Anthropic one. Default: refuse and name the keys that work, rather than ship an untested GPT lead (Ruling P10).
3. **Live route test.** The spec says M1 tests the OpenRouter route end to end, and that costs money and needs a key. Default: wiremock fixtures in CI, plus `live_openrouter_smoke` run by hand before the release, capped at $0.50.
4. **Data retention on OpenRouter.** Default: `data_collection: deny` always, and `zdr` off unless `providers.openrouter.zdr` is set, because zero-retention routing narrows the upstreams that can serve a request.
