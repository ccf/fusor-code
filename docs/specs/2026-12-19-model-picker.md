# The model picker

**Status** Proposed, 2026-12-19. Code references are to `ccd92dc4`.

## Summary

Choose the lead and sidekick side by side. Below them, move one effort scale from low through medium
to high. First run, `fusor setup` and `/model` use the same screen. A third column appears when
Fusor can ask a critic to review finished work.

**Astra can lead before the screen changes.** Add the three missing OpenAI models first. With an
OpenAI key, `fusor --model openai:gpt-6.3-astra --no-delegate` then starts Astra alone. In chat, the
existing `/model` list and `/model openai:gpt-6.3-astra` can choose it too.

## What exists today

Here `provider/models.rs` means `crates/fusor-provider/src/models.rs`, and likewise for the other
crates.

**Why can't Astra lead?** Fusor ships no price for it. There is no rule that the lead must be
Claude. `openai:gpt-6-luna` can already lead. A model reference holds a provider and an ID. The role
belongs to the session (`protocol/usage.rs`, `protocol/event.rs`).

- `provider/models.rs` already reads a bare `gpt-*` ID as OpenAI. Astra, Sol and Terra are missing
  from `crates/fusor-provider/prices.json`. Launch and a change in chat both require a price. With
  access, a valid row in `~/.fusor/prices.json` already suffices (`provider/pricing.rs`,
  `code/launch_plan.rs`, `agent/session.rs`).
- Two other tables affect what you see and what you can send. Without a row in `NAMES`, the picker
  shows the ID. Without a row in `HIGHEST_EFFORT`, a GPT-6 model gets at most `high`
  (`tui/models.rs`, `provider/openai/request.rs`).
- `default_pairing` in `provider/pairing.rs` recommends Opus with Luna directly, then both through
  OpenRouter, then Opus with Haiku directly. OpenAI access alone gives no pair. With no lead named,
  `code/launch_plan.rs` can offer Luna alone. It checks for Luna on a plan before offering that
  choice.
- Launch asks about pairs in the single list in `fusor_tui::ask` (`code/defaults.rs`). Setup checks
  keys and recommends a pair. It can say who would pay without fetching the plan's model list
  (`code/setup.rs`). Launch checks that list once for plan access (`code/access.rs`). In chat,
  `models::Picker` groups leads by provider. Picking or typing a name changes only the lead.
- The lead takes `--effort`, then `effortLevel`, then the profile's effort. The sidekick takes only
  the profile's effort. Both are fixed at launch. There is no `/effort`. The supervisor holds one
  `SidekickConfig` for the run. The sidekick cannot change in chat. Only the lead gets a `model_switch`
  (`code/launch.rs`, `supervisor/supervisor.rs`, `tui/commands.rs`, `agent/session.rs`).
- Resume starts from the last lead in the log unless `--model` or managed policy overrides it. It
  resolves the sidekick and efforts afresh. Replaying requests already takes account of lead switches
  (`code/launch.rs`, `agent/rebuild.rs`).
