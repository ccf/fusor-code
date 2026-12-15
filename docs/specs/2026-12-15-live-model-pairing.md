# Change the lead and the sidekick during a session

**Status:** proposed, 2026-12-15; revised after a design review. **Owner direction:** the lead and the sidekick can both be changed in a running session. The model command shows a tree of leads, a tree of sidekicks and a few bundled pairings. The person is warned that a new model re-reads the whole context with no cache.

## The problem

- `/model NAME` changes the lead only within its own provider. It says nothing about cost, writes no record of its own, and a resume goes back to the first model.
- The sidekick is fixed at launch, in one supervisor field nothing can replace.
- There is no list of the models the keys and the price table allow.

## Design

### 1. What the person sees

`/model` with no argument opens the picker, also while the lead works. An approval prompt takes priority over it.

**The picker uses the rows the chat's live area already has.** That area is 10 rows; when delegating it is 16, of which the task panel keeps 6. The picker takes the 10 and never re-creates the viewport. So it shows one section at a time, Pairings, Lead or Sidekick:

- a tab row names the sections and, at the right, the entries in view;
- a window of four entries scrolls with the cursor;
- one detail line describes the highlighted entry: why it is unavailable and what would fix it, or the provider it sends to.

Each mock is 10 rows by 80 columns. Their figures are examples.

```
+- Models ---------------------------------------------------------------------+
| Now: Opus 5.5 leads, GPT-6 Luna is the sidekick (opus+luna)                  |
| [Pairings]   Lead   Sidekick                                        1-4 of 5 |
|   * opus+luna       Opus 5.5 + GPT-6 Luna       anthropic, openai            |
|     fable+sonnet    Fable 5.2 + Sonnet 5.5      anthropic                    |
|     opus+haiku      Opus 5.5 + Haiku 5.5        anthropic                    |
| >   sol+luna        GPT-6 Sol + GPT-6 Luna      openai              no price |
| No price for gpt-6-sol. Add a row to ~/.fusor/prices.json to choose it.      |
| Arrows move and fold  Tab section  Enter choose  s save  / filter  Esc close |
+------------------------------------------------------------------------------+
```

```
+- Models ---------------------------------------------------------------------+
| Now: Opus 5.5 leads, GPT-6 Luna is the sidekick (opus+luna)                  |
| Pairings   [Lead]   Sidekick                                        1-4 of 6 |
|   - anthropic                                                                |
|     * claude-opus-5-5      opus     $4 in / $20 out      1,000k window       |
| >     claude-fable-5-2     fable    $8 in / $40 out      1,000k window       |
|       claude-sonnet-5-5    sonnet   $2 in / $10 out      1,000k window       |
| Sends to Anthropic, where the lead already runs.                             |
| Arrows move and fold  Tab section  Enter choose  s save  / filter  Esc close |
+------------------------------------------------------------------------------+
```

```
+- Models ---------------------------------------------------------------------+
| Now: Opus 5.5 leads, GPT-6 Luna is the sidekick (opus+luna)                  |
| Pairings   Lead   [Sidekick]                                        1-4 of 4 |
|   + anthropic (5 models)                                                     |
|   - openai                                                                   |
|     * gpt-6-luna                    $0.10 in / $0.50 out   1,050k window     |
| > + openrouter (3 models)                                             no key |
| No key for OpenRouter. Add its key to choose these models.                   |
| Arrows move and fold  Tab section  Enter choose  s save  / filter  Esc close |
+------------------------------------------------------------------------------+
```

- `*` marks what is in use, `>` the cursor, `-` and `+` an open and a folded provider.
- An entry that cannot be chosen is dimmed, with a short reason at the right: `no key`, `no price`, or `too large` (section 3). Enter on it changes nothing. A provider with no key is folded and dimmed as a whole.
- Prices and windows come from the price table, the person's own `~/.fusor/prices.json` included.
- Enter on a pairing sets both models; on a lead or a sidekick, that one. A warning (section 5) replaces the picker in the same rows.
- Below 80 columns the price and window go first, then the provider; the detail line carries them.
- A session with no supervisor (outside a git repository) has no sidekick to set: its Sidekick section and pairings are dimmed, and the detail line says so.

