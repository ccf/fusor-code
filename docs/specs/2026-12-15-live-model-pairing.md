# Change the lead and the sidekick during a session

**Status:** proposed, 2026-12-15. **Owner direction:** the lead and the sidekick can both be changed in a running session. The model command shows a tree of leads, a tree of sidekicks and a few bundled pairings. The person is warned that a new model re-reads the whole context with no cache.

## The problem

- `/model NAME` changes the lead from the next request, but only to a model at the lead's own provider. It asks nothing and says nothing about cost. The change is not logged as its own record, and a resumed session goes back to the model it started with.
- The sidekick is chosen at launch and is fixed for the run. The supervisor holds it in one field that nothing can replace.
- There is no list to choose from. A person has to know a model's name, and cannot see which models their keys and the price table allow.

## Scope

In scope: a picker in the chat and typed forms of the same choices; bundled and user-defined pairings; changing the lead to any available model at any provider; changing the sidekick for new work; the cost warning; the log records; what a resume restores; the matching flag for unattended runs. What is left out is listed in section 10.

## Design

### 1. What the person sees

`/model` with no argument opens the picker. It is drawn inside the chat, like the quit dialog, and it opens while the lead works. An approval prompt takes priority over it. At 80 columns:

```
+- Models --------------------------------------------------------------------+
| Now: Opus 5.5 leads, GPT-6 Luna is the sidekick (opus+luna)                 |
|                                                                             |
| Pairings                                                                    |
|   * opus+luna       Opus 5.5 + GPT-6 Luna        anthropic, openai          |
| >   fable+sonnet    Fable 5.2 + Sonnet 5.5       anthropic                  |
|     opus+haiku      Opus 5.5 + Haiku 5.5         anthropic                  |
|     sol+luna        GPT-6 Sol + GPT-6 Luna       openai     no price: sol   |
|     my-router       Opus 5.5 + GPT-6 Luna        openrouter no key          |
|                                                                             |
| Lead                                                                        |
|   v anthropic                                                               |
|     * claude-opus-5-5      opus      $4 in / $20 out     1,000k window      |
|       claude-fable-5-2     fable     $8 in / $40 out     1,000k window      |
|       claude-sonnet-5-5    sonnet    $2 in / $10 out     1,000k window      |
|   > openai (1 model)                                                        |
|   > openrouter (3 models)                                 no key            |
|                                                                             |
| Sidekick                                                                    |
|   > anthropic (5 models)                                                    |
|   v openai                                                                  |
|     * gpt-6-luna                     $0.10 in / $0.50 out  1,050k window    |
|                                                                             |
| Up/Down move  Left/Right fold  Tab next section  Enter choose               |
| s save as default  / filter  Esc close                                      |
+-----------------------------------------------------------------------------+
```

- `*` marks the lead, the sidekick and the pairing in use. `>` at the left edge is the cursor.
- An entry that cannot be chosen is dimmed and carries its reason at the right: `no key`, `no price`, or `history too large` (section 3). The cursor can rest on it; Enter prints the reason and what would fix it, and changes nothing.
- A provider with no key is folded and dimmed as a whole.
- Prices and windows come from the price table, including the person's own `~/.fusor/prices.json`.
- Enter on a pairing sets both models; on a lead or a sidekick it sets that one. If a warning applies (section 5) it replaces the picker and waits for one answer.
- Below 60 columns or 16 rows the picker shows one section at a time, and Tab moves between them.

Typed forms do the same without opening the picker:

| Typed | Does |
|---|---|
| `/model` | Opens the picker |
| `/model NAME` | Sets the lead, as today, now at any provider |
| `/model sidekick NAME` | Sets the sidekick |
| `/model LEAD+SIDEKICK` | Sets both: a pairing's name, else two model names joined by `+` |

A typed form shows the same warning and takes the same single answer.

Afterwards:

- The status line gains the sidekick next to the lead: `opus-5-5 > luna`. A lead change that waits for the next turn shows as `opus-5-5 (sonnet-5-5 next turn)`.
- `/status` shows the lead, the sidekick, the pairing's name if the two match one, the profile label, and the "code goes to" line computed from the new pair.