- Setup and the defaults question write `lead.model` and `sidekick.model` to the person's
  `~/.fusor/settings.json`. Today a trusted folder can change the lead through plain `model`
  only when neither `--model` nor `lead.model` chose it and the destination stays the same
  (`config/settings.rs`, `code/headless.rs`). Part 2 replaces that rule with
  [Fusor's settings][settings]. A trusted repository can choose each role, effort and level.

## Design

### The catalogue

Keep one table in `crates/fusor-provider/src/catalogue.rs`. Each row gives one model, its name,
aliases, tier, effort range and the exact references for the ways Fusor can reach it. The order
within each tier is the order on screen.

| Tier | Display name | Direct reference | Short name |
|---|---|---|---|
| `lead` | Fable 5.2 | `anthropic:claude-fable-5-2` | `fable` |
| `lead` | GPT-6.3 Astra | `openai:gpt-6.3-astra` | `astra` |
| `lead` | Opus 5.5 | `anthropic:claude-opus-5-5` | `opus`, `best` |
| `lead` | GPT-6.2 Sol | `openai:gpt-6.2-sol` | `sol` |
| `sidekick` | Sonnet 5.5 | `anthropic:claude-sonnet-5-5` | `sonnet` |
| `sidekick` | GPT-6.1 Terra | `openai:gpt-6.1-terra` | `terra` |
| `sidekick` | Haiku 5.5 | `anthropic:claude-haiku-5-5` | `haiku` |
| `sidekick` | GPT-6 Luna | `openai:gpt-6-luna` | `luna` |

**Tier decides where a model is listed.** It grants no permission and sets no price, effort,
instructions or default. It is separate from the proposed [sidekick instructions by model][g3]. Any
priced model with working access can take either role by name, including a personal price entry, an
earlier model or the same model in both roles. For example, `--model luna --sidekick-model opus`
works. Show a choice from outside its column above the lists as `Lead in use · GPT-6 Luna`. Keep it
until the person picks a replacement.

- Move names and descriptions out of `tui/models.rs` into the catalogue. Keep names for older IDs
  such as Fable 5.1 without giving them a current row. An unknown ID still stands for itself.
- Derive alias lookup in `provider/models.rs` from the same rows. Today's `ALIASES` assumes
  Anthropic. Keep `best`, the Anthropic `[1m]` rule and personal alias overrides as described in
  [Fusor's settings][settings]. Resolve the four GPT short names to OpenAI. A provider prefix
  must never silently select another provider.
- Keep rates and windows in `prices.json`, looked up by full reference with the existing bare
  Anthropic fallback. A personal price replaces the price row, leaving the tier alone. If it omits a
  listed model's window, use the bundled window for that reference. Keep the price file format.
- Use the catalogue for the listed models' effort limits, including in `effort_for`. Keep the older
  `gpt-6-sol` entry at `max` for people who price it themselves. It is a different ID from
  `gpt-6.2-sol`.
- Keep the checked OpenRouter references for Opus, Haiku and Luna alongside their direct references.
  Each has its own price. OpenRouter prices for Astra, Sol and Terra are unchecked. Add those
  references only after checking the IDs and rates there.

A test walks every listed reference, direct and routed. It must find a bundled price, window,
display name and explicit effort row. Falling back to the ID or to `high` fails this test. Every
alias must round-trip to the intended provider and ID with no overrides.

#### Three OpenAI price rows

[OpenAI pricing][prices] and the linked model pages, checked 2026-12-19.
USD per million tokens. Put the sources and date on each new row.

| Model | Prompt | Input | Cached input | Output | 30m write | 12h write |
|---|---|---:|---:|---:|---:|---:|
| [GPT-6.3 Astra][astra] | Base | 8.00 | 0.40 | 40.00 | 10.00 | 20.00 |
| | Long | 16.00 | 0.80 | 60.00 | 20.00 | 40.00 |
| [GPT-6.2 Sol][sol] | Base | 2.00 | 0.10 | 10.00 | 2.50 | 5.00 |
| | Long | 4.00 | 0.20 | 15.00 | 5.00 | 10.00 |
| [GPT-6.1 Terra][terra] | Base | 1.00 | 0.05 | 5.00 | 1.25 | 2.50 |
| | Long | 2.00 | 0.10 | 7.50 | 2.50 | 5.00 |

Long applies to the whole request **above 272,000 prompt tokens**. Count uncached input, cache reads
and all writes. Exactly 272,000 still uses base rates (`Usage::prompt_tokens`,
`provider/pricing.rs`, `turn_cost`).

All three use the Responses API. Each has a 1,050,000-token context window and can return up to
128,000 tokens. Keep Fusor's default of 64,000 output tokens for the lead on a key. A plan request
leaves the output limit and caching to OpenAI (`agent/session.rs`, `provider/openai/request.rs`).

Astra and Sol take `low` through `max`. Sol rejects `none`. Terra takes `none` through `max`.
Fusor's lowest effort is `low`. It sends no `none` for any of these models.

### One picker

Use one set of rows, keys and checks in `fusor-tui`, with a caller before chat and another in chat.
Replace the first-run pair question, setup's pair selection, the Luna-alone question and the three
planned screens Select fusion, Select lead and Select sidekick. Keep the earlier questions about
trust and access.

Launch supplies the prices, the selected way to pay, usable providers and the result of checking the
plan. Setup must get that same result before offering plan choices. Opening the picker, moving the
cursor and drawing a row make no requests.

Show every current model. Dim unavailable rows, with the reason beside the price and the remedy
below the scale. If the plan omits a model, keep its name visible but disable plan access to it. For
a model with several routes, prefer the one in use, then the recommended route, then direct access,
then OpenRouter. Only preselect a usable route. Label an indirect route `via OpenRouter`. Show the
exact destination and payer before confirmation.

### Defaults

Start a new chat with the choices in force under [Fusor's settings][settings]. Use a trusted
repository's models without asking. If a shared model lacks a price or access, name it and
explain why. Use the person's own choice for that role and name its file. Keep the other roles.
A flag or a personal choice that cannot run still needs a deliberate replacement. Leave that
role unmarked and block confirmation until the person chooses.

Offer the picker before the first prompt when the lead or sidekick is unset, after access is
known. Keep the role already chosen and suggest only the missing one. A model flag skips this
offer. Setup edits personal defaults. On first use, show any suggestions from Claude Code and
their sources before saving. Once mapped, model and effort come from Fusor's own settings.

With nothing saved or named, these are the proposed marks. They assume delegation is available and
both models pass the access checks.

| Access | Lead | Sidekick | Who pays |
|---|---|---|---|
| Anthropic and OpenAI keys | Opus 5.5 | GPT-6 Luna | Their respective keys |
| Anthropic key only | Opus 5.5 | Haiku 5.5 | Anthropic key |
| OpenAI key only | GPT-6.3 Astra | GPT-6.1 Terra | OpenAI key |
| ChatGPT plan only | GPT-6.3 Astra | GPT-6.1 Terra | Plan for both |
| Plan and Anthropic key | Opus 5.5 | GPT-6 Luna | Anthropic key and plan respectively |
| OpenRouter key only | Opus 5.5 | GPT-6 Luna | OpenRouter key for both |

Keep the three existing pairings in their current order when several apply. In particular, an
OpenRouter key still comes before the Anthropic-only fallback. A plan and a direct OpenAI key
together use the access selected for OpenAI (`code/access.rs`). Never fill a gap in a plan with that
key.

- For OpenAI alone, try Astra then Sol for lead, Terra then Luna for sidekick, independently. Use
  the first available of each. A missing sidekick gives `None`.
- With Anthropic and a working plan missing Luna, propose Opus with Terra if listed, else Opus
  alone. Explain the missing Luna and require an answer. Never silently move sidekick spend onto
  Anthropic.
- If the only usable models are sidekick-tier, keep the solo way in on the same screen. Show
  `Solo lead · GPT-6 Luna` above the columns for a Luna-only plan, with `None` marked. Use Terra
  first if available. This is the same exception as typing a lead outside its column.
- A failed plan check is different from a short list. Show the failure, enable no plan row and never
  infer coverage. With no usable model, offer the access step again or quit. Remove the preliminary
  Luna check from `code/launch_plan.rs` so a list with Astra but no Luna can reach the picker.

Require an answer before using a suggested pair. Esc, a plan error or a launch without a terminal
never accepts a suggestion. An OpenAI lead named on its own with only OpenAI access still runs
solo in chat if the person has chosen no sidekick. Keep working unattended defaults. Where `-p`
previously stopped for lack of a pair, require saved or explicit models, or a named lead with
`--no-delegate`.

### Effort

Show **low, medium, high** in place of `--level`. The scale sets the lead's effort and the sidekick
follows. Clamp the chosen value separately for each model. For instance, if you request `max` in
settings and the lead accepts only `high`, a sidekick that accepts `max` still gets it. Show both
effective values if they differ, and `off` for a model that takes no reasoning field.

Today the OpenAI builder clamps, including on a plan. Anthropic passes effort through. OpenRouter
passes it through for Claude and uses the OpenAI lookup for other upstreams
(`provider/{openai,anthropic,openrouter}/request.rs`). Use one calculation for the display, log and
request. Keep the existing fallback for IDs outside the catalogue.

**An untouched scale keeps today's behaviour.** Resolve `--level` and `profile.level` in
[settings order][order], with `standard` as the default. These are the shipped efforts in
`crates/fusor-supervisor/profiles/`, before an override.

| Level | Scale opens at | Lead | Sidekick |
|---|---|---|---|
| `standard` | medium | medium | medium |
| `max` | high | high | high, except xhigh for Opus with Luna directly or through OpenRouter |

A profile also sets delegation limits and routing. Moving to high never raises a budget, changes
routing or gives a task more attempts. A model change looks up the new pair's effort defaults at the
launch level. Use `generic` for a pair without a profile. Keep the launch limits and routing.

**A deliberate choice overrides the profile.** All three Fusor files can set `pairEffort` for
both roles or `effortLevel` for the lead alone. Walk [settings order][order] for each role.
Within one file try `pairEffort` first. Use the level's effort where no request applies.
`--effort` still sets only the lead. A choice on the scale applies to both roles for this run
where policy or a command-line choice leaves them free. Show any fixed value and its source.
Report the file behind a folder's effort and level at launch. Reapply the requested effort
after model changes and undo, clamping it again for each model.

Open on the resolved lead effort, including overrides. Only flags and settings reach `xhigh` or
`max`. With either in force, print the actual value beside the scale, for example
`Lead max · Sidekick medium`. Leave the three stops unmarked if the lead is above high. The first
arrow press there selects high. Opening the picker or saving just the models must never round a
value down or save `--effort` or `--level`.

If [effort by turn type][b2] arrives, an explicit effort still wins for every turn type. A
profile's review or takeover adjustment applies only to the lead and never moves the scale.

### Changing in chat

Show a role fixed by policy, a flag or `--settings` with its source. Leave it in place when
editing the other roles. A session choice takes precedence over the three saved files.

**Lead and effort take effect at the next request.** Finish a request already sent, including its
retries, on its original model and effort. Take the latest confirmed choice before building the next
request. An effort-only change must work even when the model stays the same. `agent/session.rs`
currently drops a switch to the model in use.

Today a change within one destination can happen between requests of one turn. Another destination
waits for the next turn. This design moves that change to the next request too, after confirmation.
Finish outstanding calls and pair each call with its result. Keep the destination-specific view in
`provider/view.rs`. Omit foreign reasoning and item IDs, keep call and result IDs matched and leave
the log intact. If a continuation cannot be sent safely, stop before sending it and say why. Verify
a change in the middle of a turn on each supported path.

**Sidekick changes take effect at the next attempt.** Keep the following parts of the
[step 3 plan][step3] for a change from one model to another.

| Part | What carries over |
|---|---|
| 3a and 3b | The named pairs and usage tally, the starting sidekick record after each delegating start or resume and the replay of each pair's usage |
| 3c | A replaceable sidekick in the supervisor. Take model, effort and cache choice together when marking an attempt live. Use the checked client for that model. Keep the destination guard and never replace a confirmed key with a launch client |
| 3d | Each task shows its own last model. Count affected tasks, log a switch before installing it and let the supervisor change effort alone without restarting anything |
| 3e | Restart eligible waits and pauses once, tell the lead and preserve the checkout, step spend and attempt allowance. Record all moves before waking any task |

Apply the shared effort rule above in place of 3d's profile-only choice. An attempt in progress
keeps its model and effort. A new attempt, including a retry after failed checks, takes the new
settings. A wait on a sidekick rate limit ends on a model change. For a recorded pause, a different
model can clear a rate limit or retirement. A spend, credit, sign-in or plan stop needs another
provider. Leave other pauses, lead decisions, review and takeovers alone. Keep the plan stop on the
old provider.

**None, lead works alone.** At launch, this starts a solo lead. In chat with a supervisor, stop
admitting new sidekick tasks. To avoid stranding a retry, allow this choice only once outstanding
tasks have finished or been cancelled. Keep the supervisor for the session so another choice can reopen
delegation. Tell the lead to do the work itself. Never widen write permissions. With no supervisor,
mark None and dim the other sidekick rows. Setup and first run can still save a pair for future
sessions when this folder cannot delegate. Say `The lead works alone here.` A forced solo run,
including `--no-delegate`, never saves None over a preference.

**One answer for a pair.** Keep the status and typed forms of 3f, 3g and 3i. Check all roles and
build all needed clients before asking. Recheck the choice at the answer. Apply the sidekick first.
A refusal changes nothing. If the switch was recorded but journalling a restart stops the
supervisor, report the change and stop there. Restart nothing. If the lead later fails its size
check or is undone, the sidekick stands. Report both outcomes and recalculate efforts for the actual
pair.

A lead choice replaces any queued lead choice. Explicitly picking the current lead cancels a
different pending one. Changing just the sidekick or effort leaves the queued lead alone. Show what
is in use and what is waiting in `/status`, including destinations still used by running tasks.

### Cache and compaction

- Changing effort alone leaves the history, session key, cache lifetime and recorded prefix alone.
  `provider/prefix.rs` records tools and system blocks. `Session::request` supplies effort
  separately. Providers may reuse less of the conversation. To check, compare cached reads with the
  previous prompt size on each provider and access path. The miss count in `code/stats.rs` only
  catches zero reads.
- Effort alone neither requests a summary nor changes its threshold. A summary already running keeps
  its effort and can still be used. New summaries take the new effort. The freshness check in
  `agent/session/compaction.rs` compares the destination generation, model, client, access and plan
  state. Effort is absent. Discard stale summaries on a model or payer change. Count the cost of
  even a discarded metered summary once. Keep background preparation off under a dollar cap.
- A lead change can require a full reread. Recompute the cache choice and `compact_at` from the new
  model. The threshold is 85% of the smaller of its window and any `autoCompactWindow`, rounded
  down. For each new GPT model that is 892,500 tokens without a lower cap. With automatic compaction
  off or the window unknown there is no automatic threshold (`agent/compact.rs`).
- At or above the target threshold, or the known window with automatic compaction off, offer only
  compact first or cancel. Summarise on the old lead and check again. Keep the old lead if the
  summary fails or the history still won't fit. Keep the trial and logged undo on first-request
  overflow or a refusal at a new destination that would leave the person stuck, including a plan
  stop (`agent/session.rs`). Sidekick attempts start fresh and have no automatic compaction.

### Critic

Add the column only with [B6][b6]. Until then there is no heading, space or key reserved for it.
Default to `None`. List every lead-tier model except the selected lead. Compare catalogue identities
across aliases and routes. If the lead is outside that tier, list all four. If a new lead would be
its own critic, clear the draft critic to None and say `Choose another critic or confirm None.` A
typed lead change needs the same confirmation. Refuse a launch naming the same lead and critic.
Wait for a pending lead change before using its chosen critic. Recheck the actual lead when the
change takes effect, fails or is undone. On a conflict leave the critic off and tell the person.

**This revises [decision 23][decisions].** Allow a critic at another provider. At launch, including
`-p`, resolve `critic.model` like the other roles. A trusted repository can choose it. Show the
source, destination and payer before use, without a question. `--critic-model` overrides a saved
choice. In chat, mark a change to a new destination `new` and ask before switching. Compare with
the current critic's destination, or the lead's if there is no critic. Name the upstream vendor,
payer and the data it will see.

Keep decisions 21, 22 and 24. Choosing a critic turns [B5][b5] off. Returning to None does not turn
B5 on. The permission reviewer is separate. At most one round per task across retries, takeover and
resume, zero on a skip. Send only the goal and redacted diff. The lead decides what to do with the
findings. Keep B6's separate cost row, refusal and skip rules. Changing critics never gives a task a
second round.

### Money and safety

1. Honour a trusted repository's lead, sidekick, critic, effort and level in
   [settings order][order]. A different provider, upstream vendor or higher price is a valid
   choice. Name the file behind each role at launch and use a working choice without asking,
   including in `-p`. The person keeps control of provider endpoints, accounts and the budget cap.
2. Every role needs a supported provider, a price and usable access. A plan also needs that exact ID
   on its live list (`code/access.rs`, `check_role`). Enforce this below the screen for typed names,
   flags, saved choices, resumed work and restarts. Never run an unpriced model, even on a plan.
   This replaces the earlier proposal to allow one.
3. Price each metered request on its own model, including failed attempts with usage. Count output
   once, including thinking. Use the same amounts for the task and session meters, `/cost`, `/stats`
   and `fusor stats`. A change resets no spending. Check the remaining budget before each attempt.
   Report plan usage separately. Dollar limits exclude plan turns (`agent/session.rs`,
   `agent/meter.rs`, `code/stats.rs`). Every listed model needs a working cost display and a
   compaction threshold when it leads with automatic compaction on.
4. Keep the selected pair's blended list rate and sidekick token share on the detail line and in
   `/status`. Read the session tally, including plan tokens at list rates for this comparison alone.
   Show `no usage yet` without tokens and `rate unknown` for missing historical prices. The effort
   scale is the only bar.

### Streams

Later, choose how many streams work at once on independent parts of a job. Each has a lead, sidekick
and critic. This needs [two sidekicks at once (B1)][b1], an isolated worktree per stream, one merge
at a time and a way to divide one budget among streams. There is no design yet.

## What the person sees

**80 columns.** First run with only an OpenAI key.

```text
Choose models · List rates in USD per million tokens, input/output
Enter saves to ~/.fusor/settings.json and uses these choices.

Lead                                      Sidekick
   Fable 5.2      $8/$40       no key        Sonnet 5.5     $2/$10       no key
❯✓ GPT-6.3 Astra  $8/$40                   ✓ GPT-6.1 Terra  $1/$5
   Opus 5.5       $4/$20       no key        Haiku 5.5      $0.10/$0.50  no key
   GPT-6.2 Sol    $2/$10                     GPT-6 Luna     $0.10/$0.50
                                             None, lead works alone

Effort     low ───── [medium] ───── high
Lead and sidekick · OpenAI API key · openai:gpt-6.3-astra

↑↓ move · ←→ column · Tab next · Space pick · Enter save · s this run · Esc quit
```

**120 columns.** In chat after B6. Opus and Haiku run on an Anthropic key. The person has marked
Astra as critic. No code has gone to OpenAI yet.

```text
Choose models · List rates in USD per million tokens, input/output
Enter saves your defaults. Press s for this session only.

Lead                                     Sidekick                                 Critic
   Fable 5.2      $8/$40                    Sonnet 5.5     $2/$10                    Fable 5.2      $8/$40
   GPT-6.3 Astra  $8/$40                    GPT-6.1 Terra  $1/$5                  ❯✓ GPT-6.3 Astra  $8/$40       new
 ✓ Opus 5.5       $4/$20                  ✓ Haiku 5.5      $0.10/$0.50               GPT-6.2 Sol    $2/$10       new
   GPT-6.2 Sol    $2/$10                    GPT-6 Luna     $0.10/$0.50               None
                                            None, lead works alone

Effort     low ───── [medium] ───── high
Critic · openai:gpt-6.3-astra · OpenAI API key · new destination · turns off the automatic result check
Opus 5.5 ✦ Haiku 5.5 · Anthropic API key · no usage yet
↑↓ move · ←→ column · Tab next · Shift+Tab back · Space select · Enter save · s this session · Esc cancel
```

`❯` is the cursor. `✓` marks the draft in each column. Open on the marked lead, or the first
usable choice when it has no row. Remember the cursor in each column. If the only choice is a
solo lead outside its column, start on None. Brackets mark the effort. Show `❯` beside
Effort when it has focus. Use the same marks without colour. Show `plan` only beside an available
plan rate. The detail line names the focused ID, destination and payer, or the reason and remedy.
For a different route, put its name beside the model, wrapping if needed.

| Dim mark | Detail when the cursor visits |
|---|---|
| `no key` | `No Anthropic key. Add one with fusor setup.` |
| `absent` | `Astra is not on your plan. With an OpenAI key, start with --openai-auth api-key.` |
| `unknown` | `Could not check your plan's models. Try again later.` |
| `limit` | `Plan allowance used up. Wait for a reset or choose another provider.` |
| `no price` | `No price. Add a row to ~/.fusor/prices.json before use.` |
| `solo` | `This chat has no sidekick. Choose one when starting a new chat with delegation.` |
| `busy` | `Finish or cancel outstanding tasks before choosing None.` |

Stack the columns in order below 80 columns for two or 120 for three. Keep the scale below them.
Wrap prices and explanations before cutting a name. Show the full focused name in the detail. On
short screens remove blank lines, then scroll the lists with the cursor. Keep the scale, detail and
applicable keys visible. Resize keeps the draft and focus. If even these cannot fit, show
`Make the window larger to choose models.` and accept only cancel. A warning must show every changed
payer and destination before it can take an answer.

### Keys

| Key | Effect |
|---|---|
| Up, Down | Move within the column, including dim rows. Stop at the ends. On the scale, Up returns to the last column visited and Down stays put |
| Left, Right | Move between columns, including when stacked. On the scale move one stop, stopping at low or high |
| Tab, Shift+Tab | Cycle through Lead, Sidekick, Critic when present, and Effort, forwards or backwards |
| Space | Mark the focused model or None. On the scale explicitly choose the marked stop. With none marked use an arrow first |
| `r` | Where there are multiple routes, preview the next one and its rates. Space selects it |
| Enter | Confirm the marked choices together, after any warning. Save and use them. In setup, save only |
| `s`, `S` | Apply for this session only. Absent in setup |
| Esc | Discard the draft. In a warning return to the draft. From a typed warning keep the current choices |
| Ctrl+C | Keep the usual interrupt. Never confirm or save |

No digit jumps or filter. Moving through a list selects nothing. On a dim row Space, Enter and `s`
do nothing. Hide those hints. Other keys never reach chat input. An approval takes priority and
returns to the same draft. On the scale the arrow hint reads `←→ effort`. Show `r route` when
there is a choice. Previewing a route leaves the mark on the original route until Space.

In setup the footer ends `Enter save · Esc cancel`. On first run, Esc keeps an already runnable
launch and says `No default saved.` Use `Esc quit` when a choice is required. The chat footer says
`Esc cancel`. When opened from a plan stop to change sidekicks, focus only that column. Enter reads
`Enter use this session`, never saves and Esc returns to the stop.

### Before code moves

These questions cover changes made in chat. Keep the lead warning (`tui/commands.rs`,
`tui/models.rs`). Ask after an answer at 20,000 history tokens or more, and always for a new
destination or payer, even before the first request. A destination is a provider and, for
OpenRouter, its upstream vendor (`provider/destination.rs`).
Compare each role separately. A sidekick change also asks with tasks in progress, waiting or paused.
Say what leaves and which tasks restart, for example `New task briefs and files go to Anthropic
using your API key. One task finishes on GPT-6 Luna. One waiting task restarts on Haiku 5.5.`

```text
Change the lead to GPT-6.3 Astra?
Its first request may reread the whole conversation.
  History    100,000 tokens at $10.00 per million (30m cache write)
  Estimate   about $1.00 at this size
  When       at the next request
  Sent to    OpenAI, including the code in this conversation
  Paid by    OpenAI API key
  Kept       for this session only
Enter change · c compact first, then change · Esc keep Opus 5.5
```

This example uses the base write rate. Keep the warning's allowance for growth near a long-prompt
boundary. Show `covered by your plan` in place of a dollar estimate for plan access. Offer `c` only
for a lead change. For `too large` remove Enter. Wait for a second without a key after drawing a
question. Esc declines even in a window too small to confirm.

For the critic above ask
`Send the goal and redacted diff to GPT-6.3 Astra at OpenAI using your API key?` Include it in a
combined warning when several roles change. A change from plan to key keeps the separate
`Use metered API key? [y] then Enter [n]o` question (`tui/plan_prompt.rs`). Press `y`, pause, then
Enter. `n` or Esc declines. This changes direct OpenAI access for the rest of this session only. A
model pick cannot answer that question.

## Settings, flags and commands

Use [one order][order] for every role and effort. The three files below are
`.fusor/settings.local.json`, `.fusor/settings.json` and `~/.fusor/settings.json`.

| Setting, flag or command | Meaning |
|---|---|
| `lead.model`, `--model ID`, `/model ID` | Choose the lead in any of the three files, at launch or in chat |
| `sidekick.model`, `--sidekick-model ID`, `/model sidekick ID` | Choose the sidekick independently in the same places |
| `sidekick.model` set to `"none"`, `--no-delegate` | Save solo explicitly, or force it for one launch. A missing setting still invites a default |
| `--openai-auth chatgpt`, `--openai-auth api-key` | Choose access ahead of personal `providers.openai.auth` (`chatgpt` or `apiKey`). Saving models leaves access alone |
| `profile.level`, `--level standard`, `--level max` | Set the level, including its limits, in any of the three files or at launch |
| `effortLevel`, `--effort VALUE` | Lead override in any of the three files or at launch. Both accept low, medium, high, xhigh and max |
| `pairEffort` | Shared request saved by the scale. All three files accept all five values |
| `/effort`, `/effort low`, `/effort medium`, `/effort high` | Open on the scale or set both for this session. Other values give `Choose low, medium or high. For xhigh or max use --effort or settings.` |
| `/model`, `/model sidekick` | Open on Lead or Sidekick |
| `/model astra+terra`, `/model sol+luna` | Choose a named pair. Keep the other [pair names][pairs]. Try a known pair first, then a whole priced ID, then two names joined by `+` |
| `/model save` | Save the models and explicit shared effort now in use. Offer “Save for me” and “Save for this repository” in a trusted repository. Never save a pending change |
| `critic.model`, `--critic-model ID` | With B6, choose a critic in any of the three files or at launch, including in `-p`. Use `none` to turn it off |

Typed changes last for this run. Enter and “Save for me” write `~/.fusor/settings.json`.
[Save for this repository][save] writes `.fusor/settings.json` and adds
`.fusor/settings.local.json` to `.gitignore`.
Show the destination and values first. Merge full `provider:model` references and an explicitly
chosen scale value. Keep inherited repository choices out of personal defaults unless the
person chooses to save them.

Distinguish setting `"none"` from leaving a role untouched. Keep other keys and file permissions.
Write after confirmation, never on a refused choice. If saving fails, say
`Could not save defaults. Using these choices for this session only.` Setup reports a failed save.
If a later trial undoes the lead, say which default is still saved.

## Log and resume

- Write `model_switch` for each model change when it takes effect, with the role, old and new full
  references, profile and confirmation. Record an undo the same way. Keep 3b's starting sidekick record with no
  `from` immediately after each delegating start or resume. `-p --output-format stream-json`
  includes that line. Record a deliberate None at solo start, resume or a live change with a
  separate `role_disabled` event. Distinguish a temporary inability to delegate from a person's
  choice. Keep the previous choice for the next resume that can delegate.
- Log an effort-only change as `effort_changed` before the next affected request or attempt starts.
  On a combined change, record effort with the model change before waking any task. Record the
  requested value, old and new effective efforts by role and the model references. If recording
  fails, send nothing at the new effort. Say
  `Effort high from the next lead request and the next sidekick attempt.`
- `ModelTurn.request.effort` currently holds what Fusor asked for before provider clamping. Keep
  that value and record the effective value too, including for summaries. Never infer either from
  the last reply to arrive. A background reply can arrive late. Use optional fields for old logs and
  version new record kinds so older readers stop safely.
- For `--continue`, `--resume` and `/resume`, take the last effective lead and sidekick, including
  an undo or None, as the session's choices in [settings order][order]. At launch and when
  resuming in chat, compare the proposed lead's destination with the last lead's. A change of
  destination goes through `/model` with its warning. For old logs without a sidekick record,
  resolve that role at launch and say so.
  Check access and prices before restarting tasks. Ask about a lost choice, or stop unattended.
- Resolve effort afresh from flags, settings and the level. An unsaved `/effort` ends with the run.
  The log explains past requests. It grants no consent, restores no temporary payer change and never
  authorises another critic round.

## Build order and tests

| Part | Change | Tests |
|---|---|---|
| 1 | **Add the three models and tiers.** Supply the catalogue, prices, names, aliases and effort rows to the current picker. Leave defaults alone. | Walk every row. Start Astra by flag and select it by list and ID. Check the new rates at 272,000 and 272,001 tokens, both cache lifetimes and all five efforts. Check budgets, cost display and compaction for every listed model. Keep old Sol distinct and existing request bodies unchanged. |
| 2 | Read role models and effort from a repository's Fusor settings. | In chat and `-p`, use both folder files, aliases and full IDs. Let Astra lead over a personal Opus. Check the source for each role, effort and level, flag overrides, no trust, fallback on missing access or price and refusal of a payer or endpoint. |
| 3 | Resolve the suggested choices, including incomplete plan lists. | All six access rows, overlapping keys, a missing Luna, only Luna, empty and failed lists, one saved role and a lost key. No switch to a paying key and no changed unattended default. |
| 4 | Save solo and shared effort. | Round-trip None, omitted roles and both overrides. Keep other settings. A failed write leaves the old file intact. Test both levels on all profiles. |
| 5a | Keep 3a's pair names and usage tally. | Resolve each name. Count reported tokens once, including a plan and key on one model, late summaries and failed attempts. |
| 5b | Add 3b's starting record and replay. | Compare live and replayed usage. Check the extra line in `stream-json` and no change to totals. |
| 6 | Make the sidekick replaceable as in 3c. | Hold a request during a switch. The attempt finishes on the old client. A retry takes the new one. Refuse an unconfirmed destination. |
| 7 | Add 3d's task rows, records and effort changes. | Check the model and effort at the moment an attempt starts, refusal on a failed log write and unchanged task limits. |
| 8a | Add 3e's restart transition. | Check the two allowed moves, unchanged attempt count and refusal from other states. |
| 8b | Wake waiting tasks and restart eligible pauses. | Race a switch with a reset. Restart once, preserve spend, leave other pauses alone and wake nothing on journal failure. |
| 9 | Apply lead changes at the next request across destinations. | Switch between rounds, filter reasoning, match calls and replies, test refusal, compact first, overflow undo and a second choice during compaction. |
| 10 | Apply shared effort and add `/effort high` and its two other values. | Change effort during a request and a summary. Check independent clamps, stable prefix and threshold, no extra summary, correct log order and unchanged active attempts. Reject `/effort max`. |
| 11a | Show status and accept a typed sidekick change. | Check the warning, running task destinations, None with pending work and no supervisor. |
| 11b | Accept a typed pair with one warning. | Check one answer, changed payer, changed upstream, repeated Enter, too little room, pending changes and partial failure. |
| 12 | Draw and operate the shared picker. | Check the two-column drawing, stacked lists, scrolling, resizing, dim rows, key hints, routes, focus and cancellation without colour. |
| 13a | Use the picker on first run. | Select Astra with a key and with a plan. Test save, skip, quit, no terminal and saving a pair outside a repository. |
| 13b | Use it in setup. | Check the list before offering a plan row. Keep a usable saved choice. Fail clearly on a write error. |
| 14a | Open it from chat. | Exercise `/model`, `/effort`, approvals, session only, both save destinations and the plan stop in a terminal. Check typed choices outside each tier and that a forced solo run preserves settings. |
| 14b | Restore the last pair. | Resume old and new logs after a switch, undo, explicit None, unsaved effort and lost access. |
| 15 | With B6, add Critic. | Check the three-column drawing. Exclude the lead by every route. Use a repository critic without asking in chat and `-p`. Override it locally and by flag. Decline a switch in chat and change the lead. Check B5 is off, only the goal and redacted diff leave and no round repeats on resume. |

## Open decisions for the owner

1. **Which OpenAI pair to recommend first?** Use Astra and Terra when both are available. Show both
   rates and require an answer. Sol and Luna remain one choice away in each column.
2. **Should saving effort give an old lead setting a new meaning?** Use a separate `pairEffort`.
   Existing scripts keep their lead-only override and people can still set the profile's limits
   separately.
3. **Should a temporary effort survive resume?** Resolve it afresh, as today. Enter saves a
   preference, while `s` and a typed change leave the next launch alone.
4. **Should the picker save a critic with the pair?** Save an explicit critic or None to the
   chosen file. Keep the critic off by default. Scripts use the same settings as chat.

[settings]: 2026-12-19-settings.md
[order]: 2026-12-19-settings.md#precedence
[save]: 2026-12-19-settings.md#fusor-init-and-model-save
[prices]: https://developers.openai.com/api/docs/pricing
[astra]: https://developers.openai.com/api/docs/models/gpt-6.3-astra
[sol]: https://developers.openai.com/api/docs/models/gpt-6.2-sol
[terra]: https://developers.openai.com/api/docs/models/gpt-6.1-terra
[pairs]: 2026-12-15-live-model-pairing.md#2-fusions
[step3]: ../plans/2026-12-17-fusion-picker-step-3.md
[g3]: 2026-12-17-delegation-next.md#g3-sidekick-tier-and-per-tier-instructions
[b1]: 2026-12-17-delegation-next.md#b1-two-sidekicks-at-once
[b2]: 2026-12-17-delegation-next.md#b2-lead-effort-by-turn-type
[b5]: 2026-12-17-delegation-next.md#b5-a-small-check-before-the-lead-reads-a-result
[b6]: 2026-12-17-delegation-next.md#b6-a-critic-for-finished-work
[decisions]: 2026-12-17-delegation-next.md#proposals-for-the-owner
