# Fusions, build step 1c: Select lead and the warning

**Spec:** `docs/specs/2026-12-15-live-model-pairing.md`, "Build order", step 1. Read sections 1, 3 and 5 before building. Steps 1a and 1b are merged; their plan is `docs/plans/2026-12-15-fusion-picker-step-1.md`.

**Base commit:** `fc43f71` on `main`. Every file and line reference below was checked against that commit.

**What 1c is.** The rest of the spec's step 1: the picker's Select lead screen and the warning, inside the lead's own provider, with the names table, friendly names on the status line, the live area taking and giving back rows, and the cost estimate. Of the spec's 28 step 1 tests, 1a delivered seven and 1b none. The other 21 are here.

**1c is split in five parts.** An honest count is about 3,250 changed lines, tests included. That is far over one pull request. Each part below is one pull request. Each builds and passes alone, on the merge commit of the part before it. Each has its own file list, tasks, tests, commands and reviewer list.

| Part | What | Code | Tests | Total |
| --- | --- | --- | --- | --- |
| 1c-1 | The names table; friendly names on the status line | about 90 | about 160 | about 250 |
| 1c-2 | The live area's rows; an empty picker; who owns the keys | about 230 | about 420 | about 650 |
| 1c-3 | Select lead: the list, marks, numbers, moving, folding, choosing, the short form | about 430 | about 520 | about 950 |
| 1c-4 | The filter and the narrow forms | about 220 | about 330 | about 550 |
| 1c-5 | The warning, the estimate, too large, compact first | about 330 | about 520 | about 850 |

These figures already hold the 40 per cent that 1a and 1b ran over their first counts.

**Between the parts.** After 1c-2, `/model` with no name opens a picker with no list. After 1c-3 a choice in the picker is applied with no warning, as `/model NAME` is today. Do not cut a release between 1c-2 and 1c-5.

**The rule 1b set, which every part keeps.** The chat keeps no copy of the session's switch state. The model on screen comes from the session's events, in order (`App::show_model`, `app.rs:586`). A waiting change is read from the session's handle at each use (`Controls::waiting`, `commands.rs:48`). The picker and the warning follow it: they hold where the cursor is and what was typed, and nothing about the session. The mark for the model in use, the mark for a waiting change, the `too large` tag, the size and the estimate are all worked out again at each draw and each key.

## Spec corrections needed

1. **The warning's first line overstates.** The spec's mock says the new model "has nothing cached here: its first request re-reads everything". 1b changed the chat's note to "may have nothing cached here, so its first request may re-read" (`commands.rs:225`), because a change back within the old cache's lifetime may still hit it (spec section 3, "The cache and effort"). This plan uses "may" in the warning too. The line is `NAME may have no cache here: its first request may re-read everything.`
2. **`c` cannot be built on 1a's request as it is.** 1a's `compact_first` compacts only when the history is at or over the limit (`session.rs:848`). The warning's `c compact first, then change` must also compact a history that fits. 1c-5 adds one field to `SwitchRequest` and one condition to the session.
3. **A rejected summary with no limit would be silent.** With that new field a summary can run when there is no limit. Today the drop is reported only when there is a limit (`session.rs:873` to `875`). 1c-5 reports it in both cases.
4. **The spec's skip rule and its too-large rule disagree under 20,000 tokens.** Section 1 says Enter on a `too large` entry opens the warning. Section 5 says no confirmation under 20,000 tokens. This plan follows section 5 (decision D12): 1b already compacts first without asking, and its tests hold.
5. **The picker has no way to show a waiting change.** The spec gives `✓` for the model in use and nothing for a change that waits for the next request. This plan adds the mark `→` (decision D7).
6. **Two test names in the spec's step 1 list name things step 1 does not have** (carried from the 1a plan, correction 7). `the_warning_fits_10_rows_and_80_columns` covers "the fusion form too"; fusions arrive in step 3, so 1c-5 tests the lead's form only. `an_entry_that_cannot_be_chosen_drops_the_enter_and_s_hints` and `typing_s_or_a_digit_in_the_filter_chooses_nothing` name `s`; until step 4 `s` is not offered, so the tests assert that `s` is never in the footer and does nothing.
7. **Step 1's file list is short again.** 1c also needs `crates/fusor-tui/src/banner.rs` (two items made visible inside the crate), `crates/fusor-agent/tests/compact.rs`, `crates/fusor-agent/src/live.rs` (a doc comment), `crates/fusor-tui/tests/terminal.rs`, a new `crates/fusor-tui/src/models/tests.rs`, and `CHANGELOG.md`.
8. **"Text in the input is kept" has nothing to keep at the opening.** The picker opens when `/model` is sent, and sending empties the input (`History::push`, `editor.rs:293`). What 1c guarantees is the other half: nothing typed while the picker or the warning is open reaches the input.
9. **The spec's "destination" is not used yet.** By the 1a plan's correction 2, a change of OpenRouter upstream keeps working as today. So the picker lists the lead's provider, not the lead's destination (decision D2).

## What is there today

- **The command.** `/model` with no name writes a note with the model in use and any waiting change (`commands.rs:179` to `189`). `/model NAME` parses the name, refuses another provider (`commands.rs:198` to `205`), sends a `SwitchRequest` with `compact_first: true` and the launch profile (`commands.rs:207` to `219`), and writes one of three notes (`commands.rs:223` to `233`).
- **The session's handle.** `ModelSwitch` (`session.rs:399`) gives `request` (417), `cancel` (432), `waiting` (437), `size` (407) and `prices` (444). `size` is the history in prompt tokens, as the session last published it (`session.rs:762` to `780`). `SwitchRequest` (`session.rs:347` to `374`) carries `estimate_usd` and `confirmed`; nothing sets them yet.
- **The status line.** `Status::facts` (`status.rs:43`) shows `Status.model`, the bare model id, and `MODEL (NEXT next request)` when a change waits. `App::status_parts` (`app.rs:883` to `888`) passes the waiting model's id.
- **Keys.** `App::on_key` (`app.rs:176` to `289`) checks in this order: Ctrl+C after Park (187); the quit dialog, when no approval prompt is up (192); Ctrl+C while the lead works, which interrupts (196); the approval prompt's pause for a person who is typing, during which letters go to the draft (200 to 210); the approval prompt (211); the file popup (216); a held landing (223); then the editor's own keys, where Esc interrupts a working lead (271). `on_paste` is at `app.rs:567`.
- **Drawing.** `render` (`render.rs:124` to `353`) draws the whole live area. With an approval prompt it draws the task panel at the top and the prompt under it (`render.rs:198` to `218`), and returns. A prompt too tall is written above the area once (`lib.rs:863` to `870`, `App::announce_prompt` at `app.rs:432`) and drawn in a short form (`render.rs:475` to `488`). `wrap` (`render.rs:648`) and `draw_lines` (`render.rs:631`) are the helpers to reuse.
- **The live area's height.** `live_height` (`lib.rs:460`) is 10 rows (`LIVE_HEIGHT`, `render.rs:19`), plus 6 where the session delegates (`panel::MAX_ROWS`, `panel.rs:23`), plus one when the terminal is exactly one row taller. `Chat::start` makes the area at that height (`lib.rs:700` to `714`). `Chat::draw_inner` re-creates it only when a resize changes that height (`lib.rs:842` to `859`): it puts the cursor on the area's top row and calls `inline_terminal` (`lib.rs:468`) on a clone of the backend. The session's end clears the area from its top row (`lib.rs:1122` to `1125`).
- **The terminal library's inline area** (`Terminal::with_options` with `Viewport::Inline(height)`). It starts the area at the cursor's row. It appends `height - 1` lines after the cursor, which scrolls the screen when the area would pass the bottom, and it moves the area's top row up by as many rows as scrolled. It caps the area's own height at the terminal's rows, but it appends lines for the height it was asked for. So a height over the terminal's rows scrolls extra blank rows into the scrollback. A new `Terminal` starts with empty buffers and writes only cells that differ from blank, so whatever is on the screen under a new area must be cleared first.
- **Colours.** `BLUE`, `AMBER` and `SPARK` (`banner.rs:58`, `59`, `63`) and `colour` (`banner.rs:84`) are private to `banner.rs`. `true_colour` (`banner.rs:29`) and `colour_enabled` (`banner.rs:23`) are read once into `App.true_colour` and `App.colour_enabled` (`app.rs:142`, `143`). The assistant's blue mark shows the pattern to follow (`render.rs:585` to `590`).
- **Prices.** `PriceTable.models` is keyed by `provider:model`; a bare key is an Anthropic model (`pricing.rs:7`, `lookup_ref` at `pricing.rs:436`). `ModelPrice` (`pricing.rs:72`) holds `base`, `long_prompt` (a threshold and its rates) and `context_window`. `Rates.cache_write` (`pricing.rs:43`) maps a cache tier to its rate. The tier a model resolves to is `fusor_provider::cache::family(provider, model).resolve(intent)` (`fusor-provider/src/cache.rs:25`, `fusor-protocol/src/cache.rs:84`), as `LeadConfig::cache_tier` does (`session.rs:89`).
- **Tests that draw.** The chat's tests run a real `Chat` on the library's `TestBackend` (`tests.rs:176`), type keys (`type_str`, `send`, `tests.rs:232` and `241`), and read rows: `rows(buffer)` (`tests.rs:217`), `committed()` (the scrollback and the rows above the area, `tests.rs:287`), `live_region()` (`tests.rs:295`). The drawing tests draw `render` into a `TestBackend` of a chosen height (`render.rs:681`). `env()` (`tests.rs:40`) makes a fake `.git` directory and starts no process.
- **The terminal rig** (`crates/fusor-tui/tests/terminal.rs`, behind the `test-rig` feature) starts the built program in a real terminal with `--no-delegate --model anthropic:claude-opus-5-5` (line 1553), the bundled price table and a scripted provider. It reads the screen (`screen`, 1613; `trimmed_screen`, 1617), the screen with its scrollback (`screen_with_history`, 1657) and every byte written (`rig.output`). Its home directory is made with a real `git init` (line 1496).