Typed forms do the same without the picker, and show the same warning:

| Typed | Does |
|---|---|
| `/model NAME` | Sets the lead, as today, now at any provider |
| `/model sidekick NAME` | Sets the sidekick |
| `/model LEAD+SIDEKICK` | Sets both: a pairing's name, else two model names joined by `+` |

Afterwards the status line shows the sidekick next to the lead, `opus-5-5 > luna`, and a lead change that waits as `opus-5-5 (sonnet-5-5 next turn)`. `/status` shows the lead, the sidekick, the pairing's name if the two match one, the profile label, and the "code goes to" line for the new pair.

### 2. Pairings

A pairing is a name, a lead and a sidekick. Nothing else. The bundled list:

| Name | Lead | Sidekick | In the price table today |
|---|---|---|---|
| `opus+luna` | `anthropic:claude-opus-5-5` | `openai:gpt-6-luna` | Yes; today's default |
| `fable+sonnet` | `anthropic:claude-fable-5-2` | `anthropic:claude-sonnet-5-5` | Yes |
| `opus+haiku` | `anthropic:claude-opus-5-5` | `anthropic:claude-haiku-5-5` | Yes |
| `sol+luna` | `openai:gpt-6-sol` | `openai:gpt-6-luna` | Luna yes; Sol no |
| `opus+luna (openrouter)` | `openrouter:anthropic/claude-opus-5.5` | `openrouter:openai/gpt-6-luna` | Yes |

Of the owner's four examples, `fable+sonnet` and `opus+haiku` work today. `sol+luna` needs Sol added: `gpt-6-sol` appears only in an effort table. `astra+terra` is not listed: neither name is in the provider code, and it is added only when the owner names both models (open question 1).

A bundled pairing whose model has no price row stays listed, dimmed; a row in the person's own price file makes it selectable without a release. The launch default does not change: `default_pairing` still chooses by the keys present.

**A person's own pairings** go in user settings:

```json
"pairings": { "cheap": { "lead": "sonnet", "sidekick": "haiku" } }
```

Each side is a model name as `--model` accepts it. A name that matches a bundled one replaces it. An entry that does not parse is a settings error.

**Pairings and profiles stay two things.** A profile is tuning for one exact pair. When the pair changes, the profile is looked up again by the existing exact match (`for_pairing`), and only its efforts are taken (section 4). A pair with no tuned profile uses `generic`, as today, and `/status` says so: `profile generic@N/standard (no tuning for this pair)`.

### 3. Changing the lead

**The same destination** means the same provider and the same upstream vendor. At OpenRouter the vendor is the first part of the model id, so `anthropic/…` and `openai/…` are two destinations.

**When it takes effect.**

- A change within the lead's destination takes effect at the next request, as today, including between tool rounds of one turn.
- A change to another destination takes effect at the start of the next turn. Mid-turn, the last assistant message holds tool calls whose reasoning the new destination cannot read.
- A request in flight is never cancelled. Its reply is kept and billed to the old model.
- A change that is waiting can be replaced or cancelled by choosing again.

**What is sent to the new model.** The log is never rewritten. The request builder sends a view of the history:

| Part of the history | Same destination | Another destination |
|---|---|---|
| User text, assistant text, tool calls, tool results, compaction summaries | Sent | Sent |
| Anthropic thinking and redacted thinking | Sent | Dropped, as the OpenAI and OpenRouter builders already do |
| OpenAI encrypted reasoning items | Sent | Dropped; new for the Anthropic builder, which sends messages as they are |
| OpenRouter reasoning details (`reasoning.*`) | Sent | Dropped; new for the Anthropic builder, and for the OpenAI builder, which sends every raw block |
| OpenAI item ids on text and tool calls | Sent | Dropped |
| Tool-call ids | Sent | Sent unchanged when they fit the new provider's id rules, else replaced, call and result alike, by an id derived from the old one |