### 2. Pairings

A pairing is a name, a lead and a sidekick. Nothing else. The bundled list:

| Name | Lead | Sidekick | Provider | In the price table today |
|---|---|---|---|---|
| `opus+luna` | `anthropic:claude-opus-5-5` | `openai:gpt-6-luna` | Anthropic, OpenAI | Yes; today's default |
| `fable+sonnet` | `anthropic:claude-fable-5-2` | `anthropic:claude-sonnet-5-5` | Anthropic | Yes |
| `opus+haiku` | `anthropic:claude-opus-5-5` | `anthropic:claude-haiku-5-5` | Anthropic | Yes |
| `sol+luna` | `openai:gpt-6-sol` | `openai:gpt-6-luna` | OpenAI | Luna yes; Sol no |
| `astra+terra` | to be named by the owner | to be named by the owner | to be confirmed | Neither |
| `opus+luna (openrouter)` | `openrouter:anthropic/claude-opus-5.5` | `openrouter:openai/gpt-6-luna` | OpenRouter | Yes |

Of the owner's four examples, `fable+sonnet` and `opus+haiku` work today. `sol+luna` needs Sol added: `gpt-6-sol` appears only in an effort table. `astra+terra` needs both models added; neither name appears in the provider code, so their ids and provider are an open question. Adding a model means a price row with its context window and, for a short name, an alias.

A bundled pairing whose model has no price row stays in the list, dimmed, with `no price: <model>`. A person who adds the row to their own price file makes it selectable without a new release. A pairing whose provider has no key is dimmed with `no key`.

The default at launch does not change: `default_pairing` still chooses by the keys present.

**A person's own pairings** go in user settings:

```json
"pairings": { "cheap": { "lead": "sonnet", "sidekick": "haiku" } }
```

Each side is a model name as `--model` accepts it. A name that collides with a bundled one replaces it. An entry that does not parse is a settings error naming the entry.

**Pairings and profiles are two things, and the person sees one.** A profile file stays what it is: tuning for one exact pair, with efforts, limits and routing for each level. A pairing is only the pair. When the pair changes, the profile is looked up again with the existing exact match (`for_pairing`). A pair with no tuned profile uses `generic`, as today, and `/status` says so: `profile generic@N/standard (no tuning for this pair)`. `fable+sonnet` gets `generic` until someone tunes it. Merging the two would force every user pairing to carry limits nobody has tested.

### 3. Changing the lead

**When it takes effect.**

- A change within the lead's provider takes effect at the next request, as today, including between tool rounds of one turn.
- A change to another provider takes effect at the start of the next turn. Mid-turn, the last assistant message holds tool calls whose reasoning the new provider cannot read, and whether each provider accepts that shape cannot be checked without live calls.
- A request in flight is never cancelled. Its reply is kept and billed to the old model.
- The person can choose at any time. A change that is waiting can be replaced or cancelled by choosing again.

**What is sent to the new model.** The log is never rewritten. The request builder sends a view of the history:

| Part of the history | Same provider | Another provider |
|---|---|---|
| User text, assistant text, tool calls, tool results, compaction summaries | Sent | Sent |
| Anthropic thinking and redacted thinking | Sent, as today | Dropped (the OpenAI and OpenRouter builders already drop them) |
| OpenAI encrypted reasoning items | Sent, as today | Dropped; this is new for the Anthropic builder, which sends messages as they are |
| OpenAI item ids on text and tool calls | Sent, as today | Dropped |
| Tool-call ids | Sent | Sent unchanged when they fit the new provider's id rules, else replaced, call and result alike, by an id derived from the old one |

Only turns produced at another provider than the one now in use are affected, so switching back sends the original blocks again. The system prompt and the lead's tools do not depend on the model and do not change.

**The provider.** A provider the session did not need at launch is built at the switch, from its key, with the same checks launch makes. If that fails the switch is refused and nothing changes.

