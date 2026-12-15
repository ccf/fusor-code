# Fusions: change the lead and the sidekick during a session

**Status:** proposed, 2026-12-15; revised after a design review and three owner reviews of the picker. **Owner direction:** the lead and the sidekick can both be changed in a running session. The model command lists the **fusions** (a lead with a sidekick), a tree of leads and a tree of sidekicks, in a roomy terminal. The person is warned that a new model re-reads the whole context with no cache.

## The problem

- `/model NAME` changes the lead only within its own provider. It says nothing about cost, writes no record of its own, and a resume goes back to the first model.
- The sidekick is fixed at launch, in one supervisor field nothing can replace.
- There is no list of the models the keys and the price table allow.

## Design

### 1. What the person sees

`/model` with no argument opens the picker, also while the lead works. The open picker or warning owns every key but Ctrl+C, Esc included. An approval prompt takes priority: the picker's keys count as typing for the existing pause, and the picker returns as it was after the answer.

**A fusion is shown as its two friendly names joined by the spark:** `Opus 5.5 ✦ GPT-6 Luna`, lead first, always. `✦` is the spark of the launch banner and the working spinner, and reads without colour. In the picker it takes the banner's spark colour, a pale yellow (`SPARK` in `banner.rs`); on the status line and in chat it is plain. A person cannot type it, so a fusion also has a slug, `fable+sonnet`, for `/model`, `--fusion` and the settings key.

**The layout assumes a terminal of at least 100 columns by 30 rows.** It has no box and no tabs: a bold title, a dim subtitle that says what Enter and `s` do, the list with a blank row between its groups, a detail line, and the key hints, each set off by a blank row. The detail line gives, for a fusion, slug · both model ids · where each is sent · its blended rate; for a model, id · window · where it is sent; for a Lead or Sidekick row, the same for the model in use; for an entry that cannot be chosen, its slug or id, why, and the fix.

**Select fusion** opens first: every fusion, then two rows that open **Select lead** and **Select sidekick**, each a tree of providers with every one that has a key open at once.

In the mocks, figures and descriptions are examples, and each is its own session; the first began on Opus 5.5 ✦ GPT-6 Luna. The first is 16 rows, the second 21; both are 96 columns wide.

```
Select fusion
Enter saves your pick as the default for new sessions. s: this session only.

  1. Opus 5.5 ✦ GPT-6 Luna          default           $4/$20 ────✦─────── $0.10/$0.50    ✦ $1.84
❯ 2. Fable 5.2 ✦ Sonnet 5.5 ✓                         $8/$40 ────────✦─── $2/$10         ✦ $1.96
  3. Opus 5.5 ✦ Haiku 5.5                             $4/$20 ──────────── $0.10/$0.50
  4. GPT-6.3 Astra ✦ GPT-6.1 Terra                  no price              no price      no price
  5. GPT-6.2 Sol ✦ GPT-6 Luna                       no price              $0.10/$0.50   no price
  6. Opus 5.5 ✦ GPT-6 Luna          via OpenRouter    $4/$20 ──────────── $0.10/$0.50     no key

  ▸ Lead                            Fable 5.2
  ▸ Sidekick                        Sonnet 5.5

fable+sonnet · claude-fable-5-2, claude-sonnet-5-5 · Anthropic · $1.96 per million, 69% sidekick

↑↓ move · 1-9 jump · / filter · enter save · s this session · esc close
```

```
Select lead
Enter saves your pick as the default for new sessions. s: this session only.

  ▾ Anthropic
    1. Fable 5.2         Most capable                                            $8 in / $40 out
    2. Fable 5.1         Earlier Fable                                          $10 in / $50 out
    3. Opus 5.5 ✓        For long coding work                                    $4 in / $20 out
❯   4. Sonnet 5.5        Routine work, lower price                               $2 in / $10 out
    5. Haiku 5.5         Fast and cheap                                     $0.10 in / $0.50 out

  ▾ OpenAI
    6. GPT-6.3 Astra     Most capable                                                   no price
    7. GPT-6.2 Sol       Fast, for everyday coding                                      no price
    8. GPT-6.1 Terra     Efficient                                                      no price
    9. GPT-6 Luna        Fast and affordable                                $0.10 in / $0.50 out

  ▸ OpenRouter (3 models)                                                                 no key

claude-sonnet-5-5 · 1,000k window · sent to Anthropic, as the lead is now

↑↓ move · ←→ fold · 1-9 jump · / filter · enter save · s this session · esc back
```