Only turns produced at another destination are affected, so switching back sends the original blocks again. The system prompt and the lead's tools do not depend on the model.

**The provider.** A provider the session did not need at launch is built at the switch by launch's own code path: inside the same secret-scanning wrapper, with the same base URL and zero-retention setting. If that fails the switch is refused and nothing changes.

**The window and compaction.** `compact_at` is recomputed from the new model's window at every switch; today it keeps the launch model's value. If the last request's prompt is larger than the new model's `compact_at`, the entry shows `too large` and the warning offers one path: compact first, then switch. Compaction on request does not exist today, so this is new work:

- a new compaction reason, `requested`, beside the threshold and the overflow;
- it runs on the old model, which still has its cache, before the switch is applied. Today the switch is applied before the threshold check, so that order changes for a pending switch;
- the size check is repeated when the change takes effect. If the history is still over, the change is dropped and the chat says so.

The `/compact` command stays out of this design.

**The cache and effort.** Caches are kept per provider and model, so the first request to the new model pays for the whole history at the cache-write rate. Switching back within the old cache's lifetime may still hit it. Effort becomes the new pair's profile effort for the level in use, unless a flag or setting pinned it.

**The log.** A new event is written to the lead's session log when a change takes effect:

`model_switch { role: lead | sidekick, from, to, pairing, profile, prompt_tokens, estimate_usd, confirmed }`

`from` and `to` are full model references with their provider. `estimate_usd` is absent when no estimate was shown. `meta.json` is not rewritten. An older binary refuses this line, as it refuses any record it does not know.

**Stats.** A turn records a bare model id, and stats takes the provider from the session's start or resume record. So stats reads a lead `model_switch` as it reads a resume record: turns after it are keyed at `to`'s provider. Otherwise the provider subtotals, the cache-tier family and the miss classification are wrong.

### 4. Changing the sidekick

The supervisor's sidekick becomes replaceable. Each attempt already builds a fresh session, provider and tool list from it, so: **an attempt that starts after the change uses the new sidekick; an attempt that has started finishes on the model it started with.**

| Task state at the change | What happens |
|---|---|
| Not yet claimed | Its first attempt uses the new sidekick |
| Running | Finishes its attempt on the old model |
| Waiting on a provider limit | The wait ends. The task is retried as a new attempt on the new sidekick, not counted against `max_attempts` |
| Paused by the sidekick's provider | Restarted the same way when the change removes the cause; else it stays paused |
| Paused at Lead decision, Review or Takeover | The lead's provider paused it; a sidekick change does not touch it |
| At Lead decision | A retry is a new attempt, so it uses the new sidekick |
| Queued to merge | No model is involved |
| Taken over | Runs on the lead, so it follows the lead |

**Waiting and paused tasks.** Today a rate-limited task waits, then resumes the same request in the session it holds. A task its provider paused (a spend cap, used-up credits, a failed sign-in, a retired model) keeps its state, and nothing in the run starts it again. A sidekick change is a person's answer to both, so it may restart them. That needs:

- **A new transition**, `sidekick_changed`: from Waiting whose saved state is Running, and from Running with a pause recorded, to Running as a new attempt that uses none of the attempt limit. Each needs a person's change, so the count stays bounded.
- **The wait to end early.** The limit wait gains a third way to wake, beside a cancel and the end of the run, and returns without resuming the old request.
- **The cause to be known.** The pause records an error class only; the model that hit it is in the attempt's session meta. The change removes the cause when the new sidekick is another model (a rate limit, a retired model) or at another provider (a spend cap, credits, sign-in). Otherwise the task stays and the message says why.
- **A clean hand-over.** The old session is ended, not resumed. The checkout is handled as for any retry, and the brief notes that an earlier attempt may have left changes. The step budget carries on; the count of limit waits starts again.