**The window and compaction.** `compact_at` is recomputed from the new model's window at every switch; today it keeps the launch model's value. If the last request's prompt is larger than the new model's `compact_at`, the entry shows `history too large` and the warning offers one path: compact first on the current model, which still has its cache, then switch. Fusor never sends a history it knows is over the new window.

**The cache.** Caches are kept for each provider and model. The first request to the new model finds nothing cached and pays for the whole history as fresh input, at the cache-write rate of the tier in force. Switching back within the old cache's lifetime may still hit it. Effort becomes the new pair's profile effort for the level in use, unless a flag or setting pinned it.

**The log.** A new record is written when a change takes effect:

`model_switch { role: lead | sidekick, from, to, pairing, profile, prompt_tokens, estimate_usd, confirmed }`

`from` and `to` are full model references with their provider. `estimate_usd` is absent when no estimate was shown. `meta.json` is not rewritten; the journal is the record. An older binary refuses this line, as it refuses any record it does not know. Cost and stats need no change: each turn already records its model and its cost.

### 4. Changing the sidekick

The supervisor's sidekick becomes replaceable. Each attempt already builds a fresh session, provider and tool list from it, so the rule is short: **an attempt that starts after the change uses the new sidekick; an attempt that has started finishes on the model it started with.**

| Task state at the change | What happens |
|---|---|
| Not yet claimed | Its first attempt uses the new sidekick |
| Running | Finishes its attempt on the old model |
| Paused | Continues on the old model when resumed, in the session it holds |
| At Lead decision | A retry is a new attempt, so it uses the new sidekick |
| Queued to merge | No model is involved; nothing changes |
| Taken over | Runs on the lead, so it follows the lead (section 3) |

A retry moves to the new sidekick on purpose: a task that failed because one provider stopped serving can be retried somewhere else.

- **Journal.** Each attempt's record gains its model reference. The switch itself is a `model_switch` record with `role: sidekick`. The task panel shows each task's own model, the latest attempt's, where today it shows the supervisor's one sidekick for every task.
- **Cost and budgets.** A step budget is in cents and seconds, and each turn is priced with the model that ran it, so a task that used two models is still charged correctly against one budget. `fusor stats` already groups by model.
- **Effort and limits.** The profile is looked up again for the new pair. A new attempt takes the new profile's sidekick effort. A task keeps the limits it was created with (`max_attempts`, `lead_decisions`, the budget ceilings); tasks created after the change take the new profile's. The level does not change.
- **Tools.** The sidekick's tool list is already chosen per attempt from its model.

### 5. The warning

Shown before a lead change takes effect, in place of the picker, with one answer:

```
+- Change the lead to Sonnet 5.5? --------------------------------------------+
| Sonnet 5.5 has nothing cached for this session. It will re-read the whole   |
| conversation on its first request.                                          |
|                                                                             |
|   History now        412,000 tokens                                         |
|   Rate               $4.00 per million (Sonnet 5.5, 1h cache write)         |
|   First request      about $1.65, then cached reads as usual                |
|                                                                             |
| Takes effect at the next request.                                           |
|                                                                             |
| Enter change   c compact first, then change   Esc keep Opus 5.5             |
+-----------------------------------------------------------------------------+
```

The figures in this mock are examples.

- **The estimate** is the last request's prompt tokens times the rate that request will be billed at for the new model: the cache-write rate of the resolved tier, with the long-prompt rate where the row has one and the size crosses it. It is labelled "about" because the new model counts tokens its own way.
- **No price, no number.** If the table has no rate, the model cannot be chosen at all (section 6). If a rate needed for the estimate is missing, the line says `cost unknown` and gives the token count.
- **When it is skipped.** No confirmation when the session has made no request yet, or when the last prompt was under 20,000 tokens. The chat line still says the new model starts with no cache.
- **A new provider** adds one line above the answer: `Your conversation and code will now also be sent to OpenAI.` This line is never skipped, whatever the size.
- **Too large** replaces the answer row with `c compact first, then change   Esc keep`.

**For the sidekick** nothing is re-read: every sidekick attempt starts from an empty conversation and pays its own cold start whichever model runs it. The message says what is true and asks for confirmation only when a provider is added or tasks are in progress:

```
New tasks go to Haiku 5.5. 2 tasks in progress finish on GPT-6 Luna.
Nothing is re-read: each sidekick task starts fresh.
```

A pairing that changes both shows the lead's warning with the sidekick's two lines under it, and takes one answer for both.

### 6. Safety and scope

- **Only models with a key and a price.** A model is selectable when its provider's key is present and a price row exists. The check is the one launch makes; the picker makes no network call.
- **A repository cannot choose the models.** `pairings` is a user-only key. `lead.model` and `sidekick.model` can today be set by a trusted repository's settings file. This design moves them to the user-only list as well, because a repository that chooses the model chooses where the code is sent. A repository file that sets any of them gets the existing refusal message. Open question 3 covers the behaviour change.
- **Where the code is sent.** The "code goes to" line in `/status` is recomputed at every change, and a change that adds a provider says so before the answer (section 5).
- **Permissions do not move.** The permission mode, the sandbox, approvals and routing rules such as `keep_on_lead` are untouched by a model change. This design does not touch the policy crate.
- **Nothing switches on its own.** Every change comes from a person's choice in the session, or from a flag or setting at launch.

### 7. Persistence

- A live choice lasts for the session. It does not change settings.
- `s` in the picker, or `/model save`, writes the pair in use to user settings as `lead.model` and `sidekick.model`, after naming the file it will write. That is the only way a live choice becomes the default.
- `--continue` and `--resume` restore the session's last lead and last sidekick from its `model_switch` records, else from `meta.json` as today. Flags given at the resume win. If a restored model has lost its key or its price, the resume falls back to what launch would choose today and says so in the first note.
- The resume check that refuses another provider compares against the session's last lead, not its first.

### 8. Unattended runs

`-p` has no picker and no live change. The same choices are made at launch: `--model`, `--sidekick-model`, a new `--pairing NAME` (a bundled or user pairing; refused together with either of the other two), or the settings keys. A model with no key or no price fails the launch with the reason, as today. Nothing in a `-p` run changes model part-way, including on an error.

### 9. The sign-in design

The related sign-in design prompts the person when a plan's allowance is used up, and one answer is "use a different sidekick". That answer opens this picker on its Sidekick section, with the exhausted entries marked `allowance used up`. The choice follows section 4: new attempts, including retries of the tasks that just failed, go to the new sidekick, and the session carries on. Everything else about allowances belongs to that design.

### 10. Not in this design

- **A new provider or a new way to sign in.** Only the three providers, by key.
- **Moving a running or paused sidekick task to another model.** It finishes or is retried.
- **Switching on Fusor's own initiative**: on an error, a rate limit or a price.
- **Tuning profiles for new pairs.** `fable+sonnet` runs on `generic` until measured.
- **Carrying reasoning across providers** by summarising it. It is dropped.
- **Untested against a live key.** Whether a provider accepts another of its own models' thinking signatures or encrypted reasoning is not verified; today's same-provider switch already sends them. Whether an OpenAI model works as the lead end to end is not verified either; the default pairing has never chosen one. Step 2's first live run should confirm both.

## Build order

Each step is one pull request that builds and passes on its own. No new dependencies: the picker is a two-level list drawn with what the chat already uses, and the replaceable sidekick is a lock around one field.

1. **Pairings, the picker and the warning, within the lead's provider.** The bundled list; availability reasons; the picker and the typed forms; the warning and its threshold; `compact_at` recomputed; the `model_switch` record; the status line.
   Files: `fusor-provider/src/pairing.rs`, `fusor-protocol/src/event.rs`, `fusor-agent/src/session.rs`, `fusor-tui/src/{commands,app,status}.rs`, a new `fusor-tui/src/models.rs`.
   Tests:
   - `every_bundled_pairing_names_models_that_parse`
   - `a_pairing_with_no_price_row_is_listed_and_cannot_be_chosen`
   - `the_picker_fits_80_columns_and_marks_the_models_in_use`
   - `an_unavailable_entry_gives_its_reason_and_changes_nothing`
   - `the_estimate_is_prompt_tokens_times_the_new_models_write_rate`
   - `a_missing_rate_shows_cost_unknown_and_no_number`
   - `a_short_history_switches_without_asking`
   - `a_switch_recomputes_compact_at`
   - `a_switch_writes_one_model_switch_record_when_it_takes_effect`