- **Names.** A row shows a friendly name. The code holds ids only, so one new bundled table gives each model id a name and a short description. A model outside it shows its id.
- **Marks.** `❯` is the cursor, in the banner's blue; `✓` follows what is in use; `▸` is a row that opens or a folded provider, `▾` an open one. Each reads without colour. `❯`, `▸` and `▾` are new; `✓` is today's tool-success mark, here uncoloured. A name too long for its column is cut with `…`.
- **The note column** of a fusion row is dim: `default` for the one new sessions start with, `via OpenRouter` to tell apart two with the same names, its slug for a person's own. Notes join with ` · `.
- **Prices are list token rates, always**, in dollars per million tokens, also for a model a signed-in plan covers. That one adds a dim `plan` after its rate, never in its place. Model rows keep `$4 in / $20 out`, with no bar.
- **What is listed.** Every model with a price row, the person's own `~/.fusor/prices.json` included, and every model a fusion names.
- **An entry that cannot be chosen** is dimmed, with the reason at the right: `no key`, `no price`, or `too large` (section 3). Enter and `s` on it change nothing, and the footer drops `enter save` and `s this session` there. `too large` is the exception: the entry is tagged and keeps both hints, and Enter or `s` on it opens the warning, whose only answers are `c` and Esc. A provider with no key is folded and dimmed as a whole, and does not open.
- **Keys.** Up and down move; left and right, or Enter, fold and open a provider. Esc goes back to Select fusion, and from there closes the picker. On a Lead, Sidekick or provider row the hint reads `enter open` and `s` does nothing.
- **Numbers** run through the whole list in screen order, over rows that hold a choice; provider, Lead and Sidekick rows have none. Rows after the ninth show none and are reached with the arrows or the filter. A digit moves the cursor to its entry and chooses nothing, because a choice can cost money.
- **The filter.** `/` turns the subtitle into a filter line. While it is open, every printable key, `s` and digits included, is filter text; only up, down, Enter, Backspace and Esc act. Enter closes the line and keeps the filtered list, where Enter, `s` and digits work as usual. Esc clears the filter; a second Esc goes back. It matches the friendly name, the id and the slug, case ignored. A provider row stays while one of its models matches, and a folded provider with a key opens. The title's right counts the rows left, in place of the scrolling count; with none, the list reads `No match`.
- **Enter chooses and saves** the choice as the default for new sessions; **`s` chooses for this session only** (section 7). On a fusion either sets both models; on a model, that one. Enter on the entry in use saves it as the default and changes nothing else. A warning (section 5) replaces the picker; Esc on it returns to the picker on the same row, or closes it after a typed form. After Enter or `s`, with no warning or once it is answered, the picker closes and the chat line reports the change.
- A session with no supervisor (outside a git repository) has no sidekick to set: its fusions and its Sidekick row are dimmed, and the detail line says so.

**The range bar** is a fusion row's price; a line under 8 cells sends the note to the detail line first.

- **Bookends:** the lead's list rates at the left, the sidekick's at the right, as input/output (`$4/$20`), joined by a dim line of `─`, at least 8 cells.
- **The spark** sits at the sidekick's share of the pair's tokens, from all on the lead at the left end to all on the sidekick at the right: of n cells, cell round(share × (n − 1)) from 0, an end cell only at exactly none or all. It has the picker's spark colour and reads without it.
- **The figure**, `✦ $1.84`, is the **blended rate as used**: the list-price cost of all the pair's tokens over those tokens, per million. Each request is priced by `turn_cost`, so input, cache writes, cached reads and output each count at their own rate; failed attempts that report usage count. It is a rate, not a bill: plan-covered requests count at list rates from the table, not their logged 0, while dollar sums elsewhere still follow the sign-in design.
- **Position is by token share; the number is the blended rate.** They agree: the blended rate is the token-weighted mean of the two models' effective rates (list cost over tokens), so the share is its exact place between them. The bookends are list rates, so cached reads can put the number under both input rates.
- **Usage** is this session's: the spark of the fusion in use moves as requests finish. Another fusion has one when this session used both its models in their roles. With none there is no spark and no figure.
- **A reason tag** takes the figure's place. A model with no price row has `no price` as its bookend, and no line is drawn.

