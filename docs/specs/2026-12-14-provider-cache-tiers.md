# Cache tiers belong to the provider

**Status:** proposed, 2026-12-14. **Owner direction:** cache tiers are stored and managed as a provider-specific construct.

## The problem

Fusor's core types assume every provider has Anthropic's two prompt-cache lifetimes:

- `CacheTtl` has two values, `5m` and `1h`.
- `Usage` counts cache writes in `cache_write_5m` and `cache_write_1h`.
- The price table has a `cache_write_5m` and a `cache_write_1h` rate on every row.

OpenAI's lifetimes are 30 minutes and 12 hours. Fusor stores them in the fields named `5m` and `1h`. The money is right, because the rates sit in the same misnamed fields, but every label a person or a script sees is wrong, and a provider with one lifetime, or none it lets a request choose, has nowhere to go.

## What the providers offer

Checked against the public documentation on 2026-12-14.

| Provider | Tiers | Can a request choose? | Write price | Does usage split writes by tier? |
|---|---|---|---|---|
| Anthropic | `5m`, `1h` | Yes, `cache_control.ttl` | 1.25x, 2x input | Yes |
| OpenAI, GPT-5.6 and later, Responses | `30m`, `12h` | Yes, `prompt_cache_options.ttl` | 1.25x, 2.5x input | Yes |
| OpenAI, earlier models | One, decided by OpenAI | No | Free | No writes reported |
| OpenRouter, Anthropic upstream | `5m`, `1h` | Yes, passed through | As Anthropic | Not documented; one `cache_write_tokens` |
| OpenRouter, OpenAI upstream | `30m`, `12h` | Yes, passed through | As OpenAI | No, both tiers in one field |
| OpenRouter, other upstreams | One, decided upstream | No | Varies | Not documented |

A read refreshes an Anthropic entry and an OpenAI 30-minute entry. It does not restart OpenAI's 12-hour clock.

## Design

### 1. A provider declares its tiers

`fusor-provider` gains one function, the only place that knows tier names:

```rust
pub struct CacheTierSpec {
    pub name: &'static str,          // as the provider spells it: "5m", "1h", "30m", "12h", "auto"
    pub intent: CacheIntent,         // Short or Long
    pub lifetime: Option<Duration>,  // None when the provider does not state one
    pub selectable: bool,            // false when the provider decides
    pub read_refreshes: bool,
}

pub fn cache_tiers(model: &ModelRef) -> &'static [CacheTierSpec];
```

| Model | Tiers returned |
|---|---|
| `anthropic:*`, `openrouter:anthropic/*` | `5m` (short), `1h` (long) |
| OpenAI with timed tiers (GPT-5.6 and later), and the same models under `openrouter:openai/*` | `30m` (short), `12h` (long) |
| Everything else | `auto` (short, not selectable, no stated lifetime) |

The list is never empty and always has exactly one short tier. It has at most one long tier.

### 2. The harness asks for an intent

`CacheTtl` is replaced by two types in `fusor-protocol`:

- `CacheIntent`: `Short` or `Long`. This is what the harness decides. The rules that decide it do not change: an explicit setting, else short for a one-shot run without delegation, else the model's default.
- `CacheTier`: the provider's tier name. This is what is sent, logged, priced and shown. It is a small `Copy` value holding up to eight ASCII characters inline, and it serializes as a plain string. A longer or non-ASCII name in a log is a parse error.

`resolve(model, intent)` returns the tier with that intent, or the short tier when the model has no long one. The request builders take the resolved `CacheTier` and put it on the wire exactly as they do today. No request changes for any provider, so cached prefixes written before this change still match.

### 3. Usage is keyed by tier name

```rust
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_writes: CacheWrites,   // was cache_write_5m, cache_write_1h
    pub thinking: Option<u64>,
}
```

`Usage` is `Copy` today and is passed by value throughout the agent and the supervisor, so it stays `Copy`. `CacheWrites` is a fixed-capacity list of up to four `(CacheTier, u64)` pairs, kept sorted by name, that serializes as a JSON object (`{"30m": 1200, "12h": 0}` is written as `{"30m": 1200}`; zero counts are not written). Four is twice what any provider offers a single request. A fifth distinct name in one usage is a parse error on read and a debug assertion on add; in a release build the tokens are added to the request's own tier, so they are still counted and priced.

Each stream parser files writes under the provider's own name: Anthropic's `ephemeral_5m_input_tokens` under `5m`, OpenAI's `ttl_12h_tokens` under `12h`. Where the provider reports one unsplit count (OpenRouter, and any tokens Anthropic's split leaves uncovered), the count goes under the tier the request asked for. That is the inference Fusor makes today; it is now written down as one.

### 4. Old logs still parse

Session logs, journals and `meta.json` are read back by later versions. Three serialized names change, and each old form stays readable for good:

| Old form | Read as |
|---|---|
| `"cache_write_5m": n`, `"cache_write_1h": n` in a usage object | `cache_writes: {"5m": n, "1h": n}`, zero counts dropped |
| `"cache_ttl": "5m"` or `"1h"` in a request or session record | `cache_tier: "5m"` or `"1h"` |
| A usage object with both old fields and `cache_writes` | A parse error, as a corrupt line is today |

An old OpenAI log therefore carries tier names `5m` and `1h` for a model whose tiers are `30m` and `12h`. Nothing rewrites it. Instead, one rule covers every reader:

> **Legacy names.** When a tier name is not one of the model's tiers, and it is `5m` or `1h`, it means the model's short or long tier.

Pricing and display both resolve names through this rule, so an old log is priced the same as before and is shown under the provider's real names.

New records are written only in the new form.

### 5. Prices are keyed by tier name

A price row's two fixed rates become a map:

```json
"openai:gpt-6-luna": {
  "base": {
    "input": "0.10", "output": "0.50", "cache_read": "0.01",
    "cache_write": { "30m": "0.125", "12h": "0.25" }
  }
}
```

- The bundled table moves to this form, with each row using its provider's names.
- A person's own `~/.fusor/prices.json` may keep `cache_write_5m` and `cache_write_1h`. They are read as the model's short and long tiers. A row with both forms is refused with a message naming the row.
- Loading checks each row against `cache_tiers`: a rate for a name the model does not have is refused, and a missing rate for a selectable tier is refused. A model whose only tier is `auto` may omit `cache_write`, which means writes are free.
- `turn_cost` prices each entry of `cache_writes` at its tier's rate, after the legacy-name rule. A write under a name with no rate makes the turn unpriced, handled exactly as a model with no price row is today. It is never priced at zero silently.

### 6. The setting takes the provider's names

`providers.<id>.cacheTtl` accepts:

- `short` or `long`, as today;
- a tier name of that provider: `5m` or `1h` for `anthropic`, `30m` or `12h` for `openai`, any of the four for `openrouter`.

Any other value is a settings error that lists the valid values for that provider. A name resolves to its intent when the settings load, so the rest of the harness sees only an intent. If the model in use does not have the named tier (an OpenRouter user pins `1h` and runs an OpenAI upstream; an earlier OpenAI model has only `auto`), the tier with the same intent is used, and the session's first note says which tier is in force and why.

### 7. What a person sees

- **`fusor stats`.** One write column per tier name that appears in the session, headed with the name: `write 5m`, `write 1h`, `write 30m`, `write 12h`, `write auto`. A model without a tier shows a blank cell. Columns with no writes at all are left out. The legend added on 2026-12-14 goes away, because the headings now say it. Subtotals and totals sum every column.
- **Cache-miss explanation.** The expected lifetime comes from the tier's `lifetime`. When it is `None`, stats reports the miss and makes no claim about whether it was expected. This replaces today's assumed five minutes for every model that is not Claude or a timed OpenAI model.
- **`fusor stats --json` and `fusor.model_usage` in `-p` JSON.** Each model gains `cache_writes: {"<tier>": tokens}`. The keys `cache_write_5m` and `cache_write_1h` stay for one release and carry only tiers really named `5m` and `1h`, so they are zero for OpenAI models from now on. The changelog says so.
- **`-p` JSON `usage`.** `cache_creation_input_tokens` is the total across tiers, as today. `cache_creation.ephemeral_5m_input_tokens` and `ephemeral_1h_input_tokens` stay and carry Anthropic's tiers only.
- **`/cost` and `/status`.** No change; they show money.

## What does not change

- Bytes on the wire to any provider, and therefore cache hits across the upgrade.
- How the intent is decided, and the budget, spend-meter and routing code, which only ever call `turn_cost`.
- The number of tiers a request uses: one. Mixing lifetimes inside one request is out of scope.

## Out of scope, recorded

- **Per-breakpoint lifetimes.** OpenAI's Chat Completions offers 12 hours only per breakpoint. Fusor uses Responses for OpenAI, where the request-level field works.
- **Tier-upgrade billing.** Moving valid 30-minute coverage to 12 hours bills a new write, and a 1-hour request that reads a 5-minute Anthropic entry keeps it at 5 minutes. Fusor prices what the provider reports and does not model either.
- **Price rows for OpenRouter's other upstreams.** Gemini and DeepSeek bill writes in their own ways. They get the `auto` tier now; rows are added when someone uses them.
- **Untested against a live key.** OpenRouter's documentation says request-level `ttl: "12h"` works for OpenAI upstreams on its chat endpoint, which OpenAI's own endpoint does not allow. Fusor sends it today and will keep doing so. The first live OpenRouter run should confirm it, and confirm which read rate OpenRouter charges for OpenAI models, where its page and OpenAI's disagree.

## Build order

Each step is one pull request that builds and passes on its own.

1. **Types, tiers and prices.** `CacheIntent`, `CacheTier`, `cache_tiers`, `resolve`; `Usage.cache_writes` with the old fields readable; the price table's new form with the old form readable; the parsers and `turn_cost`. Call sites keep compiling through small helpers (`usage.writes_total()`, `usage.written(tier)`).
   Tests: `an_old_usage_line_reads_as_named_tiers`, `a_usage_line_with_both_forms_is_refused`, `an_old_openai_log_is_priced_as_before` (a fixture log from before this change costs the same to the cent), `openai_writes_are_filed_under_30m_and_12h`, `an_unsplit_openrouter_write_goes_to_the_requested_tier`, `a_price_row_with_an_unknown_tier_is_refused`, `a_write_with_no_rate_is_unpriced_not_free`, `every_bundled_model_has_a_rate_for_each_selectable_tier`.
2. **Selection and settings.** The intent replaces `CacheTtl` through launch, session, supervisor and the chat; records write `cache_tier`; the setting accepts tier names.
   Tests: `an_old_session_record_with_cache_ttl_still_resumes`, `the_setting_accepts_a_provider_tier_name`, `the_setting_refuses_another_providers_tier_name`, `a_pinned_tier_the_model_lacks_falls_back_by_intent_and_says_so`, `request_bytes_are_unchanged_for_each_provider` (golden requests from before this change).
3. **Output.** Stats columns by tier name, the miss explanation, the JSON shapes.
   Tests: `stats_heads_each_write_column_with_the_providers_tier_name`, `an_old_openai_session_is_shown_under_30m_and_12h`, `a_model_with_no_stated_lifetime_gets_no_expected_miss_claim`, `print_json_keeps_the_anthropic_tier_fields`, `the_old_json_keys_carry_only_tiers_named_5m_and_1h`.