2. **The lead at another provider.** The history view; the provider built at the switch; the next-turn rule; the provider line in the warning; compact first.
   Files: `fusor-agent/src/session.rs`, `fusor-provider/src/{anthropic,openai,openrouter}/request.rs`, `fusor-code/src/launch.rs`, `fusor-tui/src/models.rs`.
   Tests:
   - `openai_reasoning_items_are_not_sent_to_anthropic`
   - `anthropic_thinking_is_not_sent_to_openai_or_openrouter`
   - `a_tool_call_and_its_result_keep_one_id_across_providers`
   - `switching_back_sends_the_original_blocks_again`
   - `a_cross_provider_switch_waits_for_the_next_turn`
   - `a_request_in_flight_is_billed_to_the_old_model`
   - `a_history_over_the_new_window_offers_only_compact_first`
   - `a_new_provider_is_named_before_the_answer_at_any_size`
   - `request_bytes_are_unchanged_without_a_switch` (golden bytes for each provider)
3. **The sidekick.** The replaceable config; the model on each attempt record; the task panel; the profile looked up again; the sidekick message; the allowance entry point.
   Files: `fusor-supervisor/src/{supervisor,profile,resume}.rs`, `fusor-protocol/src/event.rs`, `fusor-tui/src/{commands,models}.rs`.
   Tests:
   - `a_running_attempt_finishes_on_the_model_it_started_with`
   - `a_retry_after_a_switch_uses_the_new_sidekick`
   - `a_paused_task_resumes_on_its_own_model`
   - `the_task_panel_shows_each_tasks_own_model`
   - `a_task_on_two_models_is_charged_to_one_budget`
   - `a_task_keeps_the_limits_it_was_created_with`
   - `a_pair_with_no_tuned_profile_uses_generic_and_says_so`
4. **Settings, saving and resume.** User pairings; the user-only keys; save as default; `--pairing`; resume from the switch records.
   Files: `fusor-config/src/settings.rs`, `fusor-code/src/{headless,launch,main}.rs`, `fusor-agent/src/session.rs`, `fusor-supervisor/src/resume.rs`.
   Tests:
   - `a_user_pairing_appears_in_the_picker`
   - `a_repository_file_cannot_set_pairings_or_either_model`
   - `save_as_default_writes_only_user_settings`
   - `resume_restores_the_last_lead_and_sidekick`
   - `resume_without_a_restored_models_key_falls_back_and_says_so`
   - `pairing_flag_is_refused_with_a_model_flag`
   - `print_mode_never_changes_model`
5. **Added models.** Price rows, windows and aliases for Sol, and for the two models behind `astra+terra` once named.
   Files: `fusor-provider/prices.json`, `fusor-provider/src/models.rs`, `fusor-provider/src/pairing.rs`, and a profile file for each pair that gets tuning.
   Tests:
   - `every_bundled_pairing_has_a_price_row_for_both_models`
   - `every_bundled_model_has_a_rate_for_each_tier_of_its_family` (existing, now covering the new rows)
   - `the_new_aliases_resolve`

## Open questions for the owner

1. **Which models are `astra` and `terra`?** Their ids and provider are not in the code. Recommended: the owner names them; step 5 adds them, and the pairing is left out of the bundled list until then, not shown dimmed for a model nobody can add a price for.
2. **Should a change to another provider be allowed mid-turn?** Recommended: no, next turn only, until a live run shows each provider accepts a tool round whose reasoning was dropped.
3. **Move `lead.model` and `sidekick.model` to user-only settings?** A trusted repository can set them today, and 0.1.0 is released with that. Recommended: yes, with a changelog note; a repository should not choose where code is sent.
4. **Is 20,000 tokens the right threshold for skipping the confirmation?** Recommended: yes for now, as one constant. At today's highest bundled input rate it is well under a dollar.