**The usage tally** is new work: today the TUI gets the lead's usage with no model, nothing from sidekicks, and only dollars from the meter. Sessions share a tally as they share the spend meter. Where a session charges the meter it adds the request's tokens and `turn_cost` under its role and model. A fusion's usage is its lead's lead entry plus its sidekick's sidekick entry. A resume rebuilds it by the replay `fusor stats` does.

**Other sizes.** Rows are laid out to the terminal's width, at most 96 columns.

- **A shorter terminal** loses all blank rows at once. Then the list scrolls in a window that follows the cursor, and the title's right shows the rows in view out of the list's rows. The floor is 10 rows: title, subtitle, six entries, detail line, hints. Under 10 the picker does not open, and the chat says `The picker needs 10 rows; this terminal has 8. Use /model NAME.`
- **A narrower terminal** loses, each when the widest row no longer fits with two spaces between columns: the description or note column (a fusion's note moves to the detail line), then the bar's line and figure, leaving `$4/$20 · $0.10/$0.50`, then the price. The marks, the name and the reason stay. The detail line keeps the slug, id or reason first and cuts the rest with `…`; a dropped price replaces the window there.
- **Under 80 columns** the subtitle is `enter: default · s: this session`. A footer that does not fit drops `1-9 jump`, then `/ filter`, then the fold hint, and always keeps enter, `s` and esc where they apply.

**Rows for the picker.** Today the live area's height is set at launch, 10 rows or 16 where the session delegates (6 are the task panel's), and re-created only on a resize: an approval prompt too tall for it is written above it. New work:

- **Opening** re-creates the area from its top row at the picker's or the warning's height, plus the task panel's 6 rows where the session delegates, capped at the terminal's height before the area is made. A spare row above goes to the picker, as to the chat today. If the area would pass the bottom of the screen, finished chat lines scroll up; they are already final.
- **While open**, the task panel stays on top and keeps updating, as above an approval prompt; short of rows, it gives way before the picker goes under its floor. The chat rows, the input frame and the status line are not drawn, and text in the input is kept. Finished chat lines still print above. While an approval prompt is up the area keeps its height and is drawn as for any prompt.
- **A resize while open** re-creates the area by the same rule for the new size; under 10 rows the picker closes with the chat line above. A terminal made shorter while it is open may push rows into its own scrollback; that is accepted.
- **Closing** clears the area and re-creates it at its usual height from the same top row. The rows below stay blank until new chat lines move the area down. The picker and the warning are drawn only inside the live area, so but for that shrink nothing of them stays in the scrollback.

Typed forms do the same without the picker, and show the same warning:

| Typed | Does |
|---|---|
| `/model NAME` | A slug sets both; else a model name sets the lead, as today, now at any provider |
| `/model sidekick NAME` | Sets the sidekick |
| `/model LEAD+SIDEKICK` | Sets both: a slug, else two model names joined by `+` |
| `/model save` | Makes the fusion in use the default for new sessions |

Afterwards the status line shows the fusion where the lead's id is today, `Opus 5.5 ✦ GPT-6 Luna`, and a waiting lead change as `Opus 5.5 (Sonnet 5.5 next turn) ✦ GPT-6 Luna`. It adds `via OpenRouter` when both models run there, and shows the lead's name alone with no sidekick. `/status` shows the fusion, the lead's full `provider:model` reference as today and now the sidekick's, the slug if any, the profile label, the "code goes to" line for the new pair, and one new line: `blended rate $1.96 per million tokens at list rates, 69% on Sonnet 5.5`, or `no usage yet`. The status line is unchanged.

### 2. Fusions

A listed fusion is a slug, a lead and a sidekick. Nothing else. The bundled list, in the picker's order:

| Slug | Lead | Sidekick | In the price table today |
|---|---|---|---|
| `opus+luna` | `anthropic:claude-opus-5-5` | `openai:gpt-6-luna` | Yes; today's default |
| `fable+sonnet` | `anthropic:claude-fable-5-2` | `anthropic:claude-sonnet-5-5` | Yes |
| `opus+haiku` | `anthropic:claude-opus-5-5` | `anthropic:claude-haiku-5-5` | Yes |
| `astra+terra` | `openai:gpt-6.3-astra` | `openai:gpt-6.1-terra` | No; neither |
| `sol+luna` | `openai:gpt-6.2-sol` | `openai:gpt-6-luna` | Luna yes; Sol no |
| `opus+luna@openrouter` | `openrouter:anthropic/claude-opus-5.5` | `openrouter:openai/gpt-6-luna` | Yes |

`astra+terra` and `sol+luna` wait for step 5. Their three new ids are likely, not confirmed (open question 1). None is in the provider code. Each needs an effort row to go above `high`.

A bundled fusion whose model has no price row stays listed, dimmed; a row in the person's own price file makes it selectable without a release. The launch default does not change: `default_pairing` still chooses by the keys present.

**A person's own fusions** go in user settings, each under its slug:

```json
"fusions": { "cheap": { "lead": "sonnet", "sidekick": "haiku" } }
```

Each side is a model name as `--model` accepts it. A slug that matches a bundled one replaces it. An entry that does not parse is a settings error.

**What may be typed.** A slug has no spaces. `/model NAME` and `--fusion NAME` try a slug first, then a model name; for `--fusion` that is two names joined by `+`. A person's slug equal to a model name or alias is a settings error.

**Fusions and profiles stay two things.** A fusion is a choice of two models. A profile is tuning for one exact pair, and no screen calls it a fusion. A profile's name (`opus-luna`) is not a slug and cannot be typed. Today's code names (`pairing.rs`, `default_pairing`, `for_pairing`) stay. `fusor setup`'s lines and the README, setup and headless pages say "pairing" today; step 4 changes them to "fusion". When the pair changes, the profile is looked up again by the existing exact match (`for_pairing`), and only its efforts are taken (section 4). A pair with no tuned profile uses `generic`, as today, and `/status` says so: `profile generic@N/standard (no tuning for this pair)`.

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

**The window and compaction.** `compact_at` is recomputed from the new model's window at every switch; today it keeps the launch model's value.

**The size of the history** is what the new `compact_at` is compared with: the last request's prompt tokens as the provider reported them, plus an estimate of every message added since (its reply, tool results, new user text). After a compaction there is no reported figure until the next reply (the session's count is set to 0), so the whole request is estimated: system prompt, tools and the replacement history. The estimate is the bytes the request would carry, divided by 3, which is meant to err high (verification item 5). It is one new function. The session publishes the size; the picker and the warning read it; the session's own check when the change takes effect decides.

If that size is over the new `compact_at`, the entry shows `too large` and the warning offers one path: compact first, then switch. With automatic compaction off there is no `compact_at` and the size is compared with the window; with no window, nothing is compared and the trial below is the only guard. Compaction on request is new work:

- a new compaction reason, `requested`, beside the threshold and the overflow;
- it runs on the old model, which still has its cache, before the switch is applied. Today the switch comes before the threshold check, so that order changes for a pending switch;
- the size is taken again when the change takes effect. If it is still over, the change is dropped and the chat says so.

**If the estimate was too low**, the new model refuses its first request as too long. Today's overflow compaction cannot help: straight after a compaction its count is 0 and it does not run; otherwise it asks the new model, uncached and at full price, to summarise a history it may refuse too. So the first request after a lead change is a trial, checked before the overflow rule; no overflow compaction runs on it. If it is refused for size, the change is undone: the session goes back to the old model, sends the request again there, and the chat says why. A second `model_switch` record, back to the old model, keeps a resume and the stats right. A resume between the switch record and the first reply loses the trial, so that request can stop the turn with the size error; this is accepted. After the new model's first reply, compaction works as today.

The `/compact` command stays out of this design.

**The cache and effort.** Caches are kept per provider and model, so the first request to the new model pays for the whole history at the cache-write rate. Switching back within the old cache's lifetime may still hit it. Effort becomes the new pair's profile effort for the level in use, unless a flag or setting pinned it.

**The log.** A new event is written to the lead's session log when a change takes effect:

