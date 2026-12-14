# Cache tiers belong to the provider

**Status:** proposed, 2026-12-14; revised the same day after an independent design review. **Owner direction:** cache tiers are stored and managed as a provider-specific construct.

## The problem

Fusor's core types assume every provider has Anthropic's two prompt-cache lifetimes:

- `CacheTtl` has two values, `5m` and `1h`.
- `Usage` counts cache writes in `cache_write_5m` and `cache_write_1h`.
- The price table has a `cache_write_5m` and a `cache_write_1h` rate on every row.

OpenAI's lifetimes are 30 minutes and 12 hours. Fusor stores them in the fields named `5m` and `1h`. The money is right, because the rates sit in the same misnamed fields. What is wrong:

- every JSON key a script reads (`fusor stats --json`, `-p` JSON) names Anthropic's tiers for every provider;
- the text table can only say `write short` and `write long` and explain itself in a legend;
- a provider with one lifetime, or none a request can choose, has nowhere to go, and stats assumes five minutes for it.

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

### 1. The tiers are a closed list, and each provider declares which are its own

`fusor-protocol` gains the list of every tier any supported provider offers, and what the harness needs to know about each:

```rust
pub enum CacheTier { M5, H1, M30, H12, Auto }   // serialized "5m", "1h", "30m", "12h", "auto"

pub enum CacheIntent { Short, Long }

pub enum TierFamily { Anthropic, OpenAiTimed, ProviderDecided }

impl TierFamily {
    pub fn tiers(self) -> &'static [CacheTier];          // Anthropic: [M5, H1]; OpenAiTimed: [M30, H12]; ProviderDecided: [Auto]
    pub fn resolve(self, intent: CacheIntent) -> CacheTier;   // the tier with that intent, else the short one
}

impl CacheTier {
    pub fn intent(self) -> CacheIntent;                  // M5, M30, Auto: Short. H1, H12: Long
    pub fn lifetime(self) -> Option<Duration>;           // Auto: None
    pub fn read_refreshes(self) -> bool;                 // H12 and Auto: false
}
```