## Decisions the spec leaves open

- **D1. The names table is a constant in `crates/fusor-tui/src/models.rs`**, keyed by provider and model id. Reason: nine rows; no file to load and no failure to handle.
- **D2. The list is the lead's provider's models**: every names-table id at that provider, in the table's order, then every other priced id at that provider, sorted by id. Reason: it is the set `/model NAME` accepts today. A names-table id with no price row is listed with `no price`, which gives that path a real source before fusions arrive.
- **D3. The descriptions are the spec's mock's.** Reason: the spec calls them examples and gives no others.
- **D4. Notes in the chat keep the full `provider:model` reference.** Only the status line, the picker and the warning use friendly names. Reason: the notes match `/status` and the log, and no note test changes.
- **D5. The cursor starts on the model in use.** Up and Down stop at the ends. Left on a model row folds its provider and moves the cursor to the provider's row; Right on a model row does nothing.
- **D6. The hint on a provider row is `enter fold` when it is open and `enter open` when it is folded.** Reason: the hint says what the key does.
- **D7. A waiting change is marked `→` after its name**, and its detail line ends ` · waits for the next request`. Reason: correction 5.
- **D8. Wording until step 4.** Subtitle: `Enter uses your pick for this session only.`; under 80 columns `enter: this session`. Hint: `enter use this session`. `Kept` row: `for this session only`. `s` and `S` do nothing. Esc closes the picker, and its hint is `esc close`, because there is no Select fusion to go back to.
- **D9. Ctrl+C under an open picker or warning.** While the lead works it interrupts the lead and the picker stays. While the lead is idle it closes the picker or warning and changes nothing else: it does not clear the input and does not arm the quit. Reason: nothing the person cannot see is changed.
- **D10. An approval prompt's typing pause, with the picker open, drops the keys.** They reach neither the draft, the picker nor the prompt, and the pause starts again. Reason: a picker key must not land in a hidden draft.
- **D11. The area's height is chosen once, when the picker or warning opens.** It is the picker's height with every provider open and no filter, at least 10 rows. A warning over the picker is drawn in the picker's rows. A warning from a typed form uses 10 rows, which is the usual height, so it re-creates nothing. Reason: folding or filtering must not move the area.
- **D12. The warning is skipped under 20,000 tokens or before the first answered request, too large or not.** A skipped change is sent as 1b sends it, with `compact_first: true`. "Before the first answered request" is `app.status.context.is_none()` (`app.rs:628`, `lib.rs:626`). The skip rule does not look at the destination; step 2 adds that with its own test.
- **D13. Enter on the warning sends `compact_first: true`**, as the typed form does. Reason (1b's D15): if the history grows over the limit before the change takes effect, compacting is better than a dropped change. `c` also sets the new field `compact_always`.
- **D14. `estimate_usd` records what the person saw.** It is the shown figure for Enter and for `c`, and absent in the too-large form and when the cost is unknown. `confirmed` is true only when a warning was answered.
- **D15. The 10-row floor is checked against the terminal's rows, which the chat tells the app.** Reason: the command runs inside the app, which has no terminal; a check at the next draw would let keys reach a picker that never shows.
- **D16. Heights are capped where the area is re-created, not at launch.** Reason: the launch path stays byte for byte as it is, and so does every existing resize test, because none resizes below the usual height.
- **D17. A paste under an open picker or warning is dropped**, except into an open filter line, which takes its printable characters.
- **D18. `no key` is not built.** Reason: in step 1 the only provider listed is the lead's, which has a key. Step 2 adds it.
- **D19. A filter folds nothing.** While a filter has text, every provider with a match shows open, and Left and Right do nothing. The folds return when the filter is cleared.
- **D20. The scrolling window keeps the cursor on its last row once the cursor passes it**, as the file list does (`render.rs:275`). Reason: no scroll position to store.

## The design the parts share

### The names table

In `crates/fusor-tui/src/models.rs`:

| Provider | Model id | Name | Description |
| --- | --- | --- | --- |
| Anthropic | `claude-fable-5-2` | Fable 5.2 | Most capable |
| Anthropic | `claude-fable-5-1` | Fable 5.1 | Earlier Fable |
| Anthropic | `claude-opus-5-5` | Opus 5.5 | For long coding work |
| Anthropic | `claude-sonnet-5-5` | Sonnet 5.5 | Routine work, lower price |
| Anthropic | `claude-haiku-5-5` | Haiku 5.5 | Fast and cheap |
| OpenAI | `gpt-6-luna` | GPT-6 Luna | Fast and affordable |
| OpenRouter | `anthropic/claude-opus-5.5` | Opus 5.5 | For long coding work |
| OpenRouter | `openai/gpt-6-luna` | GPT-6 Luna | Fast and affordable |
| OpenRouter | `anthropic/claude-haiku-5.5` | Haiku 5.5 | Fast and cheap |

These are the nine rows of the bundled price table (`crates/fusor-provider/prices.json`). `name(&ModelRef) -> String` gives the name, or the bare model id for a model outside the table. `provider_name(ProviderId) -> &'static str` gives `Anthropic`, `OpenAI`, `OpenRouter` or `Local`.

### State

`App` gains three fields:

- `picker: Option<models::Picker>`: the cursor (a provider, or a model by its reference, never an index), the set of folded providers, and the filter (its text, and whether its line is open).
- `warning: Option<models::Warning>`: the model asked for, whether it came from the picker, and whether it was already written above the area.
- `rows: u16`: the terminal's rows, `u16::MAX` until the chat sets it.

The warning is on top when both are set. `App::overlay_rows() -> Option<u16>` is `None` when neither is set; else the rows of decision D11.

### Who owns each key

`App::on_key` gains one branch, after the approval prompt's branch (`app.rs:211` to `214`) and before the file popup (`app.rs:216`). The order becomes:

| Order | Condition | Owner | With the picker or warning open |
| --- | --- | --- | --- |
| 1 | Ctrl+C after Park (`app.rs:187`) | the run's end | unchanged |
| 2 | the quit dialog is up, no approval prompt (`app.rs:192`) | the quit dialog | cannot happen: the dialog opens from the input, which the picker owns, and `/model` is refused while the session is quitting or ending |
| 3 | Ctrl+C while the lead works (`app.rs:196`) | interrupts the lead | unchanged; the picker stays (D9) |
| 4 | an approval prompt waits out a typing pause (`app.rs:200`) | the draft | the key is dropped and the pause starts again (D10) |
| 5 | an approval prompt is up (`app.rs:211`) | the prompt | unchanged; the picker is as it was after the answer |
| 6 | the picker or warning is open (new) | `models::on_key` | every other key, Esc, Enter, Tab, Shift+Tab, Ctrl+O and Ctrl+D included |
| 7 | everything after (`app.rs:216` on) | popup, landing, editor | not reached |

So Esc under an open picker never interrupts a working lead, and no typed character reaches the editor. Every key already counts as typing for the approval pause, because `last_key` is set at the top of `on_key` (`app.rs:181`).

Keys in the picker (a key not listed does nothing):

| Key | Does |
| --- | --- |
| Up, Down | move the cursor one row; stop at the ends |
| Left, Right | fold, open (D5) |
| Enter on a provider row | fold or open it |
| Enter on a model that can be chosen | chooses it |
| Enter on a `no price` row | nothing |
| `1` to `9` | move the cursor to the model with that number; choose nothing |
| `/` | open the filter line (1c-4) |
| Esc | clear a kept filter if there is one; else close the picker |
| Ctrl+C, lead idle | close the picker (D9) |

Keys in the open filter line (1c-4): every printable key, `s`, digits and `/` included, is filter text. Backspace removes one character. Up and Down move the cursor. Enter closes the line and keeps the filter. Esc clears the filter and closes the line.

Keys in the warning (1c-5): Enter changes; `c` or `C` compacts first, then changes; Esc keeps the model in use. In the too-large form Enter does nothing. Ctrl+C with the lead idle is Esc.

### The area's rows: the exact sequence

`Chat` gains `height: u16`, the height the area was last asked for. `Chat::start` sets it to the value it passes to `inline_terminal` (`lib.rs:701`) and calls `app.set_rows(size.height)`.

`Chat::wanted_height(rows)`:

- no picker and no warning: `live_height(rows, delegating)`, as today;
- else: `h = (overlay_rows + 6 if delegating).min(rows)`, plus one when `rows == h + 1` (the spare row).

`Chat::remake(height)`:

1. Read the area's top row: `self.term.get_frame().area().as_position()`.
2. Put the cursor there.
3. Clear from the cursor to the end of the screen: `backend_mut().clear_region(ClearType::AfterCursor)`.
4. `self.term = inline_terminal(self.term.backend().clone(), height.min(rows))`. The cap is here, before the area is made.
5. `self.height = height`.

`Chat::draw_inner` (`lib.rs:838`):

1. On a size change, as today: finish the banner, `autoresize`, set `last_size`, and schedule the replay. New: call `app.set_rows(size.height)`. The existing re-creation inside this branch (`lib.rs:846` to `853`) is removed; step 2 does it.
2. `let want = self.wanted_height(size.height); if want != self.height { self.remake(want)? }`.
3. The rest as today: announce a too-tall prompt, flush the finished rows, draw.

What follows from it:

- **Opening** sets `app.picker` in the key handler. The next draw sees a new wanted height and re-creates the area from its top row. If the taller area would pass the bottom, the library scrolls finished lines up by exactly the rows needed.
- **A resize while open** goes through step 1, then step 2 by the same rule. `App::set_rows` closes an open picker when the rows are under 10 and writes the note `The picker needs 10 rows; this terminal has N. Use /model NAME.` A warning from a typed form is not closed: it has no floor.
- **Closing** clears `app.picker` and `app.warning`. The next draw sees the usual height and re-creates the area from the same top row. The area was cleared first, so nothing of the picker is left on the screen, and the rows below the shorter area stay blank.
- **An approval prompt while open** changes nothing here: the area keeps its height.
- **The session ending while open:** `Chat::end_run` (`lib.rs:1009`) closes both.

With no picker, step 2 re-creates the area exactly when today's code does: `self.height` holds `live_height` of the old size. One thing differs from today: the height given to the library is capped at the rows. That shows only after a resize to fewer rows than the usual height, which no existing test does (D16).

### Drawing

`render` (`render.rs:124`) gains one branch, right after its size guard (`render.rs:126` to `128`): with no approval prompt and `app.overlay_rows()` set, it calls `models::render(app, frame)` and returns. With an approval prompt it goes on as today.

`models::render`:

- The picker or warning gets `min(its rows, area.height)` rows, and never under 10 while the area has 10. The task panel gets what is left above, cut to its own lines (`app.panel.lines`, `panel.rs:94`). The panel is drawn at the top and the picker directly under it, top-aligned.
- No chat row, no input frame and no status line is drawn.
- The terminal's cursor is shown only at the end of an open filter line.

Styles: the title is bold; the subtitle, descriptions and footer are dim; a row that cannot be chosen is dim as a whole; `❯` is the banner's blue (`banner::colour(banner::BLUE)` with `App.true_colour`, `Color::Blue` without, no colour when `App.colour_enabled` is false). `✓` and `→` are plain.

### The list's layout

Width `W` is the area's width, at most 96.

- **Provider row:** cursor mark or a space, a space, `▾` or `▸`, a space, the provider's name; a folded one adds ` (N models)`.
- **Model row:** cursor mark or a space, three spaces, `N. ` or three spaces after the ninth, the name column, the description, then the price right-aligned to `W`.
- **Name column:** the name, then ` ✓` for the model in use or ` →` for a waiting change, padded to the column's width. The width is the longest such text on the list plus two, at least 18 and at most 32. A longer text is cut with `…`.
- **Price:** `$8 in / $40 out` from the base rates. A whole number of dollars has no decimals; else two decimals; a rate with more is printed in full. `too large` follows the rates after two spaces. `no price` stands in their place.
- **Detail line:** for a model, `ID · WINDOW window · sent to WHERE`, with ` · waits for the next request` for a waiting change. `WINDOW` is thousands of tokens with separators, `1,000k`; `window unknown` without one. `WHERE` is `Anthropic, as the lead is now`; at OpenRouter it is `Anthropic through OpenRouter`, with `, as the lead is now` only when the vendor (the id's first part) is the lead's. For `no price`: `ID · no price · add it to ~/.fusor/prices.json`. For `too large`: `ID · too large · about SIZE tokens here, its limit is LIMIT · enter compacts first`. For a provider row: `Anthropic · 5 models`.
- **Footer:** `↑↓ move · ←→ fold · 1-9 jump · / filter · enter use this session · esc close`. On a `no price` row the enter hint is dropped. On a provider row it is `enter fold` or `enter open`. `/ filter` appears from 1c-4.
- **Too large** means `size >= limit`, where `size` is `ctl.switch.size()` and `limit` is `(ctl.compact_at)(&model)`, else the model's `context_window`; with neither, never. This is the session's own rule (`session.rs:840` to `848`).

The roomy screen, 100 columns by 30 rows, five priced Anthropic models, the lead on Opus 5.5, just opened:

```
Select lead
Enter uses your pick for this session only.

  ▾ Anthropic
    1. Fable 5.2         Most capable                                            $8 in / $40 out
    2. Fable 5.1         Earlier Fable                                          $10 in / $50 out
❯   3. Opus 5.5 ✓        For long coding work                                    $4 in / $20 out
    4. Sonnet 5.5        Routine work, lower price                               $2 in / $10 out
    5. Haiku 5.5         Fast and cheap                                     $0.10 in / $0.50 out

claude-opus-5-5 · 1,000k window · sent to Anthropic, as the lead is now

↑↓ move · ←→ fold · 1-9 jump · / filter · enter use this session · esc close
```

It is 13 rows. Every model row is 96 columns wide.

**Short of rows.** The picker has `R` rows. With every blank row it needs the list's rows plus 7. If `R` is less, all blank rows go at once: title, subtitle, list, detail, footer. If the list still does not fit in `R - 4` rows, it shows a window of `R - 4` rows that starts at `(cursor index + 1) - window`, or 0 (D20), and the title's right shows `FIRST-LAST of TOTAL`, dim, right-aligned to `W`.

**Narrow** (1c-4). The description column goes when any model row needs more than `W` with it: 7, the name column, the description, two spaces, the price. The price goes when any row needs more than `W` without the description. A reason stays. With the price gone, the detail line shows the price in place of the window. The detail line is cut with `…` at `W`. Under 80 columns the subtitle is `enter: this session`. A footer wider than `W` drops `1-9 jump`, then `/ filter`, then `←→ fold`.

The same list at 60 columns by 10 rows:

```
Select lead
enter: this session
  ▾ Anthropic
    1. Fable 5.2                             $8 in / $40 out
    2. Fable 5.1                            $10 in / $50 out
❯   3. Opus 5.5 ✓                            $4 in / $20 out
    4. Sonnet 5.5                            $2 in / $10 out
    5. Haiku 5.5                        $0.10 in / $0.50 out
claude-opus-5-5 · 1,000k window · sent to Anthropic, as the…
↑↓ move · ←→ fold · enter use this session · esc close
```

### The warning

Ten rows at 80 columns, for a change from Opus 5.5 to Sonnet 5.5 at 412,000 tokens, the long cache tier:

```
Change the lead to Sonnet 5.5?
Sonnet 5.5 may have no cache here: its first request may re-read everything.

  History    412,000 tokens at $4.00 per million (1h cache write)
  Estimate   about $1.65 for the first request, then cached reads as usual
  When       at the next request
  Sent to    Anthropic, as now
  Kept       for this session only

enter change · c compact first, then change · esc keep Opus 5.5
```

- **The label column** is two spaces and the label padded to 11.
- **The arithmetic.** `size` is `ctl.switch.size()`. The tier is `family(provider, model).resolve((ctl.cache_intent)(&model))`. The rates are the model's `long_prompt` rates when `size` is over its threshold, else `base`; the History row then ends `(TIER cache write, long prompt)`. The rate is `rates.cache_write.get(&tier)`. The estimate is `size × rate ÷ 1,000,000`. Do not use `turn_cost`: its private `write_rate` (`pricing.rs:47`) falls back to another rate and so can never report a missing one.
- **Formats.** Tokens have thousands separators. The rate has at least two decimals (`$4.00`, `$0.125`). The estimate is `status::usd` (`status.rs:84`): `$1.65`, or `<$0.01`.
- **A missing rate** (`a_missing_rate_shows_cost_unknown_and_no_number`). The History row is `  History    412,000 tokens` and the Estimate row is `  Estimate   cost unknown`. No `$` is on the screen. A loaded price table always has the rate (`pricing.rs:395` to `404`); only a table built by hand lacks one.
- **No price.** A model with no price row never reaches the warning: the picker does nothing on it, and a typed name gets today's notice `not switched: no price for model …` from `ModelSwitch::request`.
- **No key.** Not possible in step 1 (D18).
- **`Sent to`** is `Anthropic, as now`; for another upstream vendor at OpenRouter it is `OpenAI through OpenRouter as well`.
- **Too large.** The subtitle is `About SIZE tokens here; NAME takes LIMIT. Compact first.` The Estimate row is `  Estimate   not shown: the conversation is compacted first`. The answer row is `c compact first, then change · esc keep`.
- **Short of rows.** Each row is wrapped at the area's width (`wrap`, `render.rs:648`). When the rows do not fit with both blank rows, both go. When they still do not fit, the warning is written once in full above the area, as dim note rows (`Transcript::block` of `Row::note`, `transcript.rs:403` and `49`), and the area shows the title's first row, `  (shown in full above)` and the answer row.

How the answers map onto `SwitchRequest` (D13, D14):

| Answer | `compact_first` | `compact_always` | `estimate_usd` | `confirmed` |
| --- | --- | --- | --- | --- |
| skipped (D12) | true | false | absent | false |
| Enter | true | false | the shown figure, absent for `cost unknown` | true |
| `c` | true | true | the same | true |
| `c`, too large | true | false | absent | true |
| Esc | no request | | | |

Every request also carries the cache intent, the threshold and the launch profile, as today (`commands.rs:207` to `215`). After Enter the note is today's (`commands.rs:224` to `227`). After `c` it is `model: REF from the next request, after the conversation is compacted on CURRENT.` After either, the warning and the picker close. Esc on a warning from the picker returns to the picker on the same row; on one from a typed form it closes.

---

## Part 1c-1: the names table and the status line

**Base:** `fc43f71` on `main`.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/models.rs` (new) | The names table, `name`, `provider_name`. |
| `crates/fusor-tui/src/models/tests.rs` (new) | Its tests. |
| `crates/fusor-tui/src/lib.rs` | `mod models;` in the module list (`lib.rs:6` to `23`). |
| `crates/fusor-tui/src/status.rs` | `facts` takes the name to show. |
| `crates/fusor-tui/src/app.rs` | `status_parts` passes friendly names. |
| `crates/fusor-tui/src/commands/tests.rs` | Thirteen tests assert names on the status line. |
| `crates/fusor-tui/src/tests.rs` | The one other caller of `facts` (line 1567). |
| `CHANGELOG.md` | One entry under `[Unreleased]`. |

Nothing else. `crates/fusor-policy` is frozen. Do not touch it.

### Task 1: the table

**Change.** `models.rs` as "The names table" above, with `#[cfg(test)] mod tests;` at its end.

**Tests,** in `models/tests.rs`:

- `a_model_with_no_name_row_shows_its_id` (spec): `name` of `anthropic:claude-opus-5-5` is `Opus 5.5`; of `anthropic:claude-unknown-9` it is `claude-unknown-9`; of `openai:claude-opus-5-5` it is `claude-opus-5-5`, because the provider is part of the key.
- `every_name_row_has_a_bundled_price_row`: each table row's reference is found by `lookup_ref` in `load_price_table(BUILTIN_PRICES, None)` (`pricing.rs:288`, `26`).
- `the_names_table_has_no_duplicate_ids`.

**Verify:** `cargo test -p fusor-tui --lib models::`.

### Task 2: the status line

**Change.**

- `Status::facts` (`status.rs:43`) becomes `facts(&self, model: &str, next: Option<&str>)` and shows `model` where it shows `self.model` today. `Status.model` stays the bare id; `show_model` (`app.rs:586`) is not changed. `facts` has two callers: `App::status_parts` and one test (`tests.rs:1567`), which becomes `a.status.facts(&a.status.model, None)` and asserts what it asserted.
- `App::status_parts` (`app.rs:883`): with a session, `model` is `models::name(&ctl.model)` and `next` is `models::name` of the waiting change. With no session it passes `self.status.model` and `None`, as today.
- `CHANGELOG.md`: the status line shows a model's name, such as `Opus 5.5`; a model Fusor has no name for shows its id; `/status` and the notes keep the full reference.

**Tests.** New, in `commands/tests.rs`:

- `the_status_line_shows_the_models_name_and_status_keeps_the_reference`: a chat on `claude-opus-5-5`. `status_line()` holds `Opus 5.5` and not `claude-opus-5-5`. After `/status` the screen holds `model: anthropic:claude-opus-5-5 · effort`.
- `the_status_line_shows_the_id_of_a_model_with_no_name`: the launch's model and price row are `claude-unknown-9`; `status_line()` holds it.

Existing tests that change, all in `commands/tests.rs`. In each, only the assertions on `status_line()` and `live_region()` change: `claude-opus-5-5` becomes `Opus 5.5`, `claude-sonnet-5-5` becomes `Sonnet 5.5`, `claude-haiku-5-5` becomes `Haiku 5.5`. Add three constants for the names. Assertions on notes, `/status`, the provider's requests and the log stay as they are. The reason is the same for all: the status line now shows the name.

| Test | Lines |
| --- | --- |
| `model_switch_applies_to_the_next_request` | 164, 173 |
| `the_status_line_shows_a_waiting_change_until_its_request` | 196, 214 |
| `choosing_the_model_in_use_cancels_a_waiting_change` | 229 |
| `choose_original_with_queued_event` | 287, 309 |
| `a_dropped_no_op_does_not_leave_a_change_waiting_on_the_status_line` | 339, 347 |
| `a_choice_made_before_an_undo_is_shown_waits_on_the_status_line` | 374, 381 |
| `choices_made_before_a_change_is_shown_end_on_the_last_one` | 407, 415 |
| `a_drop_read_after_its_replacement_was_taken_does_not_hide_the_change` | 441 |
| `an_older_drop_does_not_clear_a_new_request_for_the_same_model` | 473, 480 |
| `the_model_command_compacts_first_when_the_conversation_does_not_fit` | 563 |
| `the_status_line_goes_back_when_a_change_is_dropped` | 594 |
| `the_status_line_goes_back_when_a_change_is_undone` | 629 |
| `an_older_change_does_not_replace_a_newer_choice_on_the_status_line` | 679, 685 |

Where one of these says a model is not on the line (`!line.contains(FIRST)`), change it to the name too, or the check passes for the wrong reason.

`status_line_shows_mode_spend_and_sandbox_off` (line 97) is not changed: its app has no session, so the line shows `Status.model`. The task panel keeps model ids (`approvals/tests.rs:652`); that is step 3's.

**Verify:** `cargo test -p fusor-tui --lib commands::`.

### Verifying 1c-1

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p fusor-tui -p fusor-code --features fusor-tui/test-rig,fusor-code/test-rig --all-targets -- -D warnings
cargo build --workspace --tests
cargo test -p fusor-tui --lib models::
cargo test -p fusor-tui --lib commands::
cargo test -p fusor-tui --lib -- --skip panel:: --skip landings:: --skip quit:: --skip resume::
```

The first two are the pre-commit hook (`.githooks/pre-commit`). The third is CI's second lint job; it also compiles the terminal rig's tests. The last runs the chat's tests less the four modules that build git repositories; say in the hand-back whether the sandbox let it run.

**The builder's sandbox cannot run** tests that start a process or need git. The integrator runs `cargo test -p fusor-tui --lib` as a whole and `cargo test -p fusor-tui --features test-rig --test terminal`. The builder cannot commit; the integrator commits through the hooks.

### How the reviewer checks 1c-1

1. The diff touches only the files in the table.
2. `Status.model` and `show_model` are unchanged; only `facts` and `status_parts` changed.
3. The thirteen tests changed only in their status-line assertions. No assertion on a note, on `/status` or on a request changed.
4. No negative assertion still names an id the line can no longer hold.
5. Reproduce one claim: make `name` return the id always, and see `the_status_line_shows_the_models_name_and_status_keeps_the_reference` fail.

---

## Part 1c-2: the area's rows and an empty picker

**Base:** 1c-1's merge commit.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/models.rs` | `Picker` (empty for now), `on_key`, `render`, `PICKER_FLOOR`. |
| `crates/fusor-tui/src/app.rs` | The three fields, `overlay_rows`, `set_rows`, `close_overlay`, the key branch, the paste rule, `popup`. |
| `crates/fusor-tui/src/commands.rs` | `/model` with no name opens the picker; the help text. |
| `crates/fusor-tui/src/render.rs` | The one branch. |
| `crates/fusor-tui/src/lib.rs` | `Chat.height`, `wanted_height`, `remake`, the change to `draw_inner`, `end_run`. |
| `crates/fusor-tui/src/tests.rs` | `chat_sized(launch, cols, rows)`; `chat` calls it with 80 and 30. |
| `crates/fusor-tui/src/models/tests.rs`, `src/commands/tests.rs` | Tests. |
| `crates/fusor-tui/tests/terminal.rs` | Two rig tests. |

### Task 3: the state, the keys and the empty picker

**Change.**

- `models::PICKER_FLOOR: u16 = 10`. `Picker` is an empty struct in this part. `App` gains `picker`, `warning` (a placeholder type until 1c-5; always `None`) and `rows`, with `overlay_rows`, `set_rows` and `close_overlay` as in "State" and "The area's rows".
- `commands::model` (`commands.rs:175`), the branch with no name (`commands.rs:179` to `189`), becomes:
  - the session is quitting or ending (`app.quitting`, `app.ending`): the notice `not available: the session is ending`;
  - `app.rows` under 10: the note `The picker needs 10 rows; this terminal has N. Use /model NAME.`;
  - else `app.picker = Some(Picker::default())`.

  The note it wrote before is gone; `/status` shows the same facts (`commands.rs:343` to `347`).
- `COMMANDS` (`commands.rs:56` to `59`): `/model` is `[name] choose the lead's model from a list, or switch to NAME from the next request`.
- `App::on_key`: the branch and rows 4 and 6 of the key table. `models::on_key` in this part: Esc closes; Ctrl+C with the lead idle closes; every other key does nothing.
- `App::on_paste` (`app.rs:567`): with the picker or warning open and no approval comment being typed, return after `last_key` and the pause are updated (D17).
- `App::popup` (`app.rs:864`) is empty while the picker or warning is open.
- `render` gains its branch. `models::render` in this part draws the task panel as "Drawing" says, and under it four rows: `Select lead`, the subtitle (D8), a blank row, `esc close`. In this part `overlay_rows` is 12 for the picker. That is on purpose: 12 differs from the usual 10, so opening and closing re-create the area and Task 4's tests exercise it. 1c-3 replaces the 12 with the list's height.

**Tests,** in `models/tests.rs`, on a `Chat` from `chat` or `chat_sized`, with `launch` and `env` from `crate::tests`:

- `the_model_command_opens_the_picker_and_esc_closes_it`: after `/model` the live region's first row is `Select lead`, and it holds no `─` and no `ready (`. After Esc the live region holds `ready (` and two rules, and the transcript gained no note.
- `keys_typed_in_the_picker_do_not_reach_the_input`: with the picker open, type `hello`, Up, Tab, Shift+Tab, and Ctrl+D. After Esc the editor is empty, the mode is unchanged, and the chat is not quitting.
- `esc_under_the_picker_does_not_interrupt_a_working_lead`: a `HeldProvider` holds the first request (as `tests.rs` uses it). Open the picker, press Esc. The picker is closed and `app.interrupting` is false. Press Esc again: now it is true.
- `ctrl_c_under_the_picker_interrupts_a_working_lead_and_closes_an_idle_one` (D9).
- `an_approval_prompt_takes_the_keys_and_the_picker_returns_as_it_was`: open the picker, then `app.on_request` with a request built as `render.rs:835` to `845` builds one, then `app.pause()`. The live region shows `Allow Bash?` and not `Select lead`. `y` answers it. The live region shows `Select lead` again.
- `keys_during_the_approval_pause_reach_neither_the_draft_nor_the_picker` (D10): press a key, then `on_request` at once, then `x` and Esc. The editor is empty, the picker is still open, and the prompt is not answered.
- `a_paste_under_the_picker_is_dropped` (D17).
- `the_model_command_is_refused_while_the_session_ends`.

Existing tests that change, in `commands/tests.rs`, because `/model` alone no longer writes a note:

- `the_status_line_shows_a_waiting_change_until_its_request`, lines 200 to 209: send `/status` in place of `/model`, and assert `model: anthropic:claude-opus-5-5 · effort` and `next: anthropic:claude-sonnet-5-5, from the next request`.
- `unpriced_model_is_refused`, lines 762 to 768: send `/status` in place of `/model`, and assert `model: anthropic:claude-opus-5-5 · effort`.

**Verify:** `cargo test -p fusor-tui --lib models::`, `cargo test -p fusor-tui --lib commands::`.

### Task 4: the rows

**Change.** `Chat.height`, `wanted_height`, `remake`, `draw_inner` and `end_run` as in "The area's rows: the exact sequence". `Chat::start` (`lib.rs:700` to `714`) keeps its own call to `inline_terminal`, uncapped (D16).

**Tests,** in `models/tests.rs`. `c.term.get_frame().area()` gives the area; `c.term.backend_mut().resize(cols, rows)` resizes, as `tests.rs:359` does.

- `the_picker_takes_its_rows_and_gives_them_back` (spec): at 80 by 30. One turn is answered first, so finished rows are above the area. Note the area's top row and `committed()`. The area is 10 rows. After `/model` and a draw: the area's top row is the same, its height is 12, and its first row is `Select lead`. After Esc and a draw: the same top row, height 10, the input frame is back, the two rows below the area are blank, and `committed()` is unchanged. Then the same with `c.app.delegating = true` set before the first draw (the flag alone adds the panel's six rows; no supervisor is needed): 16 rows, 18 while open, 16 after.
- `the_area_is_capped_at_the_terminals_height_before_it_is_made` (spec): at 80 by 12 with `c.app.delegating = true` set before the first draw. The usual height is then 16 and the picker's is 18, both over the terminal's 12 rows. One turn is answered first. Open the picker. The area's height is 12 and its top row is 0. `committed()` holds exactly the rows it held before, with no blank row added. Close it: the height is 12, the top row is 0, and `committed()` is again unchanged. Also assert that `wanted_height(12)` is 12 while the picker is open. (Without the cap in `remake`, closing asks the library for 16 rows on a 12-row terminal, which scrolls four blank rows into the scrollback.)
- `a_single_spare_row_above_goes_to_the_picker`: at 80 by 13, the area is 10 rows before, 13 while open (12 and the one spare row) and 10 after.
- `under_10_rows_the_picker_does_not_open_and_the_chat_says_so` (spec): at 80 by 8, after `/model`: `app.picker` is `None`, `committed()` holds `The picker needs 10 rows; this terminal has 8. Use /model NAME.`, and a key typed next reaches the editor.
- `a_resize_under_an_open_picker_re_creates_its_rows_and_closes_it_under_10` (spec): open at 80 by 30. Resize to 80 by 20 and draw: the picker is open, the area is 12 rows and ends at or above the screen's last row. Resize to 80 by 9 and draw: the picker is closed, `committed()` holds the note with `has 9`, and the live region holds `ready (`.
- `the_task_panel_stays_above_the_open_picker` (spec): `c.app.delegating = true` and `c.app.on_tasks(vec![task], vec![])`, with the task built as `render.rs:1014` to `1022` builds one. With the picker open, the area is 18 rows, its first row holds the task's title and the next row is `Select lead`. Call `on_tasks` again with a new title and draw: the first row holds the new title. Then draw `render` into a `TestBackend` of 80 by 10 with six tasks: `Select lead` is on the first row and no task row is drawn, because the picker keeps its floor.
- `a_closed_picker_leaves_nothing_in_the_scrollback` (spec): answer a turn, open, close, answer another turn with a reply of 30 lines so the area's old rows scroll off. Neither `committed()` nor the live region holds `Select lead`, the subtitle or `esc close`.
- `the_viewport_takes_a_single_spare_row_at_launch_and_on_resize` (`tests.rs:337`) must pass unchanged. It builds a git repository, so the integrator runs it.

In `tests/terminal.rs`, for the integrator to run (the builder writes them; the third lint command compiles them):

- `the_picker_opens_and_closes_on_a_real_terminal`: `Rig::start(100, false, vec![reply("hello")])`. Send a message and wait for `ready (`. Keep `trimmed_screen()`. Send `/model` and Enter; `see("Select lead")`; the screen holds no `ready (`. Send Esc, as `esc_interrupts_under_a_pty` sends it (line 432); `see("ready (")`. Then: `trimmed_screen()` equals the kept one; `screen_with_history()` holds no `Select lead`, holds `hello` once and holds exactly 200 `─`; `rig.output` holds no `\x1b[1;1r`.
- `under_10_rows_the_picker_says_so_on_a_real_terminal`: `Rig::spawn(open_size(80, 8), …)`; after `/model` the screen with its history holds the note once.

What the rig can assert: the rows on the screen while open, that the screen after closing equals the screen before opening, what is in the scrollback, and the bytes written. It cannot see the library's area; the `TestBackend` tests above assert that.

**Verify:** `cargo test -p fusor-tui --lib models::`.

### Verifying 1c-2

The seven commands of 1c-1, and:

```sh
cargo test -p fusor-tui --lib render::
```

**Integrator only:** `cargo test -p fusor-tui --lib` as a whole (`tests::the_viewport_takes_a_single_spare_row_at_launch_and_on_resize` and the panel tests draw the area on short terminals), and `cargo test -p fusor-tui --features test-rig --test terminal`, which holds the two new rig tests and every resize test that must not change.

### How the reviewer checks 1c-2

1. `Chat::start` is unchanged but for `height` and `set_rows`. With no picker, `draw_inner` re-creates the area exactly when it did before.
2. `remake` clears before it re-creates, and passes `height.min(rows)`.
3. The key branch sits after the approval prompt and before the file popup. Ctrl+C while the lead works is above it.
4. `render` reaches `models::render` only with no approval prompt.
5. The app holds no model, no size and no waiting change for the picker.
6. Reproduce one claim: remove the cap in `remake` and see `the_area_is_capped_at_the_terminals_height_before_it_is_made` fail.
7. The integrator's run of the terminal rig is green, the existing resize tests included.

---

## Part 1c-3: Select lead

**Base:** 1c-2's merge commit.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/models.rs` | The groups, the rows, the cursor, folding, numbers, the layout, the detail line, the footer, the short form. |
| `crates/fusor-tui/src/banner.rs` | `BLUE` (line 58) and `colour` (line 84) become `pub(crate)`. |
| `crates/fusor-tui/src/commands.rs` | `change_model`, shared by the command and the picker. |
| `crates/fusor-tui/src/app.rs` | `overlay_rows` uses the list's height. |
| `crates/fusor-tui/src/models/tests.rs` | Tests. |
| `crates/fusor-tui/tests/terminal.rs` | One rig test. |
| `CHANGELOG.md` | One entry. |

### Task 5: the list and its layout

**Change.**

- `models::groups(prices: &PriceTable, provider: ProviderId) -> Vec<Group>` by decision D2. A price key becomes a reference so: a bare key is Anthropic's; `p:rest`, where `p` is a provider's `as_str` (`fusor-protocol/src/usage.rs:190`), is that provider's; duplicates are dropped. The functions that lay rows out take `&[Group]`, so tests can pass more than one.
- A row's facts, worked out at each draw from `Controls`: in use (`ctl.model`), waiting (`ctl.waiting()`), the price or `no price` (`ctl.switch.prices().lookup_ref`), too large.
- The layout of "The list's layout", roomy and short, as a function from the picker, the facts, a width and a height to lines. The narrow rules are 1c-4's: until then a row wider than `W` is cut.
- `overlay_rows` for the picker: the list's rows with every provider open, the blank rows between groups, plus 7; at least 10.
- `Picker::default` is replaced by `Picker::open(ctl)`, with the cursor on the model in use (D5).

**Tests,** in `models/tests.rs`. Add a helper `picker_prices()`: the five Anthropic rows with the bundled rates and a window of 1,000,000 each, built as `tests.rs:55` to `75` builds its table, and put it in the launch's `deps.prices`. `launch_with_other` (`commands/tests.rs:59`) is private to its module: move it to `crate::tests` where a test here needs it. Add a helper that draws `render` into a `TestBackend` of a given size and returns `rows(buffer)`.

- `the_picker_shows_every_row_at_30_rows_by_100_columns` (spec): a chat at 100 by 30 on `picker_prices()`, lead Opus 5.5. After `/model`, the area's 13 rows equal the roomy screen above, row for row, but for one thing: until 1c-4 the footer has no `/ filter`. The cell of `❯` is not dim; the description cells are.
- `a_model_row_shows_its_list_token_rates` (spec): the five price texts, each ending at column 96. A row with base rates 2.50 and 0.125 reads `$2.50 in / $0.125 out`. A model with `long_prompt` rates still shows its base rates.
- `a_row_for_a_model_with_no_name_row_shows_its_id`: a sixth price row `claude-unknown-9` is listed last, numbered 6, with its id as the name and no description.
- `numbers_run_through_open_providers_and_stop_at_nine` (spec): the layout function with three hand-built groups of 5, 3 and 4 models, the second folded. The first group is numbered 1 to 5, the folded group shows `▸ NAME (3 models)` and no model row, the third is numbered 6 to 9, and its last three rows have three spaces where the number would be.
- `an_unavailable_entry_gives_its_reason_and_changes_nothing` (spec): the table lacks `claude-fable-5-1`. Its row ends `no price` at column 96 and is dim as a whole. With the cursor on it the detail line is `claude-fable-5-1 · no price · add it to ~/.fusor/prices.json`. Enter leaves the picker open and `ctl.switch.waiting()` `None`.
- `an_entry_that_cannot_be_chosen_drops_the_enter_and_s_hints` (spec, correction 6): on that row the footer is `↑↓ move · ←→ fold · 1-9 jump · esc close` (with `/ filter` from 1c-4). On a row that can be chosen it holds `enter use this session`. No footer in any state holds `s this session`, and `s` and `S` change nothing.
- `a_too_large_row_is_tagged_and_keeps_its_enter_hint`: the launch's `compact_at` gives the second model 5,000, and a first turn reports 6,000 (`large_turn`, `commands/tests.rs:486`; move it to `crate::tests` or copy it). The row ends `$2 in / $10 out  too large`, the footer keeps `enter use this session`, and the detail line holds `too large` and `enter compacts first`.
- `a_waiting_change_is_marked_on_its_row`: after `/model claude-sonnet-5-5`, the picker shows `Sonnet 5.5 →` and `Opus 5.5 ✓`, and the detail line of the Sonnet row ends `waits for the next request`. After the next request is answered and the picker is opened again, `✓` is on Sonnet 5.5 and there is no `→`.
- `a_short_picker_drops_its_blank_rows_and_then_scrolls`: at 100 by 12 the 13 rows become 10 with no blank row. With a sixth and a seventh model at 100 by 10, six list rows show, the title's right is `1-6 of 8`, and after Down to the last row it is `3-8 of 8` and `❯` is on the last list row.
- `the_picker_is_capped_on_a_terminal_shorter_than_its_list`: at 100 by 12 with one answered turn: the area is 12 rows from row 0 and `committed()` is unchanged by opening and by closing.

**Verify:** `cargo test -p fusor-tui --lib models::`.

### Task 6: moving, folding and choosing

**Change.**

- `models::on_key`: the picker's key table, less `/`.
- `commands::change_model(app, next: ModelRef)`: the body of `commands::model` from the provider check on (`commands.rs:198` to `233`), unchanged in what it does. `model` parses the name and calls it. Enter on a model row calls it and closes the picker, when it wrote a note and not a notice.
- `CHANGELOG.md`: `/model` with no name opens a list of the lead's provider's models with their list prices; Enter switches for this session from the next request.

**Tests:**

- `a_digit_moves_the_cursor_and_chooses_nothing` (spec): `5` puts `❯` on Haiku 5.5 and the detail line on its id; `ctl.switch.waiting()` is `None` and the picker is open. `9` and `0` with five models change nothing.
- `up_and_down_stop_at_the_ends_and_cross_the_provider_row`.
- `left_folds_the_provider_and_enter_opens_it` (D5, D6): Left on a model row leaves `▸ Anthropic (5 models)` with `❯` on it, the footer holds `enter open`, and the detail line is `Anthropic · 5 models`. Enter opens it, and the footer then holds `enter fold`.
- `enter_chooses_the_model_for_the_session`: Down then Enter. The picker is closed, `committed()` holds `model: anthropic:claude-sonnet-5-5 from the next request.`, the status line holds `Opus 5.5 (Sonnet 5.5 next request)`, and after a message the request names the new model.
- `enter_on_the_model_in_use_cancels_a_waiting_change`: as `choosing_the_model_in_use_cancels_a_waiting_change` (`commands/tests.rs:222`), through the picker.
- `the_picker_follows_a_change_that_takes_effect_while_it_is_open`: with a change waiting and the picker open, send the event `ModelSwitched` through `c.on_live` (as `commands/tests.rs:680` does). On the next draw `✓` has moved and `→` is gone; the cursor has not moved.

In `tests/terminal.rs`, for the integrator: `the_picker_lists_the_bundled_models_on_a_real_terminal`: at `open_size(100, 30)`, after `/model` the screen holds `▾ Anthropic`, `Opus 5.5 ✓` and `$4 in / $20 out`. Send Down and Enter; `see("from the next request")`; the screen with its history holds no `Select lead`.

**Verify:** `cargo test -p fusor-tui --lib models::`, `cargo test -p fusor-tui --lib commands::`.

### Verifying 1c-3

The seven commands of 1c-1 and `cargo test -p fusor-tui --lib render::`. **Integrator only:** the two of 1c-2.

### How the reviewer checks 1c-3

1. `Picker` holds a cursor, a set of folded providers and nothing about the session. `✓`, `→`, `too large` and the prices are worked out at each draw.
2. `change_model` is the old body moved, with no change to its notes or its request.
3. The roomy test compares all 13 rows exactly, at 96 columns.
4. Too large uses the session's rule: at or over the limit; the threshold, else the window.
5. No `s` hint, and `s` does nothing.
6. Reproduce one claim: number folded providers' models too, and see `numbers_run_through_open_providers_and_stop_at_nine` fail.

---

## Part 1c-4: the filter and the narrow forms

**Base:** 1c-3's merge commit.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-tui/src/models.rs` | The filter; the narrow rules. |
| `crates/fusor-tui/src/app.rs` | A paste into an open filter line. |
| `crates/fusor-tui/src/models/tests.rs` | Tests. |

### Task 7: the filter

**Change.**

- `/` opens the filter line in place of the subtitle. The line shows `/` and the text, with the terminal's cursor after it. The footer is `type to filter · ↑↓ move · enter keep · esc clear`.
- The keys of the open line are in the key section. A paste adds its printable characters (D17).
- A model matches when the text, case ignored, is part of its friendly name or of its model id. A provider row stays while one of its models matches, and shows open (D19). An empty text matches everything.
- When the cursor's row no longer matches, the cursor moves to the first model row that does.
- The title's right shows `N matches`, or `1 match`, in place of the scrolling count. With none, the list is the one dim row `No match`, the detail line is empty, and the footer has no enter hint.
- Enter closes the line and keeps the filter. The subtitle is then `Filter: TEXT`, and the footer is the usual one with `esc clear filter` for `esc close`. Esc clears the filter; the next Esc closes the picker.
- The footer everywhere gains `/ filter` after `1-9 jump`. Update the last row that `the_picker_shows_every_row_at_30_rows_by_100_columns` and `an_entry_that_cannot_be_chosen_drops_the_enter_and_s_hints` expect.

**Tests:**

- `typing_s_or_a_digit_in_the_filter_chooses_nothing` (spec): `/`, then `s`, `5`, `S`. The line shows `/s5S`, the cursor did not jump to the fifth model, `ctl.switch.waiting()` is `None`, and the picker is open.
- `the_filter_matches_the_name_and_the_id_in_any_case`: `/SONNET` leaves the provider row and the Sonnet row, with `1 match`; `/5-5` leaves the three whose ids hold it; `/zzz` shows `No match` and `0 matches`.
- `enter_keeps_the_filter_and_digits_work_again`: `/5-5`, Enter. The subtitle is `Filter: 5-5`. `2` moves the cursor to the second row left, Sonnet 5.5. Enter chooses it.
- `esc_clears_the_filter_and_a_second_esc_closes`: both from the open line and from a kept filter.
- `a_filter_opens_a_folded_provider_and_the_fold_returns` (D19).
- `the_filter_line_shows_the_cursor`: the backend's cursor is after the text on the second row; with the line closed, no cursor is set.

**Verify:** `cargo test -p fusor-tui --lib models::`.

### Task 8: the narrow forms

**Change.** The narrow rules of "The list's layout".

**Tests:**

- `the_picker_fits_10_rows_and_keeps_its_choice_keys_at_60_columns` (spec): the ten rows equal the 60-column screen above, row for row. The footer keeps `enter use this session` and `esc close`.
- `a_narrow_picker_drops_the_description_then_the_price`: at 67 columns the descriptions show; at 66 they are gone and the prices show (the Sonnet row needs 67). At 45 columns the prices still show; at 44 they are gone, a `no price` row still ends `no price`, and the detail line reads `claude-opus-5-5 · $4 in / $20 out · sent to…`, cut with `…`.
- `a_narrow_footer_drops_jump_then_filter_then_fold`: the footer is whole at 76 columns, has no `1-9 jump` at 70, no `/ filter` either at 60, and no `←→ fold` either at 50.
- `under_80_columns_the_subtitle_is_short`: at 79 and at 80.
- `a_long_name_is_cut_with_an_ellipsis`: an id of 40 characters with no name row fills a name column of 32 and ends `…`.

**Verify:** `cargo test -p fusor-tui --lib models::`.

### Verifying 1c-4

The seven commands of 1c-1 and `cargo test -p fusor-tui --lib render::`. **Integrator only:** the two of 1c-2.

### How the reviewer checks 1c-4

1. In the open filter line no key but Up, Down, Enter, Backspace and Esc acts; `/` itself is text there.
2. The filter text is the only new state.
3. The 60-column test compares all ten rows exactly.
4. The enter and esc hints are never dropped from a footer.
5. Reproduce one claim: let a digit jump inside the open filter line, and see `typing_s_or_a_digit_in_the_filter_chooses_nothing` fail.

---

## Part 1c-5: the warning and the estimate

**Base:** 1c-4's merge commit.

### Files

| File | Change |
| --- | --- |
| `crates/fusor-agent/src/session.rs` | `SwitchRequest.compact_always`; the compaction condition; the drop report with no limit. |
| `crates/fusor-agent/src/live.rs` | The doc comment of `ModelSwitchDropped.limit`. |
| `crates/fusor-agent/tests/compact.rs` | Two tests. |
| `crates/fusor-tui/src/models.rs` | `Warning`, `estimate`, its rows, its keys, `warning_fits`. |
| `crates/fusor-tui/src/commands.rs` | `change_model` asks first when the rule says so. |
| `crates/fusor-tui/src/app.rs` | `announce_warning`. |
| `crates/fusor-tui/src/lib.rs` | `draw_inner` writes a too-tall warning above the area. |
| `crates/fusor-tui/src/models/tests.rs`, `src/commands/tests.rs` | Tests. |
| `crates/fusor-tui/tests/terminal.rs` | One rig test. |
| `CHANGELOG.md` | One entry. |

This is the only part that touches `crates/fusor-agent`, and only for the one flag.

### Task 9: compact first, always

**Change,** in `session.rs`:

- `SwitchRequest` (line 347) gains `pub compact_always: bool`, documented "Compact on the old model first even when the history fits the new one." `SwitchRequest::new` (line 362) sets it false. Every other place that builds one spreads from `new` (`session.rs:1271`, `commands.rs:207`, `tests/compact.rs:47`), so nothing else changes.
- In `switch_before_request`, the condition at line 848 becomes `request.compact_always || (request.compact_first && limit.is_some_and(|limit| size >= limit))`. The rest of that block is unchanged: a resend still waits, an interrupted summary still leaves the change waiting.
- The report at lines 873 to 885 becomes: report when `report && (rejected || limit.is_some_and(|limit| size >= limit))`, with `limit: limit.unwrap_or(0)` in the event (correction 3).
- `live.rs:79`: document that `limit` is 0 when nothing was compared. The chat's note for `CompactionFailed` uses neither figure (`app.rs:743`).

**Tests,** in `crates/fusor-agent/tests/compact.rs`, with its harness (`change`, line 47):

- `a_forced_compaction_runs_when_the_history_fits`: a change with `compact_first` and `compact_always` and a threshold far over the size. The provider's requests are the first turn's, then a summary's on the old model, then one that names the new model and starts from the summary. The log holds `CompactionStarted { reason: Requested }`, `HistoryReplaced`, then `ModelSwitch`.
- `a_rejected_forced_compaction_with_no_limit_is_reported`: the new model has no window and the request no threshold; the summary reply is a tool call. No `ModelSwitch` is written, the next request names the old model, and the live channel carries `ModelSwitchDropped` with `CompactionFailed` and `limit: 0`.

**Verify:** `cargo test -p fusor-agent --test compact`.

### Task 10: the estimate and the warning's rows

**Change.**

- `models::estimate(price: &ModelPrice, tier: CacheTier, size: u64) -> Option<Estimate>`, where `Estimate` holds the rate, the dollars and whether the long-prompt rates were used; `None` when the tier has no rate. The arithmetic is in "The warning".
- The warning's rows as a function from its facts (the names, the size, the tier, the estimate, the limit when too large, where it is sent) and a width to lines, with the three forms: roomy, no blank rows, and the short form. `models::warning_fits(app, area) -> bool`.
- `models::render` draws the warning when one is set, in the picker's place.
- `App::announce_warning` writes the full warning above the area once, and `Chat::draw_inner` calls it when `warning_fits` is false and no approval prompt is up, beside the prompt's own check (`lib.rs:863` to `870`).

**Tests,** in `models/tests.rs`:

- `the_estimate_uses_the_long_prompt_rate_past_its_threshold`: a price with a threshold of 100: at 100 the base rate, at 101 the long one.
- `the_warning_fits_10_rows_and_80_columns` (spec, correction 6): the row function with the mock's facts gives the ten rows of "The warning", exactly, each at most 80 columns. In 8 rows it gives the same rows without the two blank ones. With a 13-character name every row still fits 80 columns.
- `a_missing_rate_shows_cost_unknown_and_no_number` (spec): a price whose `cache_write` is empty. The History row is `  History    412,000 tokens`, the Estimate row is `  Estimate   cost unknown`, and no row holds `$`. Through the chat: Enter sends a request whose record has no `estimate_usd` and `confirmed` true.
- `the_too_large_form_offers_compact_first_only`: the subtitle, the Estimate row and the answer row of the too-large form, exactly.
- `a_warning_too_tall_for_the_area_is_written_above_it_with_its_answer_row_kept` (spec): a chat at 80 by 6, a first turn that reports 30,000 prompt tokens, then `/model claude-sonnet-5-5`. `committed()` holds the title and the History row. The live region is the title, `  (shown in full above)` and the answer row. After a second draw `committed()` still holds the title once.

**Verify:** `cargo test -p fusor-tui --lib models::`.

### Task 11: asking, and the answers

**Change.**

- `commands::change_model` (1c-3), after the provider check and before the request:
  - the model is the one in use: as today, never a warning;
  - the model has no price: as today; `request` refuses and the notice says so;
  - the skip rule holds (D12): as today, with `confirmed` false;
  - else `app.warning = Some(…)`, with whether the picker is open.
- The warning's keys and the table that maps answers onto `SwitchRequest`. Too large is worked out at each key, so Enter does nothing exactly when the answer row does not offer it.
- `overlay_rows` returns 10 for a warning with no picker.
- `CHANGELOG.md`: a change of the lead's model over 20,000 tokens now asks first, with the size, the cache-write rate and an estimate of the first request's cost; `c` compacts the conversation on the model in use first.

**Tests,** in `models/tests.rs` unless said. A helper builds a first turn that reports 30,000 prompt tokens, as `large_turn` does with 6,000.

- `a_short_history_switches_without_asking` (spec): before any request, and after a turn that reports 100 tokens, `/model claude-sonnet-5-5` opens no warning and writes today's note. The record, once the change takes effect, has `confirmed` false and no `estimate_usd`.
- `the_estimate_is_the_history_size_times_the_new_models_write_rate` (spec): after the 30,000-token turn, `/model claude-sonnet-5-5` opens the warning. Read `size` from `ctl.switch.size()`. The History row is `  History    SIZE tokens at $10.00 per million (1h cache write)`, from the test table's long-tier rate (`tests.rs:61`), and the Estimate row holds `status::usd(size × 10 ÷ 1,000,000)`. Enter, then a message: the record has `estimate_usd` equal to that product, unrounded, and `confirmed` true.
- `a_too_large_entry_opens_the_warning_with_compact_first_only` (spec): the launch's `compact_at` gives the second model 25,000. In the picker its row ends `too large`. Enter on it opens the warning in its too-large form. Enter there does nothing: the warning stays and nothing waits. `c` closes the warning and the picker. With a summary and a reply scripted, the provider's requests name the first model, the first model (the summary), then the second. The record has `confirmed` true and no `estimate_usd`, and comes after `CompactionStarted { reason: Requested }`.
- `c_compacts_first_even_when_the_conversation_fits`: no threshold. `c` on the warning. The requests are as above, and the note is `model: anthropic:claude-sonnet-5-5 from the next request, after the conversation is compacted on anthropic:claude-opus-5-5.`
- `esc_on_the_warning_returns_to_the_picker_on_the_same_row`: the picker is open with `❯` on the same row, and nothing waits.
- `esc_on_a_typed_warning_closes_it_and_changes_nothing`: the live region holds `ready (`, no note was written, and nothing waits.
- `a_typed_warning_re_creates_no_area`: the area's top row and height are the same before the warning, while it is open and after, with and without `c.app.delegating`.
- `the_warning_owns_its_keys`: letters, Tab and Up change nothing and reach no editor; an approval prompt takes priority and the warning returns after its answer.
- `the_warning_follows_the_session`: with the warning open, a larger turn's events arrive. The History row shows the new size on the next draw.

Existing tests: none changes. No existing test sends `/model NAME` after a turn of 20,000 tokens or more: the largest is `large_turn`, 6,000 (`commands/tests.rs:486`), so each still skips the warning. If one fails, stop and report it.

In `tests/terminal.rs`, for the integrator: `the_warning_is_answered_on_a_real_terminal`: the script's first reply is 70,000 characters of text, so the size passes 20,000. After it, send `/model sonnet` and Enter; `see("Change the lead to Sonnet 5.5?")`; the screen holds `1h cache write` and `enter change`. Send Enter; `see("from the next request")` and `see("ready (")`. The screen with its history holds no `Change the lead to`.

**Verify:** `cargo test -p fusor-tui --lib models::`, `cargo test -p fusor-tui --lib commands::`.

### Verifying 1c-5

The seven commands of 1c-1, `cargo test -p fusor-tui --lib render::`, and:

```sh
cargo test -p fusor-agent --lib
cargo test -p fusor-agent --test compact --test rebuild --test resume
```

**Integrator only:**

- `cargo test -p fusor-agent --test hooks --test lead_loop`: they run shell commands, and hold the tests of `set` that the session change must not break.
- `cargo test -p fusor-supervisor`: it builds sessions on the changed `Session`.
- `cargo test -p fusor-tui --lib` as a whole, and `cargo test -p fusor-tui --features test-rig --test terminal`.
- `cargo test -p fusor-code` as a whole.

### How the reviewer checks 1c-5

1. In `crates/fusor-agent` the diff is the one field, the one condition, the report, a doc comment and two tests.
2. The estimate reads `cache_write.get(&tier)` and never falls back to another rate.
3. The warning holds the model asked for, where it came from and whether it was announced. The size, the estimate and too large are read at each draw and each key.
4. The four answers build the four requests of the table, and Esc builds none.
5. The skip rule is `status.context.is_none()` or a size under 20,000, in one place.
6. A typed warning re-creates no area.
7. Reproduce one claim: use the base rates always, and see `the_estimate_uses_the_long_prompt_rate_past_its_threshold` fail.
8. All 21 of the spec's remaining tests exist by name across the five parts: one in 1c-1, six in 1c-2, six in 1c-3, two in 1c-4, six in 1c-5.

---

## Out of scope for every part

Do not start any of these.

- Select fusion, Select sidekick, the Lead and Sidekick rows, slugs, the range bar, the spark, the usage tally and the blended rate. They are step 3. So are the sidekick's message in the warning, the fusion on the status line and each task's own model in the panel.
- A model at another provider, the `no key` reason, the destination rule, "from the next turn" and the warning that is never skipped for a new destination. They are step 2. The provider check in `/model` stays (`commands.rs:198`).
- Saving a default, the `s` key, `/model save`, `/model sidekick`, `/model A+B`, `--fusion`, settings and resume. They are step 4. `COMMANDS` gains no entry.
- New models, price rows and name rows for them. They are step 5.
- `plan` notes, `allowance used up` and anything of the sign-in design.
- A change to the launch's own call that makes the area (`lib.rs:714`), or to the usual height on a short terminal.
- `/compact`, the README and the setup pages.
- Anything in `crates/fusor-policy`.

## Noted, not fixed

- At launch the usual height is still passed to the library uncapped (`lib.rs:701`, `714`). On a terminal shorter than the usual height this scrolls blank rows into the scrollback at the start. 1c caps every re-creation and leaves the launch as it is (D16).