`model_switch { role: lead | sidekick, from, to, fusion, profile, prompt_tokens, estimate_usd, confirmed }`

`from` and `to` are full model references with their provider; `fusion` is the slug, if the pair has one. `estimate_usd` is absent when no estimate was shown. `meta.json` is not rewritten. An older binary refuses this line, as it refuses any record it does not know.

**Stats.** A turn records a bare model id, and stats takes the provider from the session's start or resume record. So stats reads a lead `model_switch` as it reads a resume record: turns after it are keyed at `to`'s provider. Otherwise the provider subtotals, the cache-tier family and the miss classification are wrong.

### 4. Changing the sidekick

The supervisor's sidekick becomes replaceable. Each attempt already builds a fresh session, provider and tool list from it, so: **an attempt that starts after the change uses the new sidekick; an attempt that has started finishes on the model it started with.**

| Other task states at the change | What happens |
|---|---|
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

**Effort, limits and routing.** Only efforts follow the pair: a new attempt takes the new profile's sidekick effort. Limits and routing stay as launched for the session; they are read supervisor-wide at each transition, not per task. The level does not change.

### 5. The warning

Shown before a lead change takes effect, with one answer; here it is 10 rows by 74 columns:

```
Change the lead to Sonnet 5.5?
Sonnet 5.5 has nothing cached here: its first request re-reads everything.

  History    412,000 tokens at $4.00 per million (1h cache write)
  Estimate   about $1.65 for the first request, then cached reads as usual
  When       at the next request
  Sent to    Anthropic, as now
  Kept       as the default for new sessions

enter change · c compact first, then change · esc keep Opus 5.5
```

- **The estimate** is the size of the history (section 3) times the new model's cache-write rate for the resolved tier, at the long-prompt rate where the size crosses it. It says "about" because the new model counts tokens its own way. If a rate it needs is missing, the row says `cost unknown`.
- **When it is skipped.** No confirmation when the session has made no request yet, or when that size is under 20,000 tokens. The chat line still says the new model starts with no cache.
- **A new destination** changes the `Sent to` row: `OpenAI as well, from the next turn`, or `OpenAI through OpenRouter as well` for a new upstream vendor. With it the warning is never skipped, whatever the size.
- **`Kept`** says what the key pressed in the picker chose: `as the default for new sessions`, or `for this session only`.
- **Too large** replaces the answer row with `c compact first, then change · esc keep`.
- **A fusion** is titled `Change to Fable 5.2 ✦ Sonnet 5.5?` and adds the sidekick's message below, at most two rows, under the lead's rows, with one answer for both.
- **Short of rows**, the warning drops its blank rows first; the fusion form then fits 10 rows. One still too tall is written above the area as a too-tall approval prompt is today, with its answer row kept.

**For the sidekick** nothing is re-read: every attempt starts from an empty conversation. The message asks for confirmation only when a destination is added or tasks are in progress, waiting or paused:

```
New tasks go to Haiku 5.5. 2 tasks in progress finish on GPT-6 Luna.
1 waiting task restarts on Haiku 5.5. Nothing is re-read.
```

### 6. Safety and scope

- **Only models with a key and a price**, by the check launch makes. The picker makes no network call.
- **A repository cannot set `fusions`, `lead.model` or `sidekick.model`.** `fusions` is a user-only key. A trusted repository's settings file can set the other two today; this design makes them user-only, because a repository that chooses the model chooses where the code is sent. A repository file that sets one gets the existing refusal. That does not close the matter: the any-scope `model` key is the lead's fallback and accepts `provider:model`, and a repository can set `profile.level` (open question 2).
- **Where the code is sent** is recomputed at every change, in `/status` and in the warning (section 5).
- **Permissions do not move.** The permission mode, the sandbox, approvals, limits and routing rules such as `keep_on_lead` are untouched, as is the policy crate.
- **Nothing switches on its own**, on an error, a rate limit or a price. Every change comes from a person's choice in the session, or from a flag or setting at launch. A resume is no exception.

### 7. Persistence