The list lives in `fusor-protocol` because `fusor-config` validates the setting and depends only on that crate. `fusor-provider` decides which family a model belongs to, with the classification it already has (`family()` in `cache.rs`, which also handles OpenRouter's `~` aliases):

| Model | Family |
|---|---|
| `anthropic:*` and Claude upstreams on OpenRouter | `Anthropic` |
| OpenAI models with timed tiers (GPT-5.6 and later), direct or on OpenRouter | `OpenAiTimed` |
| Everything else | `ProviderDecided` |

Adding a provider with new lifetimes means adding variants and a family. An older binary reading a log with a tier it does not know refuses the line, as it does for any record it cannot parse.

`CacheTtl` is removed. The existing `pub type CacheTier` closure in `fusor-tui` is renamed `TierChoice`.

### 2. The harness asks for an intent

The harness decides a `CacheIntent`. The rules do not change: an explicit setting, else short for a one-shot run without delegation, else the model's default. A request carries the intent. The provider's family resolves it to a `CacheTier`, and the request builders put that tier on the wire exactly as they do today.

The intent is not recoverable from the tier: a long intent on a `ProviderDecided` model resolves to `auto`, whose own intent is short. So both are kept. A request record and a session record store `cache_intent` and `cache_tier`; an old record's `cache_ttl` gives both (section 4).

The family and the tier are resolved again at every model switch. `/model` stays within one provider, but OpenRouter's Claude and OpenAI upstreams are different families, so a session can use more than one.

**No request changes for any provider.** This includes the provider-neutral prefix record (`prefix.rs`), which is hashed to detect a changed prefix. It keeps writing `5m` for a short intent and `1h` for a long one, for every provider, so a session resumed across the upgrade is not reported as a changed prefix. Rebuilding a request from a log uses the logged intent, which an old log gives through its `cache_ttl`.

### 3. Usage is keyed by tier

```rust
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input: u64,
    pub cache_writes: CacheWrites,   // was cache_write_5m, cache_write_1h
    pub cache_read: u64,
    pub output: u64,
    pub thinking: Option<u64>,
}
```

`Usage` stays `Copy`. `CacheWrites` holds one count per `CacheTier` variant and serializes as a JSON object of the non-zero counts: `{"30m": 1200}`. `Usage` is also used as a running total across models and providers, and a total can hold every tier at once, which a fixed list of variants handles with no capacity rule.

Helpers, so call sites and tests stay short: `cache_writes.total()`, `.get(tier)`, `.long()` and `.short()` (the sum of the long tiers, and of the rest), `.iter()`, and `Usage::with_write(tier, n)` for tests.

Each stream parser files writes under the provider's own tier:

- Anthropic: `ephemeral_5m_input_tokens` to `5m`, `ephemeral_1h_input_tokens` to `1h`. Tokens the split leaves uncovered go to the resolved tier of the request, as today.
- OpenAI: `ttl_30m_tokens` to `30m`, `ttl_12h_tokens` to `12h`. Tokens the split leaves uncovered go to `30m`, as today.
- OpenRouter: the one unsplit count goes to the resolved tier of the request, as today. "Resolved" matters: a pinned long intent gives `12h` on an OpenAI upstream and `auto` on an upstream with no long tier.

A parser never files a write under a tier outside the model's family.

### 4. Old logs still parse

Session logs and `meta.json` are read back by later versions. Each old form stays readable for good; new records are written only in the new form.

| Old form | Read as |
|---|---|
| A usage object with `cache_write_5m` and `cache_write_1h` | `cache_writes` with those counts under `5m` and `1h` |
| A usage object with only one of the two old fields, or with an old field and `cache_writes` | A parse error, as a corrupt line is today |
| `"cache_ttl": "5m"` or `"1h"` in a request or session record | `cache_intent` short or long, and `cache_tier` with the same value, read through the legacy rule below |

Each line is written whole by one binary, so a log that an old and a new binary both appended to has old lines and new lines, never a mixed line. An old binary refuses a new line, because the old fields are required and absent.

An old OpenAI log therefore carries `5m` and `1h` for a model whose tiers are `30m` and `12h`. Nothing rewrites it. One rule covers every reader:

> **Legacy names.** When a tier is not in the model's family and it is `5m` or `1h`, it means the family's short or long tier. `1h` for a family with no long tier means its short tier.

Completed turns keep the cost that was logged with them, so the rule only prices billed failed attempts in old logs. For Anthropic, timed OpenAI and their OpenRouter upstreams the result is the same to the cent. The one exception is a single-tier model used while a long tier is pinned, which only a person's own price row can describe (no bundled row is single-tier). Its writes were filed under `1h` and priced at the row's `cache_write_1h` rate; they are now `auto` writes priced at the `auto` rate, which an old-form row takes from `cache_write_5m`. This applies to new turns and to billed failed attempts in old logs alike. Fusor sends no lifetime to such a model, so the single rate is the accurate one.

### 5. Prices are keyed by tier

A rate block's two fixed write rates become a map, in `base` and in `long_prompt.rates` alike:

```json
"openai:gpt-6-luna": {
  "base": {
    "input": "0.10", "output": "0.50", "cache_read": "0.01",
    "cache_write": { "30m": "0.125", "12h": "0.25" }
  }
}
```

- The bundled table moves to this form. A tier named twice in one `cache_write` map is refused.
- A row's key names its model as today: a bare id is an Anthropic model, `provider:id` otherwise. A key whose provider Fusor does not know is loaded as it is and treated as `ProviderDecided`.
- **Loading makes pricing total.** For each row the loader builds a rate for every tier of the model's family, in both rate blocks, and refuses the file with a message naming the row when it cannot: a rate for a tier outside the family, or a missing rate for a tier in it. For a `ProviderDecided` model, a missing `auto` rate defaults to the row's input rate, because OpenRouter subtracts written tokens from input and a free default would undercount; an explicit `"0"` is allowed.
- **A person's own `~/.fusor/prices.json` may keep the old keys.** `cache_write_5m` and `cache_write_1h` are read as the family's short and long tiers. For a `ProviderDecided` model, `cache_write_5m` becomes the `auto` rate and `cache_write_1h` is not used, though it is still checked like any other rate, so every file that loaded before still loads. A block with both the old keys and `cache_write` is refused.
- `turn_cost` keeps its signature and stays infallible. The resolved price carries its family's rates, and a live turn's usage only ever holds tiers of that family (section 3).
- **Replay is the only place a tier can be outside the family**, after the legacy rule: a hand-edited log, or a price row whose family changed. Restored spend and `fusor stats` then price those tokens at the highest write rate of the row, so a resumed budget never undercounts, and stats prints one line saying which session held an unexpected tier.

### 6. The setting takes the provider's names

`providers.<id>.cacheTtl` accepts:

- `short` or `long`, as today;
- a tier of that provider: `5m` or `1h` for `anthropic`, `30m` or `12h` for `openai`, any of the four for `openrouter`.

Any other value is a settings error that lists the valid values for that provider. A tier name is turned into its intent when the settings load, so the rest of the harness sees only an intent. If the model in use does not have the named tier (an OpenRouter user pins `1h` and runs an OpenAI upstream; an earlier OpenAI model has only `auto`), the tier with the same intent is used, and the session's first note says which tier is in force and why.

### 7. What a person sees

- **`fusor stats`.** One write column per tier that has writes in the session, headed with its name: `write 5m`, `write 1h`, `write 30m`, `write 12h`, `write auto`. A cell is blank when its count is zero and the tier is not one the row can have: for a model, a tier outside its family; for a provider subtotal, a tier outside the family of every model under it. A count that is not zero is always shown, including a tier a replayed log filed outside the model's family. The total row always shows numbers. The legend goes away. Subtotals and totals sum each column across every row.
- **Cache-miss explanation.** The expected lifetime comes from the logged tier, through the legacy rule. A miss after a changed prefix is a cold resume whatever the tier, as it is today. Otherwise, when the tier has no stated lifetime, the miss is counted with the unexpected ones and the text says the provider does not state a lifetime. In both cases its `ttl` in JSON is `null`. This replaces today's assumed five minutes.
- **`fusor stats --json` and `fusor.model_usage` in `-p` JSON.** Every tally (each model, each provider subtotal and the total) gains `cache_writes: {"<tier>": tokens}`. The keys `cache_write_5m` and `cache_write_1h` stay for one release: `cache_write_1h` is the sum of the long tiers (`1h`, `12h`) and `cache_write_5m` is the sum of the rest (`5m`, `30m`, `auto`), so a script that adds them keeps getting the right number. One split moves: writes to a single-tier model made while a long tier was pinned are counted under `cache_write_1h` today and will be under `cache_write_5m`, because that model has no long tier. The keys are then removed together, and the changelog says all of this in both releases.
- **`-p` JSON `usage`.** `cache_creation_input_tokens` is the total across tiers. `cache_creation.ephemeral_5m_input_tokens` and `ephemeral_1h_input_tokens` are computed the same way as those two keys, so they still add up to the total. This block mirrors Anthropic's response shape and is kept as it is; the real tier names are in `fusor.model_usage`.
- **`-p --output-format stream-json`.** Each event line is the log record itself, byte for byte, so the `usage` on `model_turn` and `provider_error` lines takes the new form (`cache_writes`) as soon as the log does, with no overlap of the old keys. Putting the old keys back would mean writing them to the log, where an older binary must not find them. The final result line is unchanged. The changelog says so.
- **`/cost` and `/status`.** No change; they show money.

## What does not change

- Bytes on the wire to any provider, and the prefix record, so cache hits and prefix checks carry across the upgrade.
- How the intent is decided.
- `turn_cost`'s signature, and the budget, spend-meter and routing code that call it.
- The number of tiers a request uses: one.

## Out of scope, recorded

- **Per-breakpoint lifetimes.** OpenAI's Chat Completions offers 12 hours only per breakpoint. Fusor uses Responses for OpenAI, where the request-level field works.
- **Tier-upgrade billing.** Moving valid 30-minute coverage to 12 hours bills a new write, and a 1-hour request that reads a 5-minute Anthropic entry keeps it at 5 minutes. Fusor prices what the provider reports and does not model either.
- **Price rows for OpenRouter's other upstreams.** Gemini and DeepSeek bill writes in their own ways. They get the `auto` tier now; rows are added when someone uses them.
- **Untested against a live key.** OpenRouter's documentation says request-level `ttl: "12h"` works for OpenAI upstreams on its chat endpoint, which OpenAI's own endpoint does not allow. Fusor sends it today and will keep doing so. The first live OpenRouter run should confirm it, and confirm which read rate OpenRouter charges for OpenAI models, where its page and OpenAI's disagree.

## Build order

Each step is one pull request that builds and passes on its own.

1. **Types, usage and prices.** `CacheTier`, `CacheIntent`, `TierFamily`; `Usage.cache_writes` with the old fields readable; the price table's new form with the old form readable; the parsers, which are handed the model's family and the request's resolved tier; `turn_cost`. `CacheTtl` stays for this step as the request's field, bridged by `From<CacheTtl> for CacheIntent`. Stats and `-p` output read through `short()` and `long()`, so what a person sees is unchanged in this step, except the one split described in section 7 and the `stream-json` event lines, which follow the log.
   Tests:
   - `an_old_usage_line_reads_as_named_tiers`
   - `a_usage_line_with_one_old_field_or_both_forms_is_refused`
   - `a_new_usage_line_has_no_old_fields`
   - `one_log_with_old_and_new_lines_reads_whole`
   - `an_old_openai_log_restores_the_same_spend` (a fixture with a billed failed attempt, resumed)
   - `a_long_prompt_turn_is_priced_per_tier`
   - `openai_writes_are_filed_under_30m_and_12h`, `an_uncovered_openai_write_goes_to_30m`
   - `an_unsplit_openrouter_write_goes_to_the_resolved_tier`
   - `a_price_row_with_a_tier_outside_the_family_is_refused`
   - `an_old_form_user_row_for_an_auto_only_model_still_loads`
   - `every_bundled_model_has_a_rate_for_each_tier_of_its_family`
   - `a_replayed_tier_outside_the_family_is_priced_at_the_highest_write_rate`
2. **Selection and settings.** The intent replaces `CacheTtl` through launch, session, supervisor and the chat; records write `cache_tier`; the setting accepts tier names.
   Tests:
   - `an_old_session_record_with_cache_ttl_still_resumes`
   - `the_setting_accepts_a_provider_tier_name`, `the_setting_refuses_another_providers_tier_name`
   - `a_pinned_tier_the_model_lacks_falls_back_by_intent_and_says_so`
   - `request_bytes_are_unchanged_for_each_provider` and `prefix_bytes_are_unchanged_for_each_provider` (golden bytes captured before this change)
   - `a_request_rebuilt_from_an_old_openai_log_keeps_its_cache_options`
   - `a_long_intent_on_a_single_tier_model_is_logged_and_keeps_its_prefix_bytes`
   - `a_model_switch_between_openrouter_upstreams_resolves_the_tier_again`
3. **Output.** Stats columns by tier, the miss explanation, the JSON shapes.
   Tests:
   - `stats_heads_each_write_column_with_the_tier_name`
   - `an_old_openai_session_is_shown_under_30m_and_12h`
   - `a_total_across_three_providers_sums_every_tier`
   - `a_tier_with_no_stated_lifetime_gets_no_expected_miss_claim`
   - `the_old_json_keys_keep_their_sums_on_models_subtotals_and_total`
   - `print_json_cache_creation_still_adds_up`