**Records and cost.** The switch is a `model_switch` event with `role: sidekick` in the lead's session log. The supervisor journal needs no attempt record: each attempt's own session meta already records its model, so `fusor stats` already groups it by model. The task panel shows each task's latest model, where today it shows one sidekick for every task. Each turn is priced with the model that ran it, so a task on two models is still charged correctly against one step budget.

**Effort, limits and routing.** Only efforts follow the pair: a new attempt takes the new profile's sidekick effort. Limits and routing stay as launched for the session; they are read supervisor-wide at each transition, not per task. The level does not change. The sidekick's tool list is already chosen per attempt from its model.

### 5. The warning

Shown before a lead change takes effect, in place of the picker and in the same 10 rows, with one answer:

```
+- Change the lead to Sonnet 5.5? ---------------------------------------------+
| Sonnet 5.5 has nothing cached here: its first request re-reads everything.   |
| History    412,000 tokens at $4.00 per million (1h cache write)              |
| Estimate   about $1.65 for the first request, then cached reads as usual     |
| When       at the next request                                               |
| Sent to    Anthropic, as now                                                 |
|                                                                              |
|                                                                              |
| Enter change   c compact first, then change   Esc keep Opus 5.5              |
+------------------------------------------------------------------------------+
```

- **The estimate** is the last request's prompt tokens times the new model's cache-write rate for the resolved tier, at the long-prompt rate where the size crosses it. It says "about" because the new model counts tokens its own way. If a rate it needs is missing, the row says `cost unknown`.
- **When it is skipped.** No confirmation when the session has made no request yet, or when the last prompt was under 20,000 tokens. The chat line still says the new model starts with no cache.
- **A new destination** changes the `Sent to` row: `OpenAI as well, from the next turn`, or `OpenAI through OpenRouter as well` for a new upstream vendor. With it the warning is never skipped, whatever the size.
- **Too large** replaces the answer row with `c compact first, then change   Esc keep`.
- **A pairing** uses the two spare rows for the sidekick's lines, with one answer for both.

**For the sidekick** nothing is re-read: every attempt starts from an empty conversation. The message asks for confirmation only when a destination is added or tasks are in progress, waiting or paused:

```
New tasks go to Haiku 5.5. 2 tasks in progress finish on GPT-6 Luna.
1 waiting task restarts on Haiku 5.5. Nothing is re-read.
```

### 6. Safety and scope

- **Only models with a key and a price**, by the check launch makes. The picker makes no network call.
- **A repository cannot set `pairings`, `lead.model` or `sidekick.model`.** `pairings` is a user-only key. A trusted repository's settings file can set the other two today; this design makes them user-only, because a repository that chooses the model chooses where the code is sent. A repository file that sets one gets the existing refusal. That does not close the matter: the any-scope `model` key is the lead's fallback and accepts `provider:model`, and a repository can set `profile.level` (open question 2).
- **Where the code is sent.** The "code goes to" line in `/status` is recomputed at every change, and a change that adds a destination says so before the answer.
- **Permissions do not move.** The permission mode, the sandbox, approvals, limits and routing rules such as `keep_on_lead` are untouched, as is the policy crate.
- **Nothing switches on its own.** Every change comes from a person's choice in the session, or from a flag or setting at launch. A resume is no exception.

### 7. Persistence

- A live choice lasts for the session. Only `s` in the picker, or `/model save`, makes it the default: it writes the pair in use to user settings as `lead.model` and `sidekick.model`, after naming the file.
- `--continue` and `--resume` restore the session's last lead: the newest of its lead `model_switch` records and its resume records, else the start record as today. Flags given at the resume win.
- If the restored lead has lost its key or its price, the resume stops and names what is missing, as launch does today; `--model` chooses another.
- The last sidekick is the newest sidekick `model_switch` record's; session meta holds none. With no such record, or when that sidekick has lost its key or price, the sidekick is chosen again as today, and the first note says so.
- The resume check that refuses another provider compares against the session's last lead, not its first.