- **Enter in the picker saves.** It writes the choice to user settings, as `lead.model`, `sidekick.model` or both, and the chat names the file. It is written when the choice is confirmed, or at Enter when none is asked. A change that is later dropped or undone (section 3) leaves the saved default and a fusion's sidekick half in place, and the chat says so.
- **`s` in the picker and every typed form last for the session**, until `/model save`.
- **One exception:** a picker opened from the allowance prompt saves nothing (section 9).
- `--continue` and `--resume` restore the session's last lead: the newest of its lead `model_switch` records and its resume records, else the start record as today. Flags given at the resume win.
- If the restored lead has lost its key or its price, the resume stops and names what is missing, as launch does today; `--model` chooses another.
- The last sidekick is the newest sidekick `model_switch` record's; session meta holds none. With no such record, or when that sidekick has lost its key or price, the sidekick is chosen again as today, and the first note says so.
- The resume check that refuses another provider compares against the session's last lead, not its first.

### 8. Unattended runs

`-p` has no picker and no live change, on an error included. The choices are made at launch: `--model`, `--sidekick-model`, a new `--fusion NAME` (section 2; refused with either of the other two), or the settings keys.

### 9. The sign-in design

The related sign-in design prompts when a plan's allowance is used up, and one answer is "use a different sidekick". The contract it relies on:

- That answer opens this picker on Select sidekick, with the exhausted entries dimmed and marked `allowance used up`.
- The choice applies at once to new delegation in the running session.
- Tasks follow section 4. The task that raised the prompt is Waiting on that limit, so it is retried like any other. Another provider's model removes the cause of a used-up allowance.
- **Enter applies to this session only here.** The choice is a way round a stopped plan, not a new default. The subtitle says so, the hint reads `enter use this session`, and `s` is not offered. `/model save` still works afterwards.
- Opened this way, the picker is Select sidekick only: Esc returns to the allowance prompt, and Select fusion and Select lead cannot be reached.

**Plan usage is not shown.** The owner asked for it if an OpenAI interface gives it. None is documented (programme pages read 2026-12-15; to verify), and ChatGPT's `backend-api`, where the vendor's client reads it, is forbidden. So the picker works without it (verification item 6, open question 5).

**The sign-in design must say:**

- Its "never shows a dollar figure" covers costs and sums; list rates and the blended rate are shown.
- A marked record keeps its tokens by kind, for the tally.
- A plan model with no price row reads `no price · plan`, can still be chosen, and has no line or blended rate.
- `/status` adds the blended-rate line beside its plan line.
- Its allowance meter stays out of scope (open question 5).

### 10. Not in this design

- A new provider or a new way to sign in: only the three providers, by key.
- Moving a running sidekick attempt to another model.
- Restarting a task the lead's provider paused by changing the lead.
- Tuning profiles for new pairs: `fable+sonnet` runs on `generic` efforts until measured.
- Carrying reasoning across destinations by summarising it.
- An effort line in the picker.
- Other sessions' usage on the bar: the store has no index by pair.

## To verify on the first live run

None of these is an owner decision; none can be checked without live calls. Step 2's first live run settles the first five.

1. **A change to another destination mid-turn.** It waits for the next turn until a live run shows each provider, and each OpenRouter upstream, accepts a tool round whose reasoning was dropped.
2. **That another destination's reasoning is refused.** It is inferred from the request shapes; the view drops it either way.
3. **Same-destination replay**: another of a provider's own models' thinking signatures or encrypted reasoning. Today's switch already sends them.
4. **An OpenAI model as the lead**, end to end. The launch default has never chosen one.
5. **That bytes divided by 3 is not under a provider's own token count** for a real history. The trial request (section 3) covers the case where it is.
6. **Whether a plan request returns usage headers.** Nothing documents it; the sign-in design's first live run shows.

## Build order

Each step is one pull request. No new dependencies.

1. **Select lead and the warning, within the lead's destination**, with the names table, the size estimate, compaction on request, the `model_switch` record and the status line. Until steps 2 and 3 land, the picker opens on Select lead with the lead's destination only, and a typed form that needs a later step answers "not available in this build". Until step 4 Enter lasts for the session: the subtitle, the hint and `Kept` use the wording of section 9, and `s` is not offered.
   Files: `fusor-protocol/src/event.rs`, `fusor-agent/src/session.rs`, `fusor-code/src/stats.rs`, `fusor-tui/src/{lib,render,commands,app,status}.rs`, a new `fusor-tui/src/models.rs`.
   Tests: `the_picker_shows_every_row_at_30_rows_by_100_columns`, `the_picker_fits_10_rows_and_keeps_its_choice_keys_at_60_columns`, `under_10_rows_the_picker_does_not_open_and_the_chat_says_so`, `a_resize_under_an_open_picker_re_creates_its_rows_and_closes_it_under_10`, `the_area_is_capped_at_the_terminals_height_before_it_is_made`, `an_entry_that_cannot_be_chosen_drops_the_enter_and_s_hints`, `a_digit_moves_the_cursor_and_chooses_nothing`, `numbers_run_through_open_providers_and_stop_at_nine`, `typing_s_or_a_digit_in_the_filter_chooses_nothing`, `a_model_with_no_name_row_shows_its_id`, `a_model_row_shows_its_list_token_rates`, `the_warning_fits_10_rows_and_80_columns` (the fusion form too, blank rows dropped), `a_warning_too_tall_for_the_area_is_written_above_it_with_its_answer_row_kept`, `the_picker_takes_its_rows_and_gives_them_back`, `the_task_panel_stays_above_the_open_picker`, `a_closed_picker_leaves_nothing_in_the_scrollback`, `an_unavailable_entry_gives_its_reason_and_changes_nothing`, `a_too_large_entry_opens_the_warning_with_compact_first_only`, `the_estimate_is_the_history_size_times_the_new_models_write_rate`, `text_added_since_the_last_request_counts_toward_the_size`, `after_a_compaction_the_whole_request_is_estimated`, `a_missing_rate_shows_cost_unknown_and_no_number`, `a_short_history_switches_without_asking`, `a_switch_recomputes_compact_at`, `compact_first_runs_on_the_old_model_before_the_switch`, `a_history_still_over_the_window_drops_the_change`, `a_first_request_refused_for_size_goes_back_to_the_old_model`, `a_switch_writes_one_model_switch_record_when_it_takes_effect`.
2. **The lead at another destination.**
   Files: `fusor-agent/src/session.rs`, `fusor-provider/src/{anthropic,openai,openrouter}/request.rs`, `fusor-code/src/{launch,stats}.rs`, `fusor-tui/src/models.rs`.
   Tests: `openai_reasoning_items_are_not_sent_to_anthropic`, `anthropic_thinking_is_not_sent_to_openai_or_openrouter`, `openrouter_reasoning_details_are_not_sent_to_anthropic_or_openai`, `a_tool_call_and_its_result_keep_one_id_across_providers`, `switching_back_sends_the_original_blocks_again`, `a_cross_provider_switch_waits_for_the_next_turn`, `a_change_of_openrouter_upstream_waits_for_the_next_turn`, `a_new_destination_is_named_before_the_answer_at_any_size`, `a_provider_built_at_the_switch_scans_its_requests_for_secrets`, `a_turn_after_a_cross_provider_switch_is_keyed_at_the_new_provider`, `request_bytes_are_unchanged_without_a_switch` (golden bytes for each provider).