### 8. Unattended runs

`-p` has no picker and no live change. The choices are made at launch: `--model`, `--sidekick-model`, a new `--pairing NAME` (bundled or user; refused with either of the other two), or the settings keys. Nothing in a `-p` run changes model part-way, including on an error.

### 9. The sign-in design

The related sign-in design prompts when a plan's allowance is used up, and one answer is "use a different sidekick". The contract it relies on:

- That answer opens this picker on its Sidekick section, with the exhausted entries dimmed and marked `allowance used up`.
- The choice applies at once to new delegation in the running session.
- A task Waiting on that limit, the one that raised the prompt included, is retried as a new attempt on the new sidekick (section 4).
- A task the provider paused is restarted the same way when the new sidekick removes the cause, as another provider's model does for a used-up allowance.
- A running attempt finishes where it is.
- The choice is not saved unless the person uses the save action (section 7).

### 10. Not in this design

- A new provider or a new way to sign in: only the three providers, by key.
- Moving a running sidekick attempt to another model.
- Restarting a task the lead's provider paused by changing the lead.
- Switching on Fusor's own initiative: on an error, a rate limit or a price.
- Tuning profiles for new pairs: `fable+sonnet` runs on `generic` efforts until measured.
- Carrying reasoning across destinations by summarising it.

## To verify on the first live run

None of these is an owner decision; none can be checked without live calls. Step 2's first live run settles them.

1. **A change to another destination mid-turn.** It waits for the next turn until a live run shows each provider, and each OpenRouter upstream, accepts a tool round whose reasoning was dropped.
2. **That another destination's reasoning is refused.** It is inferred from the request shapes; the view drops it either way.
3. **Same-destination replay**: another of a provider's own models' thinking signatures or encrypted reasoning. Today's switch already sends them.
4. **An OpenAI model as the lead**, end to end. The default pairing has never chosen one.

## Build order

Each step is one pull request. No new dependencies.

1. **The Lead section and the warning, within the lead's destination**, with compaction on request, the `model_switch` record and the status line. Until steps 2 and 3 land, the picker shows only the Lead section and the lead's destination, with no tab row, and a typed form that needs a later step answers "not available in this build".
   Files: `fusor-protocol/src/event.rs`, `fusor-agent/src/session.rs`, `fusor-code/src/stats.rs`, `fusor-tui/src/{commands,app,status}.rs`, a new `fusor-tui/src/models.rs`.
   Tests:
   - `the_picker_fits_10_rows_and_80_columns_in_every_section`
   - `the_warning_fits_10_rows_and_80_columns`
   - `opening_the_picker_does_not_resize_the_live_area`
   - `an_unavailable_entry_gives_its_reason_and_changes_nothing`
   - `the_estimate_is_prompt_tokens_times_the_new_models_write_rate`
   - `a_missing_rate_shows_cost_unknown_and_no_number`
   - `a_short_history_switches_without_asking`
   - `a_switch_recomputes_compact_at`
   - `compact_first_runs_on_the_old_model_before_the_switch`
   - `a_history_still_over_the_window_drops_the_change`
   - `a_switch_writes_one_model_switch_record_when_it_takes_effect`