3. **The sidekick and the fusions**, with Select fusion, the range bar, the usage tally, Select sidekick and the allowance entry point. The `plan` note lands with the sign-in design.
   Files: `fusor-supervisor/src/{supervisor,machine,profile,resume}.rs`, `fusor-provider/src/pairing.rs`, `fusor-agent/src/session.rs`, a new `fusor-agent/src/tally.rs`, `fusor-code/src/{launch,stats}.rs`, `fusor-tui/src/{commands,models,render}.rs`.
   Tests: `every_bundled_fusion_names_models_that_parse`, `a_fusion_row_shows_lead_spark_sidekick_and_its_slug_on_the_detail_line`, `two_fusions_with_the_same_names_differ_by_their_note_and_on_the_status_line`, `a_slug_is_tried_before_a_model_name`, `the_status_line_shows_the_fusion_lead_first`, `a_fusion_with_no_price_row_is_listed_and_cannot_be_chosen`, `a_fusion_row_has_its_lead_at_the_left_bookend_and_its_sidekick_at_the_right`, `the_spark_sits_at_the_sidekicks_share_of_tokens`, `a_share_between_none_and_all_is_never_on_an_end_cell`, `the_blended_rate_is_list_cost_over_tokens_priced_per_request`, `the_blended_rate_is_the_weighted_mean_of_the_two_effective_rates`, `a_plan_request_counts_at_list_rates_in_the_blended_rate_and_in_no_dollar_sum`, `a_fusion_with_no_usage_has_a_line_and_no_spark_or_figure`, `a_fusion_not_in_use_needs_usage_on_both_models_for_a_spark`, `a_fusion_with_no_price_draws_no_line`, `the_bar_reads_without_colour`, `the_spark_moves_when_a_sidekick_request_finishes_under_an_open_picker`, `a_narrow_fusion_row_drops_its_note_then_its_line_then_its_rates`, `the_tally_rebuilt_on_resume_equals_the_live_tally`, `status_shows_the_blended_rate_and_the_status_line_does_not`, `a_running_attempt_finishes_on_the_model_it_started_with`, `a_retry_after_a_switch_uses_the_new_sidekick`, `a_waiting_task_is_retried_on_the_new_sidekick_without_using_an_attempt`, `a_task_paused_by_its_provider_restarts_on_another_providers_sidekick`, `a_paused_task_stays_paused_when_the_change_does_not_remove_the_cause`, `a_task_paused_by_the_leads_provider_is_untouched`, `the_task_panel_shows_each_tasks_own_model`, `limits_and_routing_stay_as_launched_after_a_switch`, `a_pair_with_no_tuned_profile_uses_generic_and_says_so`, `a_session_with_no_supervisor_has_no_sidekick_to_set`, `the_allowance_answer_opens_select_sidekick_and_enter_saves_nothing_and_esc_returns_to_the_prompt`.
4. **Settings, saving and resume.**
   Files: `fusor-config/src/settings.rs`, `fusor-code/src/{headless,launch,main,setup}.rs`, `fusor-agent/src/session.rs`, `fusor-supervisor/src/resume.rs`, `README.md`, `docs/setup.md`, `docs/headless.md`.
   Tests: `a_repository_file_cannot_set_fusions_or_either_model`, `a_slug_with_a_space_or_equal_to_a_model_name_is_a_settings_error`, `setup_says_fusion`, `enter_writes_the_choice_to_user_settings_only`, `s_and_the_typed_forms_write_no_settings`, `the_allowance_picker_still_saves_nothing`, `resume_restores_the_newest_of_the_switch_and_resume_records`, `resume_stops_when_the_restored_lead_lost_its_key_or_price`, `resume_chooses_the_sidekick_again_when_it_is_gone_and_says_so`, `fusion_flag_is_refused_with_a_model_flag`, `print_mode_never_changes_model`.
5. **Added models.** GPT-6.3 Astra, GPT-6.2 Sol and GPT-6.1 Terra, once their ids are confirmed: a price row, an effort row and a name row each.
   Files: `fusor-provider/prices.json`, `fusor-provider/src/{models,pairing}.rs`, `fusor-provider/src/openai/request.rs`, and a profile file for each pair that gets tuning.
   Tests: `every_bundled_fusion_has_a_price_row_for_both_models`, `the_new_aliases_resolve`.

## Open questions for the owner

1. **Are these the right ids?** `gpt-6.3-astra`, `gpt-6.1-terra` and `gpt-6.2-sol` are read off the display names in OpenAI's picker, not off its model pages. Recommended: confirm each against its model page when step 5 adds its rows.
2. **Which model keys should a repository lose?** 0.1.0 is released with what section 6 lists. Recommended: make `lead.model` and `sidekick.model` user-only and refuse a repository's `model` when it names a provider, with a changelog note. Leave `profile.level` settable.
3. **Is 20,000 tokens the right threshold for skipping the confirmation?** Recommended: yes for now, as one constant; at today's highest bundled rate it is under a dollar.
4. **Should Enter save?** It does here (sections 7 and 9). Recommended: yes. The pickers of three other terminal coding agents do the same, and people arrive with that habit.
5. **Plan usage in the picker.** None is documented (section 9). Recommended: ship without it; if verification item 6 finds usage headers, ask OpenAI before showing them, and then only on a plan-covered entry's detail line (`plan: 42% of the 5-hour allowance used, resets 14:10`), never in place of the rates.