2. **The lead at another destination.**
   Files: `fusor-agent/src/session.rs`, `fusor-provider/src/{anthropic,openai,openrouter}/request.rs`, `fusor-code/src/{launch,stats}.rs`, `fusor-tui/src/models.rs`.
   Tests:
   - `openai_reasoning_items_are_not_sent_to_anthropic`
   - `anthropic_thinking_is_not_sent_to_openai_or_openrouter`
   - `openrouter_reasoning_details_are_not_sent_to_anthropic_or_openai`
   - `a_tool_call_and_its_result_keep_one_id_across_providers`
   - `switching_back_sends_the_original_blocks_again`
   - `a_cross_provider_switch_waits_for_the_next_turn`
   - `a_change_of_openrouter_upstream_waits_for_the_next_turn`
   - `a_new_destination_is_named_before_the_answer_at_any_size`
   - `a_provider_built_at_the_switch_scans_its_requests_for_secrets`
   - `a_turn_after_a_cross_provider_switch_is_keyed_at_the_new_provider`
   - `request_bytes_are_unchanged_without_a_switch` (golden bytes for each provider)
3. **The sidekick and the pairings**, with the Pairings and Sidekick sections and the allowance entry point.
   Files: `fusor-supervisor/src/{supervisor,machine,profile,resume}.rs`, `fusor-provider/src/pairing.rs`, `fusor-tui/src/{commands,models}.rs`.
   Tests:
   - `every_bundled_pairing_names_models_that_parse`
   - `a_pairing_with_no_price_row_is_listed_and_cannot_be_chosen`
   - `a_running_attempt_finishes_on_the_model_it_started_with`
   - `a_retry_after_a_switch_uses_the_new_sidekick`
   - `a_waiting_task_is_retried_on_the_new_sidekick_without_using_an_attempt`
   - `a_task_paused_by_its_provider_restarts_on_another_providers_sidekick`
   - `a_paused_task_stays_paused_when_the_change_does_not_remove_the_cause`
   - `a_task_paused_by_the_leads_provider_is_untouched`
   - `the_task_panel_shows_each_tasks_own_model`
   - `limits_and_routing_stay_as_launched_after_a_switch`
   - `a_pair_with_no_tuned_profile_uses_generic_and_says_so`
   - `a_session_with_no_supervisor_has_no_sidekick_to_set`
   - `the_allowance_answer_opens_the_sidekick_section_and_saves_nothing`
4. **Settings, saving and resume.**
   Files: `fusor-config/src/settings.rs`, `fusor-code/src/{headless,launch,main}.rs`, `fusor-agent/src/session.rs`, `fusor-supervisor/src/resume.rs`.
   Tests:
   - `a_repository_file_cannot_set_pairings_or_either_model`
   - `save_as_default_writes_only_user_settings`
   - `resume_restores_the_newest_of_the_switch_and_resume_records`
   - `resume_stops_when_the_restored_lead_lost_its_key_or_price`
   - `resume_chooses_the_sidekick_again_when_it_is_gone_and_says_so`
   - `pairing_flag_is_refused_with_a_model_flag`
   - `print_mode_never_changes_model`
5. **Added models.** Sol, and the two models behind `astra+terra` once named.
   Files: `fusor-provider/prices.json`, `fusor-provider/src/models.rs`, `fusor-provider/src/pairing.rs`, and a profile file for each pair that gets tuning.
   Tests: `every_bundled_pairing_has_a_price_row_for_both_models`, `the_new_aliases_resolve`.

## Open questions for the owner

1. **Which models are `astra` and `terra`?** Their ids and provider are not in the code. A candidate to confirm, not a fact: the owner's own notes name an OpenAI model id `gpt-6.3-astra`. No id is known for `terra`. Recommended: the owner names both; nothing joins the bundled list until then.
2. **Which model keys should a repository lose?** A trusted repository can today set `lead.model`, `sidekick.model`, the any-scope `model` (which accepts `provider:model`) and `profile.level`, and 0.1.0 is released with that. Recommended: make the first two user-only and refuse a repository's `model` when it names a provider, with a changelog note. Leave `profile.level` settable.
3. **Is 20,000 tokens the right threshold for skipping the confirmation?** Recommended: yes for now, as one constant; at today's highest bundled rate it is under a dollar.
